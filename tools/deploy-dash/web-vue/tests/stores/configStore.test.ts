// configStore 的用例（规范 048 M3，接替旧分片 f2-config.js 里房间规则以外的部分）。用例名和旧单测 tests/web-unit.js 一样的是移植过来的，期望值照抄：
//   分段 8：跳到某一组要等设置读完（gotoConfigGroup）、loadConfig 记下「正在读」、只保存的请求次序和提示、房间那一块并进请求体；
//   分段 18：保存前对照别的站点（sitePortsClashNow）、只保存和保存并重新部署各种结局下发的请求和说的话。
// 旧用例把 api 换成假的、只记路径；这里换的是 fetch，路径按旧用例的写法记（带站点的路径还原成不带的，等任务的那几次记成「等任务 #编号」）。
// 切到哪一页、确认框、重新读设置和「马上刷新」旧用例是换成假的，这里也一样（切页记一笔、确认框直接答「是」）。
// 要量页面的几样（滚到哪一组）由用例登记一个假的 layout。设置页画出来的样子在 components/config.test.ts。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { roomsUpdate } from '../../src/domain/config.js';
import { useConfigStore, type ConfigForm } from '../../src/stores/configStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore } from '../../src/stores/roomsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

type Data = Record<string, any>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
// 答复：对象就照答；函数就调用（可以返回一个一直悬着的答复，或者抛出拒绝）
type Answer = unknown | ((o: RequestInit) => unknown);
let calls: string[];
let script: Record<string, Answer>;

/** 请求记成旧用例的写法：「GET /v1/config」「PUT /v1/config/services」，带站点的还原，问任务做完没有记成「等任务 #7」 */
function keyOf(url: string, o: RequestInit): string {
  const p = String(url).replace(/^https?:\/\/[^/]+/, '').split('?')[0].replace(/^\/v1\/sites\/[^/]+\//, '/v1/');
  const method = (o && o.method) || 'GET';
  const m = /^\/v1\/jobs\/(\d+)$/.exec(p);
  return method === 'GET' && m ? '等任务 #' + m[1] : method + ' ' + p;
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  calls = [];
  script = {};
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
    const key = keyOf(url, o || {});
    calls.push(key);
    if (key.startsWith('等任务 #')) return json({ job: { id: Number(key.slice(5)), state: 'done', exit_code: 0 } });
    const a = Object.prototype.hasOwnProperty.call(script, key) ? script[key] : {};
    const v = typeof a === 'function' ? await (a as (o: RequestInit) => unknown)(o || {}) : a;
    return v && typeof v === 'object' && 'status' in (v as object) && 'text' in (v as object) ? v : json(v);
  });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const settle = async () => { for (let i = 0; i < 3; i++) await new Promise((r) => setTimeout(r, 0)); };
const refused = (code: string, message: string) => () => json({ error: code, message }, 409);
const pending = () => {
  let settleWith: (body: unknown, status?: number) => void = () => {};
  const p = new Promise((resolve) => { settleWith = (body, status = 200) => resolve(json(body, status)); });
  return { answer: () => p, resolve: (body: unknown) => settleWith(body), reject: (status: number, body: unknown) => settleWith(body, status) };
};

function open() {
  const cfg = useConfigStore();
  const fleet = useFleetStore();
  const ui = useUiStore();
  const status = useStatusStore();
  const rooms = useRoomsStore();
  vi.spyOn(ui, 'askConfirm').mockResolvedValue(true);
  vi.spyOn(ui, 'switchView').mockImplementation((v: string) => { calls.push('切到 ' + v); });
  vi.spyOn(status, 'refreshNow').mockResolvedValue(undefined);
  return { cfg, fleet, ui, status, rooms };
}
// 表单：PLANT-B 的设置，端口按用例改
const formOf = (o?: Partial<ConfigForm>): ConfigForm => ({
  e3d_root: 'D:/AVEVA', name: 'PLANT-B', dir: '', code: '2002', version: 'e3d31', mdb: 'ALL', db_host: '127.0.0.1', db_user: 'root', db_pass: '',
  port_db: '8109', port_be: '8122', port_rs: '9198',
  rs_plat_url: '', rs_plat_ukey: '', rs_puhua_ip: '', rs_puhua_port: '', rs_puhua_user: '', rs_puhua_pass: '',
  rs_mysql_ip: '', rs_mysql_port: '', rs_mysql_user: '', rs_mysql_pass: '',
  port_fe: '3200', loopback: 'false', ...o
});

// =====================================================================================================================
// 分段 8：跳到某一组要等设置读完
// =====================================================================================================================
describe('跳到设置页的某一组：设置还在读的时候先不滚，读完才滚，最多等 1.5 秒，只滚一次', () => {
  const make = () => {
    const ctx = open();
    const scrolled: string[] = [];
    ctx.cfg.registerLayout({ syncOffsets: () => {}, spy: () => {}, scrollTo: (g) => { scrolled.push(g); } });
    return { ...ctx, scrolled };
  };

  it('gotoConfigGroup 设置还在读时先不滚', async () => {
    const { cfg, scrolled } = make();
    const first = pending();
    script['GET /v1/config'] = first.answer;
    void cfg.loadConfig();
    cfg.gotoConfigGroup('database');
    await settle();
    expect(scrolled.join()).toBe('');
  });
  it('gotoConfigGroup 等读取最多等 1.5 秒', () => {
    const { cfg } = make();
    script['GET /v1/config'] = pending().answer;
    void cfg.loadConfig();
    const spy = vi.spyOn(globalThis, 'setTimeout');
    cfg.gotoConfigGroup('database');
    const waits = spy.mock.calls.map((c) => c[1]).join(',');
    spy.mockRestore();
    expect(waits).toBe('1500');
  });
  it('gotoConfigGroup 读完时又有一次读取在进行，接着等', async () => {
    const { cfg, scrolled } = make();
    const first = pending();
    const second = pending();
    script['GET /v1/config'] = first.answer;
    void cfg.loadConfig();
    cfg.gotoConfigGroup('database');
    script['GET /v1/config'] = second.answer;
    void cfg.loadConfig();
    first.resolve({});
    await settle();
    expect(scrolled.join()).toBe('');
    second.resolve({});
  });
  it('gotoConfigGroup 读完以后才滚', async () => {
    const { cfg, scrolled } = make();
    const first = pending();
    script['GET /v1/config'] = first.answer;
    void cfg.loadConfig();
    cfg.gotoConfigGroup('database');
    first.resolve({});
    await settle();
    expect(scrolled.join()).toBe('database');
  });
  it('gotoConfigGroup 已经滚过，1.5 秒到时不再滚一次', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const { cfg, scrolled } = make();
      const first = pending();
      script['GET /v1/config'] = first.answer;
      void cfg.loadConfig();
      cfg.gotoConfigGroup('database');
      first.resolve({});
      for (let i = 0; i < 20; i++) await Promise.resolve();
      vi.advanceTimersByTime(1500);
      expect(scrolled.join()).toBe('database');
    } finally {
      vi.useRealTimers();
    }
  });
  it('gotoConfigGroup 等过 1.5 秒还没读完也照样滚', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const { cfg, scrolled } = make();
      script['GET /v1/config'] = pending().answer;
      void cfg.loadConfig();
      cfg.gotoConfigGroup('frontend');
      vi.advanceTimersByTime(1500);
      expect(scrolled.join()).toBe('frontend');
    } finally {
      vi.useRealTimers();
    }
  });
  it('gotoConfigGroup 超时滚过以后，读完不再滚一次', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const { cfg, scrolled } = make();
      const stuck = pending();
      script['GET /v1/config'] = stuck.answer;
      void cfg.loadConfig();
      cfg.gotoConfigGroup('frontend');
      vi.advanceTimersByTime(1500);
      stuck.resolve({});
      for (let i = 0; i < 20; i++) await Promise.resolve();
      expect(scrolled.join()).toBe('frontend');
    } finally {
      vi.useRealTimers();
    }
  });
});

// =====================================================================================================================
// 分段 8：loadConfig 一开始记下「正在读」，读完（成、败都算）清掉并放行等着的跳转；跳转排在提示框摆好之后
// =====================================================================================================================
describe('loadConfig 记下「正在读」，跳转等它', () => {
  // 「摆提示」：读到设置时摆提示框和各组的状态（每读到一次换一份）；「滚」：滚到后端那一组
  const make = () => {
    const ctx = open();
    const log: string[] = [];
    let states = ctx.cfg.groupStates;
    ctx.cfg.registerLayout({
      syncOffsets: () => {},
      spy: () => {},
      scrollTo: () => {
        if (ctx.cfg.groupStates !== states) { log.push('摆提示'); states = ctx.cfg.groupStates; }
        log.push('滚');
      }
    });
    const sawStates = () => { if (ctx.cfg.groupStates !== states) { log.push('摆提示'); states = ctx.cfg.groupStates; } };
    return { ...ctx, log, sawStates };
  };
  const cfgRes = { project: {}, services: [], database: {}, listen: {} };

  it('loadConfig 一开始就记下「正在读」；没读回来时跳转等着；读回来以后先摆提示框、再滚；读完清掉「正在读」', async () => {
    const { cfg, log } = make();
    const p1 = pending();
    script['GET /v1/config'] = p1.answer;
    const done = cfg.loadConfig();
    const r1 = cfg.isLoading();
    cfg.gotoConfigGroup('backend');
    await settle();
    const r2 = log.join(',');
    p1.resolve(cfgRes);
    await done;
    await settle();
    expect([r1, r2, log.join(','), cfg.isLoading()].join(' / ')).toBe('true /  / 摆提示,滚 / false');
  });
  it('loadConfig 一开始就记下「正在读」', () => {
    const { cfg } = make();
    script['GET /v1/config'] = pending().answer;
    void cfg.loadConfig();
    expect(cfg.isLoading()).toBe(true);
  });
  it('loadConfig 没读回来时跳转等着', async () => {
    const { cfg, log } = make();
    script['GET /v1/config'] = pending().answer;
    void cfg.loadConfig();
    cfg.gotoConfigGroup('backend');
    await settle();
    expect(log.join(',')).toBe('');
  });
  it('loadConfig 读回来以后先摆提示框、再滚', async () => {
    const { cfg, log } = make();
    const p1 = pending();
    script['GET /v1/config'] = p1.answer;
    const done = cfg.loadConfig();
    cfg.gotoConfigGroup('backend');
    p1.resolve(cfgRes);
    await done;
    await settle();
    expect(log.join(',')).toBe('摆提示,滚');
  });
  it('loadConfig 读完清掉「正在读」', async () => {
    const { cfg } = make();
    script['GET /v1/config'] = cfgRes;
    await cfg.loadConfig();
    expect(cfg.isLoading()).toBe(false);
  });
  it('loadConfig 读取失败也放行等着的跳转', async () => {
    const { cfg, log } = make();
    const p2 = pending();
    script['GET /v1/config'] = p2.answer;
    const done = cfg.loadConfig();
    cfg.gotoConfigGroup('backend');
    p2.reject(500, { message: 'boom' });
    await done;
    await settle();
    expect(log.join(',')).toBe('滚');
  });
  it('loadConfig 读取失败也清掉「正在读」', async () => {
    const { cfg } = make();
    script['GET /v1/config'] = () => json({ message: 'boom' }, 500);
    await cfg.loadConfig();
    expect(cfg.isLoading()).toBe(false);
  });
  it('loadConfig 读取失败照旧报错', async () => {
    const { cfg } = make();
    script['GET /v1/config'] = () => json({ message: 'boom' }, 500);
    await cfg.loadConfig();
    expect(cfg.msgText).toBe('读取失败: boom');
  });
  it('loadConfig 前一次读完、后一次还在读：记着的是后一次，跳转接着等', async () => {
    const { cfg, log, sawStates } = make();
    const p3 = pending();
    const p4 = pending();
    script['GET /v1/config'] = p3.answer;
    const d3 = cfg.loadConfig();
    cfg.gotoConfigGroup('backend');
    script['GET /v1/config'] = p4.answer;
    const d4 = cfg.loadConfig();
    p3.resolve(cfgRes);
    await d3;
    await settle();
    sawStates();
    expect((cfg.isLoading() ? '在读' : '没在读') + '|' + log.join(',')).toBe('在读|摆提示');
    p4.resolve(cfgRes);
    await d4;
  });
  it('loadConfig 最后一次读完才滚', async () => {
    const { cfg, log, sawStates } = make();
    const p3 = pending();
    const p4 = pending();
    script['GET /v1/config'] = p3.answer;
    const d3 = cfg.loadConfig();
    cfg.gotoConfigGroup('backend');
    script['GET /v1/config'] = p4.answer;
    const d4 = cfg.loadConfig();
    p3.resolve(cfgRes);
    await d3;
    await settle();
    sawStates();
    p4.resolve(cfgRes);
    await d4;
    await settle();
    expect(log.join(',')).toBe('摆提示,摆提示,滚');
  });
  it('loadConfig 都读完以后「正在读」清掉', async () => {
    const { cfg } = make();
    const p3 = pending();
    const p4 = pending();
    script['GET /v1/config'] = p3.answer;
    const d3 = cfg.loadConfig();
    script['GET /v1/config'] = p4.answer;
    const d4 = cfg.loadConfig();
    p3.resolve(cfgRes);
    p4.resolve(cfgRes);
    await Promise.all([d3, d4]);
    expect(cfg.isLoading()).toBe(false);
  });
  it('进设置页时先量偏移、再按当前位置亮按钮', async () => {
    const { cfg } = open();
    const seen: string[] = [];
    cfg.registerLayout({ syncOffsets: () => seen.push('量偏移'), spy: () => seen.push('亮按钮'), scrollTo: () => {} });
    script['GET /v1/config'] = () => { seen.push('读设置'); return cfgRes; };
    await cfg.loadConfig();
    expect(seen.join(',')).toBe('量偏移,亮按钮,读设置');
  });
});

// =====================================================================================================================
// 分段 8：只保存——先写 services 再写 project（跑自检）；成功后紧接着的重新读取留着「已保存」；房间那一块并进请求体
// =====================================================================================================================
describe('只保存（这里的服务器不认多站点：保存前不读站点清单）', () => {
  const cfgRes = { project: {}, services: [], database: {}, listen: {}, rooms: { enabled: true, key_words: ['-RM'] } };
  const make = () => {
    const ctx = open();
    ctx.cfg.registerForm(() => formOf());
    ctx.fleet.agentInfo = { schema: 1, caps: [] };
    script['GET /v1/config'] = cfgRes;
    return ctx;
  };
  // 设置页那一套房间规则面板：开关和关键字按用例给
  const roomsPanel = (rooms: ReturnType<typeof useRoomsStore>, on: boolean, kw: string) => {
    rooms.takeConfigRooms(cfgRes.rooms);
    rooms.registerPanel('cfg', () => ({ on, kw, noun: '', depth: '', extract: '', rule: '' }));
  };

  it('saveConfigOnly 先写端口与库配置再写工程参数并跑自检', async () => {
    const { cfg } = make();
    await cfg.saveConfigOnly();
    await settle();
    expect(calls.slice(0, 2).join(' -> ')).toBe('PUT /v1/config/services -> PUT /v1/config/project');
  });
  it('只保存成功、重新读取完以后，「已保存」的提示还在', async () => {
    const { cfg } = make();
    await cfg.saveConfigOnly();
    await settle();
    expect([cfg.msgCls + '|' + cfg.msgText, calls.includes('GET /v1/config')].join(' / ')).toBe('form-msg field-msg ok|设置已保存并同步到底层配置 / true');
  });
  it('只保存后的那次重新读取读完了（「正在读」已清掉）', async () => {
    const { cfg } = make();
    await cfg.saveConfigOnly();
    await settle();
    expect(cfg.isLoading()).toBe(false);
  });
  it('saveConfigOnly 房间开关并进 services 请求体', async () => {
    const { cfg, rooms } = make();
    roomsPanel(rooms, false, '-RM');
    let svcBody: Data | null = null;
    script['PUT /v1/config/services'] = (o: RequestInit) => { svcBody = JSON.parse(String(o.body)); return {}; };
    await cfg.saveConfigOnly();
    await settle();
    expect(svcBody && (svcBody as Data).room_enabled).toBe(false);
  });
  it('saveConfigOnly 改了房间设置：说清什么时候生效', async () => {
    const { cfg, rooms } = make();
    roomsPanel(rooms, false, '-RM');
    await cfg.saveConfigOnly();
    await settle();
    expect(cfg.msgText).toBe('设置已保存并同步到底层配置；房间设置在后端下次启动时生效');
  });
  it('saveConfigOnly 房间填错：报错、不写', async () => {
    const { cfg, rooms } = make();
    roomsPanel(rooms, true, '');
    await cfg.saveConfigOnly();
    expect(cfg.msgText + '|' + calls.filter((c) => c.startsWith('PUT ')).join()).toBe('房间名称关键字至少要填一个（如 -RM）|');
  });
  it('平时读取成功照旧清掉提示', async () => {
    const { cfg } = make();
    await cfg.saveConfigOnly();
    await settle();
    await cfg.loadConfig();
    expect(cfg.msgText).toBe('');
  });
  it('roomsUpdate 携带自定义房间规则 changed=true', () => {
    const customUpd = roomsUpdate({ enabled: true, key_words: ['-RM'] }, true, ['-R-'], { room_noun: 'sbfr', panel_depth: '1', extract_rule: '-R-(.+)$', name_rule: '^[A-Z0-9]+·\\d+$' });
    expect(customUpd.changed).toBe(true);
  });
});

// =====================================================================================================================
// 分段 18：保存前对照别的站点；被别的站点挡住时说清这次做到了哪一步
// =====================================================================================================================
describe('设置页（Spec 042）：保存前对照别的站点的端口', () => {
  const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100 } };
  const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 } };
  const mine = B.ports;
  const moved = (o: Partial<typeof mine>) => ({ ...mine, ...o });
  const clashSay = (hits: string) => `端口和别的站点冲突：${hits}。换别的端口再保存`;
  const PORT_SAID = '端口和别的站点冲突：后端端口 8022 已经是站点「PLANT-A」的后端端口。换别的端口再保存';
  const CODE_SAID = '工程代号 1001 已经被站点「PLANT-A」用了。一台机器上各站点的工程代号不能重复';
  const STOPPED_SAID = '；服务这次已经先停了：改好后再点「保存并重新部署」，或者先点「一键启动」把服务起回来';

  function make() {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: ['sites.v1'] };
    ctx.fleet.curSite = 'PLANT-B';
    return ctx;
  }
  // 保存前的对照：只有不止一个站点时才现读清单；以现读到的为准，不用手头那份；读不到就不拦
  const ask = async (ctx: ReturnType<typeof make>, rows: Data[] | null, fresh: Answer, svcs?: Data) => {
    calls.length = 0;
    ctx.fleet.siteRows = rows as never;
    script['GET /v1/sites'] = fresh;
    const said = await ctx.cfg.sitePortsClashNow(svcs || moved({ backend: 8022 }));
    return calls.join(',') + ' → ' + said;
  };
  const list = (rows: Data[]) => ({ schema: 1, sites: rows });

  it('保存前对照 面板服务不认多站点：什么都不发', async () => {
    const ctx = make();
    ctx.fleet.agentInfo = { schema: 1, caps: [] };
    expect(await ask(ctx, [A, B], list([A, B]))).toBe(' → ');
  });
  it('保存前对照 没有清单、或者只有一个站点：什么都不发', async () => {
    const ctx = make();
    expect([await ask(ctx, null, list([A, B])), await ask(ctx, [A], list([A, B]))].join(' / ')).toBe(' →  /  → ');
  });
  it('保存前对照 不止一个站点：现读一次清单，撞了就说', async () => {
    expect(await ask(make(), [A, B], list([A, B]))).toBe('GET /v1/sites → ' + PORT_SAID);
  });
  it('保存前对照 手头那份说撞、现读的说不撞（那个站点刚换了端口）：不拦', async () => {
    expect(await ask(make(), [A, B], list([{ ...A, ports: { database: 8209, backend: 8222, rs_server: 9298, frontend: 3300 } }, B]))).toBe('GET /v1/sites → ');
  });
  it('保存前对照 手头那份说不撞、现读的说撞（刚多了一个站点）：拦', async () => {
    const fresh = list([A, B, { name: '新站', is_default: false, state: 'configured', dir: '新站', ports: { database: 8209, backend: 8222, rs_server: 9298, frontend: 3300 } }]);
    expect(await ask(make(), [A, B], fresh, moved({ frontend: 3300 }))).toBe('GET /v1/sites → ' + clashSay('前端端口 3300 已经是站点「新站」的前端端口'));
  });
  it('保存前对照 清单没读到、答复不认识：不拦，留给面板服务在写入时对照', async () => {
    const ctx = make();
    const got = [
      await ask(ctx, [A, B], () => { throw new TypeError('offline'); }),
      await ask(ctx, [A, B], { schema: 2, sites: [A, B] }),
      await ask(ctx, [A, B], { schema: 1 })
    ];
    expect(got.join(' / ')).toBe('GET /v1/sites →  / GET /v1/sites →  / GET /v1/sites → ');
  });

  // 两个保存按钮。表单里是 PLANT-B 的设置，每次按需要改一两个端口
  const SITES = 'GET /v1/sites';
  const SAVE2 = 'PUT /v1/config/services, PUT /v1/config/project';
  const REDEPLOY = 'GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services, PUT /v1/config/project, 等任务 #7, POST /v1/jobs, 切到 overview';
  const running = { 'GET /v1/status': { services: [{ name: 'backend', pid: 4321, state: 'ok' }] }, 'POST /v1/jobs': { job_id: 7 }, 'PUT /v1/config/project': { job_id: 7 } };
  const idle = { ...running, 'GET /v1/status': { services: [{ name: 'backend', pid: 0, state: 'stopped' }] } };
  const fresh = (rows: Data[]) => ({ 'GET /v1/sites': list(rows) });
  const portKeys: Record<string, keyof ConfigForm> = { database: 'port_db', backend: 'port_be', rs_server: 'port_rs', frontend: 'port_fe' };
  /** 跑一次保存，返回发出的请求（保存成功后那次重新读设置和「马上刷新」不列，重新读了几次另记在 reloads） */
  async function run(ctx: ReturnType<typeof make>, which: 'saveConfigOnly' | 'saveAndRedeploy', rows: Data[], ports: Partial<typeof mine> | null, s: Record<string, Answer>) {
    calls.length = 0;
    ctx.fleet.siteRows = rows as never;
    const p = moved(ports || {});
    const o: Partial<ConfigForm> = {};
    for (const [k, f] of Object.entries(portKeys)) o[f] = String(p[k as keyof typeof mine]);
    ctx.cfg.registerForm(() => formOf(o));
    ctx.cfg.msgCls = '';
    ctx.cfg.msgText = '';
    script = { 'GET /v1/config': {}, ...s };
    await ctx.cfg[which]();
    await settle();
    const reloads = calls.filter((c) => c === 'GET /v1/config').length;
    return { said: calls.filter((c) => c !== 'GET /v1/config').join(', '), reloads };
  }
  const msg = (ctx: ReturnType<typeof make>) => ctx.cfg.msgCls + '|' + ctx.cfg.msgText;

  it('只保存 只有一个站点：不读站点清单，请求和以前一样', async () => {
    expect((await run(make(), 'saveConfigOnly', [A], null, {})).said).toBe(SAVE2);
  });
  it('只保存 不止一个站点、没撞：先读清单再照常保存', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveConfigOnly', [A, B], null, fresh([A, B]));
    expect([r.said, msg(ctx), r.reloads].join(' / ')).toBe(SITES + ', ' + SAVE2 + ' / form-msg field-msg ok|设置已保存并同步到底层配置 / 1');
  });
  it('只保存 新端口撞了别的站点：说出来，什么都不写', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveConfigOnly', [A, B], { backend: 8022 }, fresh([A, B]));
    expect([r.said, msg(ctx), ctx.cfg.saving, ctx.cfg.saving].join(' / ')).toBe(SITES + ' / form-msg field-msg err|' + PORT_SAID + ' / false / false');
  });
  it('只保存 页面没查出来、面板服务在写端口时拒绝：原话后面说设置没有改动', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveConfigOnly', [A, B], { backend: 8022 }, { ...fresh([B]), 'PUT /v1/config/services': refused('site_port_conflict', PORT_SAID) });
    expect([r.said, msg(ctx)].join(' / ')).toBe(SITES + ', PUT /v1/config/services / form-msg field-msg err|保存失败: ' + PORT_SAID + '。设置没有改动。');
  });
  it('只保存 工程代号和别的站点重了：原话后面说清端口那一步已经存了', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveConfigOnly', [A, B], null, { ...fresh([A, B]), 'PUT /v1/config/project': refused('site_code_taken', CODE_SAID) });
    expect([r.said, msg(ctx), r.reloads].join(' / ')).toBe(SITES + ', ' + SAVE2 + ' / form-msg field-msg err|保存失败: ' + CODE_SAID + '。服务端口与数据库设置已经保存，工程参数没有改。 / 0');
  });
  it('只保存 别的失败（服务还在运行）：话和以前一样', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveConfigOnly', [A], null, { 'PUT /v1/config/services': refused('services_running', '有服务在运行：先全部停止，才能修改服务端口') });
    expect([r.said, msg(ctx)].join(' / ')).toBe('PUT /v1/config/services / form-msg field-msg err|保存失败: 有服务在运行：先全部停止，才能修改服务端口');
  });

  it('保存并重新部署 只有一个站点：不读站点清单，步骤和以前一样', async () => {
    expect((await run(make(), 'saveAndRedeploy', [A], null, running)).said).toBe(REDEPLOY);
  });
  it('保存并重新部署 不止一个站点、没撞：先读清单再照常做', async () => {
    expect((await run(make(), 'saveAndRedeploy', [A, B], null, { ...fresh([A, B]), ...running })).said).toBe(SITES + ', ' + REDEPLOY);
  });
  it('保存并重新部署 新端口撞了别的站点：说出来，服务不停、什么都不写', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A, B], { frontend: 8009 }, { ...fresh([A, B]), ...running });
    expect([r.said, msg(ctx), ctx.cfg.saving, ctx.cfg.saving].join(' / ')).toBe(SITES + ' / form-msg field-msg err|' + clashSay('前端端口 8009 已经是站点「PLANT-A」的数据库端口') + ' / false / false');
  });
  it('保存并重新部署 停了服务以后写端口被拒绝：说设置没有改动、服务已经停了、怎么起回来', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A, B], { backend: 8022 }, { ...fresh([B]), ...running, 'PUT /v1/config/services': refused('site_port_conflict', PORT_SAID) });
    expect([r.said, msg(ctx)].join(' / ')).toBe(SITES + ', GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services / form-msg field-msg err|重新部署失败: ' + PORT_SAID + '。设置没有改动' + STOPPED_SAID + '。');
  });
  it('保存并重新部署 服务本来就停着：不说「这次已经先停了」', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A, B], { backend: 8022 }, { ...fresh([B]), ...idle, 'PUT /v1/config/services': refused('site_port_conflict', PORT_SAID) });
    expect([r.said, msg(ctx)].join(' / ')).toBe(SITES + ', GET /v1/status, PUT /v1/config/services / form-msg field-msg err|重新部署失败: ' + PORT_SAID + '。设置没有改动。');
  });
  it('保存并重新部署 工程代号重了：说清端口那一步已经存了、服务已经停了', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A, B], null, { ...fresh([A, B]), ...running, 'PUT /v1/config/project': refused('site_code_taken', CODE_SAID) });
    expect([r.said, msg(ctx)].join(' / ')).toBe(SITES + ', GET /v1/status, POST /v1/jobs, 等任务 #7, ' + SAVE2 + ' / form-msg field-msg err|重新部署失败: ' + CODE_SAID + '。服务端口与数据库设置已经保存，工程参数没有改' + STOPPED_SAID + '。');
  });
  it('保存并重新部署 别的失败：话和以前一样', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A], null, { ...running, 'PUT /v1/config/services': refused('bad_request', '数据库 IP 不能为空') });
    expect([r.said, msg(ctx)].join(' / ')).toBe('GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services / form-msg field-msg err|重新部署失败: 数据库 IP 不能为空');
  });
  it('保存并重新部署 核对的时候换了站点：不往下做，也不写提示', async () => {
    const ctx = make();
    const r = await run(ctx, 'saveAndRedeploy', [A, B], null, { ...running, 'GET /v1/sites': () => { ctx.fleet.switchSite('PLANT-A'); return list([A, B]); } });
    expect([r.said, msg(ctx), ctx.cfg.saving].join(' / ')).toBe(SITES + ' / | / false');
  });
});

describe('rs-server 布置平台接口与 MySQL 配置读写与校验', () => {
  it('loadConfig 回填 rs_server 非密字段，清空密钥并更新占位提示', async () => {
    const { cfg } = open();
    script['GET /v1/config'] = {
      project: { e3d_root: 'D:/AVEVA', name: 'PLANT-B', code: '2002', e3d_version: 'e3d31', mdb: 'ALL' },
      services: [{ name: 'database', port: 8109 }, { name: 'backend', port: 8122 }, { name: 'rs_server', port: 9198 }, { name: 'frontend', port: 3200 }],
      database: { host: '127.0.0.1', user: 'root', password_set: true },
      rs_server: {
        plat_url: 'http://10.0.0.10:8080',
        plat_ukey_set: true,
        puhua_database_ip: '10.0.0.10',
        puhua_database_port: '3306',
        puhua_database_user: 'phuser',
        puhua_database_password_set: true,
        mysql_ip: '10.0.0.11',
        mysql_port: '3307',
        mysql_user: 'myuser',
        mysql_password_set: false
      },
      listen: { loopback_only: false }
    };
    await cfg.loadConfig();
    expect(cfg.fill.rs_plat_url).toBe('http://10.0.0.10:8080');
    expect(cfg.fill.rs_plat_ukey).toBe('');
    expect(cfg.fill.rs_puhua_ip).toBe('10.0.0.10');
    expect(cfg.fill.rs_puhua_port).toBe('3306');
    expect(cfg.fill.rs_puhua_user).toBe('phuser');
    expect(cfg.fill.rs_puhua_pass).toBe('');
    expect(cfg.fill.rs_mysql_ip).toBe('10.0.0.11');
    expect(cfg.fill.rs_mysql_port).toBe('3307');
    expect(cfg.fill.rs_mysql_user).toBe('myuser');
    expect(cfg.fill.rs_mysql_pass).toBe('');
    expect(cfg.platUkeyPlaceholder).toBe('已设置（留空保留原令牌）');
    expect(cfg.puhuaPassPlaceholder).toBe('已设置（留空保留原密码）');
    expect(cfg.rsMysqlPassPlaceholder).toBe('输入 MySQL 密码');
  });

  it('loadConfig 兼容旧后端把端口写在地址里：拆成两栏回填', async () => {
    const { cfg } = open();
    script['GET /v1/config'] = { rs_server: { puhua_database_ip: '10.0.0.10:3306' } };
    await cfg.loadConfig();
    expect(cfg.fill.rs_puhua_ip).toBe('10.0.0.10');
    expect(cfg.fill.rs_puhua_port).toBe('3306');
  });

  it('saveConfigOnly 提交 rs_server 字段：非密字段照传，留空密钥不带，非空密钥才带', async () => {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: [] };
    script['GET /v1/config'] = {};
    let sent: Data = {};
    script['PUT /v1/config/services'] = (o: RequestInit) => { sent = JSON.parse(String(o.body)); return {}; };

    ctx.cfg.registerForm(() => formOf({
      rs_plat_url: 'http://10.0.0.10:8080',
      rs_puhua_ip: '10.0.0.10',
      rs_puhua_port: '3306',
      rs_puhua_user: 'phuser',
      rs_mysql_ip: '10.0.0.11',
      rs_mysql_port: '3307',
      rs_mysql_user: 'myuser'
    }));
    await ctx.cfg.saveConfigOnly();
    await settle();
    expect(sent.rs_plat_url).toBe('http://10.0.0.10:8080');
    expect(sent.rs_puhua_database_ip).toBe('10.0.0.10');
    expect(sent.rs_puhua_database_port).toBe('3306');
    expect('rs_plat_ukey' in sent).toBe(false);
    expect('rs_puhua_database_password' in sent).toBe(false);
    expect('rs_mysql_password' in sent).toBe(false);

    ctx.cfg.registerForm(() => formOf({
      rs_plat_url: 'http://10.0.0.10:8080',
      rs_plat_ukey: 'new-ukey',
      rs_puhua_pass: 'new-ph-pass',
      rs_mysql_pass: 'new-my-pass'
    }));
    await ctx.cfg.saveConfigOnly();
    await settle();
    expect(sent.rs_plat_ukey).toBe('new-ukey');
    expect(sent.rs_puhua_database_password).toBe('new-ph-pass');
    expect(sent.rs_mysql_password).toBe('new-my-pass');
  });

  it('saveConfigOnly 拦截非法 plat_url / mysql_port / mysql_ip，不发 PUT 请求', async () => {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: [] };
    for (const patch of [
      { rs_plat_url: '10.0.0.10:8080' },
      { rs_puhua_ip: '10.0.0.10:3306' },
      { rs_puhua_port: '70000' },
      { rs_mysql_port: '70000' },
      { rs_mysql_ip: '10.0.0.11:3306' }
    ]) {
      calls.length = 0;
      ctx.cfg.registerForm(() => formOf(patch));
      await ctx.cfg.saveConfigOnly();
      expect(cfgErr(ctx) + '|' + calls.filter((c) => c.startsWith('PUT ')).join()).toMatch(/^[^|]+\|$/);
    }
    function cfgErr(c: ReturnType<typeof open>) {
      return c.cfg.msgCls.includes('err') ? c.cfg.msgText : '';
    }
  });
});

describe('按需热更新（applyConfig -> POST /v1/config/apply）', () => {
  it('applyConfig("rs_server") 仅提交 rs_server 分组字段、在确认窗列出仅重启 rs-server 并等待任务完成', async () => {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    ctx.cfg.registerForm(() => formOf({ port_rs: '19098', rs_plat_url: 'http://10.0.0.10:8080', rs_plat_ukey: 'tok-1' }));
    const confirmSpy = vi.spyOn(ctx.ui, 'askConfirm');
    const bodies: Data[] = [];
    script['GET /v1/config'] = {};
    script['POST /v1/config/apply'] = (o: RequestInit) => {
      const b = JSON.parse(String(o.body));
      bodies.push(b);
      if (b.dry_run) {
        return {
          mode: 'selective_restart',
          plan: {
            changed_fields: [{ key: 'rs_server.port', label: 'rs-server 端口', group: 'rs_server' }],
            restart_services: ['rs_server'],
            unaffected_running: ['database', 'backend', 'frontend'],
            summary: '将仅重启 rs-server'
          }
        };
      }
      return { mode: 'selective_restart', job_id: 42 };
    };

    await ctx.cfg.applyConfig('rs_server');
    await settle();

    expect(bodies).toHaveLength(2);
    expect(bodies[0]).toMatchObject({ rs_server: 19098, rs_plat_url: 'http://10.0.0.10:8080', rs_plat_ukey: 'tok-1', dry_run: true });
    expect('database' in bodies[0] || 'backend' in bodies[0] || 'project' in bodies[0]).toBe(false);
    expect(bodies[1]).toMatchObject({ dry_run: false, confirm: true, force: false });
    expect(confirmSpy).toHaveBeenCalledTimes(1);
    const confirmBody = (confirmSpy.mock.calls[0]?.[0] as { body?: string } | undefined)?.body || '';
    expect(confirmBody).toContain('仅重启受影响服务：rs-server');
    expect(confirmBody).toContain('保持运行不中断：数据库、后端、前端');
    expect(calls).toContain('等任务 #42');
    expect(ctx.cfg.msgCls).toBe('form-msg field-msg ok');
    expect(ctx.cfg.msgText).toBe('设置已应用，仅重启：rs-server');
  });

  it('applyConfig("all") 处理 no_change、hot 以及后端忙(exit_code=6)后用户确认 force 重试', async () => {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    ctx.cfg.registerForm(() => formOf());
    const rooms = useRoomsStore();
    rooms.takeConfigRooms({ enabled: true, key_words: ['-RM'] });
    rooms.registerPanel('cfg', () => ({ on: true, kw: '-RM', noun: '', depth: '', extract: '', rule: '' }));
    script['GET /v1/config'] = {};

    const confirmSpy = vi.spyOn(ctx.ui, 'askConfirm');
    script['POST /v1/config/apply'] = () => ({ mode: 'no_change', message: '设置没有变化，无需保存或重启' });
    await ctx.cfg.applyConfig('all');
    expect(confirmSpy).not.toHaveBeenCalled();
    expect(ctx.cfg.msgText).toBe('设置没有变化，无需保存或重启');

    script['POST /v1/config/apply'] = (o: RequestInit) => {
      const b = JSON.parse(String(o.body));
      if (b.dry_run) {
        return {
          mode: 'hot',
          plan: { changed_fields: [{ key: 'rooms.key_words', label: '房间名称关键字', group: 'backend' }], restart_services: [], unaffected_running: ['database', 'backend'] }
        };
      }
      return { mode: 'hot', rooms_applied_live: true, message: '房间规则已热更新到后端' };
    };
    await ctx.cfg.applyConfig('all');
    await settle();
    expect(ctx.cfg.msgText).toBe('房间规则已热更新到后端');

    const sentForce: boolean[] = [];
    script['POST /v1/config/apply'] = (o: RequestInit) => {
      const b = JSON.parse(String(o.body));
      if (b.dry_run) {
        return {
          mode: 'selective_restart',
          plan: { changed_fields: [{ key: 'backend.port', label: '后端端口', group: 'backend' }], restart_services: ['backend', 'rs_server'], unaffected_running: ['database'] }
        };
      }
      sentForce.push(!!b.force);
      return { mode: 'selective_restart', job_id: b.force ? 79 : 78 };
    };
    const origFetch = globalThis.fetch;
    vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
      if (String(url).endsWith('/v1/jobs/78')) {
        return json({ job: { id: 78, state: 'done', exit_code: 6, message: '后端正在忙', busy_reasons: ['库 7997 正在解析'] } });
      }
      return (origFetch as typeof fetch)(url, o);
    });
    await ctx.cfg.applyConfig('all');
    await settle();
    expect(sentForce).toEqual([false, true]);
    expect(ctx.cfg.msgText).toBe('设置已应用，仅重启：后端、rs-server');
  });

  it('applyConfig 遇到 exit_code=6 但 busy_reasons 为空时仍提示原因并支持强制重试，且弹窗期间切站不会误写入新站', async () => {
    const ctx = open();
    ctx.fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    ctx.cfg.registerForm(() => formOf({ port_be: '8122' }));
    script['GET /v1/config'] = {};

    const confirmBodies: string[] = [];
    vi.spyOn(ctx.ui, 'askConfirm').mockImplementation(async (o) => {
      confirmBodies.push(typeof o === 'string' ? o : String(o?.body || ''));
      return true;
    });
    const sentForce: boolean[] = [];
    script['POST /v1/config/apply'] = (o: RequestInit) => {
      const b = JSON.parse(String(o.body));
      if (b.dry_run) {
        return {
          mode: 'selective_restart',
          plan: { changed_fields: [{ key: 'backend.port', label: '后端端口', group: 'backend' }], restart_services: ['backend'], unaffected_running: [] }
        };
      }
      sentForce.push(!!b.force);
      return { mode: 'selective_restart', job_id: b.force ? 89 : 88 };
    };
    const origFetch = globalThis.fetch;
    vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
      if (String(url).endsWith('/v1/jobs/88')) {
        return json({ job: { id: 88, state: 'done', exit_code: 6, message: '后端接口没应答，判断不了是否在写东西', busy_reasons: [] } });
      }
      return (origFetch as typeof fetch)(url, o);
    });
    await ctx.cfg.applyConfig('backend');
    await settle();
    expect(sentForce).toEqual([false, true]);
    expect(confirmBodies[1]).toContain('后端接口没应答，判断不了是否在写东西');

    calls.length = 0;
    vi.spyOn(ctx.ui, 'askConfirm').mockImplementationOnce(async () => {
      ctx.fleet.switchSite('PLANT-B');
      return true;
    });
    await ctx.cfg.applyConfig('backend');
    await settle();
    const writes = calls.filter((c) => c === 'POST /v1/config/apply');
    expect(writes).toHaveLength(1);
  });
});

describe('独立切换站点历史归档', () => {
  it('预览和确认只带归档开关，不改其它表单；支持在确认时取消', async () => {
    const { cfg, fleet, ui } = open();
    fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    cfg.registerForm(() => formOf({ name: '临时编辑', port_be: '9100' }));
    script['GET /v1/config'] = { history_archive_enabled: false };
    await cfg.loadConfig();
    const send: Data[] = [];
    script['POST /v1/config/apply'] = (o: RequestInit) => {
      const body = JSON.parse(String(o.body));
      send.push(body);
      if (!body.dry_run) script['GET /v1/config'] = { history_archive_enabled: body.history_archive_enabled };
      return { mode: 'saved_stopped', plan: { changed_fields: [{ key: 'history_archive_enabled', label: '启用历史归档' }] } };
    };
    vi.mocked(ui.askConfirm).mockResolvedValueOnce(false);
    await cfg.applyConfig('history');
    expect(send).toEqual([{ history_archive_enabled: true, dry_run: true }]);
    await cfg.applyConfig('history');
    expect(send[2]).toEqual({ history_archive_enabled: true, dry_run: false, confirm: true, force: false, note: 'web-hot-apply-history' });
    expect(cfg.historyEnabled).toBe(true);
    await cfg.applyConfig('history');
    expect(send[3]).toEqual({ history_archive_enabled: false, dry_run: true });
  });
  it('旧代理未提供开关时不发送写入', async () => {
    const { cfg } = open();
    await cfg.loadConfig();
    await cfg.applyConfig('history');
    expect(calls).not.toContain('POST /v1/config/apply');
  });
});
