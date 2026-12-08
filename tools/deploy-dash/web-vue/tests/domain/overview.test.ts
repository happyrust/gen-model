// M2 移植的「改签名」类用例：旧单测 tests/web-unit.js 分段 4、6、7、8、20 里测纯函数的那些断言。
// 用例名沿用旧断言的名字，期望值原样照抄；变的只是调用方式：原来函数自己读的顶层状态和环境值，现在由入参给。
// 后面另有一组新加的用例，测 M2 从旧的画页面函数里拆出来的纯计算（历史采样、状态格子、曲线、磁盘趋势、搜索命中的切分）。
// 台账见 specs/048-deploy-dash-vue/test-ledger.md。
import { describe, expect, it } from 'vitest';
import {
  HIST_WIN, WAIT_LONG_MS, deriveProblems, diskTrend, dropPlantUiOpens, essentialLine, hasWatchdogCap, histNote, histParse, histPoint, hlParts, hostPortUrl, noteStateSince,
  plantUiAfterStart, plantUiLinks, serviceWebUrl, settlePlantUiOpen, sparkGeom, tickCells, waitingMs
} from '../../src/domain/status.js';
import { resolveEffectivePeerServer } from '../../src/domain/upgrade.js';

const ORIGIN = 'http://10.0.0.5:8600';
const urls = { backend: 'http://10.0.0.5:8022/', rs_server: 'http://10.0.0.5:9098/' };
const rsSvc = (state: string, extra?: Record<string, unknown>) => Object.assign({ name: 'rs_server', state, enabled: true }, extra || {});

describe('plant-ui 链接：启用了 rs-server 就指它的根路径（没起好时置灰说原因），后端另列「后端界面」；没启用还是后端那份', () => {
  const up = plantUiLinks({ urls, services: [rsSvc('ok')] }, ORIGIN);
  it('plantUiLinks rs-server 起好了：plant-ui 指它', () => expect(up.plantUi).toBe('http://10.0.0.5:9098/'));
  it('plantUiLinks rs-server 起好了：后端另列', () => expect(up.backend).toBe('http://10.0.0.5:8022/'));
  it('plantUiLinks rs-server 起好了：不带原因', () => expect(up.why).toBe(''));
  const waiting = plantUiLinks({ urls, services: [rsSvc('waiting', { reason_code: 'waiting_storage_version' })] }, ORIGIN);
  it('plantUiLinks rs-server 没起好：plant-ui 置灰', () => expect(waiting.plantUi).toBe(''));
  it('plantUiLinks rs-server 等库版本：说原因', () => expect(/在等库版本一致/.test(waiting.why)).toBe(true));
  it('plantUiLinks rs-server 没起好：后端界面照样给', () => expect(waiting.backend).toBe('http://10.0.0.5:8022/'));
  it('plantUiLinks rs-server 没在跑：说原因', () => expect(/没在跑/.test(plantUiLinks({ urls, services: [rsSvc('stopped')] }, ORIGIN).why)).toBe(true));
  it('plantUiLinks rs-server 异常：说原因', () => {
    expect(/异常（进程不在）/.test(plantUiLinks({ urls, services: [rsSvc('bad', { reason_code: 'not_running' })] }, ORIGIN).why)).toBe(true);
  });
  it('plantUiLinks rs-server 没启用：plant-ui 指后端', () => expect(plantUiLinks({ urls, services: [rsSvc('ok', { enabled: false })] }, ORIGIN).plantUi).toBe('http://10.0.0.5:8022/'));
  it('plantUiLinks rs-server 地址不安全：退回后端', () => {
    expect(plantUiLinks({ urls: { backend: urls.backend, rs_server: 'javascript:alert(1)' }, services: [rsSvc('ok')] }, ORIGIN).plantUi).toBe('http://10.0.0.5:8022/');
  });
  it('plantUiLinks 没有状态', () => expect(plantUiLinks(null, ORIGIN).plantUi).toBe(''));
});

describe('单击「启动 rs-server」自动打开 plant-ui', () => {
  const rsUp = { urls, services: [rsSvc('ok')] };
  it('plantUiAfterStart 做成了：导到 rs-server', () => expect(plantUiAfterStart({ state: 'done', exit_code: 0 }, rsUp, ORIGIN).href).toBe('http://10.0.0.5:9098/'));
  it('plantUiAfterStart 没做成：不导', () => expect(plantUiAfterStart({ state: 'done', exit_code: 4 }, rsUp, ORIGIN).href).toBe(''));
  it('plantUiAfterStart 没做成：说原因', () => expect(/没起好/.test(plantUiAfterStart({ state: 'done', exit_code: 4 }, rsUp, ORIGIN).why)).toBe(true));
  it('plantUiAfterStart 被拒：说原因', () => expect(/没执行/.test(plantUiAfterStart({ state: 'rejected' }, rsUp, ORIGIN).why)).toBe(true));
  it('plantUiAfterStart 已取消：说原因', () => expect(/已取消/.test(plantUiAfterStart({ state: 'cancelled' }, rsUp, ORIGIN).why)).toBe(true));
  it('plantUiAfterStart 地址不安全：不导', () => {
    expect(plantUiAfterStart({ state: 'done', exit_code: 0 }, { urls: { rs_server: 'javascript:alert(1)' } }, ORIGIN).href).toBe('');
  });

  // 点击时开好的等待页：只用到这几样
  interface FakeTab {
    closed: boolean;
    opener: unknown;
    href: string;
    document: { body: { textContent: string } };
    location: { replace: (href: string) => void };
  }
  function fakeTab(): FakeTab {
    const tab: FakeTab = { closed: false, opener: {}, href: '', document: { body: { textContent: '等待' } }, location: { replace: () => undefined } };
    tab.location = { replace: (href) => { tab.href = href; } };
    return tab;
  }
  type Pending = Map<string, { tab: FakeTab | null; blocker: string }>;

  describe('启动任务结束，等待页导过去：做成了', () => {
    const pending: Pending = new Map();
    const tab = fakeTab();
    pending.set('11', { tab, blocker: '' });
    settlePlantUiOpen(pending, { id: 11, state: 'done', exit_code: 0 }, rsUp, ORIGIN);
    it('settlePlantUiOpen 做成了：等待页导到 plant-ui', () => expect(tab.href).toBe('http://10.0.0.5:9098/'));
    it('settlePlantUiOpen 做成了：断开 opener', () => expect(tab.opener).toBe(null));
    it('settlePlantUiOpen 只收一次', () => expect(pending.size).toBe(0));
  });
  describe('启动任务结束：没做成', () => {
    const pending: Pending = new Map();
    const tab = fakeTab();
    pending.set('12', { tab, blocker: '' });
    settlePlantUiOpen(pending, { id: 12, state: 'done', exit_code: 4 }, rsUp, ORIGIN);
    it('settlePlantUiOpen 没做成：等待页不导', () => expect(tab.href).toBe(''));
    it('settlePlantUiOpen 没做成：等待页说原因', () => expect(/没起好/.test(tab.document.body.textContent)).toBe(true));
  });
  it('settlePlantUiOpen 别的机器：提示里说原因', () => {
    const pending: Pending = new Map([['13', { tab: null, blocker: '面板是从别的机器上打开的' }]]);
    expect(/别的机器/.test(settlePlantUiOpen(pending, { id: 13, state: 'done', exit_code: 0 }, rsUp, ORIGIN))).toBe(true);
  });
  it('settlePlantUiOpen 别的机器且没做成：不多说', () => {
    const pending: Pending = new Map([['14', { tab: null, blocker: '面板是从别的机器上打开的' }]]);
    expect(settlePlantUiOpen(pending, { id: 14, state: 'done', exit_code: 4 }, rsUp, ORIGIN)).toBe('');
  });
  it('settlePlantUiOpen 不是等着的任务', () => {
    expect(settlePlantUiOpen(new Map(), { id: 99, state: 'done', exit_code: 0 }, rsUp, ORIGIN)).toBe('');
  });
  describe('换了服务器：等待页不再等', () => {
    const pending: Pending = new Map();
    const tab = fakeTab();
    pending.set('15', { tab, blocker: '' });
    dropPlantUiOpens(pending);
    it('dropPlantUiOpens 等待页说原因', () => expect(/换到了别的服务器/.test(tab.document.body.textContent)).toBe(true));
    it('dropPlantUiOpens 清空', () => expect(pending.size).toBe(0));
  });
});

describe('服务行直达 rs-plant（使用 rs-server 自身地址，而非外层/后端）', () => {
  it('serviceWebUrl rs_server 优先用 urls.rs_server', () => {
    expect(serviceWebUrl(rsSvc('ok', { port: 9098 }), { urls }, '', ORIGIN)).toBe('http://10.0.0.5:9098/');
  });
  it('serviceWebUrl rs_server 缺 urls.rs_server 时按端口兜底', () => {
    expect(serviceWebUrl(rsSvc('ok', { port: 9098 }), { urls: { backend: urls.backend } }, '', ORIGIN)).toBe('http://10.0.0.5:9098/');
  });
  it('按端口兜底时用当前服务器的主机名：看着另一台就是那一台的', () => {
    expect([hostPortUrl(3100, '', ORIGIN), hostPortUrl(3100, 'https://10.0.0.9:8600', ORIGIN), hostPortUrl(3100, 'not a url', ORIGIN)].join(' | '))
      .toBe('http://10.0.0.5:3100/ | https://10.0.0.9:3100/ | ');
  });
  it('前端没报地址也没报端口：按 3100；数据库没有网页', () => {
    expect([serviceWebUrl({ name: 'frontend' }, {}, '', ORIGIN), serviceWebUrl({ name: 'database', port: 8009 }, { urls }, '', ORIGIN), serviceWebUrl(null, { urls }, '', ORIGIN)].join(' | '))
      .toBe('http://10.0.0.5:3100/ |  | ');
  });
});

describe('Spec 039 Iteration 2：对比待升级服务器版本号（和谁比）', () => {
  it('本机视角仅有 1 台远端服务器时自动配对为待升级服', () => {
    const eff = resolveEffectivePeerServer('', '', [{ base: 'http://10.0.0.12:8600' }], ORIGIN);
    expect(eff && eff.base + '|' + eff.role + '|' + eff.host).toBe('http://10.0.0.12:8600|target|10.0.0.12:8600');
  });
  it('远端待升级服务器视角默认自动对比本机面板', () => {
    const eff = resolveEffectivePeerServer('http://10.0.0.12:8600', '', [{ base: 'http://10.0.0.12:8600' }], ORIGIN);
    expect(eff && eff.base + '|' + eff.selectVal + '|' + eff.role + '|' + eff.host).toBe('|__local__|ref|10.0.0.5:8600');
  });
  it('显式选不对比时返回 null', () => {
    expect(resolveEffectivePeerServer('http://10.0.0.12:8600', '__none__', [{ base: 'http://10.0.0.12:8600' }], ORIGIN)).toBe(null);
  });
  it('本机视角：两台以上要明确选过才比；选的那台已经不在列表里就不比', () => {
    const two = [{ base: 'http://10.0.0.12:8600' }, { base: 'http://10.0.0.13:8600' }];
    const pick = resolveEffectivePeerServer('', 'http://10.0.0.13:8600', two, ORIGIN);
    expect([resolveEffectivePeerServer('', '', two, ORIGIN), pick && pick.base + '|' + pick.role, resolveEffectivePeerServer('', 'http://10.0.0.99:8600', two, ORIGIN)].join(' / '))
      .toBe(' / http://10.0.0.13:8600|target / ');
  });
  it('看着另一台时可以拿第三台来比；选的是正看着的这台就改比本机', () => {
    const two = ['http://10.0.0.12:8600', 'http://10.0.0.13:8600'];
    const third = resolveEffectivePeerServer('http://10.0.0.12:8600', 'http://10.0.0.13:8600', two, ORIGIN);
    const self = resolveEffectivePeerServer('http://10.0.0.12:8600', 'http://10.0.0.12:8600', two, ORIGIN);
    expect([third && third.base + '|' + third.role, self && self.selectVal + '|' + self.role].join(' / ')).toBe('http://10.0.0.13:8600|peer / __local__|ref');
  });
});

describe('增量任务页（Spec 041）：问题条里的「近 24 小时失败」', () => {
  interface FailProblem { text: string; sub: string; act: { label: string } }
  const problemOf = (js: unknown) => deriveProblems({ services: [], guard: {}, host: {}, drift: [], jobs_summary: js }, null, false, {}).find((p: { key: string }) => p.key === 'fails') as unknown as FailProblem;
  it('问题条 失败次数取较大值，主按钮去增量任务', () => {
    const both = problemOf({ failures_24h: [{ dbnum: 9, message: '写库失败', at: '2026-11-20T16:00:00+08:00' }], done_24h: { failed: 4, ok: 1 } });
    expect(both.text + '|' + both.sub + '|' + both.act.label).toBe('后端任务近 24 小时失败 4 次|写库失败|看增量任务');
  });
  it('问题条 只有 done_24h 失败也列出来', () => {
    const onlyDc = problemOf({ failures_24h: [], done_24h: { failed: 2, ok: 1 } });
    expect(onlyDc.text + '|' + onlyDc.sub).toBe('后端任务近 24 小时失败 2 次|');
  });
  it('问题条 没有失败不列', () => expect(!!problemOf({ failures_24h: [], done_24h: { failed: 0, ok: 1 } })).toBe(false));
});

// ── 下面是新加的用例：M2 从旧的画页面函数里拆出来的纯计算 ──

describe('近 15 分钟的历史', () => {
  const NOW = Date.parse('2026-11-25T10:00:00+08:00');
  const st = {
    services: [
      { name: 'database', state: 'ok', pid: 11, cpu_pct: 1.749, mem_gb: 0.42006 },
      { name: 'backend', state: 'bad', pid: 0, cpu_pct: 3, mem_gb: 1 },
      { name: 'frontend', state: 'stopped', pid: 0 }
    ],
    host: { commit_free_gb: 18.4838, disks: [{ drive: 'D:', role: 'root', free_gb: 41.3 }] },
    jobs_summary: { running: 1, queued: 2 }
  };

  it('一个采样点：各服务的状态、有进程的才记 CPU 和内存（各留一位、三位小数）、磁盘、可提交内存（两位小数）、在跑加排队的任务数', () => {
    const p = histPoint(st, {}, NOW);
    expect(JSON.stringify(p)).toBe(JSON.stringify({ t: NOW, s: { database: 'ok', backend: 'bad', frontend: 'off' }, c: { database: 1.7 }, m: { database: 0.42 }, d: 41.3, cf: 18.48, q: 3 }));
  });
  it('两次采样之间出现过的最差状态不会漏：中间坏过一下、采样时已经好了，这一点记成坏的', () => {
    const worst: Record<string, string> = {};
    histNote({ services: [{ name: 'database', state: 'bad', pid: 0 }] }, worst);
    histNote({ services: [{ name: 'database', state: 'waiting', pid: 5 }] }, worst);
    const p = histPoint({ services: [{ name: 'database', state: 'ok', pid: 5 }] }, worst, NOW);
    expect(worst.database + '|' + (p.s as Record<string, string>).database).toBe('bad|bad');
  });
  it('读回存着的历史：只留还在 15 分钟窗口里、格式对的；存的不是 JSON 或没存过就是空', () => {
    const ok = (t: number) => ({ t, s: {}, c: {}, m: {} });
    const raw = JSON.stringify({ v: 1, samples: [ok(NOW - HIST_WIN - 1), ok(NOW - HIST_WIN), ok(NOW - 5000), { t: NOW - 1000, s: {} }, ok(NOW + 999), ok(NOW + 5000), null] });
    expect([histParse(raw, NOW).map((p: { t: number }) => p.t - NOW).join(), histParse('{坏的', NOW).length, histParse(null, NOW).length, histParse('{"samples":3}', NOW).length].join(' | '))
      .toBe(`${-HIST_WIN},-5000,999 | 0 | 0 | 0`);
  });
  it('状态格子：30 格、每格 30 秒、最右边是现在；一格里取最差的；没有数据的格是空的；超出 15 分钟的不画', () => {
    const pt = (ago: number, s: string) => ({ t: NOW - ago, s: { x: s } });
    const cells: string[] = tickCells([pt(16 * 60000, 'bad'), pt(95000, 'ok'), pt(40000, 'ok'), pt(35000, 'warn'), pt(31000, 'ok'), pt(1000, 'busy')], (p: { s: Record<string, string> }) => p.s.x, NOW);
    expect([cells.length, cells.slice(0, 26).join(''), cells.slice(26).join(',')].join(' | ')).toBe('30 |  | ok,,warn,busy');
  });
  it('等了多久：从这个服务变成「等待」那一刻算起；页面刚打开就在等的，从它的启动时刻算起；不在等的是 0', () => {
    const since: Record<string, { state: string; at: number }> = {};
    const w = (state: string, started_at?: string) => ({ services: [{ name: 'backend', state, started_at }] });
    noteStateSince(since, w('waiting', '2026-11-25T09:57:00+08:00'), NOW, 0);
    const fromStart = waitingMs(since, { name: 'backend' }, NOW);
    noteStateSince(since, w('ok'), NOW + 1000, 0);
    const notWaiting = waitingMs(since, { name: 'backend' }, NOW + 2000);
    noteStateSince(since, w('waiting', '2026-11-25T09:57:00+08:00'), NOW + 5000, 0);
    noteStateSince(since, w('waiting'), NOW + 9000, 0);
    expect([fromStart, notWaiting, waitingMs(since, { name: 'backend' }, NOW + 65000), waitingMs(since, { name: 'database' }, NOW)].join()).toBe('180000,0,60000,0');
  });
  it('等了多久：本机时钟比服务器快时，启动时刻按这个差换算过来；换算完还在「将来」的就从现在算', () => {
    const fast: Record<string, { state: string; at: number }> = {};
    noteStateSince(fast, { services: [{ name: 'backend', state: 'waiting', started_at: '2026-11-25T09:57:00+08:00' }] }, NOW, 120000);
    const future: Record<string, { state: string; at: number }> = {};
    noteStateSince(future, { services: [{ name: 'backend', state: 'waiting', started_at: '2026-11-25T10:05:00+08:00' }] }, NOW, 0);
    expect([waitingMs(fast, { name: 'backend' }, NOW), waitingMs(future, { name: 'backend' }, NOW)].join()).toBe('60000,0');
  });
});

describe('近 15 分钟的曲线', () => {
  const NOW = Date.parse('2026-11-25T10:00:02+08:00');
  // 横轴的右端是「现在」往后取整到 5 秒：10:00:05
  const END = Date.parse('2026-11-25T10:00:05+08:00');
  const pt = (ago: number, v?: number) => ({ t: END - ago, v });

  it('两个点以上才画线；横轴 100 宽对应 15 分钟，纵轴留 12% 的头；没有值的点和窗口外的点不画', () => {
    const one = sparkGeom([pt(0, 5)], {}, NOW);
    const g = sparkGeom([pt(HIST_WIN + 5000, 9), pt(10000, 0), pt(7000), pt(5000, 10)], {}, NOW);
    expect([one.line, g.w + 'x' + g.h, g.line].join(' | ')).toBe(' | 100x24 | M98.9 23.0L99.4 3.4');
  });
  it('中间断过（隔了 17.5 秒以上没有点）：线在那里断开，不连过去', () => {
    const g = sparkGeom([pt(60000, 1), pt(55000, 1), pt(30000, 1), pt(25000, 1)], {}, NOW);
    expect(g.line.replace(/[\d. ]+/g, '')).toBe('MLML');
  });
  it('参考线：只画大于 0 的；纵轴至少到最高的参考线和给定的下限', () => {
    const g = sparkGeom([pt(5000, 1), pt(0, 1)], { floor: 10, refs: [{ v: 0, cls: 'warn' }, { v: 20, cls: 'bad' }] }, NOW);
    expect(JSON.stringify(g.refs) + ' | ' + g.line).toBe('[{"cls":"bad","d":"M0 3.4H100"}] | M99.4 22.0L100.0 22.0');
  });
  it('值全是 0、也没有参考线：不除以 0，线贴着底', () => {
    expect(sparkGeom([pt(5000, 0), pt(0, 0)], {}, NOW).line).toBe('M99.4 23.0L100.0 23.0');
  });
});

describe('磁盘趋势（运行目录所在的盘）', () => {
  const pts = (...ds: Array<number | undefined>) => ds.map((d, i) => ({ t: i * 30000, d }));
  it('历史不满 1 分钟、或不足两个点：还说不出趋势', () => {
    expect([diskTrend([]), diskTrend(pts(41)), diskTrend(pts(41, 40)), diskTrend(pts(undefined, undefined, undefined))].join()).toBe(',,,');
  });
  it('一直在掉、掉了 1 GB 以上：给出每分钟掉多少', () => {
    expect(JSON.stringify(diskTrend(pts(41.3, 41.3, 12, 11.99, 11.3)))).toBe(JSON.stringify({ spanMin: 2, delta: 11.3 - 41.3, rate: (41.3 - 11.3) / 2 }));
  });
  it('中间回升过、或者只掉了一点：不算「在掉」，速率是 0（变化量照给）', () => {
    const back = diskTrend(pts(41.3, 12, 41.3, 12))!;
    const tiny = diskTrend(pts(41.3, 41, 40.5))!;
    expect([back.rate, back.delta < -29, tiny.rate, tiny.delta.toFixed(1)].join()).toBe('0,true,0,-0.8');
  });
  it('没报磁盘的采样点跳过不算', () => {
    const t = diskTrend(pts(41.3, undefined, undefined, 30))!;
    expect(t.spanMin + '|' + (t.rate > 0)).toBe('1.5|true');
  });
});

describe('日志：按搜索词把一行切成「命中 / 没命中」几段', () => {
  const show = (text: unknown, q: string) => hlParts(text, q).map((p: { t: string; hit: boolean }) => (p.hit ? `[${p.t}]` : p.t)).join('');
  it('没有搜索词：整行一段；没命中：整行一段', () => expect([show('代理启动', ''), show('代理启动', 'x'), show(null, 'x')].join('|')).toBe('代理启动|代理启动|'));
  it('命中的每一处都标出来，不分大小写，标的是原文', () => {
    expect([show('GET /v1/Status status', 'status'), show('aaa', 'aa'), show('代理启动，代理就绪', '代理')].join(' | ')).toBe('GET /v1/[Status] [status] | [aa]a | [代理]启动，[代理]就绪');
  });
  it('转成小写以后长度变了的字（对不上位置）：这一行不标', () => expect(show('İstanbul status', 'status')).toBe('İstanbul status'));
});

describe('服务守护（规范 045）：代理会不会守护', () => {
  it('代理报了 watchdog.v1 才算会；没读到代理信息、没有能力清单都算不会', () => {
    expect([hasWatchdogCap({ caps: ['jobs.v1', 'watchdog.v1'] }), hasWatchdogCap({ caps: ['jobs.v1'] }), hasWatchdogCap({}), hasWatchdogCap(null)].join()).toBe('true,false,false,false');
  });
});

describe('必备数据（ADR-110）：纯函数判定与问题条口径', () => {
  const essSt = (bh?: Record<string, unknown>) => ({
    services: [{ name: 'backend', state: 'ok', pid: 4 }],
    guard: {},
    host: {},
    drift: [],
    backend: Object.assign({ status: 'ok', degraded_sections: [], mdb_closure_status: 'ok' }, bh || {})
  });
  const essProblems = (bh?: Record<string, unknown>) => deriveProblems(essSt(bh), null, false);
  const essLine = (bh: Record<string, unknown> | null) => {
    const l = essentialLine(bh);
    return l ? `${l.tone}:${l.text}` : 'null';
  };

  it('问题条 必备数据没全部入库：只列一条红的，说原因和几个库，不另列说不出缘由的「后端降级」', () => {
    const ep = essProblems({
      status: 'degraded',
      essential_verdict: 'failed',
      essential_reason: 'DICT 5100：入库失败 3 次，已停止自动重试：文件被占用',
      essential_counts: { total: 17, reached: 16, failed: 1, behind: 0 }
    });
    expect(ep.map((p) =>
      [p.key, p.sev, p.text, p.sub, p.act?.label || '', p.act?.kind || '', p.act?.view || ''].join('|')).join(' ## '))
      .toBe('essential|warn|必备数据部分入库失败（已跳过） · DICT 5100：入库失败 3 次，已停止自动重试：文件被占用|17 个库里到了 16 个。已记录到后端日志（logs/batch-failures-*.jsonl），不影响后续部署。修好原因后到「项目管理」页点重新初始化，或重启后端|去项目管理|view|project');
  });

  it('问题条 必备数据没入库又另有降级项：两条都列，红的在前；后端没给原因就照实说', () => {
    const ep = essProblems({ status: 'degraded', degraded_sections: ['dbnum_consistency'], essential_verdict: 'failed', essential_reason: '' });
    expect(ep.map((p) => `${p.key}:${p.text}:${p.sub}`).join(' ## '))
      .toBe('essential:必备数据部分入库失败（已跳过） · 后端没有给出原因:已记录到后端日志（logs/batch-failures-*.jsonl），不影响后续部署。修好原因后到「项目管理」页点重新初始化，或重启后端 ## degraded:后端降级 · dbnum_consistency:降级项：dbnum_consistency');
  });

  it('问题条 必备数据还在入库、已入库、老后端不报、不入库的形态：都不列', () => {
    expect(['loading', 'ready', '', 'off'].map((v) => essProblems({ essential_verdict: v }).length).join()).toBe('0,0,0,0');
  });

  it('问题条 后端没在正常状态时不据此报红（这时另有「后端异常」那一条）', () => {
    const st = Object.assign(essSt({ essential_verdict: 'failed' }), { services: [{ name: 'backend', state: 'bad', pid: 4 }] });
    expect(deriveProblems(st, null, false).some((p) => p.key === 'essential')).toBe(false);
  });

  it('后端那一格 必备数据的一行：已入库 / 入库中 / 没入库，带几个库或无计数或老后端缺省', () => {
    expect([
      essLine({ essential_verdict: 'ready', essential_counts: { total: 17, reached: 17 } }),
      essLine({ essential_verdict: 'loading', essential_counts: { total: 17, reached: 3 } }),
      essLine({ essential_verdict: 'failed', essential_counts: { total: 17, reached: 16 } }),
      essLine({ essential_verdict: 'ready' }),
      essLine({ essential_verdict: 'loading', essential_counts: { total: 0, reached: 0 } }),
      essLine({ essential_verdict: 'failed' }),
      essLine({}),
      essLine({ essential_verdict: '' }),
      essLine({ essential_verdict: 'off' }),
      essLine(null)
    ].join(' | ')).toBe('ok:必备数据已入库（17 个库） | busy:必备数据入库中 3/17 | warn:部分必备数据已跳过（17 个库里到了 16 个） | ok:必备数据已入库 | busy:必备数据入库中 | warn:部分必备数据已跳过 | null | null | null | null');
  });

  it('问题条 rs-server 等库版本在 600 秒阈值内不报黄，超过 600 秒才报黄', () => {
    const rsWait = { services: [{ name: 'rs_server', title: 'rs-server', state: 'waiting', reason_code: 'waiting_storage_version', next: '等后端写上库版本记录' }] };
    const before = deriveProblems(rsWait, null, true, { waitingMs: () => WAIT_LONG_MS - 10000 });
    const after = deriveProblems(rsWait, null, true, { waitingMs: () => WAIT_LONG_MS + 1000 });
    expect(before.some((p) => p.key === 'wait:rs_server')).toBe(false);
    expect(after.find((p) => p.key === 'wait:rs_server')?.sev).toBe('warn');
  });
});
