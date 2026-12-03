// fleetStore 的用例。大部分移植自旧单测 tests/web-unit.js 分段 17（站点这一层），用例名沿用旧断言的名字。
// 旧单测把函数一个个取出来、用假的顶层变量和空壳函数围着测；这里测的是真的 store，假的只有 fetch 和浏览器存储。
// 所以有几条的观察方式换了（比如「调了几次换服务器」改成看纪元和当前站点），期望的行为不变。台账见 test-ledger.md。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { utf8ToBase64Url } from '../../src/domain/servers.js';
import { useFleetStore, type SiteRow } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';

const OTHER = 'http://10.0.0.9:8600';
const KEY = 'aios_dash_cur_sites';
const A: SiteRow = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 3100, rs_server: 3200, frontend: 3101 }, version: '1.4.0', services: { enabled: 4, ok: 4 } };
const B: SiteRow = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8019, backend: 3110, rs_server: 3210, frontend: 3111 }, version: '1.4.0', services: { enabled: 4, ok: 2 } };
const GONE: SiteRow = { name: '旧站', is_default: false, state: 'missing', dir: '旧站', ports: null, version: '', services: null };

type Call = { url: string; o: RequestInit & { headers: Record<string, string> } };
let calls: Call[];
let answer: (url: string) => unknown;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  calls = [];
  answer = () => json({ schema: 1, sites: [] });
  vi.stubGlobal('fetch', async (url: string, o: Call['o']) => { calls.push({ url, o }); return answer(url); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

function open() {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const toasts = () => ui.toasts.map((t) => t.kind + '|' + t.text).join();
  return { ui, fleet, toasts };
}

describe('每台服务器记住上次看的站点', () => {
  it('当前站点的记忆 什么都没存：默认站点', () => {
    const { fleet } = open();
    expect(fleet.rememberedSite('') + '|' + fleet.rememberedSite(OTHER)).toBe('|');
  });
  it('当前站点的记忆 每台服务器各记各的', () => {
    const { fleet } = open();
    fleet.rememberSite('', 'PLANT-B');
    fleet.rememberSite(OTHER, '二期 A');
    expect(fleet.rememberedSite('') + '|' + fleet.rememberedSite(OTHER)).toBe('PLANT-B|二期 A');
  });
  it('当前站点的记忆 存的是一份 JSON，本页所在的服务器记在 local 下', () => {
    const { fleet } = open();
    fleet.rememberSite('', 'PLANT-B');
    fleet.rememberSite(OTHER, '二期 A');
    expect(localStorage.getItem(KEY)).toBe(JSON.stringify({ local: 'PLANT-B', [OTHER]: '二期 A' }));
  });
  it('当前站点的记忆 回到默认站点就是不记', () => {
    const { fleet } = open();
    fleet.rememberSite('', 'PLANT-B');
    fleet.rememberSite(OTHER, '二期 A');
    fleet.rememberSite('', '');
    expect(localStorage.getItem(KEY)).toBe(JSON.stringify({ [OTHER]: '二期 A' }));
  });
  it('当前站点的记忆 不像站点名的不记，原来记着的也清掉', () => {
    const { fleet } = open();
    fleet.rememberSite(OTHER, '二期 A');
    fleet.rememberSite(OTHER, '..');
    expect(localStorage.getItem(KEY)).toBe('{}');
  });
  for (const [raw, what] of [['不是 JSON', '不是 JSON'], ['[1,2]', '是个数组'], ['{"local":"a/b"}', '名字带斜杠'], ['{"local":5}', '名字不是字符串'], ['null', '是 null']]) {
    it('当前站点的记忆 存的东西坏了（' + what + '）：当默认站点', () => {
      localStorage.setItem(KEY, raw);
      const { fleet } = open();
      expect(fleet.rememberedSite('') + '|' + fleet.curSite).toBe('|');
    });
  }
  it('当前站点的记忆 不拿对象自带的属性当记忆', () => {
    localStorage.setItem(KEY, '{"local":"PLANT-B"}');
    const { fleet } = open();
    expect(fleet.rememberedSite('constructor') + '|' + fleet.rememberedSite('__proto__')).toBe('|');
  });
  it('打开页面：接着看这台服务器上次看的站点', () => {
    localStorage.setItem('aios_dash_active_server', OTHER);
    localStorage.setItem(KEY, JSON.stringify({ local: 'PLANT-A', [OTHER]: 'PLANT-B' }));
    const { fleet } = open();
    expect(fleet.activeBase + '|' + fleet.curSite).toBe(OTHER + '|PLANT-B');
  });
});

describe('站点打不开了、切换站点', () => {
  it('站点打不开 提示是原因加一句「已回到默认站点」，然后换到默认站点', () => {
    const { fleet, toasts } = open();
    fleet.switchTarget('', undefined, 'PLANT-B');
    fleet.leaveLostSite('这台机器上没有叫「PLANT-B」的站点');
    expect(toasts() + ' / ' + fleet.activeBase + '|' + fleet.curSite + '|' + fleet.rememberedSite('')).toBe('warn|这台机器上没有叫「PLANT-B」的站点。已回到默认站点 / ||');
  });
  it('站点打不开 本来就在默认站点：不提示也不换', () => {
    const { fleet, ui } = open();
    fleet.leaveLostSite('x');
    expect(ui.toasts.length + fleet.epoch).toBe(0);
  });
  it('切换站点 已经是它：什么都不做', () => {
    const { fleet } = open();
    fleet.switchTarget('', undefined, 'PLANT-B');
    const before = fleet.epoch;
    fleet.switchSite('PLANT-B');
    expect(fleet.epoch - before).toBe(0);
  });
  it('切换站点 走换服务器那条路，服务器不变；不像站点名的当默认站点', () => {
    const { fleet } = open();
    fleet.switchTarget(OTHER, undefined, 'PLANT-B');
    const seen: string[] = [];
    fleet.onTargetSwitch({ afterSwitch: () => seen.push(fleet.activeBase + '|' + fleet.curSite) });
    fleet.switchSite('PLANT-C');
    fleet.switchSite('..');
    expect(seen.join(' ')).toBe(OTHER + '|PLANT-C ' + OTHER + '|');
  });
  it('切换站点 看着默认站点时给了个不像站点名的：不动', () => {
    const { fleet } = open();
    fleet.switchSite('..');
    expect(fleet.epoch).toBe(0);
  });
});

describe('换服务器、换站点走的是同一个 switchTarget', () => {
  function tracked() {
    const ctx = open();
    const log: string[] = [];
    ctx.fleet.onTargetSwitch({
      beforeSwitch: () => log.push('before@' + ctx.fleet.curSite),
      resetForTarget: () => log.push('reset@' + ctx.fleet.curSite),
      afterSwitch: () => log.push('after@' + ctx.fleet.curSite)
    });
    return { ...ctx, log };
  }

  it('换站点 同一台服务器：清单留着，当前站点换过去并记下来，在路上的请求作废', () => {
    const { fleet } = tracked();
    fleet.siteRows = [A, B];
    fleet.switchTarget('', undefined, 'PLANT-B');
    expect([fleet.siteRows!.length, fleet.curSite, fleet.rememberedSite(''), fleet.epoch, fleet.activeBase].join('|')).toBe('2|PLANT-B|PLANT-B|1|');
  });
  it('换站点 旧站点的历史曲线先存好再换，新站点的在换了以后读', () => {
    // 各 store 在三个钩子里做这些事：切换前的钩子还看得到旧站点，清理和重新取数的钩子看到的已经是新站点
    const { fleet, log } = tracked();
    fleet.switchTarget('', undefined, 'PLANT-B');
    expect(log.join(' ')).toBe('before@ reset@PLANT-B after@PLANT-B');
  });
  it('换站点 页面上原来那个站点的东西都清掉', () => {
    // fleetStore 自己的那一份：代理信息。状态、任务等由各自的 store 清，见 statusStore.test.ts
    const { fleet } = tracked();
    fleet.agentInfo = { schema: 1, caps: ['sites.v1'] };
    fleet.switchTarget('', undefined, 'PLANT-B');
    expect(fleet.agentInfo).toBe(null);
  });
  it('换服务器 站点清单清掉，看那台上次看的站点（没记过就是默认站点）', () => {
    const { fleet } = tracked();
    fleet.siteRows = [A, B];
    fleet.switchTarget('', undefined, 'PLANT-B');
    fleet.switchTarget(OTHER);
    expect([fleet.siteRows, fleet.curSite, fleet.activeBase, localStorage.getItem('aios_dash_active_server')].join('|')).toBe('||' + OTHER + '|' + OTHER);
  });
  it('换服务器 先存的是原来那个站点的历史曲线', () => {
    const { fleet, log } = tracked();
    fleet.switchTarget('', undefined, 'PLANT-B');
    log.length = 0;
    fleet.switchTarget(OTHER);
    expect(log[0]).toBe('before@PLANT-B');
  });
  it('换回来 接着看上次那个站点', () => {
    const { fleet } = tracked();
    fleet.switchTarget('', undefined, 'PLANT-B');
    fleet.switchTarget(OTHER);
    fleet.switchTarget('');
    expect(fleet.curSite).toBe('PLANT-B');
  });
  it('换站点 指明回默认站点（地址写成本页自己的也一样）：不再记着', () => {
    const { fleet } = tracked();
    fleet.switchTarget('', undefined, 'PLANT-B');
    fleet.switchTarget('http://10.0.0.5:8600/', undefined, '');
    expect([fleet.curSite, fleet.rememberedSite(''), fleet.activeBase].join('|')).toBe('||');
  });
  it('换站点 给的站点不像站点名：当默认站点', () => {
    const { fleet } = tracked();
    fleet.switchTarget(OTHER, 'tok', '不/行');
    expect(fleet.curSite + '|' + fleet.rememberedSite(OTHER) + '|' + fleet.getTokenForBase(OTHER)).toBe('||tok');
  });

  // 升级弹窗开着的时候换服务器：升级只对默认站点，不看那台上次看的站点
  it('换服务器 升级弹窗开着：看那台的默认站点，不看它上次看的那个', () => {
    const { fleet, ui } = tracked();
    fleet.rememberSite(OTHER, 'PLANT-B');
    ui.showModal('svc-upgrade-modal');
    fleet.switchTarget(OTHER);
    expect([fleet.curSite, fleet.rememberedSite(OTHER), fleet.activeBase].join('|')).toBe('||' + OTHER);
  });
  it('换站点 升级弹窗开着但指明了站点：照指明的来', () => {
    const { fleet, ui } = tracked();
    ui.showModal('svc-upgrade-modal');
    fleet.switchTarget(OTHER, undefined, 'PLANT-B');
    expect(fleet.curSite).toBe('PLANT-B');
  });
  it('换服务器 升级弹窗关着：照旧看那台上次看的站点', () => {
    const { fleet, ui } = tracked();
    fleet.rememberSite(OTHER, 'PLANT-B');
    ui.showModal('svc-upgrade-modal');
    ui.hideModal('svc-upgrade-modal');
    fleet.switchTarget(OTHER);
    expect(fleet.curSite).toBe('PLANT-B');
  });
});

describe('读站点清单', () => {
  const withSites = { schema: 1, caps: ['jobs', 'sites.v1'] };

  it('读站点清单 代理信息还没到：不发请求', async () => {
    const { fleet } = open();
    await fleet.loadSites();
    expect(calls.length).toBe(0);
  });
  it('读站点清单 老代理（没有 sites.v1）：不发请求，不重画', async () => {
    const { fleet } = open();
    fleet.agentInfo = { schema: 1, caps: ['jobs', 'config'] };
    await fleet.loadSites();
    expect([calls.length, fleet.siteRows].join('|')).toBe('0|');
  });
  it('读站点清单 这个地址上换成了老代理：清单收掉，站点这一层不再显示', async () => {
    const { fleet } = open();
    fleet.agentInfo = { schema: 1, caps: ['jobs', 'config'] };
    fleet.siteRows = [A, B];
    await fleet.loadSites();
    expect([calls.length, fleet.siteRows, fleet.sites.length].join('|')).toBe('0||0');
  });
  it('读站点清单 有 sites.v1：问 /v1/sites，不弹令牌框', async () => {
    const { fleet, ui } = open();
    fleet.agentInfo = withSites;
    answer = () => json({}, 401);
    await fleet.loadSites();
    expect([calls.length, calls[0].url, ui.isModalOpen('token-modal')].join('|')).toBe('1|/v1/sites|false');
  });
  it('读站点清单 读到了：记下来并重画', async () => {
    const { fleet } = open();
    fleet.agentInfo = withSites;
    answer = () => json({ schema: 1, agent_version: '1.4.0', sites: [A, B] });
    await fleet.loadSites();
    expect([fleet.siteRows!.map((r) => r.name).join(','), fleet.sites.length].join('|')).toBe('PLANT-A,PLANT-B|2');
  });
  it('读站点清单 等的时候换了服务器或站点：这份答复不要', async () => {
    const { fleet } = open();
    fleet.agentInfo = withSites;
    fleet.siteRows = [A, B];
    let release!: () => void;
    answer = () => new Promise((r) => { release = () => r(json({ schema: 1, sites: [A] })); });
    const late = fleet.loadSites();
    fleet.epoch++;
    release();
    await late;
    expect(fleet.siteRows!.length).toBe(2);
  });
  it('读站点清单 先发的后到：以后发的那次为准', async () => {
    const { fleet } = open();
    fleet.agentInfo = withSites;
    const gates: ((v: unknown) => void)[] = [];
    answer = () => new Promise((r) => gates.push(r));
    const first = fleet.loadSites(), second = fleet.loadSites();
    gates[1](json({ schema: 1, sites: [A, B, GONE] }));
    await second;
    gates[0](json({ schema: 1, sites: [A] }));
    await first;
    expect(fleet.siteRows!.length).toBe(3);
  });
  it('读站点清单 答复不认识或者没读到：清单保持原样', async () => {
    const { fleet } = open();
    fleet.agentInfo = withSites;
    fleet.siteRows = [A, B, GONE];
    answer = () => json({ schema: 2, sites: [A] });
    await fleet.loadSites();
    answer = () => json({ schema: 1, sites: 'x' });
    await fleet.loadSites();
    answer = () => { throw new Error('网络断了'); };
    await fleet.loadSites();
    expect(fleet.siteRows!.length).toBe(3);
  });
  it('读站点清单 记着的名字大小写不同：照清单里的写法，不算换站点', async () => {
    localStorage.setItem(KEY, '{"local":"plant-b"}');
    const { fleet, ui } = open();
    fleet.agentInfo = withSites;
    answer = () => json({ schema: 1, sites: [A, B] });
    await fleet.loadSites();
    expect([fleet.curSite, fleet.rememberedSite(''), fleet.epoch, ui.toasts.length].join('|')).toBe('PLANT-B|PLANT-B|0|0');
  });
  it('读站点清单 记着的站点不在清单里：说一声，回到默认站点', async () => {
    localStorage.setItem(KEY, '{"local":"PLANT-C"}');
    const { fleet, toasts } = open();
    fleet.agentInfo = withSites;
    answer = () => json({ schema: 1, sites: [A, B] });
    await fleet.loadSites();
    expect(toasts() + ' / ' + fleet.curSite + '|' + fleet.epoch).toBe('warn|站点「PLANT-C」已经不在这台服务器上了。已回到默认站点 / |1');
  });
  it('读站点清单 记着的站点文件夹不在了：说一声，回到默认站点', async () => {
    localStorage.setItem(KEY, '{"local":"旧站"}');
    const { fleet, toasts } = open();
    fleet.agentInfo = withSites;
    answer = () => json({ schema: 1, sites: [A, GONE] });
    await fleet.loadSites();
    expect(toasts() + ' / ' + fleet.curSite + '|' + fleet.epoch).toBe('warn|站点「旧站」的文件夹不在了。已回到默认站点 / |1');
  });
  it('读站点清单 记着的名字现在是默认站点的：不提示，改走不带站点的路径', async () => {
    localStorage.setItem(KEY, '{"local":"plant-a"}');
    const { fleet, ui } = open();
    fleet.agentInfo = withSites;
    answer = () => json({ schema: 1, sites: [A, B] });
    await fleet.loadSites();
    expect(ui.toasts.length + ' / ' + fleet.curSite + '|' + fleet.epoch).toBe('0 / |1');
  });
  it('读代理信息：读到以后接着读站点清单；带着站点去问得到「没有这个站点」就回到默认站点', async () => {
    const { fleet, toasts } = open();
    answer = (url) => (url === '/v1/info' ? json(withSites) : json({ schema: 1, sites: [A, B] }));
    await fleet.loadAgentInfo();
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    const first = [fleet.agentInfo!.caps!.join(), calls.map((c) => c.url).join(), fleet.siteRows!.length].join('|');
    fleet.switchTarget('', undefined, 'PLANT-B');
    answer = () => json({ schema: 1, error: 'site_not_found', message: '这台机器上没有叫「PLANT-B」的站点' }, 404);
    await fleet.loadAgentInfo();
    expect(first + ' / ' + toasts() + ' / ' + fleet.curSite).toBe('jobs,sites.v1|/v1/info,/v1/sites|2 / warn|这台机器上没有叫「PLANT-B」的站点。已回到默认站点 / ');
  });
});

describe('巡检：每台服务器问一遍状态摘要', () => {
  const healthy = { schema: 1, project: { name: 'PLANT-A' }, services: [{ name: 'backend', state: 'ok', pid: 10 }, { name: 'frontend', state: 'ok', pid: 11 }] };

  it('能读到：记下站点名和几个服务正常；本页所在的这台和已保存的都问，各带各的令牌', async () => {
    localStorage.setItem('aios_agent_token', 'tok-here');
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-other', name: '二号机' }]));
    const { fleet } = open();
    answer = () => json(healthy);
    await fleet.probeAll();
    expect([
      calls.map((c) => c.url + ' ' + c.o.headers.Authorization).join(' , '),
      JSON.stringify(fleet.fleetCache[''])
    ].join(' | ')).toBe('/v1/status?summary=1 Bearer tok-here , ' + OTHER + '/v1/status?summary=1 Bearer tok-other , /v1/sites Bearer tok-here , ' + OTHER + '/v1/sites Bearer tok-other , /v1/collab/status Bearer tok-here , ' + OTHER + '/v1/collab/status Bearer tok-other | {"health":"ok","word":"2/2","full":"全部正常 2/2","name":"PLANT-A"}');
  });
  it('读不到：没授权、别的状态码、版本不符、内容异常、连不上，各有各的说法；上次记下的站点名留着', async () => {
    const { fleet } = open();
    const word = async (a: () => unknown) => { answer = a; await fleet.probeAll(); const i = fleet.fleetCache['']; return [i.name, i.health, i.word, i.full].join(':'); };
    answer = () => json(healthy);
    await fleet.probeAll();
    const got = [
      await word(() => json({}, 401)),
      await word(() => json({}, 503)),
      await word(() => json({ schema: 2, services: [] })),
      await word(() => json({ schema: 1 })),
      await word(() => { throw new TypeError('Failed to fetch'); })
    ];
    expect(got.join(' | ')).toBe('PLANT-A:bad:未授权:未授权 | PLANT-A:bad:HTTP 503:HTTP 503 | PLANT-A:bad:版本不符:代理协议或响应格式不兼容 | PLANT-A:bad:内容异常:代理协议或响应格式不兼容 | PLANT-A:bad:离线:连不上');
  });
  it('上一轮还没答完：不重复发', async () => {
    const { fleet } = open();
    let release!: () => void;
    answer = () => new Promise((r) => { release = () => r(json(healthy)); });
    const first = fleet.probeAll();
    await fleet.probeAll();
    const during = calls.length;
    // 状态摘要放行以后，巡检还要接着读站点清单和组网状态；这一步换成立刻答复，别让用例等它
    answer = () => json(healthy);
    release();
    await first;
    expect(during).toBe(1);
  });
  it('看着远程服务器时：本机问自己的 /v1/sites，不用远程的 siteRows 覆盖本机；跳过 401/离线服务器', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-other', name: '二号机' }]));
    const { fleet } = open();
    fleet.switchTarget(OTHER);
    fleet.siteRows = [{ name: 'RemoteProj', code: 'RMT', is_default: true, state: 'configured' }];
    answer = (url) => {
      if (url.startsWith(OTHER) && url.includes('/v1/status')) return json({}, 401);
      if (url === '/v1/status?summary=1') return json(healthy);
      if (url === '/v1/sites') return json({ schema: 1, sites: [{ name: 'LocalProj', code: 'LOC', is_default: true, state: 'configured' }, { name: 'Blank', code: '', is_default: false, state: 'unconfigured' }] });
      if (url === '/v1/collab/status') return json({ configured: true, active: true, group_id: 'loc', publisher: { state: 'disconnected' }, subscriber: { state: 'connected' }, conflicts: [] });
      return json({});
    };
    await fleet.probeAll();
    expect([
      fleet.sitesByBase[''].map((s) => s.name).join(','),
      OTHER in fleet.sitesByBase,
      calls.some((c) => c.url.startsWith(OTHER + '/v1/sites')),
      calls.some((c) => c.url.includes('/v1/sites/Blank')),
      fleet.siteCollab['\u0000'] && fleet.siteCollab['\u0000'].degraded
    ].join('|')).toBe('LocalProj,Blank|false|false|false|true');
  });
  it('409 backend_down 时把组网状态标记为未启动；移除服务器时作废在途探测；已删站点清理孤立组网键', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-other', name: '二号机' }]));
    const { fleet, ui } = open();
    fleet.siteCollab = {
      [OTHER + '\u0000']: { configured: true, active: true, group_id: 'g1', project_code: 'P1', location: 'l1' },
      [OTHER + '\u0000removed']: { configured: true, active: true, group_id: 'g1', project_code: 'P1', location: 'l2' }
    };
    answer = (url) => {
      if (url.startsWith(OTHER + '/v1/status')) return json(healthy);
      if (url === '/v1/status?summary=1') return json(healthy);
      if (url === '/v1/sites') return json({ schema: 1, sites: [A] });
      if (url === OTHER + '/v1/sites') return json({ schema: 1, sites: [{ ...A, name: 'RemoteProj' }] });
      if (url === OTHER + '/v1/collab/status') return json({ error: 'backend_down' }, 409);
      return json({});
    };
    await fleet.probeAll();
    const after409 = [fleet.siteCollab[OTHER + '\u0000'].active, (OTHER + '\u0000removed') in fleet.siteCollab].join('|');
    let release!: () => void;
    answer = (url) => {
      if (url.includes('/v1/sites')) return new Promise((r) => { release = () => r(json({ schema: 1, sites: [A] })); });
      return json(healthy);
    };
    const inFlight = fleet.probeFleetTree([{ base: OTHER, tok: 'tok-other' }]);
    const rm = fleet.removeSavedServer(OTHER);
    ui.settleConfirm(true);
    await rm;
    release();
    await inFlight;
    expect([after409, OTHER in fleet.sitesByBase, (OTHER + '\u0000') in fleet.siteCollab].join(' / ')).toBe('false|false / false / false');
  });
});

describe('服务器列表、令牌、地址栏参数', () => {
  it('地址栏带 #token= 打开：第一个请求之前就取走存好，地址栏里只擦掉它', () => {
    history.replaceState(null, '', '/?x=1#token=abc&keep=1');
    const { fleet } = open();
    expect([fleet.token, localStorage.getItem('aios_agent_token'), location.search + location.hash, calls.length].join('|')).toBe('abc|abc|?x=1#keep=1|0');
  });
  // 下面两条移植自旧单测分段 8（旧的 consumeUrlHashToken 直接接地址、history、存储三个参数；这里用真的地址栏），用例名和期望值照旧
  it('consumeUrlHashToken 解码并保存令牌', () => {
    history.replaceState(null, '', '/?x=1#token=sec%2B123&view=cfg');
    const { fleet } = open();
    expect(fleet.token === 'sec+123' && localStorage.getItem('aios_agent_token') === 'sec+123').toBe(true);
  });
  it('consumeUrlHashToken 擦除地址栏 token 并保留其他 hash 参数', () => {
    history.replaceState(null, '', '/?x=1#token=sec%2B123&view=cfg');
    open();
    expect(location.pathname + location.search + location.hash).toBe('/?x=1#view=cfg');
  });
  it('地址栏带 #import= 打开：分享内容取走等导入弹窗来拿，地址栏擦掉；拿过一次就没有了', () => {
    const b64: string = utf8ToBase64Url(JSON.stringify({ v: 1, sites: [{ base: OTHER, name: '二号机' }] }));
    history.replaceState(null, '', '/#import=' + b64);
    const { fleet } = open();
    const got = fleet.takePendingImport() as { ok: boolean; sites: { base: string }[] };
    expect([location.hash, got.ok, got.sites[0].base, fleet.takePendingImport()].join('|')).toBe('|true|' + OTHER + '|');
  });
  it('页面开着时地址栏又带来 #token=：正看着本页所在的这台才换上；看着另一台时只存不换', () => {
    const { fleet } = open();
    history.replaceState(null, '', '/#token=t1');
    const a = fleet.takeTokenFromHash();
    fleet.switchTarget(OTHER);
    history.replaceState(null, '', '/#token=t2');
    const b = fleet.takeTokenFromHash();
    expect([a, fleet.token, b, localStorage.getItem('aios_agent_token'), location.hash].join('|')).toBe('true|t1|false|t2|');
  });
  it('已保存的服务器：地址规范化、去重，本页自己的地址不算；下拉框里别名在前、地址在括号里', () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: '10.0.0.9', token: 't', name: ' 二号机 ' }, { base: OTHER + '/' }, { base: 'http://10.0.0.5:8600' }, { base: 'https://a.example' }, null, { base: 5 }]));
    const { fleet } = open();
    expect([
      fleet.savedServers.map((s) => s.base).join(),
      fleet.serverChoices.map((s) => s.label).join(),
      fleet.serverRows.map((r) => r.base + ':' + r.isCurrent).join()
    ].join(' | ')).toBe(OTHER + ',https://a.example | 二号机 (10.0.0.9:8600),a.example | :true,' + OTHER + ':false,https://a.example:false');
  });
  it('正看着一台不在列表里的服务器：下拉框里也列出它', () => {
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet } = open();
    expect(fleet.serverChoices.map((s) => s.base + '=' + s.label).join()).toBe(OTHER + '=10.0.0.9:8600');
  });
  it('登录本页所在的这台：令牌和账号名存进浏览器；登录另一台：令牌存在那一台名下', async () => {
    const { fleet } = open();
    answer = () => json({ token: 'sess-here', username: 'root' });
    await fleet.signIn('root', 'pw');
    fleet.switchTarget(OTHER);
    answer = () => json({ token: 'sess-other', username: 'ops' });
    await fleet.signIn('ops', 'pw');
    expect([
      fleet.token, localStorage.getItem('aios_agent_token'), localStorage.getItem('aios_agent_username'),
      fleet.getActiveToken(), localStorage.getItem('aios_dash_servers')
    ].join(' | ')).toBe('sess-here | sess-here | root | sess-other | ' + JSON.stringify([{ base: OTHER, token: 'sess-other', username: 'ops', name: '', note: '' }]));
  });
  it('从列表移除一台：先问；取消就不动；确认后列表、探测结果、记着的站点都删掉，正看着它就回到本页所在的这台', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't', name: '二号机' }]));
    const { fleet, ui } = open();
    fleet.switchTarget(OTHER, undefined, 'PLANT-B');
    fleet.fleetCache = { [OTHER]: { health: 'ok', word: '4/4' } };
    const no = fleet.removeSavedServer(OTHER);
    const asked = [ui.confirmBox.title, ui.confirmBox.okLabel, ui.confirmBox.danger].join(':');
    ui.settleConfirm(false);
    await no;
    const kept = fleet.savedServers.length;
    const yes = fleet.removeSavedServer(OTHER);
    ui.settleConfirm(true);
    await yes;
    expect([asked, kept, fleet.savedServers.length, localStorage.getItem('aios_dash_servers'), OTHER in fleet.fleetCache, fleet.rememberedSite(OTHER), fleet.activeBase].join(' | '))
      .toBe('从列表移除 10.0.0.9:8600？:移除:false | 1 | 0 | [] | false |  | ');
  });
});
