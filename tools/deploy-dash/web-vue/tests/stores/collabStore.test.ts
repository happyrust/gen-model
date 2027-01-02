// collabStore（异地协同）的用例：列表探测、页签显隐、向导从选成员到下发收敛、组状态和拓扑实况的轮询、组上的操作和操作弹窗、
// 进页和定时器。查的是发出去的请求和旧页面一样（每台服务器各自的先后，下发时各成员是并发的）、阶段和提示对，
// 以及共享密钥和 Broker 口令只在内存里。假的是两台服务器（fetch）、确认框和「等一会儿」。
// 本页这台（甲）上是默认站点 PLANT-A，装了中继；存着的另一台（二号机）上是非默认站点 PLANT-B，报了 collab.activity.v1。
import fs from 'node:fs';
import path from 'node:path';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { liveEvents, liveMerge } from '../../src/domain/collabLive.js';
import { collabMemberKey, collabRetryPlan, planSteps } from '../../src/domain/collabPlan.js';
import { useCollabStore, type CollabDom, type CollabOpForm } from '../../src/stores/collabStore';
import { COLLAB_VIEW_KEY } from '../../src/stores/storageKeys';
import { useUiStore } from '../../src/stores/uiStore';

vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const flush = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0)); };

const LOCAL = location.origin;
const HOST = new URL(LOCAL).hostname;
const OTHER = 'http://10.0.0.9:8600';
const KEY_A: string = collabMemberKey({ origin: LOCAL, site: 'PLANT-A' });
const KEY_B: string = collabMemberKey({ origin: OTHER, site: 'PLANT-B' });
const FW = 'netsh advfirewall firewall add rule name=collab-mqtt dir=in action=allow protocol=TCP localport=1883';
const SITE_A = { name: 'PLANT-A', is_default: true, state: 'configured', ports: { backend: 8022 }, code: 'SCB' };
const SITE_B = { name: 'PLANT-B', is_default: false, state: 'configured', ports: { backend: 8122 }, code: 'scb' };
/** 已经建好的组（grouped 时两个站点都拿它答） */
const GROUP = {
  schema: 1, group_id: 'scb', project_code: 'SCB', rev: 2, updated_at: '2026-11-25T08:00:00Z', updated_by: 'web-dashboard',
  broker: { server: LOCAL, host: HOST, port: 1883, username: 'collab-scb' },
  members: [
    { server: LOCAL, agent_url: LOCAL, site: 'PLANT-A', location: 'site-a', location_dbs: [7997], broker_host: '127.0.0.1', advertise_base: 'http://' + HOST + ':8022', joined_at: '2026-11-25T08:00:00Z' },
    { server: OTHER, agent_url: OTHER, site: 'PLANT-B', location: 'site-b', location_dbs: [1112], broker_host: HOST, advertise_base: 'http://10.0.0.9:8122', joined_at: '2026-11-25T08:00:00Z' }
  ]
};

interface Seen { who: string; method: string; path: string; body: string }
let seen: Seen[] = [];
/** 两个站点是不是已经在组里 */
let grouped = false;
let currentGroups = new Map<string, typeof GROUP | null>();
const operation = (x: Seen) => x.path.endsWith('/management') ? JSON.parse(x.body) : {};
const actionOf = (x: Seen) => operation(x).action;
const applied = (who: string) => seen.filter(x => x.who === who && operation(x).phase === 'apply');
const actions = (who: string) => applied(who).map(x => actionOf(x) || 'broker.' + operation(x).kind);
const runStatus = { active: true, pending_activation: false, running_generation: 'new', config_generation: 'new' };
/** 个别用例改某个请求的答复；返回 undefined 就按缺省的答，抛错就是服务器报错 */
let override: (s: Seen) => unknown = () => undefined;

// 两台服务器缺省怎么答
function answer(s: Seen): unknown {
  const local = s.who === '本机';
  const p = s.path;
  const pre = local ? '/v1' : '/v1/sites/PLANT-B';
  if (p.endsWith('/management')) {
    const { phase, action, plan, group_id, port, kind } = operation(s);
    if (p === '/v1/broker/management') return { verified: true, username: 'collab-' + group_id, running: true, desired: 'running', reloaded: true, removed: kind === 'dissolve', port };
    if (phase === 'prepare') return { prepared: true, completed: [], generation: currentGroups.has(s.who) || grouped ? 'new' : null };
    if (phase === 'verify') return { verified: true };
    if (phase === 'release') return { reserved: false };
    if (action === 'group' || action === 'delete-group') currentGroups.set(s.who, action === 'group' ? plan.target : null);
    return { completed: plan.actions.slice(0, plan.actions.indexOf(action) + 1), saved: true,
      config: { generation: 'new' }, status: runStatus, activated_at: GROUP.updated_at };
  }
  const current = currentGroups.has(s.who) ? currentGroups.get(s.who) : grouped ? GROUP : null;
  if (s.method === 'GET') {
    if (p === '/v1/info') return { name: local ? '甲' : '乙', caps: local ? ['collab.v1', 'collab.management.v1', 'broker.v1'] : ['collab.v1', 'collab.management.v1', 'collab.activity.v1'] };
    if (p.startsWith('/v1/broker/status')) return { write_guard: { protocol: 1, version: 'original' }, port: 1883, accounts: [{ group_id: 'scb', username: 'collab-scb' }], installed: true, running: grouped, port_owner: null, firewall: { command: FW } };
    if (p === '/v1/sites') return { sites: [local ? SITE_A : SITE_B] };
    if (p === pre + '/collab/status') {
      return {
        location: current?.members.find(m => m.site === (local ? SITE_A : SITE_B).name)?.location || (local ? 'site-a' : 'site-b'), configured: !!current, ...runStatus, intent: grouped ? 'active' : 'never',
        publisher: { state: 'connected' }, subscriber: { state: 'connected' }
      };
    }
    if (p === pre + '/collab/config') return { backend_project_code: 'SCB', write_guard: { protocol: 1, project_code: 'SCB' }, config: grouped ? { group_id: 'scb', detect_interval_secs: 15, manifest_interval_secs: 60, backup_keep: 7, inbox_max_attempts: 5 } : null };
    if (p === pre + '/collab/group') return { group: current };
    if (p === pre + '/collab/peers') return { total: 1, warnings: [], items: (current?.members || GROUP.members).filter(m => m.site !== (local ? SITE_A : SITE_B).name).map(m => ({ location: m.location, lag: [], outcome: 'ok', stale: false })) };
    if (p.startsWith(pre + '/collab/inbox?')) return { items: [] };
    if (p.startsWith(pre + '/collab/activity?')) return { location: local ? 'site-a' : 'site-b', queued: 0, in_flight: null, published: [], landed: [] };
    if (p === pre + '/collab/doctor') return { checks: [{ name: 'broker', status: 'ok' }], latency_ms: 12 };
    if (p === pre + '/dbnums') return { at: '2026-11-25T08:00:00Z', dbnums: [7997, 1112] };
  }
  if (p === '/v1/broker/start') return { running: true };
  if (p === pre + '/collab/test-broker') return { reachable: true, subscribe_ok: true };
  if (p === pre + '/collab/activate') return { activated_at: '2026-11-25T08:01:00Z' };
  return {};
}

/** 协同页登记的读写函数：用例改 st、op 就是改页面上的输入框 */
function fakeDom(init: { picks?: string[]; groupId?: string | null; port?: string | null } = {}) {
  const st = {
    picks: init.picks || [] as string[],
    groupId: init.groupId === undefined ? null : init.groupId,
    port: init.port === undefined ? null : init.port,
    fields: [] as { member: string; field: string; value: string }[],
    dbs: [] as { member: string; nums: number[] }[]
  };
  const op: CollabOpForm = { dissolve: '', removeRotate: false };
  const dom: CollabDom = {
    picks: () => [KEY_A, KEY_B].map((k) => ({ member: k, checked: st.picks.includes(k), disabled: false })),
    groupId: () => st.groupId,
    port: () => st.port,
    assignFields: () => st.fields,
    assignDbs: () => st.dbs,
    opForm: () => ({ ...op }),
    setOpForm: (v) => { Object.assign(op, v); }
  };
  return { st, op, dom };
}

function setup(prepare?: () => void) {
  localStorage.clear();
  sessionStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
  if (prepare) prepare();
  setActivePinia(createPinia());
  const ui = useUiStore();
  const toasts: string[] = [];
  ui.toast = ((msg: string, kind?: string) => { toasts.push((kind || '') + ':' + msg); }) as typeof ui.toast;
  const asked: string[] = [];
  ui.askConfirm = async (o) => { asked.push(typeof o === 'string' ? o : (o && o.title) || ''); return true; };
  const c = useCollabStore();
  return { c, ui, toasts, asked };
}

beforeEach(() => {
  seen = [];
  grouped = false;
  currentGroups = new Map();
  override = () => undefined;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const m = /^https?:\/\/[^/]+/.exec(url);
    const s: Seen = { who: m ? m[0] : '本机', method: String(o.method || 'GET').toUpperCase(), path: m ? url.slice(m[0].length) : url, body: typeof o.body === 'string' ? o.body : '' };
    seen.push(s);
    try {
      const r = await override(s);
      return json(r === undefined ? answer(s) : r);
    } catch (e) {
      const err = e as Error & { status?: number; code?: string };
      return json({ message: err.message, error: err.code }, err.status || 500);
    }
  });
});
// 有些操作做完在后台接着刷新（和旧实现一样不等它），换回真的 fetch 之前先让它们跑完，免得打到真地址上或混进下一条用例
afterEach(async () => {
  await flush();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

/** 一台服务器上的写请求，按先后 */
const writesOf = (who: string) => seen.filter((x) => x.who === who && x.method !== 'GET').map((x) => x.method + ' ' + x.path);
/** 一台服务器上的读请求，按先后 */
const readsOf = (who: string) => seen.filter((x) => x.who === who && x.method === 'GET').map((x) => x.path);
/** 两份浏览器存储里的全部内容 */
function storageDump(): string {
  let out = '';
  for (const st of [localStorage, sessionStorage]) {
    for (let i = 0; i < st.length; i++) {
      const k = st.key(i) as string;
      out += k + '=' + st.getItem(k) + '\n';
    }
  }
  return out;
}

/** 走到「分库与地址」：勾两个成员，选本机做中继 */
async function toAssign(c: ReturnType<typeof useCollabStore>, page: ReturnType<typeof fakeDom>) {
  await c.refreshFleet();
  c.bindCollabDom(page.dom);
  await c.onAct('open-wizard', { project: 'scb' });
  page.st.picks = [KEY_A, KEY_B];
  page.st.port = '1883';
  c.onField({ field: 'broker', value: LOCAL });
  c.next();
  await flush();
}

// =====================================================================================================================
describe('列表：各台服务器上的同工程站点', () => {
  it('先读能力，有 broker.v1 的读中继状态，再读站点清单，每个站点读协同状态、配置、组定义；按工程代号归成一组', async () => {
    const { c, ui } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    expect(readsOf('本机')).toEqual(['/v1/info', '/v1/broker/status', '/v1/sites', '/v1/collab/status', '/v1/collab/config', '/v1/collab/group']);
    expect(readsOf(OTHER)).toEqual(['/v1/info', '/v1/sites', '/v1/sites/PLANT-B/collab/status', '/v1/sites/PLANT-B/collab/config', '/v1/sites/PLANT-B/collab/group']);
    expect(c.s.fleet!.map((f) => f.name)).toEqual(['甲', '二号机']);
    expect(c.s.projects.map((p) => p.key + ':' + p.sites.map((x: { site: string }) => x.site).join(','))).toEqual(['scb:PLANT-A,PLANT-B']);
    expect(c.tabVisible).toBe(true);
    expect(c.summaryText()).toBe('按工程把各台服务器上的同工程站点编成一组，经一台中继互相收发模型库。');
  });
  it('刷新只在请求进行中标忙，重复点击复用本轮读取', async () => {
    const { c, ui } = setup();
    ui.curView = 'collab';
    const pending = c.refreshFleet();
    expect(c.s.fleetBusy).toBe(true);
    await c.refreshFleet();
    await pending;
    expect(c.s.fleetBusy).toBe(false);
    expect(readsOf('本机').filter(path => path === '/v1/info')).toHaveLength(1);
  });
  it('一台都没有 collab.v1：页签藏起来，正在看协同页就回总览', async () => {
    const { c, ui } = setup();
    override = (s) => s.path === '/v1/info' ? { name: 'x', caps: ['sites.v1'] } : undefined;
    ui.curView = 'collab';
    await c.refreshEntry();
    expect(seen.map((x) => x.who + ' ' + x.path)).toEqual(['本机 /v1/info', OTHER + ' /v1/info']);
    expect(c.tabVisible + '|' + ui.curView).toBe('false|overview');
  });
  it('探测一半换了阶段（纪元变了）：这一轮的结果不要，忙标记照样放下', async () => {
    const { c, ui } = setup();
    ui.curView = 'collab';
    override = (s) => { if (s.who === OTHER && s.path === '/v1/sites') c.s.epoch += 1; return undefined; };
    await c.refreshFleet();
    expect(c.s.fleet).toBe(null);
    expect(c.s.fleetBusy).toBe(false);
  });
  it('一台连不上：列出来并带着原因，不再问它的站点', async () => {
    const { c } = setup();
    override = (s) => { if (s.who === OTHER) throw Object.assign(new Error('拒绝连接'), { status: 502 }); return undefined; };
    await c.refreshFleet();
    expect(readsOf(OTHER)).toEqual(['/v1/info']);
    const other = c.s.fleet!.find((f) => f.origin === OTHER);
    expect(!!other.error && other.sites.length === 0).toBe(true);
    expect(c.s.projects.map((p) => p.sites.length)).toEqual([1]);
  });
});

// =====================================================================================================================
describe('向导：选成员和中继 → 分库与地址 → 预检 → 下发 → 等收敛', () => {
  it('新建：少于两个成员、没选中继、端口不对都拦下；读的是页面上的勾选框和端口', async () => {
    const { c, ui, toasts } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    const page = fakeDom();
    c.bindCollabDom(page.dom);
    await c.onAct('open-wizard', { project: 'scb' });
    expect(c.s.stage + '|' + c.s.draft.mode + '|' + c.s.draft.group_id).toBe('members|create|scb');
    c.next();
    expect(toasts.pop()).toBe('warn:至少勾选 2 个成员');
    page.st.picks = [KEY_A, KEY_B];
    c.next();
    expect(toasts.pop()).toBe('warn:先选一台中继');
    c.onField({ field: 'broker', value: LOCAL });
    page.st.port = '70000';
    c.next();
    expect(toasts.pop()).toBe('warn:端口要在 1 到 65535');
    page.st.port = '1883';
    c.next();
    expect(c.s.stage).toBe('assign');
    await flush();
    // 进这一步就去读两个成员的库号；和中继在同一台的用回环地址
    expect(seen.filter((x) => x.path.endsWith('/dbnums')).map((x) => x.who + ' ' + x.path)).toEqual(['本机 /v1/dbnums', OTHER + ' /v1/sites/PLANT-B/dbnums']);
    expect(c.s.draft.members.map((m: { dbnums: number[] }) => m.dbnums.join(','))).toEqual(['7997,1112', '7997,1112']);
    expect(c.s.draft.members.map((m: { broker_host: string }) => m.broker_host)).toEqual(['127.0.0.1', HOST]);
  });
  it('组标识和别的工程的组撞了：输入框一改就提示，点下一步也拦下', async () => {
    const { c, ui, toasts } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    c.s.projects.push({ code: 'OTH', key: 'oth', sites: [{ group: { group_id: 'taken', project_code: 'OTH' } }], group: null });
    const page = fakeDom({ picks: [KEY_A, KEY_B], port: '1883' });
    c.bindCollabDom(page.dom);
    await c.onAct('open-wizard', { project: 'scb' });
    c.onField({ field: 'broker', value: LOCAL });
    page.st.groupId = 'taken';
    c.onField({ field: 'group-id', value: 'taken' });
    expect(c.s.brokerMsg).toBe('组标识和工程「OTH」的组撞了');
    c.next();
    expect(toasts.pop()).toBe('warn:这个组标识已经用在工程「OTH」上');
    expect(c.s.stage).toBe('members');
  });
  it('预检通过后确认下发：先中继账号和启动，再每个成员配置、组定义、探测、激活；收敛后停在进度页', async () => {
    const { c, ui, asked } = setup();
    ui.curView = 'collab';
    const page = fakeDom();
    await toAssign(c, page);
    c.onDb({ member: KEY_A, nums: [7997] });
    c.onDb({ member: KEY_B, nums: [1112] });
    seen = [];
    c.next();
    await flush();
    expect(c.s.stage + '|' + c.s.precheckRows.ok + '|' + c.hasSecrets()).toBe('precheck|true|true');
    expect(readsOf('本机')).toEqual(['/v1/broker/status?port=1883']);
    expect(writesOf('本机')).toEqual(['PUT /v1/collab/config']);
    expect(writesOf(OTHER)).toEqual(['PUT /v1/sites/PLANT-B/collab/config']);
    expect(seen.filter((x) => x.method === 'PUT').map((x) => JSON.parse(x.body).check_only)).toEqual([true, true]);
    seen = [];
    await c.onAct('deploy');
    await flush();
    expect(asked).toEqual(['下发并激活？']);
    expect(actions('本机')).toEqual(['broker.create', 'config', 'group', 'activate']);
    expect(actions(OTHER)).toEqual(['config', 'group', 'activate']);
    const calls = seen.filter(r => r.path.endsWith('/management'));
    expect(calls.slice(0, 6).map(r => operation(r).phase)).toEqual(['prepare', 'prepare', 'verify', 'verify', 'verify', 'apply']);
    expect(calls.slice(-2).map(r => operation(r).phase)).toEqual(['release', 'release']);
    expect(new Set(calls.map(r => operation(r).operation_id)).size).toBe(1);
    expect(seen.filter(r => r.path.endsWith('/test-broker'))).toHaveLength(2);
    expect(c.s.stage + '|' + c.s.result.ok + '|' + c.s.converge.ok).toBe('progress|true|true');
    expect(c.summaryText()).toBe('下发做完了');
    // 组定义写的是两个成员各自的 location 和库号，第一版
    const doc = operation(seen.find(x => actionOf(x) === 'group')!).plan;
    expect(doc.target.rev + '|' + doc.target.members.map((m: { location_dbs: number[] }) => m.location_dbs.join(',')).join(' ')).toBe('1|7997 1112');
  });
  it('共享密钥和 Broker 口令只在本页内存：下发以后两份浏览器存储和组定义里都没有，回列表就丢掉', async () => {
    const { c, ui } = setup();
    ui.curView = 'collab';
    const page = fakeDom();
    await toAssign(c, page);
    c.onDb({ member: KEY_A, nums: [7997] });
    c.onDb({ member: KEY_B, nums: [1112] });
    c.next();
    await flush();
    await c.confirmDeploy();
    const pw: string = operation(applied('本机')[0]).password;
    const shared: string = operation(seen.find(x => actionOf(x) === 'config')!).input.shared_secret;
    expect(/^[0-9a-f]{48}$/.test(pw) && /^[0-9a-f]{64}$/.test(shared)).toBe(true);
    const dump = storageDump();
    expect(dump.includes(pw) || dump.includes(shared)).toBe(false);
    const groups = seen.filter(x => x.path.endsWith('/collab/management')).map(x => JSON.stringify(operation(x).plan)).join('\n');
    expect(groups.includes(pw) || groups.includes(shared)).toBe(false);
    await c.onAct('back-list');
    expect(c.s.stage + '|' + c.hasSecrets() + '|' + c.s.draft).toBe('list|false|null');
  });
  it('预检没过（中继端口被别的进程占着）：不弹确认、不下发', async () => {
    const { c, ui, asked } = setup();
    ui.curView = 'collab';
    override = (s) => s.path === '/v1/broker/status?port=1883' ? { installed: true, running: false, port_owner: { pid: 9, name: 'other.exe' } } : undefined;
    const page = fakeDom();
    await toAssign(c, page);
    c.onDb({ member: KEY_A, nums: [7997] });
    c.onDb({ member: KEY_B, nums: [1112] });
    c.next();
    await flush();
    expect(c.s.precheckRows.ok).toBe(false);
    expect(c.s.precheckRows.rows[0].message).toBe('端口被占用（other.exe pid 9）');
    seen = [];
    await c.onAct('deploy');
    await flush();
    expect(asked.length + '|' + seen.length).toBe('0|0');
  });
  it('预检页点「上一步」回分库与地址，再点回到选成员', async () => {
    const { c, ui } = setup();
    ui.curView = 'collab';
    const page = fakeDom();
    await toAssign(c, page);
    c.onDb({ member: KEY_A, nums: [7997] });
    c.onDb({ member: KEY_B, nums: [1112] });
    c.next();
    await flush();
    await c.onAct('back');
    expect(c.s.stage).toBe('assign');
    await c.onAct('back');
    expect(c.s.stage).toBe('members');
  });
  it('改分库：两个成员都在组里时直接进分库这一步，带上组里的 location、库号和中继；本页没有密钥就一并轮换', async () => {
    grouped = true;
    const { c, ui, toasts } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    await c.onAct('open-edit', { project: 'scb' });
    expect(c.s.stage).toBe('assign');
    expect(c.s.draft.members.map((m: { location: string; location_dbs: number[] }) => m.location + ':' + m.location_dbs.join(','))).toEqual(['site-a:7997', 'site-b:1112']);
    expect(c.s.draft.brokerOrigin).toBe(LOCAL);
    await flush();
    c.next();
    expect(toasts.pop()).toBe('warn:本页没有上次的密钥，本次下发会一并轮换全组密钥');
    expect(c.s.draft.forceRotate).toBe(true);
    await flush();
    expect(c.s.stage + '|' + c.hasSecrets()).toBe('precheck|true');
  });
});

// =====================================================================================================================
describe('组状态与拓扑实况', () => {
  async function toStatus() {
    grouped = true;
    const ctx = setup();
    ctx.ui.curView = 'collab';
    await ctx.c.refreshFleet();
    seen = [];
    await ctx.c.onAct('open-status', { project: 'scb' });
    await flush();
    return ctx;
  }
  it('打开组状态：每个成员依次读状态、对端、收件箱，报了 collab.activity.v1 的再读实况；同时读中继', async () => {
    const { c } = await toStatus();
    expect(c.s.stage).toBe('status');
    expect(readsOf('本机').filter((p) => !p.startsWith('/v1/broker/'))).toEqual(['/v1/collab/status', '/v1/collab/peers', '/v1/collab/inbox?limit=15']);
    expect(readsOf('本机').filter((p) => p.startsWith('/v1/broker/'))).toEqual(['/v1/broker/status?port=1883']);
    expect(readsOf(OTHER)).toEqual([
      '/v1/sites/PLANT-B/collab/status', '/v1/sites/PLANT-B/collab/peers', '/v1/sites/PLANT-B/collab/inbox?limit=15', '/v1/sites/PLANT-B/collab/activity?recent=20'
    ]);
    expect(c.s.snap.rows.map((r: { key: string; activityDegraded: boolean }) => r.key + ':' + r.activityDegraded)).toEqual([KEY_A + ':true', KEY_B + ':false']);
    expect(c.s.snap.broker.running).toBe(true);
    expect(c.s.liveState).not.toBe(null);
  });
  it('拓扑视图下每 2 秒只读实况（不读状态和对端）；全量刷新在途时让路；列表视图不读', async () => {
    const { c } = await toStatus();
    c.s.snap.at = 123;
    c.setView('topo');
    expect(localStorage.getItem(COLLAB_VIEW_KEY)).toBe('topo');
    seen = [];
    c.liveTick();
    await flush();
    expect(seen.map((x) => x.who + ' ' + x.path)).toEqual(['本机 /v1/collab/inbox?limit=15', OTHER + ' /v1/sites/PLANT-B/collab/activity?recent=20']);
    expect(c.s.snap.rows.map((r: { status: { location: string } }) => r.status.location)).toEqual(['site-a', 'site-b']);
    expect(c.s.snap.at).toBe(123);
    c.s.statusInFlight = true;
    seen = [];
    c.liveTick();
    await flush();
    expect(seen.length).toBe(0);
    c.s.statusInFlight = false;
    c.setView('list');
    c.liveTick();
    await flush();
    expect(seen.length).toBe(0);
  });
  it('组状态读回来之前回了列表：这一轮的结果不要', async () => {
    grouped = true;
    const { c, ui } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => { release = r; });
    override = async (s) => { if (s.path.endsWith('/collab/status')) await gate; return undefined; };
    await c.onAct('open-status', { project: 'scb' });
    await flush();
    await c.onAct('back-list');
    release();
    await flush();
    expect(c.s.stage + '|' + c.s.snap + '|' + c.s.statusInFlight).toBe('list|null|false');
  });
  it('缺失一个成员时不会借用本机站点，保留可达成员的只读预检，拒绝组写入', async () => {
    override = x => x.who === OTHER && x.path === '/v1/sites' ? { sites: [] } : undefined;
    const { c } = await toStatus();
    expect(c.groupIssue(c.openBucket().project)).toContain('site-b');
    expect(readsOf('本机').filter(p => p.endsWith('/collab/status'))).toHaveLength(1);
    expect(c.s.snap.rows[1].status).toBeUndefined();
    expect(c.statusPlan()).toBeNull();
    seen = [];
    await c.toggleDoctor(KEY_B);
    c.openHistory(KEY_B);
    await c.retryInbox(KEY_B, ['missing']);
    await c.broadcast('push');
    await c.onAct('edit');
    await c.onAct('dissolve');
    expect(c.s.stage).toBe('status');
    expect(c.s.history).toBeNull();
    expect(c.s.opKind).toBe('');
    expect(seen).toEqual([]);
    await c.toggleDoctor(KEY_A);
    expect(readsOf('本机')).toEqual(['/v1/collab/doctor']);
  });
  it('编辑时保留已入组但后端异常的成员，不会悄悄移除它的自有库', async () => {
    const { c } = await toStatus();
    c.openBucket().project.sites[1].backend = 'down';
    await c.onAct('edit');
    expect(c.s.draft.members[1]).toMatchObject({ picked: true, locked: true, location_dbs: [1112] });
  });
  it('实况较慢时不叠加轮询，暂停后的全量状态刷新也不改动实况', async () => {
    const { c } = await toStatus();
    c.setView('topo');
    let release = () => {};
    const wait = new Promise<void>(resolve => { release = resolve; });
    override = async x => {
      if (x.path.includes('/activity?')) {
        await wait;
        return { location: 'site-b', queued: 5, published: [], landed: [] };
      }
    };
    seen = [];
    const pending = c.refreshLiveOnly();
    c.liveTick();
    c.liveTick();
    await flush();
    expect(seen.filter(x => x.path.includes('/activity?'))).toHaveLength(1);
    await c.onAct('live-pause');
    const saved = c.s.liveState;
    release();
    await pending;
    seen = [];
    await c.refreshStatus();
    expect(seen.some(x => x.path.includes('/activity?'))).toBe(false);
    expect(c.s.liveState).toBe(saved);
    await c.onAct('live-pause');
    await flush();
    expect(c.s.liveState.summary.queued).toBe(5);
  });
  it('实况和收件箱同时失联时不沿用旧下载，保留连接状态，恢复后重新取数', async () => {
    const { c } = await toStatus();
    c.setView('topo');
    const row = c.s.snap.rows[1];
    row.status.inbox = { pending: 4 };
    row.inbox = { items: [{ id: 'old', state: 'running', location: 'site-a', dbnum: 7997 }] };
    override = x => {
      if (x.who === OTHER && /collab\/(activity|inbox)\?/.test(x.path)) throw new Error('连接中断');
    };
    await c.refreshLiveOnly();
    expect(c.s.liveState.nodeLive['site-b'].text).toBe('实况未知');
    expect(c.s.liveState.summary.queued).toBe('—');
    expect(c.s.liveState.edgeLive).not.toHaveProperty('dl:site-a->site-b');
    expect(c.s.snap.rows[1].status).toBe(row.status);
    expect(c.s.snap.rows[1].inbox).toBeNull();
    override = x => x.who === OTHER && x.path.includes('/activity?') ? { queued: 2 } : undefined;
    await c.refreshLiveOnly();
    expect(c.s.liveState.summary.unavailable).toBe(false);
    expect(c.s.liveState.summary.queued).toBe(2);
  });
  it('打开另一组时立即清空快照与实况，不让上一组的迟到响应写回', async () => {
    const { c } = await toStatus();
    let release = () => {};
    const wait = new Promise<void>(resolve => { release = resolve; });
    override = async x => {
      if (x.path.includes('/activity?')) {
        await wait;
        return { queued: 9 };
      }
    };
    const old = c.refreshLiveOnly();
    await flush();
    override = () => undefined;
    const next = structuredClone(c.openBucket().project);
    next.key = 'next';
    next.group.buckets[0].group_id = 'next';
    next.group.buckets[0].latest.group_id = 'next';
    c.s.projects.push(next);
    c.goStatus(next);
    expect(c.s.snap).toBeNull();
    expect(c.s.liveState).toBeNull();
    await flush();
    release();
    await old;
    expect(c.s.liveState.summary.queued).toBe(0);
    expect(c.openBucket().bucket.group_id).toBe('next');
  });
  it('预检乱序返回时保留最后查看的成员，组操作不会让预检一直等待', async () => {
    const { c } = await toStatus();
    let release = () => {};
    const wait = new Promise<void>(resolve => { release = resolve; });
    override = async x => { if (x.path.endsWith('/doctor')) await wait; };
    const first = c.toggleDoctor(KEY_A);
    const last = c.toggleDoctor(KEY_B);
    await c.broadcast('pull');
    release();
    await Promise.all([first, last]);
    expect(c.s.doctor).toMatchObject({ key: KEY_B, loading: false, latency_ms: 12 });
  });
  it('问一台的预检：先标着在读，读回来展开在它那一行', async () => {
    const { c } = await toStatus();
    seen = [];
    await c.onAct('doctor', { member: KEY_B });
    expect(c.s.memberOpen).toBe(KEY_B);
    await flush();
    expect(seen.map((x) => x.who + ' ' + x.path)).toEqual([OTHER + ' /v1/sites/PLANT-B/collab/doctor']);
    expect(c.s.doctor.loading + '|' + c.s.doctor.checks.length + '|' + c.s.doctor.latency_ms).toBe('false|1|12');
  });
});

// =====================================================================================================================
describe('组上的操作和操作弹窗', () => {
  async function toStatus() {
    grouped = true;
    const ctx = setup();
    ctx.ui.curView = 'collab';
    await ctx.c.refreshFleet();
    const page = fakeDom();
    ctx.c.bindCollabDom(page.dom);
    await ctx.c.onAct('open-status', { project: 'scb' });
    await flush();
    seen = [];
    return { ...ctx, page };
  }
  it('解散：弹窗要输对组标识才能点；各成员停中继、删配置、删组定义，最后删中继账号，回到列表', async () => {
    const { c, ui, toasts, page } = await toStatus();
    await c.onAct('dissolve');
    expect(ui.isModalOpen('collab-op-modal')).toBe(true);
    expect(c.s.opKind + '|' + c.s.op.heading + '|' + c.s.op.okLabel + '|' + c.s.op.okClass).toBe('dissolve|解散协同组 scb？|解散组|danger-solid');
    expect(c.s.op.dissolveSteps).toEqual([
      '2 个成员依次：停止中继 → 删除协同配置 → 删除组定义',
      '核对 甲 的账号归属，最后删除 collab-scb。仅剩此账号时中继将停止。',
      '保留：各站的台账和压缩包，再加入时接着用'
    ]);
    expect(c.opOkOn()).toBe(false);
    page.op.dissolve = 'sc';
    c.opSync();
    expect(c.opOkOn()).toBe(false);
    page.op.dissolve = ' scb ';
    c.opSync();
    expect(c.opOkOn()).toBe(true);
    await c.opOk();
    expect(ui.isModalOpen('collab-op-modal')).toBe(false);
    expect(actions('本机')).toEqual(['stop', 'delete-config', 'delete-group', 'broker.dissolve']);
    expect(operation(applied('本机')[0]).plan.confirm).toBe('scb');
    expect(actions(OTHER)).toEqual(['stop', 'delete-config', 'delete-group']);
    expect(toasts).toContain('ok:组已解散');
    expect(c.s.stage + '|' + c.hasSecrets()).toBe('list|false');
  });
  it('移出成员：默认勾着「移出后轮换」；先停它、删它的配置和组定义，其余成员改写组定义，再轮换全组密钥', async () => {
    const { c, ui, toasts, page } = await toStatus();
    await c.onAct('remove', { member: KEY_B });
    expect(ui.isModalOpen('collab-op-modal')).toBe(true);
    expect(c.s.op.heading + '|' + c.s.op.okLabel).toBe('移出成员 site-b？|移出');
    expect(c.s.op.removeSteps).toEqual(['先停止它的中继', '删除它的协同配置和组定义', '其余 1 个成员改写组定义，不再包含它']);
    expect(page.op.removeRotate + '|' + c.opOkOn()).toBe('true|true');
    await c.opOk();
    await flush();
    expect(actions(OTHER)).toEqual(['stop', 'delete-config', 'delete-group']);
    expect(actions('本机')).toEqual(['group', 'broker.rotate', 'config', 'activate']);
    const doc = operation(seen.find(x => actionOf(x) === 'group')!).plan;
    expect(doc.target.rev + '|' + doc.target.members.map((m: { location: string }) => m.location).join(',') + '|' + doc.expected.group.rev).toBe('3|site-a|2');
    expect(toasts[0]).toBe('ok:已移出');
  });
  it('移出后轮换密钥绝不把新密钥发给刚移出的成员，也不读取向导残留的草稿计划', async () => {
    grouped = true;
    const { c } = setup();
    const page = fakeDom();
    await c.refreshFleet();
    c.bindCollabDom(page.dom);
    // 先在向导阶段留下一个包含两个成员的旧草稿计划，再进组状态执行移出+轮换
    await c.onAct('open-wizard', { project: 'scb' });
    page.st.picks = [KEY_A, KEY_B];
    page.st.port = '1883';
    c.onField({ field: 'broker', value: LOCAL });
    c.next();
    await flush();
    await c.onAct('open-status', { project: 'scb' });
    await flush();
    seen = [];
    await c.onAct('remove', { member: KEY_B });
    await c.opOk();
    await flush();
    expect(actions(OTHER)).toEqual(['stop', 'delete-config', 'delete-group']);
    expect(actions('本机')).toEqual(['group', 'broker.rotate', 'config', 'activate']);
    expect(operation(applied('本机')[0]).plan.target.members).toEqual([GROUP.members[0]]);
  });
  it('移出时不勾「移出后轮换」：移完弹一条常驻提示建议轮换，重读列表', async () => {
    const { c, toasts, page } = await toStatus();
    await c.onAct('remove', { member: KEY_B });
    page.op.removeRotate = false;
    await c.opOk();
    await flush();
    expect(toasts.slice(0, 2)).toEqual(['ok:已移出', 'warn:建议轮换密钥。']);
    expect(actions('本机')).toEqual(['group']);
    expect(readsOf('本机')).toContain('/v1/sites');
  });
  it('轮换：先弹窗说清楚要做什么，确定后重新生成密钥，写中继账号，再每个成员写配置并激活', async () => {
    const { c, ui } = await toStatus();
    await c.onAct('rotate');
    expect(ui.isModalOpen('collab-op-modal')).toBe(true);
    expect(c.s.op.heading + '|' + c.s.op.okLabel + '|' + c.s.op.okClass).toBe('轮换全组密钥？|开始轮换|primary');
    expect(c.s.op.rotateSteps).toEqual(['重新生成共享密钥和 broker 口令（只在本页内存）', 'broker 甲：更新账号的口令并重启', '复核全部站点后，向 2 个成员写入配置并核对运行代次']);
    expect(seen.length).toBe(0);
    await c.opOk();
    await flush();
    expect(actions('本机')).toEqual(['broker.rotate', 'config', 'activate']);
    expect(operation(applied('本机')[1]).input).toMatchObject({ detect_interval_secs: 15, manifest_interval_secs: 60, backup_keep: 7, inbox_max_attempts: 5 });
    expect(actions(OTHER)).toEqual(['config', 'activate']);
    expect(c.hasSecrets()).toBe(true);
    expect(storageDump().includes(operation(applied('本机')[0]).password)).toBe(false);
  });
  it('轮换失败保留全部进度，单站重试只给失败站写配置和激活，不重写组定义', async () => {
    const { c } = await toStatus();
    override = req => {
      if (req.who === OTHER && actionOf(req) === 'config') throw new Error('暂时无法写入');
    };
    await c.rotate(true);
    expect(c.s.draft._plan.members.map(collabMemberKey)).toEqual([KEY_A, KEY_B]);
    expect(c.s.result.members[KEY_B].ok).toBe(false);
    override = () => undefined;
    seen = [];
    c.retryFrom('retry-member', KEY_B);
    await flush();
    expect(actions('本机')).toEqual([]);
    expect(actions(OTHER)).toEqual(['config', 'activate']);
    expect(c.s.result.ok).toBe(true);
    expect(c.s.result.activated_at[KEY_A]).toBeTruthy();
  });
  it('同时两台失败，单站重试后仍保留另一台的失败状态，全部成功才确认连接', async () => {
    const { c } = await toStatus();
    override = req => {
      if (actionOf(req) === 'activate') throw new Error('激活失败');
    };
    await c.rotate(true);
    expect(c.s.result.ok).toBe(false);
    override = () => undefined;
    seen = [];
    c.retryFrom('retry-member', KEY_A);
    await flush();
    expect(c.s.result.ok).toBe(false);
    expect(c.s.result.members[KEY_B].failedOp).toBe('activate');
    expect(c.s.converge).toBeNull();
    expect(actions('本机')).toEqual(['activate']);
    expect(actions(OTHER)).toEqual([]);
    c.retryFrom('retry-member', KEY_B);
    await flush();
    expect(c.s.result.ok).toBe(true);
    expect(c.s.converge.ok).toBe(true);
    expect(c.s.result.steps.filter((step: { op: string }) => step.op === 'config')).toHaveLength(2);
  });
  it('编辑、加成员和轮换重试都沿用原计划的步骤', () => {
    const members = GROUP.members.map((m, i) => ({ ...m, origin: m.server, existing: i === 0 }));
    const retryOps = (mode: string, key: string, forceRotate: boolean, failedOp: string) => {
      const plan = { mode, members, secrets: {}, forceRotate };
      const retry = collabRetryPlan(plan, { members: { [key]: { ok: false, failedOp } } }, key);
      return planSteps(retry).filter(step => step.phase === 'member').map(step => step.op);
    };
    expect(retryOps('edit', KEY_A, true, 'config')).toEqual(['config', 'group', 'activate']);
    expect(retryOps('add', KEY_A, false, 'group')).toEqual(['group']);
    expect(retryOps('add', KEY_B, false, 'group')).toEqual(['group', 'test-broker', 'activate']);
    expect(retryOps('rotate', KEY_B, false, 'activate')).toEqual(['activate']);
  });
  it('二次复核发现成员转组，任何站点都不执行写入，原确认计划保持不变', async () => {
    const { c, page } = await toStatus();
    c.opOpenDissolve();
    page.op.dissolve = GROUP.group_id;
    override = x => {
      if (x.who === OTHER && operation(x).phase === 'verify') throw Object.assign(new Error('已转组'), { status: 409 });
    };
    await c.opOk();
    expect(seen.some(x => operation(x).phase === 'apply')).toBe(false);
    expect(seen.filter(x => operation(x).phase === 'release')).toHaveLength(2);
    expect(c.s.stage).toBe('status');
    expect(c.s.opResult.rows.map((r: { word: string }) => r.word)).toEqual(['未执行', '失败']);
  });
  it('未收到清理账号回执时保留操作结果，重试沿用原操作号并跳过已删除成员', async () => {
    const { c, page } = await toStatus();
    c.opOpenDissolve();
    page.op.dissolve = GROUP.group_id;
    override = x => {
      if (x.path.endsWith('/broker/management') && operation(x).phase === 'apply') throw new Error('清理中断');
    };
    await c.opOk();
    const id = operation(applied(OTHER)[0]).operation_id;
    expect(c.s.opResult.rows.at(-1).message).toContain('清理中断');
    seen = [];
    override = x => operation(x).phase === 'prepare' ? { prepared: true, completed: operation(x).plan.actions } : undefined;
    await c.onAct('op-retry-failed');
    expect(actions('本机')).toEqual(['broker.dissolve']);
    expect(actions(OTHER)).toEqual([]);
    expect(operation(applied('本机')[0]).operation_id).toBe(id);
    expect(c.s.stage).toBe('list');
  });
  it('中继未启动时不下发也不显示就绪', async () => {
    const { c } = await toStatus();
    override = x => x.path.endsWith('/broker/management') ? { verified: true, username: GROUP.broker.username, running: false, desired: 'stopped' } : undefined;
    await c.rotate(true);
    expect(actions('本机')).toEqual(['broker.rotate']);
    expect(actions(OTHER)).toEqual([]);
    expect(c.s.result.brokerReady).toBe(false);
    expect(c.s.result.members[KEY_B].skipped).toBe(true);
  });
  it('只覆盖用户确认的旧版组定义，携带该站原始版本号', async () => {
    const { c, ui } = await toStatus();
    override = req => req.method === 'GET' && req.who === OTHER && req.path.endsWith('/group') ? { group: { ...GROUP, rev: 1 } } : undefined;
    await c.refreshFleet();
    ui.askConfirm = async () => false;
    await c.cover();
    expect(writesOf(OTHER)).toEqual([]);
    ui.askConfirm = async o => !!o && typeof o === 'object' && !!o.body?.includes('site-b');
    await c.cover();
    expect(actions('本机')).toEqual([]);
    expect(actions(OTHER)).toEqual(['group']);
    expect(operation(applied(OTHER)[0]).plan.expected.group.rev).toBe(1);
  });
  it('同版本内容冲突或找不到中继时禁止覆盖和改写组定义', async () => {
    const { c } = await toStatus();
    override = req => req.who === OTHER && req.path.endsWith('/group') ? { group: { ...GROUP, broker: { ...GROUP.broker, port: 2000 } } } : undefined;
    await c.refreshFleet();
    expect(c.groupIssue(c.openBucket().project)).toContain('相同版本');
    expect(c.statusPlan()).toBeNull();
    await c.cover();
    override = req => req.path.endsWith('/group') ? { group: { ...GROUP, broker: {} } } : undefined;
    await c.refreshFleet();
    expect(c.groupIssue(c.openBucket().project)).toContain('未找到中继');
    expect(c.statusPlan()).toBeNull();
    seen = [];
    await c.refreshStatus();
    await c.rotate(true);
    expect(seen.some(r => r.path.startsWith('/v1/broker/') || r.method !== 'GET')).toBe(false);
  });
  it('停止全组要先确认；启动全组发的是激活；做完提示并重读组状态', async () => {
    const { c, toasts, asked } = await toStatus();
    await c.onAct('stop');
    await flush();
    expect(asked).toEqual(['停止全组？']);
    expect(actions('本机')).toEqual(['stop']);
    expect(actions(OTHER)).toEqual(['stop']);
    expect(toasts).toContain('ok:停止已发给每个成员');
    expect(readsOf(OTHER)).toContain('/v1/sites/PLANT-B/collab/status');
    seen = [];
    await c.onAct('start');
    await flush();
    expect(asked.length).toBe(1);
    expect(actions('本机').concat(actions(OTHER))).toEqual(['activate', 'activate']);
    expect(toasts).toContain('ok:激活已发给每个成员');
  });
  it('重试死信：逐条放回队列；有的没做成只给一句总结（几条没能重试和原因）', async () => {
    const { c, toasts } = await toStatus();
    await c.retryInbox(KEY_B, ['m1', 'm2']);
    expect(writesOf(OTHER)).toEqual(['POST /v1/sites/PLANT-B/collab/inbox/m1/retry', 'POST /v1/sites/PLANT-B/collab/inbox/m2/retry']);
    expect(toasts.pop()).toBe('ok:已把死信放回队列');
    override = (s) => { if (s.path.endsWith('/m2/retry')) throw Object.assign(new Error('这条死信已经不在了'), { status: 404 }); return undefined; };
    const before = toasts.length;
    await c.retryInbox(KEY_B, ['m1', 'm2']);
    expect(toasts.slice(before)).toEqual(['warn:还有 1 条死信没能重试：这条死信已经不在了']);
    await c.retryInbox('没有这个', ['m1']);
    expect(toasts.pop()).toBe('warn:没有这个成员');
  });
  it('忙的时候只接看的操作（展开成员、切视图），别的都不接', async () => {
    const { c } = await toStatus();
    c.s.busy = true;
    await c.onAct('member-open', { member: KEY_B });
    expect(c.s.memberOpen).toBe(KEY_B);
    await c.onAct('view-topo');
    expect(c.s.viewMode).toBe('topo');
    await c.onAct('stop');
    await c.onAct('refresh-status');
    await flush();
    expect(seen.length).toBe(0);
  });
});

// =====================================================================================================================
describe('复制防火墙命令', () => {
  it('剪贴板能用就复制中继那台报的命令，写不进去就让人自己复制', async () => {
    const { c, toasts } = setup();
    await c.refreshFleet();
    expect(c.firewallText()).toBe(FW);
    const got: string[] = [];
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (t: string) => { got.push(t); } } });
    await c.copyFw();
    expect(got).toEqual([FW]);
    expect(toasts.pop()).toBe('ok:已复制防火墙命令');
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async () => { throw new Error('不让写'); } } });
    await c.copyFw();
    expect(toasts.pop()).toBe('warn:没能复制，请选中命令自己复制');
    delete (navigator as unknown as Record<string, unknown>).clipboard;
  });
});

// =====================================================================================================================
describe('进页、定时器、视图记忆', () => {
  it('组状态上次看的是拓扑：再打开面板还是拓扑；改回列表也记住', () => {
    const { c } = setup(() => localStorage.setItem(COLLAB_VIEW_KEY, 'topo'));
    expect(c.s.viewMode).toBe('topo');
    c.setView('list');
    expect(localStorage.getItem(COLLAB_VIEW_KEY)).toBe('list');
  });
  it('只启动一次：先读一次各台能力，起 10 秒和 2 秒两个定时器；切到协同页就读列表', async () => {
    const { c, ui } = setup();
    const timers = vi.spyOn(globalThis, 'setInterval').mockImplementation((() => 0) as unknown as typeof setInterval);
    c.boot();
    c.boot();
    await flush();
    expect(timers.mock.calls.map((x) => x[1])).toEqual([10000, 2000]);
    expect(seen.map((x) => x.who + ' ' + x.path)).toEqual(['本机 /v1/info', OTHER + ' /v1/info']);
    expect(c.tabVisible).toBe(true);
    seen = [];
    ui.switchView('collab');
    await flush();
    expect(c.s.opened + '|' + c.s.stage).toBe('true|list');
    expect(readsOf('本机')).toContain('/v1/sites');
  });
  it('每 10 秒巡检：页面藏起来时六次才算一次；没在看协同页就只读各台能力', async () => {
    const { c } = setup();
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    try {
      for (let i = 0; i < 5; i++) c.tick();
      await flush();
      expect(seen.length).toBe(0);
      c.tick();
      await flush();
      expect(seen.map((x) => x.who + ' ' + x.path)).toEqual(['本机 /v1/info', OTHER + ' /v1/info']);
    } finally {
      delete (document as unknown as Record<string, unknown>).hidden;
    }
  });
  it('在看组状态但页面藏起来了：六次巡检才重读一次组状态', async () => {
    grouped = true;
    const { c, ui } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    await c.onAct('open-status', { project: 'scb' });
    await flush();
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    try {
      c.s.tickN = 0;
      seen = [];
      for (let i = 0; i < 5; i++) c.tick();
      await flush();
      expect(seen.length).toBe(0);
      c.tick();
      await flush();
      expect(readsOf(OTHER)).toContain('/v1/sites/PLANT-B/collab/status');
    } finally {
      delete (document as unknown as Record<string, unknown>).hidden;
    }
  });
  it('在看组状态：每次巡检都重读组状态', async () => {
    grouped = true;
    const { c, ui } = setup();
    ui.curView = 'collab';
    await c.refreshFleet();
    await c.onAct('open-status', { project: 'scb' });
    await flush();
    seen = [];
    c.tick();
    await flush();
    expect(readsOf(OTHER)).toContain('/v1/sites/PLANT-B/collab/status');
    expect(readsOf('本机')).toContain('/v1/broker/status?port=1883');
  });
});

// =====================================================================================================================
// 下面是旧单测 tests/web-unit.js 分段 22、24 里的几条，用例名沿用旧断言的名字。
// 旧断言查的是 j-collab.js 的源码，这里查新页面协同部分的源码：store、views/collab/ 下的组件和操作弹窗。
function collabSources(): string {
  const src = path.join(__dirname, '..', '..', 'src');
  const files = [path.join(src, 'stores', 'collabStore.ts'), path.join(src, 'modals', 'CollabOpModal.vue')];
  for (const name of fs.readdirSync(path.join(src, 'views', 'collab'))) files.push(path.join(src, 'views', 'collab', name));
  return files.map((f) => fs.readFileSync(f, 'utf8')).join('\n');
}
describe('协同页的源码', () => {
  it('协同页源码不打日志', () => {
    expect(/console\./.test(collabSources())).toBe(false);
  });
  it('协同页只把视图选择写进浏览器', () => {
    // 新代码的键名登记在 storageKeys.ts，这里查源码里只用到这一个键（读一次、写一次），且键名和旧页面一样
    const stores = [...collabSources().matchAll(/(?:localStorage|sessionStorage)\.(?:getItem|setItem|removeItem)\(\s*([A-Z_]+|'[^']+')/g)].map((m) => m[1]);
    expect(stores.join(',') + '|' + COLLAB_VIEW_KEY).toBe('COLLAB_VIEW_KEY,COLLAB_VIEW_KEY|aios_collab_status_view');
  });
});

// 小文件四步合成重放（旧单测的样例：丁机房没抓到在途、下一拍直接出现在 landed）。定时器换成记下来、由用例一帧一帧触发
describe('小文件四步合成重放', () => {
  // 组内的收尾先于外层：先把定时器换回真的，外层收尾里的 flush 要用
  afterEach(() => { vi.restoreAllMocks(); });
  const nowMs = Date.parse('2026-11-24T07:52:08Z');
  const group = {
    group_id: 'scb-main',
    project_code: 'SCB',
    members: [
      { location: 'yi-scb', site: 'SCB', server: 'http://10.0.0.12:8600', location_dbs: [6000] },
      { location: 'ding-scb', site: 'SCB', server: 'http://10.0.0.19:8600', location_dbs: [7000] },
      { location: 'ding-scb-check', site: 'SCB-校对', server: 'http://10.0.0.19:8600', location_dbs: [] }
    ]
  };
  const fastPrev = [{ location: 'ding-scb', activity: { in_flight: null, landed: [] } }];
  const fastNext = [{
    location: 'ding-scb',
    activity: {
      in_flight: null,
      landed: [{ inbox_id: 'fast-1', from: 'yi-scb', dbnum: 6001, sesno: 9, outcome: 'landed', finished_at: '2026-11-24T07:52:10Z' }]
    }
  }];
  function replay() {
    const { c } = setup();
    const scheduled: { fn: () => void; ms: number }[] = [];
    vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: () => void, ms: number) => { scheduled.push({ fn, ms }); return scheduled.length; }) as unknown as typeof setTimeout);
    vi.spyOn(globalThis, 'clearTimeout').mockImplementation((() => undefined) as typeof clearTimeout);
    c.s.stage = 'status';
    c.s.liveState = { nodeLive: {}, edgeLive: {} };
    const paint0 = c.paint;
    const evs = liveEvents(fastPrev, fastNext, nowMs + 2000);
    c.probe.scheduleSyntheticReplay(evs, group, fastNext, nowMs + 2000);
    const paintCount = c.paint - paint0;
    return { c, scheduled, paintCount };
  }
  it('四步合成重放 0ms 立即触发 publish 帧且排队 400/800/1400ms 三帧', () => {
    const { c, scheduled, paintCount } = replay();
    expect(paintCount === 1 && c.s.liveState.nodeLive['yi-scb'].state === 'publish' && scheduled.map((x) => x.ms).join(',') === '400,800,1400').toBe(true);
  });
  it('四步合成重放 400ms 触发订阅端 MQTT 投递飞点', () => {
    const { c, scheduled } = replay();
    scheduled[0].fn();
    expect(c.s.liveState.edgeLive['mqtt:ding-scb'].liveState === 'broadcast' && c.s.liveState.edgeLive['mqtt:ding-scb'].flying === true).toBe(true);
  });
  it('四步合成重放 800ms 触发 CBA 下载虚线流动', () => {
    const { c, scheduled } = replay();
    scheduled[0].fn();
    scheduled[1].fn();
    expect(c.s.liveState.nodeLive['ding-scb'].percent).toBeNull();
    expect(c.s.liveState.nodeLive['ding-scb'].text).toContain('回放');
    expect(c.s.liveState.edgeLive['dl:yi-scb->ding-scb'].liveState === 'downloading' && c.s.liveState.edgeLive['dl:yi-scb->ding-scb'].flowing === true).toBe(true);
  });
});

describe('接收实况', () => {
  it('仅有发布记录时不凭空显示下载，失联成员也不会被标成空闲', () => {
    const now = Date.now();
    const live = liveMerge(GROUP, [
      { location: 'site-a', activity: { published: [{ dbnum: 7997, sesno_to: 12, at: new Date(now).toISOString() }] } },
      { location: 'site-b', activityDegraded: true }
    ], now, null);
    expect(live.items[0].state).toBe('published');
    expect(live.items[0].receivers[0].inFlight).toBe(false);
    expect(live.edgeLive).not.toHaveProperty('dl:site-a->site-b');
    expect(live.nodeLive['site-b'].text).toBe('实况未知');
    expect(live.summary.note).toContain('site-b');
    expect(live.summary.queued).toBe('—');
  });
});
