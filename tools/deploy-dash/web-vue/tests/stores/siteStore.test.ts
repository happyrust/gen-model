// siteStore（创建站点向导）的用例，移植自旧单测 tests/web-unit.js 分段 11（工程和 MDB 下拉）、分段 13（按闸门分流、首次配置、新建站点），
// 用例名沿用旧断言的名字，期望值不变。旧单测是一长串顺着走的脚本，这里一条断言一个用例、按原来的先后跑，前一个的状态留给后一个。
//
// 和旧单测一样假的是：服务器（fetch）、打开和关掉弹窗、切服务器、确认框、消息条、等任务做完；另外按旧单测的环境，
// 数据库 IP 的缺省值是 127.0.0.1、提交前的表单校验总是通过、等一秒不真等。表单用一个对象扮页面上的输入框。
import fs from 'node:fs';
import path from 'node:path';
import { createPinia, setActivePinia } from 'pinia';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { SITE_JOB_NOTE, useSiteStore, type SiteFormValues } from '../../src/stores/siteStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const h = vi.hoisted(() => ({ sitesSeen: [] as unknown[] }));
vi.mock('../../src/services/apiClient', async (orig) => {
  const m = await orig<typeof import('../../src/services/apiClient')>();
  return { ...m, api: (p: string, o?: Parameters<typeof m.api>[1], t?: Parameters<typeof m.api>[2]) => { h.sitesSeen.push(o && o.site); return m.api(p, o, t); } };
});
vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));
vi.mock('../../src/domain/servers.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), defaultHostIp: () => '127.0.0.1' }));
vi.mock('../../src/domain/config.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), validateProjectAndPorts: () => '' }));

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const EMPTY: SiteFormValues = {
  targetHost: '', targetToken: '', e3dRoot: '', name: '', dir: '', code: '', version: 'e3d31', mdb: '', loopback: 'true',
  dbHost: '', dbUser: '', dbPass: '', portDb: '', portBe: '', portRs: '', portFe: '', roomEnabled: true, doneCmd: ''
};
const tick = async () => { for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 0)); };

/** 建一套 store，把「表单」登记成一个对象 */
function setup() {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  setActivePinia(createPinia());
  const site = useSiteStore();
  const form: SiteFormValues = { ...EMPTY };
  site.bindSiteForm({
    read: () => ({ ...form }),
    write: (v) => { for (const [k, x] of Object.entries(v)) (form as unknown as Record<string, unknown>)[k] = typeof x === 'number' ? String(x) : x; }
  });
  return { site, form, ui: useUiStore(), fleet: useFleetStore(), status: useStatusStore(), jobs: useJobsStore() };
}

// =====================================================================================================================
// 分段 11：「工程名称」「MDB 名称」右边的下拉框（GET /v1/e3d/projects、/v1/e3d/mdbs）
// =====================================================================================================================
describe('创建站点：「工程名称」「MDB 名称」右边的下拉框', () => {
  let s: ReturnType<typeof setup>;
  const calls: string[] = [];
  let reply: (p: string) => unknown = () => ({});
  const fail = (status: number, message: string): never => { throw Object.assign(new Error(message), { status }); };
  const projects = { schema: 1, root: 'D:\\E3D', projects: [{ name: 'AvevaMarineSample', code: 'AMS' }, { name: 'YCYK-E3D', code: 'ACW' }] };
  const v = () => s.site.view;
  const opts = (which: 'namePick' | 'mdbPick') => v()[which].items.map(([a, b]) => a + '=' + b).join(',');
  const msg = (which: 'probe' | 'mdb') => (which === 'probe' ? v().probeMsgCls + '|' + v().probeMsgText : v().mdbMsgCls + '|' + v().mdbMsgText);
  const mdbSay = (val: string) => { s.form.mdb = val; s.site.syncSiteMdbPick(); return msg('mdb') + '|' + v().mdbPick.value; };
  beforeAll(() => {
    h.sitesSeen.length = 0;
    vi.stubGlobal('fetch', async (url: string) => {
      const p = url.replace(/^https?:\/\/[^/]+/, '');
      calls.push(p);
      try { return json(await reply(p)); } catch (e) { const err = e as Error & { status?: number }; return json({ message: err.message }, err.status || 500); }
    });
    s = setup();
    Object.assign(s.form, { targetHost: '', e3dRoot: 'D:\\E3D', name: 'YCYK', dir: 'YCYK-E3D', mdb: 'all' });
    reply = (p) => (p.startsWith('/v1/e3d/projects') ? projects : { schema: 1, project: 'YCYK-E3D', mdbs: ['ALL', 'PIPE'] });
  });
  afterAll(() => vi.unstubAllGlobals());

  it('e3d 下拉 一开始不出', () => {
    s.site.resetSitePicks();
    expect(v().namePick.hidden + '|' + v().mdbPick.hidden).toBe('true|true');
  });
  it('e3d 下拉 先列工程、再按工程子目录列 MDB', async () => {
    await s.site.loadSiteProjects();
    await tick();
    expect(calls.join(' ')).toBe('/v1/e3d/projects?root=D%3A%5CE3D /v1/e3d/mdbs?root=D%3A%5CE3D&project=YCYK-E3D');
  });
  it('e3d 下拉 工程选项带代码，子目录那个选中', () => {
    expect(opts('namePick') + '|' + v().namePick.value + '|' + v().namePick.hidden).toBe('=选工程（2 个）,AvevaMarineSample=AvevaMarineSample（AMS）,YCYK-E3D=YCYK-E3D（ACW）|YCYK-E3D|false');
  });
  it('e3d 下拉 根目录那行报找到几个', () => {
    expect(msg('probe')).toBe('field-msg ok|✓ 找到 2 个 E3D 工程，可在「工程名称」右边下拉选');
  });
  it('e3d 下拉 MDB 不分大小写对上 all', () => {
    expect(opts('mdbPick') + '|' + v().mdbPick.value + '|' + msg('mdb')).toBe('=选 MDB（2 个）,ALL=ALL,PIPE=PIPE|ALL|field-msg ok|✓ YCYK-E3D 里有 2 个 MDB，可在右边下拉选');
  });
  it('e3d 下拉 选工程：填工程名称、清掉子目录、重列 MDB', async () => {
    calls.length = 0;
    reply = () => ({ schema: 1, project: 'AvevaMarineSample', mdbs: ['HULL'] });
    s.site.pickSiteProject('AvevaMarineSample');
    await tick();
    expect([s.form.name, s.form.dir, calls.join(' ')].join('|')).toBe('AvevaMarineSample||/v1/e3d/mdbs?root=D%3A%5CE3D&project=AvevaMarineSample');
  });
  it('e3d 下拉 手填的 MDB 这个工程里没有：提示', () => {
    expect(msg('mdb') + '|' + v().mdbPick.value).toBe('field-msg warn|AvevaMarineSample 的系统库里没有叫 all 的 MDB，请从右边下拉选|');
  });
  it('e3d 下拉 清单里没有所填的 MDB：提交时算问题，说的是同一句；空着按 ALL 算', () => {
    expect(s.site.siteMdbProblem('all') + '|' + s.site.siteMdbProblem(''))
      .toBe('AvevaMarineSample 的系统库里没有叫 all 的 MDB，请从右边下拉选|AvevaMarineSample 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
  });
  it('e3d 下拉 选 MDB：填进输入框、提示变好', () => {
    s.site.pickSiteMdb('HULL');
    expect(s.form.mdb + '|' + v().mdbMsgCls).toBe('HULL|field-msg ok');
  });
  it('e3d 下拉 清单里有（不分大小写；到清单里对的时候不计前导斜杠）：不算问题', () => {
    expect([s.site.siteMdbProblem('HULL'), s.site.siteMdbProblem('hull'), s.site.siteMdbProblem(' /Hull ')].join('|')).toBe('||');
  });
  it('e3d 下拉 MDB 多写了前导斜杠、去掉以后清单里有：当场报错、说出该写成什么；下拉框不跟着选中，留着给人点', () => {
    expect(mdbSay(' /hull ')).toBe('field-msg err|✕ MDB 名称不能包含斜杠，请写成 HULL|');
  });
  it('e3d 下拉 MDB 带斜杠时从下拉里点名字：填进输入框、提示变好', () => {
    s.site.pickSiteMdb('HULL');
    expect([s.form.mdb, msg('mdb'), v().mdbPick.value].join('|')).toBe('HULL|field-msg ok|✓ AvevaMarineSample 里有 1 个 MDB，可在右边下拉选|HULL');
  });
  it('e3d 下拉 MDB 带斜杠、去掉以后清单里也没有：当场报错，请从下拉选', () => {
    expect(mdbSay('/all')).toBe('field-msg err|✕ MDB 名称不能包含斜杠，请从右边下拉选|');
  });
  it('e3d 下拉 MDB 中间带反斜杠：一样报错', () => {
    expect(mdbSay('HU\\LL')).toBe('field-msg err|✕ MDB 名称不能包含斜杠，请从右边下拉选|');
  });
  it('e3d 下拉 MDB 把斜杠去掉：提示变好', () => {
    expect(mdbSay('HULL')).toBe('field-msg ok|✓ AvevaMarineSample 里有 1 个 MDB，可在右边下拉选|HULL');
  });
  let late: () => void = () => {};
  it('e3d 下拉 改了子目录：工程下拉跟着选中', () => {
    reply = () => new Promise((r) => { late = () => r({ schema: 1, project: 'YCYK-E3D', mdbs: ['OLD'] }); });
    s.form.dir = 'YCYK-E3D';
    s.site.onSiteProjectEdited();
    expect(v().namePick.value).toBe('YCYK-E3D');
  });
  it('e3d 下拉 晚到的旧答复不覆盖新的', async () => {
    reply = () => ({ schema: 1, project: 'YCYK-E3D', mdbs: ['NEW'] });
    s.site.onSiteProjectEdited();
    await tick();
    late();
    await tick();
    expect(opts('mdbPick')).toBe('=选 MDB（1 个）,NEW=NEW');
  });
  it('e3d 下拉 老代理（404）：下拉框不出、不报错', async () => {
    v().probeMsgCls = 'field-msg ok';
    v().probeMsgText = '✓ 目标服务器目录存在且可读';
    reply = () => fail(404, 'HTTP 404');
    await s.site.loadSiteProjects();
    await tick();
    expect([v().namePick.hidden, v().mdbPick.hidden, v().probeMsgText, v().mdbMsgText].join('|')).toBe('true|true|✓ 目标服务器目录存在且可读|');
  });
  it('e3d 下拉 老代理（404）：没有清单，核对不了，提交时不算问题', () => {
    expect(s.site.siteMdbProblem('ALL')).toBe('');
  });
  it('e3d 下拉 没有清单 MDB 多写了前导斜杠：当场报错、说出该写成什么', () => {
    expect(mdbSay('/ALL')).toBe('field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL|');
  });
  it('e3d 下拉 没有清单 MDB 中间带斜杠：只说不能带', () => {
    expect(mdbSay('A/B')).toBe('field-msg err|✕ MDB 名称不能包含斜杠|');
  });
  it('e3d 下拉 没有清单 改了工程、还是读不到清单（404）：斜杠那句话还在', async () => {
    s.site.onSiteProjectEdited();
    await tick();
    expect(msg('mdb')).toBe('field-msg err|✕ MDB 名称不能包含斜杠');
  });
  it('e3d 下拉 没有清单 把斜杠去掉：那句话收走', () => {
    expect(mdbSay('ALL')).toBe('field-msg||');
  });
  it('e3d 下拉 根目录下没工程：提示填上一级', async () => {
    reply = (p) => (p.startsWith('/v1/e3d/projects') ? { schema: 1, root: 'D:\\E3D', projects: [] } : fail(400, 'YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）'));
    s.form.dir = '';
    s.form.name = 'YCYK';
    calls.length = 0;
    await s.site.loadSiteProjects();
    await tick();
    expect(v().probeMsgCls + '|' + v().probeMsgText.startsWith('这个目录下没找到 E3D 工程')).toBe('field-msg warn|true');
  });
  it('e3d 下拉 根目录下没工程：不再读 MDB、MDB 那行不重复报错', () => {
    expect([calls.length, v().mdbPick.hidden, msg('mdb')].join('|')).toBe('1|true|field-msg|');
  });
  it('e3d 下拉 根目录下没工程、MDB 带斜杠：MDB 那行只说斜杠', async () => {
    s.form.mdb = '/ALL';
    await s.site.loadSiteProjects();
    await tick();
    expect(msg('mdb')).toBe('field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL');
  });
  it('e3d 下拉 读 MDB 出错：照实报', async () => {
    s.form.mdb = 'ALL';
    s.site.onSiteProjectEdited();
    await tick();
    expect(msg('mdb')).toBe('field-msg err|✕ 读 MDB 失败: YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）');
  });
  it('e3d 下拉 读 MDB 出错：核对不了，提交时不算问题', () => {
    expect(s.site.siteMdbProblem('ALL')).toBe('');
  });
  it('e3d 下拉 读 MDB 出错后改了 MDB（不带斜杠）：报错那句话不动', () => {
    s.site.syncSiteMdbPick();
    expect(msg('mdb')).toBe('field-msg err|✕ 读 MDB 失败: YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）');
  });
  it('e3d 下拉 根目录不对（4xx）：根目录那行报错、不再读 MDB', async () => {
    calls.length = 0;
    reply = (p) => (p.startsWith('/v1/e3d/projects') ? fail(400, '读不了这个目录：系统找不到指定的路径。 (os error 3)') : { schema: 1, project: 'YCYK', mdbs: ['ALL'] });
    await s.site.loadSiteProjects();
    await tick();
    expect([msg('probe'), calls.length, v().mdbPick.hidden, v().mdbMsgText].join('|')).toBe('field-msg err|✕ 列工程失败: 读不了这个目录：系统找不到指定的路径。 (os error 3)|1|true|');
  });
  it('e3d 下拉 列工程超时：照样读所填工程的 MDB', async () => {
    calls.length = 0;
    reply = (p) => (p.startsWith('/v1/e3d/projects') ? fail(504, '10 秒内没列完（可能是掉线的网络盘）') : { schema: 1, project: 'YCYK', mdbs: ['ALL'] });
    await s.site.loadSiteProjects();
    await tick();
    expect([calls.length, opts('mdbPick')].join('|')).toBe('2|=选 MDB（1 个）,ALL=ALL');
  });
  it('e3d 下拉 根目录空着：不问、不出', async () => {
    calls.length = 0;
    s.form.e3dRoot = '';
    await s.site.loadSiteProjects();
    expect(calls.length + '|' + v().namePick.hidden + '|' + v().mdbPick.hidden + '|' + v().mdbMsgText).toBe('0|true|true|');
  });
  it('e3d 下拉 根目录空着、MDB 带斜杠：不问，MDB 那行说斜杠', async () => {
    s.form.mdb = '/ALL';
    await s.site.loadSiteProjects();
    expect(calls.length + '|' + msg('mdb')).toBe('0|field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL');
  });
  it('e3d 下拉 目标服务器地址不对：不问', async () => {
    s.form.mdb = 'ALL';
    s.form.e3dRoot = 'D:\\E3D';
    s.form.targetHost = 'ftp://10.0.0.9';
    await s.site.loadSiteProjects();
    expect(calls.length).toBe(0);
  });
  it('e3d 下拉 每个请求都指明默认站点（面板看着别的站点时也不改道）', () => {
    expect(h.sitesSeen.length > 0 && h.sitesSeen.every((x) => x === '')).toBe(true);
  });
});

// =====================================================================================================================
// 分段 13：创建站点向导按闸门分流。已有站点、代理又不会管多个站点的服务器，一个写请求都不发；会管的走新建站点
// =====================================================================================================================
const OTHER = 'http://10.0.0.9:8600';
type Server = {
  status?: Record<string, unknown>; info?: unknown; config?: unknown; siteConfig?: unknown; defaults?: unknown; check?: unknown; accept?: unknown;
  jobSteps?: Array<Record<string, unknown>>; hold?: boolean; release?: () => void; statusErr?: string; checkErr?: [string, string] | null; cancelErr?: number;
};
const firstRun = (running: boolean) => ({ schema: 1, stack: { name: '', first_run: true }, services: running ? [{ name: 'backend', state: 'ok' }] : [] });
const hasSite = (name: string) => ({ schema: 1, stack: { name, first_run: false, config_valid: true }, services: [] });
const cfgOf = (name: string) => ({
  project: { e3d_root: 'D:\\E3D', name, dir: '', code: '9002', e3d_version: 'e3d31', mdb: 'ALL' },
  services: [{ name: 'backend', port: 8022 }],
  listen: { loopback_only: true },
  database: { host: '127.0.0.1', user: 'root', password_set: true },
  rooms: { enabled: true }
});

describe('创建站点向导按闸门分流', () => {
  let s: ReturnType<typeof setup>;
  let servers: Record<string, Server> = {};
  let confirmAnswer = true;
  let jobFail = '';
  let asked: { title?: string; body?: string; okLabel?: string; danger?: boolean } | null = null;
  let copyOk = true;
  const reqs: string[] = [], bodies: Array<Record<string, unknown>> = [], did: string[] = [], snaps: string[] = [], msgSeen: string[] = [];
  const v = () => s.site.view;
  const writes = () => reqs.filter((r) => !r.startsWith('GET ')).length;
  const view = () => [v().gated ? '表单不显示' : '表单照常', v().gateHidden ? '没有说明' : v().gateTitle, v().createOff ? '不能提交' : '能提交'].join('|');
  const note = () => v().gateText;
  const fresh = () => { reqs.length = 0; bodies.length = 0; did.length = 0; snaps.length = 0; msgSeen.length = 0; asked = null; };
  const stage = () => (!v().jobHidden ? '进度' : !v().doneHidden ? '建好了' : '表单');
  const formMsg = () => v().msgCls + '|' + v().msgText;
  const err = (status: number, error: string, message?: string) => json({ error, message: message || 'HTTP ' + status }, status);

  async function serve(url: string, o: RequestInit): Promise<Resp> {
    const method = o.method || 'GET';
    const who = url.startsWith('http') ? new URL(url).origin : '本机';
    let p = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    let site = '';
    const m = /^\/v1\/sites\/([^/]+)\/(.+)$/.exec(p);
    if (m) { site = decodeURIComponent(m[1]); p = '/v1/' + m[2]; }
    // 工程下拉在旧单测里是空壳：只记一笔，不算请求；答 404（老代理）就不再往下读
    if (p.startsWith('/v1/e3d/')) { if (p === '/v1/e3d/projects') did.push('读工程下拉'); return err(404, 'not_found'); }
    reqs.push(method + ' ' + who + ' ' + p + (site ? ' @' + site : ''));
    const sv = servers[who];
    if (!sv) throw new TypeError('连不上');
    if (method === 'GET') {
      if (p === '/v1/ping') return json({ schema: 1, agent_version: '0.1.5' });
      if (p === '/v1/info') return json(sv.info || { schema: 1, backend: 'mock' });
      if (p === '/v1/config') return site ? (sv.siteConfig ? json(sv.siteConfig) : err(404, 'site_not_found')) : json(sv.config);
      if (p === '/v1/sites/new-defaults') return sv.defaults ? json(sv.defaults) : err(500, 'internal', '读不到缺省值');
      if (p.startsWith('/v1/jobs/')) {
        // 每问一次任务，先记下这时向导里摆着的进度，再答下一步
        snaps.push([v().jobText, v().jobCount, v().jobFill, v().cancelOff ? '不能取消' : '能取消'].join('|'));
        msgSeen.push(v().msgText);
        let step = (sv.jobSteps || []).shift();
        if (step && step.hold) { await new Promise<void>((r) => { sv.release = r; }); step = (sv.jobSteps || []).shift(); }
        if (!step || step.err) return json({ message: (step && step.err) || '任务没有下一步了' }, 502);
        return json({ schema: 1, job: step });
      }
      if (p !== '/v1/status') throw new Error('没想到的请求 ' + p);
      if (sv.hold) { sv.hold = false; await new Promise<void>((r) => { sv.release = r; }); }
      if (sv.statusErr) return json({}, Number(sv.statusErr.replace(/\D/g, '')) || 500);
      return json(sv.status);
    }
    if (p.endsWith('/cancel')) return sv.cancelErr ? err(sv.cancelErr, 'not_supported', '这一步不能取消') : json({ ok: true });
    const body = JSON.parse(String(o.body));
    bodies.push(body);
    if (p === '/v1/sites') {
      if (sv.checkErr) return err(409, sv.checkErr[0], sv.checkErr[1]);
      return json(body.check_only ? sv.check : sv.accept);
    }
    // 真代理也是这样：服务端口一写进去，这台服务器就算配置过了
    if (p === '/v1/config/services') sv.status = hasSite(body.stack_name || '');
    return json({ job_id: bodies.length });
  }

  beforeAll(() => {
    h.sitesSeen.length = 0;
    vi.stubGlobal('fetch', (url: string, o: RequestInit = {}) => serve(url, o));
    vi.spyOn(performance, 'now').mockReturnValue(0);
    vi.stubGlobal('navigator', { clipboard: { writeText: async () => { if (!copyOk) throw new Error('denied'); } } });
    Object.defineProperty(document, 'execCommand', { configurable: true, writable: true, value: () => false });
    s = setup();
    const ui = s.ui as unknown as Record<string, unknown>;
    const fleet = s.fleet as unknown as Record<string, unknown>;
    ui.showModal = (id: string) => { did.push('开 ' + id); };
    ui.hideModal = () => { did.push('关向导'); };
    ui.switchView = (x: string) => { did.push('到 ' + x); };
    ui.askConfirm = async (o: typeof asked) => { did.push('问确认'); asked = o; return confirmAnswer; };
    ui.toast = (m: string, k: string) => { did.push('提示[' + k + '] ' + m); return { remove: () => {} }; };
    fleet.openImportSitesModal = () => { did.push('开导入'); };
    fleet.saveServerEntry = (b: string) => { did.push('记下 ' + b); return b; };
    fleet.switchTarget = (b: string, _t: string, site: string) => { did.push('切到 ' + (b || '本机') + (site ? ' 的站点 ' + site : '')); };
    (s.jobs as unknown as Record<string, unknown>).waitJobDone = async () => { if (jobFail) throw new Error(jobFail); };
  });
  afterAll(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    delete (document as unknown as { execCommand?: unknown }).execCommand;
  });

  // ── 当前服务器已经有站点：顶栏入口打开的是说明，不是一张预填好的表单 ──
  it('站点向导 已有站点 打开：只读状态和能力表，不读它的配置', async () => {
    servers = { '本机': { status: hasSite('YCYK'), config: cfgOf('YCYK') } };
    s.status.lastStatus = servers['本机'].status as never;
    await s.site.openSiteModal();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status GET 本机 /v1/info');
  });
  it('站点向导 已有站点 打开：出说明，表单不显示，不能提交', () => {
    expect(view()).toBe('表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 已有站点 打开：说明写明哪台服务器、现有站点叫什么', () => {
    expect(note().startsWith('10.0.0.5:8600 上已经有站点「YCYK」。')).toBe(true);
  });
  it('站点向导 已有站点 打开：说的是那台的代理版本旧、升级后能再建，不说只能有一个', () => {
    expect([note().includes('它上面的面板服务还不能在同一台机器上管几个站点（版本较旧）'), note().includes('升级到新版本以后，就能从这里再建站点'), note().includes('只能有一个'), note().includes('还没上线')].join('|'))
      .toBe('true|true|false|false');
  });
  it('站点向导 已有站点 打开：标题和按钮还是原来的字', () => {
    expect(v().heading + '|' + v().createText).toBe('创建站点|创建站点并启动');
  });
  it('站点向导 已有站点 打开：是当前服务器，给「去设置」', () => {
    expect(v().gateConfigHidden).toBe(false);
  });
  it('站点向导 已有站点 打开：现有站点的值不进表单', () => {
    expect(s.form.name + '|' + did.join(' ')).toBe('|开 site-modal');
  });
  it('站点向导 已有站点 硬提交：只读一次状态和能力表，写请求 0 次', async () => {
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ') + '|' + writes()).toBe('GET 本机 /v1/status GET 本机 /v1/info|0');
  });
  it('站点向导 已有站点 硬提交：还是说明', () => {
    expect(view()).toBe('表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 说明里的两个去处：设置页、连接或导入', () => {
    fresh();
    s.site.siteGateGoConfig();
    s.site.siteGateGoImport();
    expect(did.join(' ')).toBe('关向导 到 config 关向导 开导入');
  });

  // ── 当前服务器还没配置过：向导照常 ──
  it('站点向导 还没配置过 打开：读状态、读配置', async () => {
    servers = { '本机': { status: firstRun(false), config: cfgOf('') }, [OTHER]: { status: hasSite('PLANT-B'), config: cfgOf('PLANT-B') } };
    s.status.lastStatus = servers['本机'].status as never;
    fresh();
    await s.site.openSiteModal();
    await tick();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status GET 本机 /v1/config');
  });
  it('站点向导 还没配置过 打开：数据库地址的占位提示是本机', () => {
    expect(v().placeholders.dbHost + '|' + v().placeholders.dbUser).toBe('默认本机 IP（如 127.0.0.1）|如 root');
  });
  it('站点向导 还没配置过 打开：表单照常、能提交，按配置填好', () => {
    expect([view(), s.form.e3dRoot, s.form.portBe, did.join(' ')].join('|')).toBe('表单照常|没有说明|能提交|D:\\E3D|8022|开 site-modal 读工程下拉');
  });
  it('站点向导 换了目标直接提交：按那一台刚取到的状态判，写请求 0 次', async () => {
    s.form.targetHost = '10.0.0.9:8600';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ') + '|' + writes()).toBe('GET ' + OTHER + ' /v1/status GET ' + OTHER + ' /v1/info|0');
  });
  it('站点向导 换了目标直接提交：说明写的是那一台，不给「去设置」', () => {
    expect([note().startsWith('10.0.0.9:8600 上已经有站点「PLANT-B」。'), v().gateConfigHidden, view()].join('|')).toBe('true|true|表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 连接已有站点的服务器：读到状态为止，不读配置', async () => {
    s.form.name = '手填的';
    fresh();
    await s.site.connectSiteTarget();
    expect(reqs.join(' ')).toBe(['ping', 'info', 'status'].map((x) => 'GET ' + OTHER + ' /v1/' + x).join(' '));
  });
  it('站点向导 连接已有站点的服务器：表单不回填、不能提交', () => {
    expect(s.form.name + '|' + view()).toBe('手填的|表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 连接已有站点的服务器：那一行写明没有读取配置', () => {
    expect(v().targetMsgCls + '|' + v().targetMsgText).toBe('field-msg|已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，没有读取配置');
  });
  it('站点向导 连接还没配置过的服务器：读配置、填表单、能提交', async () => {
    servers[OTHER] = { status: firstRun(false), config: cfgOf('NEW') };
    fresh();
    await s.site.connectSiteTarget();
    await tick();
    expect([reqs.length, reqs[3], s.form.name, view()].join('|')).toBe('4|GET ' + OTHER + ' /v1/config|NEW|表单照常|没有说明|能提交');
  });
  it('站点向导 连接还没配置过的服务器：那一行照旧', () => {
    expect(v().targetMsgCls + '|' + v().targetMsgText).toBe('field-msg ok|✓ 已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，已读取配置');
  });

  // ── 状态取不到、不完整：一律不写 ──
  it('站点向导 状态取不到 提交：写请求 0 次，说明带原因', async () => {
    servers[OTHER] = { statusErr: 'HTTP 500' };
    fresh();
    await s.site.createAndStartSite();
    expect([writes(), view(), note().includes('没读到 10.0.0.9:8600 的配置状态（HTTP 500）')].join('|')).toBe('0|表单不显示|没能确认这台服务器的配置状态|不能提交|true');
  });
  it('站点向导 状态里没有 stack 提交：写请求 0 次', async () => {
    servers[OTHER] = { status: { schema: 1, services: [] } };
    fresh();
    await s.site.createAndStartSite();
    expect(writes() + '|' + view()).toBe('0|表单不显示|没能确认这台服务器的配置状态|不能提交');
  });
  it('站点向导 MDB 不在清单里 提交：一个请求都不发，那一栏和表单底下都报错', async () => {
    s.site.probe.setMdbs(['MASTER', 'PIPE']);
    s.form.mdb = 'ALL';
    fresh();
    await s.site.createAndStartSite();
    expect([reqs.length, v().mdbMsgCls, v().mdbMsgText, formMsg()].join('|'))
      .toBe('0|field-msg err|✕ NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|form-msg field-msg err|NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
  });
  it('站点向导 MDB 空着按 ALL 算：一样不发请求', async () => {
    s.form.mdb = '';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.length + '|' + v().msgText).toBe('0|NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
  });
  it('站点向导 MDB 在清单里（不分大小写）：照常往下走', async () => {
    s.form.mdb = 'master';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs[0]).toBe('GET ' + OTHER + ' /v1/status');
  });
  it('站点向导 MDB 清单没读到：核对不了，照常往下走', async () => {
    s.site.probe.setMdbs([]);
    s.form.mdb = 'ALL';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs[0] + '|' + writes()).toBe('GET ' + OTHER + ' /v1/status|0');
  });
  it('站点向导 连接失败：不能提交，那一行照旧报连接失败', async () => {
    delete servers[OTHER];
    fresh();
    await s.site.connectSiteTarget();
    expect(view() + '|' + v().targetMsgText).toBe('表单不显示|没能确认这台服务器的配置状态|不能提交|✕ 连接失败: 连不上');
  });

  // ── 晚到的旧判定不盖掉新的 ──
  let opening: Promise<void> = Promise.resolve();
  it('站点向导 面板手上还没有状态时打开：先不让提交', () => {
    servers = { '本机': { status: firstRun(false), config: cfgOf(''), hold: true }, [OTHER]: { status: hasSite('PLANT-B') } };
    s.status.lastStatus = null;
    fresh();
    s.form.targetHost = '';
    opening = s.site.openSiteModal();
    expect(view() + '|' + v().targetMsgText).toBe('表单不显示|没有说明|不能提交|正在确认这台服务器的配置状态…');
  });
  it('站点向导 晚到的打开结果不盖掉后来的判定', async () => {
    s.form.targetHost = '10.0.0.9:8600';
    await s.site.connectSiteTarget();
    (servers['本机'].release as () => void)();
    await opening;
    expect(view() + '|' + reqs.filter((r) => r.endsWith('/v1/config')).length).toBe('表单不显示|这台服务器已经有站点了|不能提交|0');
  });

  // ── 首次配置：写请求的顺序和原来一样 ──
  it('站点向导 首次配置：写请求的顺序和原来一样', async () => {
    servers = { '本机': { status: firstRun(false), config: cfgOf('') } };
    s.status.lastStatus = servers['本机'].status as never;
    await s.site.openSiteModal();
    await tick();
    s.form.name = 'YCYK';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs');
  });
  it('站点向导 首次配置：写服务端口的请求不带 reset_work，房间开关照带，站点名用工程名', () => {
    expect([reqs[1], 'reset_work' in bodies[0], bodies[0].room_enabled, bodies[0].stack_name, bodies[0].database_host].join('|')).toBe('PUT 本机 /v1/config/services|false|true|YCYK|127.0.0.1');
  });
  it('站点向导 首次配置：写工程参数的请求里工程名就是这个名字', () => {
    expect(bodies[1].name + '|' + bodies[1].confirm).toBe('YCYK|true');
  });
  it('站点向导 首次配置：没有服务在跑就不弹确认', () => {
    expect(did.includes('问确认')).toBe(false);
  });
  it('站点向导 首次配置：最后是启动任务', () => {
    expect(JSON.stringify(bodies[2])).toBe('{"kind":"up","args":{},"confirm":false,"note":"create-site"}');
  });
  it('站点向导 首次配置：做完切到这台服务器、关向导、回总览', () => {
    expect(did.join(' ')).toBe('切到 本机 关向导 到 overview');
  });
  it('站点向导 首次配置 有服务在跑：先问，不同意就不写', async () => {
    servers = { '本机': { status: firstRun(true), config: cfgOf('') } };
    s.status.lastStatus = servers['本机'].status as never;
    await s.site.openSiteModal();
    await tick();
    confirmAnswer = false;
    fresh();
    await s.site.createAndStartSite();
    expect(did.join(' ') + '|' + writes()).toBe('问确认|0');
  });
  it('站点向导 首次配置 有服务在跑：同意后先停再写', async () => {
    confirmAnswer = true;
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.slice(1).join(' ') + '|' + JSON.stringify(bodies[0]))
      .toBe('POST 本机 /v1/jobs PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs|{"kind":"down","args":{"force":false},"confirm":true,"note":"create-site"}');
  });

  // ── 首次配置写到一半失败：同一次打开里对同一台服务器再提交，可以接着做 ──
  it('站点向导 写到一半失败：报错留在向导里，表单还在', async () => {
    servers = { '本机': { status: firstRun(false), config: cfgOf('') }, [OTHER]: { status: hasSite('PLANT-B') } };
    s.status.lastStatus = servers['本机'].status as never;
    await s.site.openSiteModal();
    await tick();
    jobFail = '工程目录自检没过';
    fresh();
    await s.site.createAndStartSite();
    expect([reqs.length, v().msgText, view()].join('|')).toBe('3|创建站点失败: 工程目录自检没过|表单照常|没有说明|能提交');
  });
  it('站点向导 写到一半失败：这台服务器这时已经算配置过了', () => {
    expect((servers['本机'].status as { stack: { first_run: boolean } }).stack.first_run).toBe(false);
  });
  it('站点向导 写到一半失败 同一次打开里再提交：不拦，接着写完', async () => {
    jobFail = '';
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ') + '|' + did.join(' ')).toBe('GET 本机 /v1/status PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs|切到 本机 关向导 到 overview');
  });
  it('站点向导 放行过一台：别的已有站点的服务器照样拦', async () => {
    s.form.targetHost = '10.0.0.9:8600';
    fresh();
    await s.site.createAndStartSite();
    expect(writes() + '|' + view()).toBe('0|表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 放行过的那台再点连接：照常读配置，表单能用', async () => {
    s.form.targetHost = '';
    fresh();
    await s.site.connectSiteTarget();
    expect(reqs.length + '|' + view()).toBe('4|表单照常|没有说明|能提交');
  });
  it('站点向导 关掉再打开：按已有站点处理', async () => {
    fresh();
    await s.site.openSiteModal();
    expect(reqs.join(' ') + '|' + view()).toBe('GET 本机 /v1/status GET 本机 /v1/info|表单不显示|这台服务器已经有站点了|不能提交');
  });
  it('站点向导 关掉再打开 硬提交：写请求 0 次', async () => {
    fresh();
    await s.site.createAndStartSite();
    expect(writes()).toBe(0);
  });
  it('站点向导 表单没摆出来就提交：不写，重新读一遍让人核对', async () => {
    servers['本机'] = { status: firstRun(false), config: cfgOf('') };
    fresh();
    await s.site.createAndStartSite();
    expect([writes(), view(), formMsg()].join('|')).toBe('0|表单照常|没有说明|能提交|form-msg field-msg warn|目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。');
  });

  // ── 新建站点（Spec 042）：已经有站点、代理会管多个站点的服务器 ──
  const multi = { schema: 1, backend: 'mock', caps: ['rooms', 'sites.v1'] };
  const MB = 1048576, GB = 1073741824;
  const defaults = {
    schema: 1, can_create: true, reason: '', message: '', ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 },
    loopback_only: true, e3d_version: 'e3d210', mdb: 'ALL', room_enabled: false, disk_needed_bytes: 851 * MB, disk_free_bytes: 120 * GB, version: '1.4.0'
  };
  const checked = { schema: 1, site: 'PLANT-B', dir: 'PLANT-B', disk_needed_bytes: 851 * MB, disk_free_bytes: 120 * GB };
  const accept = (id: number) => ({ schema: 1, job_id: id, job: { id, kind: 'create_site', state: 'running', label: '新建站点「PLANT-B」' }, site: 'PLANT-B', dir: 'PLANT-B' });
  const copying = (id: number) => ({ id, kind: 'create_site', state: 'running', progress: { done: 3, total: 10, step: '正在拷 bin\\aios-database.exe' } });
  const writing = (id: number) => ({ id, kind: 'create_site', state: 'running', progress: { done: 10, total: 10, step: '正在生成配置、登记' } });
  const built = (id: number) => ({ id, kind: 'create_site', state: 'done', exit_code: 0, message: '站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它' });
  const local = (extra: Server = {}): Server => Object.assign({ status: hasSite('PLANT-A'), info: multi, config: cfgOf('PLANT-A'), defaults, check: checked, accept: accept(7), jobSteps: [] }, extra);
  const fill = () => { s.form.e3dRoot = 'D:\\E3D'; s.form.name = 'PLANT-B'; s.form.code = '9003'; };
  let going: Promise<void> = Promise.resolve();

  it('新建站点 打开：读状态、能力表、新站点的缺省值，不读现有站点的配置', async () => {
    h.sitesSeen.length = 0;
    s.form.targetHost = '';
    servers = { '本机': local() };
    s.status.lastStatus = servers['本机'].status as never;
    s.fleet.agentInfo = multi;
    Object.assign(s.form, { e3dRoot: '上次留下的', name: '上次留下的', dir: '上次留下的', code: '上次留下的', dbHost: '上次留下的', dbUser: '上次留下的', dbPass: '上次留下的' });
    fresh();
    await s.site.openSiteModal();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status GET 本机 /v1/info GET 本机 /v1/sites/new-defaults');
  });
  it('新建站点 打开：表单照常、能提交，标题和按钮换成新建', () => {
    expect([view(), stage(), v().heading, v().createText, v().modeNew].join('|')).toBe('表单照常|没有说明|能提交|表单|新建站点|新建站点并启动|true');
  });
  it('新建站点 打开：端口用那台服务器给的一组，别的取发布包的缺省', () => {
    const f = s.form;
    expect([f.portDb, f.portBe, f.portRs, f.portFe, f.loopback, f.version, f.mdb, f.roomEnabled].join('|')).toBe('8109|8122|9198|3200|true|e3d210|ALL|false');
  });
  it('新建站点 打开：工程那几项和数据库登录信息留空', () => {
    const f = s.form;
    expect([f.e3dRoot, f.name, f.dir, f.code, f.dbHost, f.dbUser, f.dbPass].join('|')).toBe('||||||');
  });
  it('新建站点 打开：写明站点名就是工程名、在哪台服务器上建', () => {
    expect(v().nameMsg + '|' + v().desc.startsWith('在 10.0.0.5:8600 上再建一个站点：')).toBe('站点就用这个名字，建好以后不能改。|true');
  });
  it('新建站点 打开：说一句新建前要空出多少磁盘（含余量，不叫「程序约占」）', () => {
    expect(formMsg()).toBe('form-msg field-msg|新站点要拷一份程序，连余量要空出 851.0 MB，磁盘还剩 120.0 GB。');
  });
  it('新建站点 打开：数据库三项的占位提示写明留空用发布包里的默认', () => {
    const p = v().placeholders;
    expect([p.dbHost, p.dbUser, p.dbPass].join('|')).toBe('留空默认本机 IP（如 127.0.0.1）|留空用发布包里的默认|留空用发布包里的默认');
  });
  it('新建站点 核对不过：只发了一次只核对的请求', async () => {
    fill();
    servers['本机'].checkErr = ['site_port_conflict', '后端端口 8122 已经被站点「PLANT-A」用着'];
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ') + '|' + JSON.stringify(bodies.map((b) => b.check_only))).toBe('GET 本机 /v1/status GET 本机 /v1/info POST 本机 /v1/sites|[true]');
  });
  it('新建站点 核对不过：那台服务器的话摆在表单下面，没有问确认，表单还在', () => {
    expect([formMsg(), did.join(' '), stage(), s.form.name].join('|')).toBe('form-msg field-msg err|没有新建：后端端口 8122 已经被站点「PLANT-A」用着||表单|PLANT-B');
  });
  it('新建站点 MDB 不在清单里：一个请求都不发，那一栏和表单下面都报错，表单还在', async () => {
    s.site.probe.setMdbs(['MASTER', 'PIPE']);
    fresh();
    await s.site.createAndStartSite();
    expect([reqs.length, v().mdbMsgCls, v().mdbMsgText, formMsg(), stage()].join('|'))
      .toBe('0|field-msg err|✕ PLANT-B 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|form-msg field-msg err|PLANT-B 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|表单');
    s.site.probe.setMdbs([]);
  });
  it('新建站点 核对过了先问一次，不同意就不提交', async () => {
    servers['本机'].checkErr = null;
    confirmAnswer = false;
    fresh();
    await s.site.createAndStartSite();
    expect([bodies.length, bodies[0].check_only, did.join(' '), stage()].join('|')).toBe('1|true|问确认|表单');
  });
  it('新建站点 确认框：写着哪台服务器、站点名、文件夹、磁盘、端口和访问范围', () => {
    const a = asked || {};
    expect([a.title, a.okLabel, !!a.danger, a.body].join('\n')).toBe(['在 10.0.0.5:8600 上新建站点「PLANT-B」？', '新建并启动', 'false', '文件夹：sites\\PLANT-B', '程序从现有安装里拷一份，连余量要空出 851.0 MB，磁盘还剩 120.0 GB',
      '端口：数据库 8109 · 后端 8122 · rs-server 9198 · 前端 3200', '访问范围：只有本机', '建好后启动它的全套服务。已有的站点不受影响。'].join('\n'));
  });
  it('新建站点 提交：先核对、再真提交、然后跟任务', async () => {
    confirmAnswer = true;
    servers['本机'].jobSteps = [copying(7), writing(7), built(7)];
    fresh();
    await s.site.createAndStartSite();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status GET 本机 /v1/info POST 本机 /v1/sites POST 本机 /v1/sites GET 本机 /v1/jobs/7 GET 本机 /v1/jobs/7 GET 本机 /v1/jobs/7');
  });
  it('新建站点 提交的内容：工程参数、四个端口、访问范围、房间开关；没填的数据库三项不带，也不带站点名', () => {
    expect(JSON.stringify(bodies[1])).toBe('{"project":{"e3d_root":"D:\\\\E3D","name":"PLANT-B","dir":"","code":"9003","e3d_version":"e3d210","mdb":"ALL"},'
      + '"services":{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200,"loopback_only":true,"room_enabled":false},"start":true,"note":"create-site"}');
  });
  it('新建站点 只核对的那一次和真提交的只差 check_only', () => {
    expect(JSON.stringify(Object.assign({}, bodies[0], { check_only: undefined })) + '|' + bodies[0].check_only).toBe(JSON.stringify(bodies[1]) + '|true');
  });
  it('新建站点 进度：拷到第几个、正在做哪一步；程序拷完以后不能取消', () => {
    expect(snaps.join('\n')).toBe(['正在新建站点「PLANT-B」…||0%|能取消', '正在新建站点「PLANT-B」：正在拷 bin\\aios-database.exe|3/10|30%|能取消', '正在新建站点「PLANT-B」：正在生成配置、登记|10/10|100%|不能取消'].join('\n'));
  });
  it('新建站点 只让本机访问：建好后切到新站点、回总览、收起向导，提示用那台服务器的话', () => {
    expect(did.join(' ')).toBe('问确认 切到 本机 的站点 PLANT-B 到 overview 关向导 提示[ok] 站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它');
  });
  it('新建站点 做完：不再跟任务，主按钮恢复', () => {
    expect((!s.site.probe.running()) + '|' + v().createBusy).toBe('true|false');
  });
  it('新建站点 填了的数据库地址、用户名、密码照带', async () => {
    servers = { '本机': local({ accept: accept(8), jobSteps: [built(8)] }) };
    await s.site.openSiteModal();
    fill();
    Object.assign(s.form, { loopback: 'false', dbHost: '10.0.0.7', dbUser: 'plant', dbPass: 'pw-for-test' });
    fresh();
    await s.site.createAndStartSite();
    expect(JSON.stringify(bodies[1].services))
      .toBe('{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200,"loopback_only":false,"database_host":"10.0.0.7","database_user":"plant","room_enabled":false,"database_password":"pw-for-test"}');
  });
  it('新建站点 确认框：全部网卡的说明要放行防火墙', () => {
    expect(String((asked || {}).body).includes('访问范围：全部网卡（别的机器要访问，还得在防火墙里放行端口，建好后会列出来）')).toBe(true);
  });
  it('新建站点 全部网卡：建好后切到新站点、回总览，向导不收起', () => {
    expect(did.join(' ') + '|' + stage()).toBe('问确认 切到 本机 的站点 PLANT-B 到 overview|建好了');
  });
  it('新建站点 全部网卡：列出要放行的三个端口和命令（数据库端口不在里面）', () => {
    expect([v().doneTitle, v().donePorts, s.form.doneCmd].join('\n')).toBe(['站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它', '后端 8122 · rs-server 9198 · 前端 3200',
      'netsh advfirewall firewall add rule name="AIOS 站点 PLANT-B" dir=in action=allow protocol=TCP localport=8122,9198,3200'].join('\n'));
  });
  it('新建站点 建好了的那一页：只留「完成」，顶上「再建一个站点」的说明收起', () => {
    expect([v().siteDoneHidden, v().closeHidden, v().createHidden, v().cancelJobHidden].join('|') + '|' + v().busy + '|' + v().descHidden).toBe('false|true|true|true|true|true');
  });
  it('新建站点 复制命令：复制成了说一声，浏览器不让复制就全选让人自己按', async () => {
    fresh();
    await s.site.copySiteFwCommand();
    copyOk = false;
    await s.site.copySiteFwCommand();
    copyOk = true;
    expect(did.join(' ')).toBe('提示[ok] 已复制放行端口的命令 提示[info] 浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制');
    s.site.closeSiteModal();
  });
  it('新建站点 建好以后再打开：回到表单，顶上的说明又出来', async () => {
    servers = { '本机': local({ accept: accept(9), jobSteps: [copying(9), { id: 9, state: 'done', exit_code: 1, message: '新建站点「PLANT-B」没建成：拷程序时出错（磁盘满了）。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动' }] }) };
    await s.site.openSiteModal();
    expect(stage() + '|' + v().descHidden).toBe('表单|false');
  });
  it('新建站点 没建成：回到表单，摆出那台服务器的话，填的值还在，没有切站点', async () => {
    fill();
    fresh();
    await s.site.createAndStartSite();
    expect([stage(), formMsg(), s.form.name, did.join(' ')].join('|'))
      .toBe('表单|form-msg field-msg err|新建站点「PLANT-B」没建成：拷程序时出错（磁盘满了）。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动|PLANT-B|问确认');
  });
  it('新建站点 任务在跑：向导摆进度，表单收起，左边的按钮改叫「关闭」', async () => {
    servers['本机'] = local({ accept: accept(10), jobSteps: [copying(10), { hold: true }, { id: 10, state: 'cancelled', message: '新建站点「PLANT-B」已取消。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动' }] });
    fresh();
    going = s.site.createAndStartSite();
    await tick();
    expect([stage(), v().busy, v().closeText, v().cancelJobHidden, v().createHidden, v().jobNote].join('|')).toBe('进度|true|关闭|false|true|' + SITE_JOB_NOTE);
  });
  it('新建站点 取消：发的是不带站点的取消请求，按钮置灰，说明改成在等它停下', async () => {
    await s.site.cancelSiteCreate();
    expect([reqs[reqs.length - 1], v().cancelOff, v().jobNote].join('|')).toBe('POST 本机 /v1/jobs/10/cancel|true|已经请它停下：它会把这次建的文件夹删掉，已有的站点不受影响。');
  });
  it('新建站点 取消：再点不会重复发', async () => {
    await s.site.cancelSiteCreate();
    expect(reqs.filter((r) => r.endsWith('/cancel')).length).toBe(1);
  });
  it('新建站点 取消：任务结束后回到表单，摆出那台服务器的话（不算出错），没有切站点', async () => {
    (servers['本机'].release as () => void)();
    await going;
    expect([stage(), formMsg(), v().closeText, did.join(' ')].join('|'))
      .toBe('表单|form-msg field-msg|新建站点「PLANT-B」已取消。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动|取消|问确认');
  });
  it('新建站点 这一步不能取消：说明原因，按钮恢复，还在跟进度', async () => {
    servers['本机'] = local({ accept: accept(11), cancelErr: 501, jobSteps: [copying(11), { hold: true }, built(11)] });
    fresh();
    going = s.site.createAndStartSite();
    await tick();
    await s.site.cancelSiteCreate();
    expect([v().jobNote, v().cancelOff, stage()].join('|')).toBe('现在这一步不能取消：只有拷程序的那一段可以取消。|false|进度');
  });
  it('新建站点 这一步不能取消：任务照样跑完、切到新站点', async () => {
    (servers['本机'].release as () => void)();
    await going;
    expect(did.filter((d) => d.startsWith('切到')).join(' ')).toBe('切到 本机 的站点 PLANT-B');
  });
  it('新建站点 任务在跑时关掉向导：不再问进度、不取消、不切站点', async () => {
    servers['本机'] = local({ accept: accept(12), jobSteps: [copying(12), { hold: true }, built(12)] });
    await s.site.openSiteModal();
    fill();
    fresh();
    going = s.site.createAndStartSite();
    await tick();
    s.site.closeSiteModal();
    const before = reqs.length;
    (servers['本机'].release as () => void)();
    await going;
    await tick();
    expect([reqs.length - before, reqs.filter((r) => r.endsWith('/cancel')).length, did.join(' '), !s.site.probe.running()].join('|')).toBe('0|0|问确认 关向导|true');
  });
  it('新建站点 再打开时任务还在跑：接着跟它，建好后读新站点自己的配置', async () => {
    const running = { id: 12, kind: 'create_site', state: 'running', args: { project: { name: 'PLANT-B' } }, label: '新建站点「PLANT-B」', progress: { done: 5, total: 10, step: '正在拷 web\\index.html' } };
    servers['本机'] = local({
      status: Object.assign(hasSite('PLANT-A'), { job: running }),
      jobSteps: [built(12)],
      siteConfig: { services: [{ name: 'database', port: 8209 }, { name: 'backend', port: 8222 }, { name: 'rs_server', port: 9298 }, { name: 'frontend', port: 3300 }], listen: { loopback_only: false } }
    });
    fresh();
    await s.site.openSiteModal();
    await tick();
    expect(reqs.join(' ')).toBe('GET 本机 /v1/status GET 本机 /v1/info GET 本机 /v1/sites/new-defaults GET 本机 /v1/jobs/12 GET 本机 /v1/config @PLANT-B');
  });
  it('新建站点 再打开时任务还在跑：一打开就是进度', () => {
    expect(snaps.join('\n')).toBe('正在新建站点「PLANT-B」：正在拷 web\\index.html|5/10|50%|能取消');
  });
  it('新建站点 再打开时任务还在跑：跟进度时表单下面那句「要空出多少磁盘」不留着', () => {
    expect(msgSeen.join('|')).toBe('');
  });
  it('新建站点 接着跟的任务建好了：切到新站点，端口用新站点配置里的', () => {
    expect([did.filter((d) => d.startsWith('切到')).join(' '), stage(), v().donePorts, s.form.doneCmd.split('localport=')[1]].join('|'))
      .toBe('切到 本机 的站点 PLANT-B|建好了|后端 8222 · rs-server 9298 · 前端 3300|8222,9298,3300');
    s.site.closeSiteModal();
  });
  it('新建站点 连着五次问不到进度：不跟了，回到表单，说明任务不受影响', async () => {
    servers['本机'] = local({ accept: accept(13), jobSteps: [copying(13), { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, built(13)] });
    await s.site.openSiteModal();
    fill();
    fresh();
    await s.site.createAndStartSite();
    expect([reqs.filter((r) => r.includes('/v1/jobs/13')).length, stage(), formMsg(), did.join(' ')].join('|'))
      .toBe('6|表单|form-msg field-msg warn|连着几次没问到任务 #13 的进度（网关超时）。新建不受影响，还在那台服务器上做；稍后再点「创建站点」回来看。|问确认');
  });
  it('新建站点 那台服务器现在不能新建：摆出它的话，不能提交', async () => {
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'not_managed', message: '不能新建站点：安装文件夹里没有发布清单', ports: null }) });
    fresh();
    await s.site.openSiteModal();
    expect([formMsg(), v().createOff, v().createTip, s.form.portDb].join('|')).toBe('form-msg field-msg err|不能新建站点：安装文件夹里没有发布清单|true|那台服务器现在不能新建站点|');
  });
  it('新建站点 不能新建、它的话没带「不能新建站点」：补上这半句', async () => {
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'disk_full', message: '磁盘空间不够：新站点要拷一份程序，连余量要 900 MB，现在只剩 100 MB' }) });
    await s.site.openSiteModal();
    expect([formMsg(), v().createOff].join('|')).toBe('form-msg field-msg err|那台服务器现在不能新建站点：磁盘空间不够：新站点要拷一份程序，连余量要 900 MB，现在只剩 100 MB|true');
  });
  it('新建站点 不能新建、它没说原因：只说不能', async () => {
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'registry', message: '' }) });
    await s.site.openSiteModal();
    expect([formMsg(), v().createOff].join('|')).toBe('form-msg field-msg err|那台服务器现在不能新建站点|true');
  });
  it('新建站点 没找到空闲端口：端口留空，说一声，还能提交', async () => {
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { ports: null, disk_needed_bytes: 0 }) });
    await s.site.openSiteModal();
    expect([formMsg(), s.form.portBe, v().createOff].join('|')).toBe('form-msg field-msg|没找到一组空闲端口，四个端口请自己填。||false');
  });
  it('新建站点 缺省值没读到：说明原因，表单是空的，还能提交', async () => {
    servers['本机'] = local({ defaults: null });
    await s.site.openSiteModal();
    expect([formMsg(), s.form.portBe, s.form.mdb, view()].join('|')).toBe('form-msg field-msg warn|没读到新站点的默认值（读不到缺省值），四个端口请自己填。||ALL|表单照常|没有说明|能提交');
  });
  it('新建站点 表单和目标对不上（这边是新建，那台要首次配置）：写请求 0 次，按那一台重新读', async () => {
    servers = { '本机': local(), [OTHER]: { status: firstRun(false), config: cfgOf('NEW') } };
    await s.site.openSiteModal();
    fill();
    s.form.targetHost = '10.0.0.9:8600';
    fresh();
    await s.site.createAndStartSite();
    expect([writes(), reqs.join(' '), v().heading, s.form.name].join('|'))
      .toBe('0|GET ' + OTHER + ' /v1/status ' + ['ping', 'info', 'status', 'config'].map((x) => 'GET ' + OTHER + ' /v1/' + x).join(' ') + '|创建站点|NEW');
  });
  it('新建站点 表单和目标对不上：说明已经重新读过', () => {
    expect(formMsg()).toBe('form-msg field-msg warn|目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。');
  });
  it('新建站点 连接另一台会管多个站点的服务器：读新站点的缺省值，不读它现有站点的配置', async () => {
    servers[OTHER] = local({ status: hasSite('PLANT-X'), accept: accept(21), jobSteps: [built(21)] });
    fresh();
    await s.site.connectSiteTarget();
    expect(reqs.join(' ')).toBe(['ping', 'info', 'status', 'sites/new-defaults'].map((x) => 'GET ' + OTHER + ' /v1/' + x).join(' '));
  });
  it('新建站点 连接另一台：那一行写明读的是新站点的默认值，标题换成新建，表单清空', () => {
    expect([v().targetMsgText, v().heading, s.form.name, s.form.portFe].join('|')).toBe('✓ 已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，已读取新站点的默认值|新建站点||3200');
  });
  it('新建站点 建在另一台服务器上：确认框写的是那一台，建好后记下它、切到它上面的新站点', async () => {
    fill();
    fresh();
    await s.site.createAndStartSite();
    expect(String((asked || {}).title) + '|' + did.slice(1, 4).join(' ')).toBe('在 10.0.0.9:8600 上新建站点「PLANT-B」？|记下 ' + OTHER + ' 切到 ' + OTHER + ' 的站点 PLANT-B 到 overview');
    s.form.targetHost = '';
  });
  it('站点向导 发出去的每个请求都指明了站点：读新站点配置的那一次指新站点，其余都指默认站点', () => {
    expect([...new Set(h.sitesSeen.map((x) => (typeof x === 'string' ? x || '默认' : '没写')))].sort().join(',')).toBe('PLANT-B,默认');
  });

  // ── 表单里的服务设置 ──
  it('表单里的服务设置 首次配置：数据库地址补成本机，站点名用工程名', () => {
    Object.assign(s.form, { portDb: '81', portBe: '81', portRs: '81', portFe: '81', loopback: 'true', roomEnabled: true, dbHost: '', dbUser: '', dbPass: '' });
    expect(JSON.stringify(s.site.readSiteServices(false, 'YCYK')))
      .toBe('{"database":81,"backend":81,"rs_server":81,"frontend":81,"loopback_only":true,"database_host":"127.0.0.1","database_user":"","stack_name":"YCYK","room_enabled":true}');
  });
  it('表单里的服务设置 新建站点：没填的数据库三项不带，站点名不带', () => {
    expect(JSON.stringify(s.site.readSiteServices(true, 'YCYK'))).toBe('{"database":81,"backend":81,"rs_server":81,"frontend":81,"loopback_only":true,"room_enabled":true}');
  });
});

// 旧单测查的是旧网页片段；这里查新页面的源码
describe('站点向导的标记', () => {
  const src = path.join(__dirname, '..', '..', 'src');
  const files = (dir: string): string[] => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? files(path.join(dir, e.name)) : [path.join(dir, e.name)]));
  const hits = (re: RegExp) => files(src).filter((f) => re.test(fs.readFileSync(f, 'utf8'))).map((f) => path.basename(f)).join(',');
  it('站点向导 网页片段里不再有 reset_work 和那个勾选框', () => {
    expect(hits(/reset[-_]work/)).toBe('');
  });
  it('站点向导 网页片段里不再有「站点名称」那一栏', () => {
    expect(hits(/site-stack-name/)).toBe('');
  });
});
