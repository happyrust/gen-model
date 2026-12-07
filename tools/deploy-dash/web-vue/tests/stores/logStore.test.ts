// logStore 的用例：日志的轮询、缓冲、来源、级别、关键字、跟随滚动、暂停、清空。
// 旧单测没有测这一块（pollLogs / renderLogs 直接读写页面），这一组是新加的，期望值对着旧分片 c3-actions.js 的写法定。
// 时间是假的；日志请求按用例排好的次序一个一个答，排完了的停在路上（长轮询就是这样等着）。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useLogStore, type LogLine } from '../../src/stores/logStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const L = (text: string, level = 'INFO', t = '10:00:00') => ({ t, level, text });

/** 发出去的日志请求（只记地址） */
let asked: string[];
/** 按次序答：每来一个日志请求取走最前面那一个；排完了就停在路上 */
let script: Array<(url: string) => unknown>;
/** 搜索框里现在的字 */
let query: string;

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  history.replaceState(null, '', '/');
  asked = [];
  script = [];
  query = '';
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    if (!url.includes('/logs?')) return Promise.resolve(json({}));
    asked.push(url);
    const next = script.shift();
    if (next) return Promise.resolve(next(url));
    // 停在路上，直到页面中止这个请求（换来源、换目标时会中止）
    return new Promise((_answer, fail) => {
      const signal = o && o.signal;
      if (signal) signal.addEventListener('abort', () => fail(new DOMException('请求被中止', 'AbortError')));
    });
  });
  setActivePinia(createPinia());
});
afterEach(() => {
  useLogStore().stopPolling();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function open() {
  const log = useLogStore();
  log.bindView({ query: () => query });
  const texts = () => log.rows.map((r: LogLine) => (r.gap ? `…${r.gap}…` : (r.src ? r.src + ':' : '') + r.text)).join(',');
  return { log, texts };
}
const settle = () => vi.advanceTimersByTimeAsync(0);
/** 答「现在到第几行」那一问，再答第一批 */
function firstBatch(lines: unknown[], extra: Record<string, unknown> = {}): void {
  script.push(() => json({ newest: 1000 }));
  script.push(() => json({ lines, next: 700 + lines.length, newest: 1000, ...extra }));
}
/** 一个先停在路上、等用例放行的答复 */
function held(): { wait: () => Promise<unknown>; answer: (body: unknown, status?: number) => void } {
  let release!: (v: unknown) => void;
  const p = new Promise((r) => { release = r; });
  return { wait: () => p, answer: (body, status = 200) => release(json(body, status)) };
}

describe('单个来源', () => {
  it('先问现在到第几行，从倒数 300 行取起；取到以后带着游标长轮询，还有没取完的就马上接着取', async () => {
    const { log, texts } = open();
    const before = JSON.stringify(log.empty);
    firstBatch([L('a'), L('b', 'WARN')], { more: true, file: 'D:/aios/run/logs/backend.log' });
    log.startPolling();
    await settle();
    expect([before, asked.join(' '), texts(), log.countText, log.countTip.replace(/\n/g, '↵'), log.empty].join(' | '))
      .toBe('{"msg":"正在读取后端日志…","bad":false} | /v1/logs?source=backend&after=0&max=1&wait=0 /v1/logs?source=backend&after=700&max=200&wait=0 /v1/logs?source=backend&after=702&max=200&wait=2 | a,b | 2 行 | 页面里只留最近 800 行。↵完整日志在服务器上：D:/aios/run/logs/backend.log | ');
  });

  it('没有「还有」时歇 250 毫秒再问；日志不到 300 行就从头取', async () => {
    const { log } = open();
    script.push(() => json({ newest: 120 }));
    script.push(() => json({ lines: [L('a')], next: 120, newest: 120 }));
    log.startPolling();
    await settle();
    const n = asked.length;
    await vi.advanceTimersByTimeAsync(249);
    const early = asked.length;
    await vi.advanceTimersByTimeAsync(1);
    expect([asked[1], n, early, asked[2]].join(' | ')).toBe('/v1/logs?source=backend&after=0&max=200&wait=0 | 2 | 2 | /v1/logs?source=backend&after=120&max=200&wait=2');
  });

  it('新来的行接在后面；人往上翻以后不再跟随，记着新来了几行；回到底部接着跟随、计数清零', async () => {
    const { log, texts } = open();
    const more = held();
    firstBatch([L('a'), L('b')], { more: true });
    script.push(more.wait);
    log.startPolling();
    await settle();
    const seq0 = log.renderSeq;
    log.onScroll(false);
    const up = [log.logFollow, log.jumpShow, log.jumpLabel].join(':');
    more.answer({ lines: [L('c'), L('d'), L('e')], next: 705, newest: 1003 });
    await settle();
    const grown = [texts(), log.logUnseen, log.jumpLabel, log.renderSeq - seq0].join(':');
    log.onScroll(true);
    const back = [log.logFollow, log.logUnseen, log.jumpShow, log.jumpLabel].join(':');
    log.onScroll(false);
    log.jumpBottom();
    expect([up, grown, back, [log.logFollow, log.jumpShow, JSON.stringify(log.bottomAsk)].join(':')].join(' | '))
      .toBe('false:true:回到最新 | a,b,c,d,e:3:回到最新 · 新 3 行:1 | true:0:false:回到最新 · 新 3 行 | true:false:{"seq":1,"focus":true}');
  });

  it('级别和关键字只是换显示，不重新取；关键字不分大小写；没有符合的写明一共几行；筛选变了就回到跟随', async () => {
    const { log, texts } = open();
    firstBatch([L('代理启动'), L('慢了', 'warning'), L('Disk FULL', 'ERROR'), L('挂了', 'fatal')]);
    log.startPolling();
    await settle();
    const n = asked.length;
    log.onScroll(false);
    log.setLogLevel('warn');
    const warn = [texts(), log.countText, log.logFollow].join(':');
    log.setLogLevel('err');
    const err = texts();
    query = ' full ';
    log.renderLogs();
    const hit = [texts(), log.shownQuery, log.countText].join(':');
    query = '没有这个词';
    log.renderLogs();
    expect([warn, err, hit, JSON.stringify(log.empty), log.countText, asked.length - n].join(' | '))
      .toBe('慢了,Disk FULL,挂了:3 / 4 行:true | Disk FULL,挂了 | Disk FULL:full:1 / 4 行 | {"msg":"没有符合条件的行（这里一共 4 行）","bad":false} | 0 / 4 行 | 0');
  });

  it('筛选着的时候新来的行：只接上符合的；「新来几行」也只数符合的', async () => {
    const { log, texts } = open();
    const more = held();
    firstBatch([L('a', 'ERROR')], { more: true });
    script.push(more.wait);
    log.startPolling();
    await settle();
    log.setLogLevel('err');
    log.onScroll(false);
    more.answer({ lines: [L('b'), L('c', 'ERROR'), L('d')], next: 704, newest: 1003 });
    await settle();
    expect([texts(), log.logUnseen, log.countText].join(' | ')).toBe('a,c | 1 | 2 / 4 行');
  });

  it('暂停：不再发请求；继续以后接着取。清空：写「已清空」，新行来了接着出现', async () => {
    const { log, texts } = open();
    firstBatch([L('a')]);
    log.startPolling();
    await settle();
    log.togglePauseLog();
    await vi.advanceTimersByTimeAsync(5000);
    const paused = asked.length;
    log.clearLogs();
    const cleared = JSON.stringify(log.empty) + log.countText;
    script.push(() => json({ lines: [L('b')], next: 702, newest: 1001 }));
    log.togglePauseLog();
    await vi.advanceTimersByTimeAsync(400);
    expect([paused, cleared, texts(), log.logPaused, log.empty].join(' | ')).toBe('2 | {"msg":"已清空。有新日志会接着出现。","bad":false} | b | false | ');
  });

  it('读不到：还没有行时写明原因，3 秒后再试；已经有行时不打扰、行留着；再读到就恢复', async () => {
    const { log, texts } = open();
    script.push(() => json({}, 500));
    log.startPolling();
    await settle();
    const first = JSON.stringify(log.empty);
    script.push(() => Promise.reject(new TypeError('Failed to fetch')));
    await vi.advanceTimersByTimeAsync(3000);
    const second = log.empty && log.empty.msg;
    firstBatch([L('a')]);
    await vi.advanceTimersByTimeAsync(3000);
    script.push(() => json({ message: '日志文件被占用' }, 503));
    await vi.advanceTimersByTimeAsync(250);
    expect([first, second, texts(), log.empty].join(' | ')).toBe('{"msg":"读不到后端日志：服务器返回 HTTP 500","bad":true} | 读不到后端日志：连不上 | a | ');
  });

  it('没登录（401）：不写「读不到」（登录框已经弹了）；要登录期间不发请求', async () => {
    const { log } = open();
    script.push(() => json({}, 401));
    log.startPolling();
    await settle();
    const status = useStatusStore();
    const denied = [status.needsToken, JSON.stringify(log.empty)].join(':');
    await vi.advanceTimersByTimeAsync(20000);
    expect(denied + ' | ' + asked.length).toBe('true:{"msg":"正在读取后端日志…","bad":false} | 1');
  });

  it('页面里只留最近 800 行；中间没取的用一行占位（筛选时不显示占位）；落后太多就跳到倒数 300 行', async () => {
    const { log } = open();
    const many = Array.from({ length: 200 }, (_, i) => L('x' + i));
    const more = held();
    firstBatch(many, { more: true });
    script.push(() => json({ lines: many, next: 1100, newest: 1100, dropped: 40, more: true }));
    script.push(() => json({ lines: many, next: 1300, newest: 3000, more: true }));
    script.push(more.wait);
    log.startPolling();
    await settle();
    const gaps = log.rows.filter((r: LogLine) => r.gap).map((r: LogLine) => r.gap).join();
    const kept = log.rows.length + ':' + log.countText;
    log.setLogLevel('warn');
    const filtered = JSON.stringify(log.empty);
    log.setLogLevel('all');
    for (let i = 0; i < 2; i++) {
      more.answer({ lines: many, next: 2900, newest: 3000 });
      await settle();
    }
    expect([gaps, kept, filtered, asked[asked.length - 1]].join(' | '))
      .toBe('40,1400 | 602:600 行 | {"msg":"没有符合条件的行（这里一共 600 行）","bad":false} | /v1/logs?source=backend&after=2700&max=200&wait=2');
  });

  it('缓冲超过 800 行：最早的行从页面上拿掉', async () => {
    const { log } = open();
    const batch = (from: number) => Array.from({ length: 200 }, (_, i) => L('x' + (from + i)));
    firstBatch(batch(0), { more: true });
    for (let k = 1; k <= 4; k++) script.push(() => json({ lines: batch(k * 200), next: 900 + k * 200, newest: 900 + k * 200, more: k < 4 }));
    log.startPolling();
    await settle();
    expect([log.rows.length, log.rows[0].text, log.rows[799].text, log.countText].join(' | ')).toBe('800 | x200 | x999 | 800 行');
  });

  it('代理说日志重置过：旧行丢掉，这一批留下，整段重画并回到跟随', async () => {
    const { log, texts } = open();
    const more = held();
    firstBatch([L('a'), L('b')], { more: true });
    script.push(more.wait);
    log.startPolling();
    await settle();
    log.onScroll(false);
    more.answer({ lines: [L('c')], next: 3, newest: 3, reset: true, dropped: 2 });
    await settle();
    expect([texts(), log.logFollow].join(' | ')).toBe('…2…,c | true');
  });
});

describe('换来源、换目标', () => {
  it('换来源：缓冲清空、回到「正在读取…」、路上的答复作废、暂停着的自动继续；同一个来源再点一次不重取', async () => {
    const { log, texts } = open();
    const old = held();
    firstBatch([L('a')], { more: true });
    script.push(old.wait);
    log.startPolling();
    await settle();
    log.togglePauseLog();
    log.setLogSource('backend');
    const same = [log.logPaused, texts()].join(':');
    script.push(() => json({ newest: 5 }));
    script.push(() => json({ lines: [L('数据库起来了')], next: 5, newest: 5 }));
    log.setLogSource('database');
    const switched = [log.logSource, log.logPaused, JSON.stringify(log.empty)].join(':');
    old.answer({ lines: [L('旧来源迟到的行')], next: 702, newest: 1001 });
    await settle();
    expect([same, switched, texts(), asked.slice(3).join(' ')].join(' | '))
      .toBe('true:a | database:false:{"msg":"正在读取数据库日志…","bad":false} | 数据库起来了 | /v1/logs?source=database&after=0&max=1&wait=0 /v1/logs?source=database&after=0&max=200&wait=0');
  });

  it('这个来源一行都没有：写「还没有日志」；任务来源写「还没有任务输出」；面板日志在别的站点上是空的，说明去哪看', async () => {
    const { log } = open();
    const emptyOf = async (src: string) => {
      script.push(() => json({ newest: 0 }));
      script.push(() => json({ lines: [], next: 0, newest: 0 }));
      log.setLogSource(src);
      await vi.advanceTimersByTimeAsync(300);
      return log.empty && log.empty.msg;
    };
    log.startPolling();
    const a = await emptyOf('frontend');
    const b = await emptyOf('job');
    useFleetStore().curSite = 'PLANT-B';
    const c = await emptyOf('agent');
    expect([a, b, c].join(' | ')).toBe('前端还没有日志。 | 还没有任务输出。 | 面板日志只有一份，记在默认站点上。切到默认站点看。');
  });

  it('去看某个来源的日志：切到概览页、换来源、要求把日志卡片滚进视野；切回概览页时还在跟随就滚到底', async () => {
    const { log } = open();
    const ui = useUiStore();
    ui.switchView('queue');
    log.focusLog('rs_server');
    const focused = [ui.curView, log.logSource, log.focusSeq].join(':');
    log.onEnterOverview();
    const following = JSON.stringify(log.bottomAsk);
    firstBatch([L('a')]);
    log.startPolling();
    await settle();
    log.onScroll(false);
    log.onEnterOverview();
    expect([focused, following, JSON.stringify(log.bottomAsk)].join(' | ')).toBe('overview:rs_server:1 | {"seq":1,"focus":false} | {"seq":1,"focus":false}');
  });

  it('切换目标：旧目标的日志全部丢掉，页面回到「正在读取」，对着新目标从头取', async () => {
    const { log, texts } = open();
    const fleet = useFleetStore();
    fleet.onTargetSwitch({ resetForTarget: log.resetForTarget });
    firstBatch([L('a')]);
    log.startPolling();
    await settle();
    script.push(() => json({ newest: 9 }));
    script.push(() => json({ lines: [L('另一台的行')], next: 9, newest: 9 }));
    fleet.switchTarget('http://10.0.0.9:8600');
    const reset = JSON.stringify(log.empty) + log.countText;
    await vi.advanceTimersByTimeAsync(300);
    expect([reset, texts(), asked[asked.length - 1]].join(' | ')).toBe('{"msg":"正在读取后端日志…","bad":false} | 另一台的行 | http://10.0.0.9:8600/v1/logs?source=backend&after=0&max=200&wait=0');
  });
});

describe('看「全部」：七个来源合在一起', () => {
  const SOURCES = ['database', 'backend', 'rs_server', 'frontend', 'job', 'stack', 'agent'];
  /** 七个来源各问一次「到第几行」再各取一批；lines 给出哪些来源有行 */
  function firstRound(lines: Record<string, unknown[]>): void {
    for (const src of SOURCES) {
      const mine = lines[src] || [];
      script.push(() => json({ newest: mine.length }));
      script.push(() => json({ lines: mine, next: mine.length, newest: mine.length }));
    }
  }

  it('每个来源各取各的（从倒数 120 行起，不挂着等），按时刻合并，每行记着来源', async () => {
    const { log, texts } = open();
    firstRound({ backend: [L('后端一', 'INFO', '10:00:02'), L('后端二', 'INFO', '10:00:05')], database: [L('库一', 'INFO', '10:00:03')], agent: [L('面板一', 'INFO', '10:00:01')] });
    log.setLogSource('all');
    log.startPolling();
    await settle();
    expect([asked.length, asked[0], asked[1], texts(), log.countText, log.countTip].join(' | '))
      .toBe('14 | /v1/logs?source=database&after=0&max=1&wait=0 | /v1/logs?source=database&after=0&max=200&wait=0 | agent:面板一,backend:后端一,database:库一,backend:后端二 | 4 行 | 页面里只留最近 800 行。');
  });

  it('之后只去取水位涨了的来源（状态里的 log_heads）；有新行就整段重画并回到跟随——往上翻不住，和旧页面一样（legacy-changes.md 的 L5）', async () => {
    const { log, texts } = open();
    const status = useStatusStore();
    status.lastStatus = { services: [], log_heads: { database: 0, backend: 1, rs_server: 0, frontend: 0, job: 0, stack: 0, agent: 0 } };
    firstRound({ backend: [L('后端一', 'INFO', '10:00:02')] });
    log.setLogSource('all');
    log.startPolling();
    await settle();
    const n = asked.length;
    log.onScroll(false);
    await vi.advanceTimersByTimeAsync(1200);
    const idle = asked.length - n;
    status.lastStatus = { services: [], log_heads: { database: 0, backend: 3, rs_server: 0, frontend: 0, job: 0, stack: 0, agent: 0 } };
    script.push(() => json({ lines: [L('后端二', 'INFO', '10:00:09')], next: 3, newest: 3 }));
    await vi.advanceTimersByTimeAsync(1200);
    expect([idle, asked.slice(n).join(), texts(), log.logFollow, log.logUnseen].join(' | '))
      .toBe('0 | /v1/logs?source=backend&after=1&max=200&wait=0 | backend:后端一,backend:后端二 | true | 0');
  });

  it('按关键字筛选时来源名也算：搜「面板」能找到面板来源的行', async () => {
    const { log, texts } = open();
    firstRound({ backend: [L('后端一', 'INFO', '10:00:02')], agent: [L('代理启动', 'INFO', '10:00:01')] });
    log.setLogSource('all');
    log.startPolling();
    await settle();
    query = '面板';
    log.renderLogs();
    expect(texts() + ' | ' + log.countText).toBe('agent:代理启动 | 1 / 2 行');
  });
});

// 代理自己的日志（页面上叫「面板」）只有一份，记在默认站点上；别的站点这个来源是空的（旧单测分段 19，用例名和期望值沿用旧断言）。
// 旧断言直接改「读没读到、有没有错、刚清空过」这几个变量，这里用假的答复把页面带到同样的地步。
describe('面板日志记在默认站点上', () => {
  /** 换到一个来源，答它「一行都没有」，返回页面上那句话 */
  const emptyOf = async (log: ReturnType<typeof useLogStore>, site: string, src: string) => {
    useFleetStore().curSite = site;
    script.push(() => json({ newest: 0 }));
    script.push(() => json({ lines: [], next: 0, newest: 0 }));
    log.setLogSource(src);
    await vi.advanceTimersByTimeAsync(300);
    return log.empty && log.empty.msg;
  };
  it('日志 别的站点上选「面板」：说明这份日志记在默认站点上', async () => {
    const { log } = open();
    log.startPolling();
    expect(await emptyOf(log, 'PLANT-B', 'agent')).toBe('面板日志只有一份，记在默认站点上。切到默认站点看。');
  });
  it('日志 别的站点上选「面板」刚清空过：还是这句（不会有新日志接着出现）', async () => {
    const { log } = open();
    log.startPolling();
    await emptyOf(log, 'PLANT-B', 'agent');
    log.clearLogs();
    expect(log.empty && log.empty.msg).toBe('面板日志只有一份，记在默认站点上。切到默认站点看。');
  });
  it('日志 默认站点上选「面板」、别的站点上选别的来源：和以前一样', async () => {
    const { log } = open();
    log.startPolling();
    const said = [await emptyOf(log, '', 'agent'), await emptyOf(log, 'PLANT-B', 'backend'), await emptyOf(log, 'PLANT-B', 'job')];
    expect(said.join(' / ')).toBe('面板还没有日志。 / 后端还没有日志。 / 还没有任务输出。');
  });
  it('日志 别的站点上选「面板」还在读、读不到：照实说', async () => {
    const { log } = open();
    useFleetStore().curSite = 'PLANT-B';
    log.setLogSource('agent');
    log.startPolling();
    await settle();
    const reading = log.empty && log.empty.msg;
    log.stopPolling();
    script.push(() => Promise.reject(new TypeError('Failed to fetch')));
    log.startPolling();
    await settle();
    expect([reading, log.empty && log.empty.msg].join(' / ')).toBe('正在读取面板日志… / 读不到面板日志：连不上');
  });
});
