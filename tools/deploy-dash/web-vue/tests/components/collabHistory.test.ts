// 成员的同步记录（中继事件）和组上操作的逐个结果：从成员行、拓扑节点、最近同步打开某一成员的记录，按事件类 / 库号 / 对端筛，
// 往前翻、开着时追新（页面藏起来就不追），收件箱按状态看并重试死信，老后端说明白并退到收件箱，跳到那台的后端日志；
// 启停推拉没全做成时逐个成员写结果并能只重试没做成的；中继停了写从什么时候起。
// 假的是两台服务器（fetch）：二号机的站点 PLANT-B 有 collab.events.v1，本机的没有。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { collabMemberKey } from '../../src/domain/collabPlan.js';
import { useCollabStore } from '../../src/stores/collabStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useLogStore } from '../../src/stores/logStore';
import { useUiStore } from '../../src/stores/uiStore';
import CollabView from '../../src/views/collab/CollabView.vue';

const hooks = vi.hoisted(() => ({ throwRun: false }));
vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));
vi.mock('../../src/domain/collabPlan.js', async (orig) => {
  const m = await orig<Record<string, (...a: unknown[]) => Promise<unknown>>>();
  return {
    ...m,
    collabRunSteps: async (...a: unknown[]) => {
      if (hooks.throwRun) { hooks.throwRun = false; throw new Error('引擎出错'); }
      return m.collabRunSteps(...a);
    }
  };
});

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };

const LOCAL = location.origin;
const HOST = new URL(LOCAL).hostname;
const OTHER = 'http://10.0.0.9:8600';
const KEY_A: string = collabMemberKey({ origin: LOCAL, site: 'PLANT-A' });
const KEY_B: string = collabMemberKey({ origin: OTHER, site: 'PLANT-B' });
const SITE_A = { name: 'PLANT-A', is_default: true, state: 'configured', ports: { backend: 8022 }, code: 'SCB' };
const SITE_B = { name: 'PLANT-B', is_default: false, state: 'configured', ports: { backend: 8122 }, code: 'scb' };
const GROUP = {
  schema: 1, group_id: 'scb', project_code: 'SCB', rev: 2, updated_at: '2026-11-25T08:00:00Z', updated_by: 'web-dashboard',
  broker: { server: LOCAL, host: HOST, port: 1883, username: 'collab-scb' },
  members: [
    { server: LOCAL, agent_url: LOCAL, site: 'PLANT-A', location: 'site-a', location_dbs: [7997], broker_host: '127.0.0.1', advertise_base: 'http://' + HOST + ':8022', joined_at: '2026-11-25T08:00:00Z' },
    { server: OTHER, agent_url: OTHER, site: 'PLANT-B', location: 'site-b', location_dbs: [1112], broker_host: HOST, advertise_base: 'http://10.0.0.9:8122', joined_at: '2026-11-25T08:00:00Z' }
  ]
};
const KINDS = ['attempt_failed', 'landed', 'published'];
const localTs = (min: number) => new Date(2026, 11, 5, 1, min, 0).toISOString();
const mkEvent = (id: number) => ({
  id, ts: localTs(id % 60), kind: KINDS[id % 3], direction: id % 3 === 2 ? 'out' : 'in', peer: id % 3 === 2 ? null : 'site-a',
  dbnum: id % 2 ? 7997 : 1112, file_name: null, sesno: id, attempt: id % 3 === 0 ? 2 : null, outcome: 'info',
  message: '事件 ' + id, detail: id % 3 === 0 ? 'clone_failed: HTTP 403 第 ' + id + ' 条' : null
});
const INBOX = [
  { id: 'm1', state: 'dead', dbnum: 7997, declared_sesno: 9, location: 'site-a', last_error: '校验不过', updated_at: '2026-12-05T01:00:00Z' },
  { id: 'm2', state: 'done', dbnum: 7997, declared_sesno: 8, location: 'site-a', updated_at: '2026-12-05T00:50:00Z' }
];

interface Seen { who: string; method: string; path: string }
let seen: Seen[] = [];
let events: ReturnType<typeof mkEvent>[] = [];
let override: ((s: Seen) => unknown) | null = null;
let mounted: VueWrapper[] = [];
class Fail { constructor(public status: number, public body: unknown) {} }

function eventsAnswer(q: URLSearchParams): unknown {
  let list = events.slice().sort((a, b) => b.id - a.id);
  const kind = q.get('kind');
  if (kind) list = list.filter((e) => kind.split(',').includes(e.kind));
  if (q.get('dbnum')) list = list.filter((e) => String(e.dbnum) === q.get('dbnum'));
  if (q.get('peer')) list = list.filter((e) => e.peer === q.get('peer'));
  const limit = Number(q.get('limit') || 100);
  if (q.get('after')) list = list.filter((e) => e.id > Number(q.get('after'))).reverse();
  else if (q.get('before')) list = list.filter((e) => e.id < Number(q.get('before')));
  return { schema: 'collab.events.v1', events: list.slice(0, limit), latest_id: events.length, oldest_id: 1 };
}

function answer(s: Seen): unknown {
  const local = s.who === '本机';
  const [p, qs] = s.path.split('?');
  const q = new URLSearchParams(qs || '');
  const pre = local ? '/v1' : '/v1/sites/PLANT-B';
  if (s.method !== 'GET') return {};
  if (p === '/v1/info') return { name: local ? '甲' : '乙', caps: local ? ['collab.v1', 'collab.management.v1', 'broker.v1'] : ['collab.v1', 'collab.management.v1', 'collab.activity.v1', 'collab.events.v1'] };
  if (p.startsWith('/v1/broker/status')) return { write_guard: { protocol: 1, version: 'original' }, port: 1883, accounts: [{ group_id: 'scb', username: 'collab-scb' }], installed: true, running: true, port_owner: null, version: 'mosquitto 2.0' };
  if (p === '/v1/sites') return { sites: [local ? SITE_A : SITE_B] };
  if (p === pre + '/collab/status') return { location: local ? 'site-a' : 'site-b', configured: true, active: true, intent: 'active', publisher: { state: 'connected' }, subscriber: { state: 'connected' } };
  if (p === pre + '/collab/config') return { backend_project_code: 'SCB', write_guard: { protocol: 1, project_code: 'SCB' }, config: { group_id: 'scb', project_code: 'SCB', ...GROUP.members[local ? 0 : 1], broker: { ...GROUP.broker, host: GROUP.members[local ? 0 : 1].broker_host } } };
  if (p === pre + '/collab/group') return { group: GROUP };
  if (p === pre + '/collab/peers') return { total: 1, warnings: [], items: [] };
  if (p === pre + '/collab/inbox') {
    const st = q.get('state');
    return { items: INBOX.filter((it) => !st || it.state === st).slice(0, Number(q.get('limit') || 100)) };
  }
  if (p === pre + '/collab/activity') return { location: local ? 'site-a' : 'site-b', queued: 0, in_flight: null, published: [], landed: [] };
  if (p === pre + '/collab/events') return local ? new Fail(404, { error: 'not_found', message: '没有这个接口' }) : eventsAnswer(q);
  return {};
}

beforeEach(() => {
  seen = [];
  override = null;
  hooks.throwRun = false;
  events = [];
  for (let i = 1; i <= 130; i++) events.push(mkEvent(i));
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const m = /^https?:\/\/[^/]+/.exec(url);
    const s: Seen = { who: m ? m[0] : '本机', method: String(o.method || 'GET').toUpperCase(), path: m ? url.slice(m[0].length) : url };
    seen.push(s);
    const forced = override ? override(s) : undefined;
    const out = forced !== undefined ? forced : answer(s);
    return out instanceof Fail ? json(out.body, out.status) : json(out);
  });
});
afterEach(async () => {
  await flush();
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
  Reflect.deleteProperty(document, 'hidden');
});

async function toStatus() {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const toasts: string[] = [];
  ui.toast = ((msg: string, kind?: string) => { toasts.push((kind || 'info') + ':' + msg); return { remove: () => undefined }; }) as unknown as typeof ui.toast;
  ui.askConfirm = (async () => true) as typeof ui.askConfirm;
  const c = useCollabStore();
  const w = mount(CollabView, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  ui.curView = 'collab';
  await c.refreshFleet();
  await nextTick();
  await w.find('.ct-group-card [data-collab-act="open-status"]').trigger('click');
  await flush();
  return { w, c, ui, toasts };
}
const btn = (w: VueWrapper, text: string, scope = '') => w.findAll((scope ? scope + ' ' : '') + 'button').find((b) => b.text() === text);
const card = (w: VueWrapper) => w.find('[data-collab-history]');
const eventRows = (w: VueWrapper) => card(w).findAll('tbody tr').map((tr) => tr.findAll('td').slice(0, 6).map((td) => td.text()).join('|'));
// 从成员列表展开那一行，点「查看同步记录」
async function openFromRow(w: VueWrapper, key: string) {
  await w.find('tr.ct-row[data-member="' + key + '"]').trigger('click');
  await nextTick();
  await btn(w, '查看同步记录', 'tr.ct-expand[data-member="' + key + '"]')!.trigger('click');
  await flush();
}

// =====================================================================================================================
describe('成员的同步记录', () => {
  it('从成员行打开：看的是那一台自己的记录，新的在上，事件类写中文，带对端、库号、会话号、第几次和说明，详情能展开', async () => {
    const { w } = await toStatus();
    await openFromRow(w, KEY_B);
    expect(card(w).find('.ct-card-title').text()).toBe('site-b 的同步记录');
    expect(seen.some((x) => x.who === OTHER && x.path.startsWith('/v1/sites/PLANT-B/collab/events?'))).toBe(true);
    const rows = eventRows(w);
    expect(rows.length).toBe(100);
    expect(rows.slice(0, 3)).toEqual([
      '12-05 01:10:00|已落盘|site-a|库 1112|会话 130|',
      '12-05 01:09:00|下载失败，等重试|site-a|库 7997|会话 129|第 2 次',
      '12-05 01:08:00|已发布|—|库 1112|会话 128|'
    ]);
    const failed = card(w).find('tbody tr:nth-child(2) details');
    expect(failed.find('summary').text() + '|' + failed.text().includes('clone_failed: HTTP 403 第 129 条')).toBe('详情|true');
    expect(card(w).find('.collab-banner').exists()).toBe(false);
  });
  it('打开记录聚焦标题，筛选只读一次，关闭后焦点回到入口', async () => {
    const { w } = await toStatus();
    await w.find('tr.ct-row[data-member="' + KEY_B + '"]').trigger('click');
    const open = w.find('tr.ct-expand [data-collab-act="history"]');
    (open.element as HTMLButtonElement).focus();
    await open.trigger('click');
    await flush();
    expect(document.activeElement).toBe(card(w).find('h3').element);
    const db = card(w).find('[data-collab-field="history-dbnum"]');
    (db.element as HTMLSelectElement).focus();
    seen = [];
    await db.setValue('7997');
    await db.trigger('change');
    await flush();
    expect(seen.filter(x => x.path.includes('/events?'))).toHaveLength(1);
    expect(document.activeElement).toBe(db.element);
    await card(w).find('[data-collab-act="history-close"]').trigger('click');
    expect(document.activeElement).toBe(open.element);
  });
  it('按事件类、库号、对端筛；「更早的」接着往前翻，翻到头就没有这个按钮', async () => {
    const { w } = await toStatus();
    await openFromRow(w, KEY_B);
    await btn(w, '失败/死信', '[data-collab-history]')!.trigger('click');
    await flush();
    expect(eventRows(w).every((r) => r.split('|')[1] === '下载失败，等重试')).toBe(true);
    expect(eventRows(w).length).toBe(43);
    const db = card(w).find('select[data-collab-field="history-dbnum"]');
    expect(db.findAll('option').map((o) => o.text())).toEqual(['全部库', '库 7997', '库 1112']);
    await db.setValue('7997');
    await flush();
    expect(eventRows(w).every((r) => r.includes('库 7997') && r.includes('下载失败'))).toBe(true);
    await btn(w, '全部', '[data-collab-history]')!.trigger('click');
    await db.setValue('');
    await card(w).find('select[data-collab-field="history-peer"]').setValue('site-a');
    await flush();
    expect(eventRows(w).every((r) => r.split('|')[2] === 'site-a')).toBe(true);
    await card(w).find('select[data-collab-field="history-peer"]').setValue('');
    await flush();
    expect(eventRows(w).length).toBe(100);
    await btn(w, '更早的', '[data-collab-history]')!.trigger('click');
    await flush();
    const rows = eventRows(w);
    expect(rows.length + '|' + rows[rows.length - 1].split('|')[4]).toBe('130|会话 1');
    expect(btn(w, '更早的', '[data-collab-history]')).toBeUndefined();
  });
  it('开着的时候每次实况心跳追新的、插到最上面；页面藏起来就不追；关掉以后也不追', async () => {
    const { w, c } = await toStatus();
    await openFromRow(w, KEY_B);
    events.push(mkEvent(131));
    c.liveTick();
    await flush();
    expect(eventRows(w)[0]).toContain('会话 131');
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    events.push(mkEvent(132));
    seen = [];
    c.liveTick();
    await flush();
    expect(seen.some((x) => x.path.includes('/collab/events')) + '|' + eventRows(w)[0].includes('会话 132')).toBe('false|false');
    Reflect.deleteProperty(document, 'hidden');
    await btn(w, '关闭', '[data-collab-history]')!.trigger('click');
    await flush();
    seen = [];
    c.liveTick();
    await flush();
    expect(card(w).exists() + '|' + seen.some((x) => x.path.includes('/collab/events'))).toBe('false|false');
  });
  it('收件箱：按状态看（一次最多 200 条），死信能重试，重试完重读', async () => {
    const { w, toasts } = await toStatus();
    await openFromRow(w, KEY_B);
    await btn(w, '收件箱', '[data-collab-history]')!.trigger('click');
    await flush();
    expect(seen.some((x) => x.path === '/v1/sites/PLANT-B/collab/inbox?limit=200')).toBe(true);
    expect(card(w).findAll('tbody tr').length).toBe(2);
    await btn(w, '死信', '[data-collab-history]')!.trigger('click');
    await flush();
    expect(card(w).findAll('tbody tr').map((tr) => tr.text())).toEqual([expect.stringMatching(/库 7997.*会话 9.*site-a.*死信.*校验不过.*重试/)]);
    seen = [];
    await btn(w, '重试', '[data-collab-history] tbody')!.trigger('click');
    await flush();
    expect(seen.filter((x) => x.method === 'POST').map((x) => x.path)).toEqual(['/v1/sites/PLANT-B/collab/inbox/m1/retry']);
    expect(seen.some((x) => x.path === '/v1/sites/PLANT-B/collab/inbox?limit=200&state=dead')).toBe(true);
    expect(toasts.pop()).toBe('ok:已把死信放回队列');
  });
  it('后端版本较旧（没报 collab.events.v1）：说清楚，直接看收件箱，「事件」点不了', async () => {
    const { w } = await toStatus();
    await openFromRow(w, KEY_A);
    expect(card(w).find('.collab-banner').text()).toBe('该成员的后端版本较旧，没有同步记录；可在概览页查看后端日志');
    expect(seen.some((x) => x.who === '本机' && x.path.startsWith('/v1/collab/events'))).toBe(false);
    expect(card(w).findAll('tbody tr').length).toBe(2);
    expect(btn(w, '事件', '[data-collab-history]')!.attributes('aria-disabled')).toBe('true');
  });
  it('报了能力、接口却回 404 not_found：一样说是老版本，退到收件箱', async () => {
    const { w } = await toStatus();
    override = (s) => (s.path.includes('/collab/events') ? new Fail(404, { error: 'not_found' }) : undefined);
    await openFromRow(w, KEY_B);
    expect(card(w).find('.collab-banner').text()).toBe('该成员的后端版本较旧，没有同步记录；可在概览页查看后端日志');
    expect(card(w).findAll('tbody tr').length).toBe(2);
  });
  it('别的错误照常报，不当成老版本', async () => {
    const { w } = await toStatus();
    override = (s) => (s.path.includes('/collab/events') ? new Fail(502, { error: 'backend_down', message: '后端没在跑' }) : undefined);
    await openFromRow(w, KEY_B);
    expect(card(w).find('.collab-banner').exists() + '|' + card(w).find('.empty-cell').text()).toBe('false|读不到同步记录：后端没在跑');
  });
  it('「看后端日志」换到那一台、那个站点，切到概览页并选中后端日志', async () => {
    const { w, ui } = await toStatus();
    const fleet = useFleetStore();
    const logs = useLogStore();
    logs.setLogSource('agent');
    await openFromRow(w, KEY_B);
    await btn(w, '看后端日志', '[data-collab-history]')!.trigger('click');
    await flush();
    expect([fleet.activeBase, fleet.curSite, ui.curView, logs.logSource].join('|')).toBe(OTHER + '|PLANT-B|overview|backend');
  });
  it('拓扑节点详情和右栏最近同步也能打开某一成员的记录', async () => {
    const { w, c } = await toStatus();
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    await w.find('[data-node-key="site-b"]').trigger('click');
    await flush();
    await btn(w, '查看同步记录', '[data-collab-topo-detail]')!.trigger('click');
    await flush();
    expect(card(w).find('.ct-card-title').text()).toBe('site-b 的同步记录');
    await btn(w, '关闭', '[data-collab-history]')!.trigger('click');
    await btn(w, '列表')!.trigger('click');
    await flush();
    expect(c.s.history).toBe(null);
    await w.find('[data-collab-recent] [data-collab-act="history"]').trigger('click');
    await flush();
    expect(card(w).find('.ct-card-title').text()).toMatch(/^site-[ab] 的同步记录$/);
  });
});

// =====================================================================================================================
describe('组上操作的逐个结果', () => {
  it('推送有成员没做成：逐个写谁做成了、谁没做成和原因；「重试没做成的」只发给没做成的那一台', async () => {
    const { w, c, toasts } = await toStatus();
    override = (s) => (s.method === 'POST' && s.path === '/v1/sites/PLANT-B/collab/push' ? new Fail(502, { error: 'backend_down', message: '后端没在跑' }) : undefined);
    await c.onAct('push');
    await flush();
    const box = w.find('[data-collab-op-result]');
    expect(box.find('.ct-card-title').text()).toBe('推送：有成员没做成');
    expect(box.findAll('tbody tr').map((tr) => tr.findAll('td').map((td) => td.text()).join('|'))).toEqual(['site-a|完成|推送|正常', 'site-b|失败|推送|后端没在跑']);
    expect(toasts.pop()).toBe('bad:有成员没做成');
    override = null;
    seen = [];
    await btn(w, '重试没做成的', '[data-collab-op-result]')!.trigger('click');
    await flush();
    expect(seen.filter((x) => x.method === 'POST').map((x) => x.who + ' ' + x.path)).toEqual([OTHER + ' /v1/sites/PLANT-B/collab/push']);
    expect(w.find('[data-collab-op-result]').exists() + '|' + toasts.pop()).toBe('false|ok:推送已发给每个成员');
  });
  it('下发引擎自己出了错：「忙」也会放下，按钮又能点', async () => {
    const { w, c } = await toStatus();
    hooks.throwRun = true;
    await c.broadcast('push').catch(() => undefined);
    await flush();
    expect(c.s.busy + '|' + (w.find('[data-collab-act="push"]').attributes('aria-disabled') || '')).toBe('false|');
  });
  it('重试多条死信：只给一句总结，不逐条弹', async () => {
    const { c, toasts } = await toStatus();
    override = (s) => (s.method === 'POST' && s.path.endsWith('/retry') ? new Fail(404, { message: '这条死信已经不在了' }) : undefined);
    const before = toasts.length;
    await c.retryInbox(KEY_B, ['m1', 'm2']);
    expect(toasts.slice(before)).toEqual(['bad:2 条死信都没能重试：这条死信已经不在了']);
  });
});

// =====================================================================================================================
describe('中继停了从什么时候起', () => {
  it('人停的成员行写「已停止（月-日 时:分 起）」', async () => {
    const at = new Date(2026, 11, 5, 1, 2, 0).toISOString();
    override = (s) => (s.path === '/v1/sites/PLANT-B/collab/status' ? { location: 'site-b', configured: true, active: false, intent: 'stopped', intent_changed_at: at, publisher: null, subscriber: null } : undefined);
    const { w } = await toStatus();
    expect(w.find('tr.ct-row[data-member="' + KEY_B + '"] td:nth-child(3) .st-pill').text()).toBe('已停止（12-05 01:02 起）');
  });
});
