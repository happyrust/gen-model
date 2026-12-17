// statusStore 的用例：状态长轮询、连接状态、登录、站点不在了，以及 M1 出口要的「切换目标后迟到的答复被丢弃」。
// 旧单测没有直接测 pollStatus（它和页面绑得太紧），这一组是新加的；只有最后一条「换站点 页面上原来那个站点的东西都清掉」
// 对应旧单测分段 17 的同名断言。时间是假的，请求停在路上等用例放行。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { summarizeSiteHealth } from '../../src/domain/status.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useLogStore } from '../../src/stores/logStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const OTHER = 'http://10.0.0.9:8600';
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const snapshot = (seq: number, extra: Record<string, unknown> = {}) => ({
  schema: 1, seq, instance: 'i1', generated_at: new Date().toISOString(), elapsed_ms: 12,
  project: { name: 'PLANT-A' }, stack: { root: 'D:/aios', version: '0.4.0' }, agent_version: '1.4.0',
  services: [{ name: 'backend', title: '后端', state: 'ok', pid: 10 }], ...extra
});

type Held = { url: string; method: string; answer: (v: unknown) => void; fail: (e: unknown) => void };
let held: Held[];
let sent: string[];
/** 写请求连请求体一起记：「方法 地址 请求体」 */
let wrote: string[];
/** 用例自己定某个请求怎么答；返回 undefined 就按下面的缺省答法 */
let answerFor: ((method: string, url: string) => unknown) | null;

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  history.replaceState(null, '', '/');
  held = [];
  sent = [];
  wrote = [];
  answerFor = null;
  // 状态请求停在路上等用例答；别的请求马上答
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    const method = String((o && o.method) || 'GET');
    sent.push(method + ' ' + url);
    if (method !== 'GET') wrote.push(`${method} ${url} ${o && typeof o.body === 'string' ? o.body : ''}`);
    const own = answerFor ? answerFor(method, url) : undefined;
    if (own !== undefined) return own;
    const path = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    if (/\/status$/.test(path) && !url.includes('summary=1')) {
      return new Promise((answer, fail) => held.push({ url, method, answer, fail }));
    }
    if (/\/info$/.test(path)) return Promise.resolve(json({ schema: 1, caps: [] }));
    return Promise.resolve(json({}));
  });
  setActivePinia(createPinia());
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function open() {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  fleet.onTargetSwitch(status.targetHooks);
  const toasts = () => ui.toasts.map((t) => t.kind + '|' + t.text).join();
  return { ui, fleet, status, toasts };
}
/** 让已经就绪的异步步骤跑完 */
const settle = () => vi.advanceTimersByTimeAsync(0);
/** 答最早那个停在路上的状态请求 */
async function reply(body: unknown, status = 200): Promise<void> {
  const h = held.shift();
  if (!h) throw new Error('没有停在路上的状态请求');
  h.answer(json(body, status));
  await settle();
}

describe('状态轮询', () => {
  it('跨站点摘要也不能把旧、缺失时间或失败的样本说成正常', () => {
    const green = snapshot(1);
    const check = (extra: Record<string, unknown>) => summarizeSiteHealth({ ...green, ...extra }, {}).health;
    expect(check({})).toBe('ok');
    expect(check({ generated_at: new Date(Date.now() - 16000).toISOString() })).toBe('warn');
    expect(check({ generated_at: '' })).toBe('warn');
    expect(check({ sample_health: { id: 2, age_ms: 200, consecutive_failures: 1 } })).toBe('warn');
  });
  it('第一份状态到了：记下来，连接算正常；下一轮带着序号去问', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    const first = held[0].url;
    await reply(snapshot(5));
    const now = [status.lastStatus.seq, status.connNow, status.connView.text.slice(0, 4), status.connView.tip.includes('代理这次采集用了 12 毫秒')].join('|');
    await vi.advanceTimersByTimeAsync(400);
    expect([first, now, held[0].url].join(' / ')).toBe('/v1/status / 5|ok|更新于 |true / /v1/status?since=5');
  });

  it('没有变化（304）：数据不换，连接照样算正常', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    await vi.advanceTimersByTimeAsync(400);
    const before = status.lastStatus;
    await reply({}, 304);
    expect([status.lastStatus === before, status.connNow, status.conn.fails].join('|')).toBe('true|ok|0');
  });

  it('304 和不同 seq 的复用样本均不续采样时间；老代理按 generated_at 去重，实际恢复才重新画点', async () => {
    const { status, ui } = open();
    status.restartStatusPoll();
    await settle();
    const first = snapshot(1);
    await reply(first);
    const n = status.hist.length;
    expect(n).toBe(1);
    await vi.advanceTimersByTimeAsync(9000);
    await reply({ ...first, seq: 2 });
    status.tick();
    expect(status.hist.length).toBe(n);
    await vi.advanceTimersByTimeAsync(8000);
    await reply({}, 304);
    ui.tick();
    status.tick();
    expect(status.connNow).toBe('ok');
    expect(status.connView.text).toBe('采样过期');
    expect(status.ctx?.o.word).toBe('状态未知');
    expect(status.activeSiteInfo?.health).not.toBe('ok');
    expect(status.hist.length).toBe(n);
    await vi.advanceTimersByTimeAsync(400);
    await reply(snapshot(3));
    expect(status.ctx?.o.key).not.toBe('stale');
    expect(status.hist.length).toBe(n + 1);
  });

  it('代理报告由单调时钟算出的年龄、失败及恢复；发布 seq 不等于采样编号', async () => {
    const { status, ui } = open();
    status.restartStatusPoll();
    await settle();
    const body = (seq: number, id: number, age: number, fails: number) => snapshot(seq, {
      // 服务器墙钟与浏览器不同也不影响新协议。
      generated_at: '2020-01-01T00:00:00Z',
      sample_health: { id, age_ms: age, consecutive_failures: fails }
    });
    await reply(body(1, 1, 20000, 0));
    expect([status.connNow, status.ctx?.o.key, status.hist.length]).toEqual(['ok', 'stale', 0]);
    await vi.advanceTimersByTimeAsync(400);
    await reply(body(2, 2, 0, 0));
    expect(status.hist.length).toBe(1);
    await vi.advanceTimersByTimeAsync(400);
    await reply(body(3, 2, 400, 2));
    expect(status.connView.alertText).toContain('连续失败 2 次');
    expect(status.ctx?.o.key).toBe('stale');
    const n = status.hist.length;
    await vi.advanceTimersByTimeAsync(16000);
    await reply({}, 304);
    ui.tick();
    status.tick();
    expect(status.hist.length).toBe(n);
    await vi.advanceTimersByTimeAsync(400);
    await reply(body(4, 3, 0, 0));
    expect(status.connView.alertOn).toBe(false);
    expect(status.ctx?.o.key).not.toBe('stale');
    expect(status.hist.length).toBe(n + 1);
  });

  it('一轮答复回来才发下一轮，不会重叠', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await vi.advanceTimersByTimeAsync(60000);
    expect(held.length).toBe(1);
  });

  it('代理重启了（instance 变了）：说一声，重新读代理信息，序号跟着新的走', async () => {
    const { status, toasts } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    await vi.advanceTimersByTimeAsync(400);
    const infoBefore = sent.filter((s) => s === 'GET /v1/info').length;
    await reply(snapshot(1, { instance: 'i2' }));
    await vi.advanceTimersByTimeAsync(400);
    expect([toasts(), sent.filter((s) => s === 'GET /v1/info').length - infoBefore, held[0].url].join(' / ')).toBe('info|代理已重启，正在重新同步状态与日志 / 1 / /v1/status?since=1');
  });

  it('答复的格式或协议版本不认识：算一次失败，原因写明', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    await reply({ schema: 2, services: [] });
    expect([status.conn.fails, status.conn.lastErr, status.lastStatus].join('|')).toBe('1|代理返回的内容或协议版本不兼容（需要 schema = 1）|');
  });
});

describe('连接状态', () => {
  it('连不上：连着两次失败算拿不到状态，告警条写明原因；再通了就恢复', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    held.shift()!.fail(new TypeError('Failed to fetch'));
    await settle();
    const once = [status.connNow, status.conn.fails, status.connView.alertOn].join(':');
    // 失败一次等 2.5 秒再试
    await vi.advanceTimersByTimeAsync(2500);
    held.shift()!.fail(new TypeError('Failed to fetch'));
    await settle();
    const twice = [status.connNow, status.connView.text, status.connView.alertText, status.connView.alertBtn, status.connView.wrapError].join(':');
    await vi.advanceTimersByTimeAsync(3500);
    await reply(snapshot(7));
    expect([once, twice, status.connNow + ':' + status.connView.alertOn].join(' / ')).toBe('loading:1:false / error:拿不到状态:拿不到状态：连不上 10.0.0.5:8600。:重试:false / ok:false');
  });

  it('15 秒没有收到回应：算过期，写「几秒前」，整页标成过期；这些随每秒的时刻重算', async () => {
    const { status, ui } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    const fresh = status.connNow;
    await vi.advanceTimersByTimeAsync(16000);
    // 没到下一次跳秒不重算（标签页在后台时就是这样），跳了才变
    const untilTick = status.connNow;
    ui.tick();
    const a = [status.connNow, status.connView.text, status.connView.wrapStale].join(':');
    await vi.advanceTimersByTimeAsync(4000);
    ui.tick();
    expect([fresh, untilTick, a, status.connView.text].join(' / ')).toBe('ok / ok / stale:16 秒前:true / 20 秒前');
  });

  it('当前站点好不好：和结论栏同一个判定；还没读到状态、拿不到状态时不给', async () => {
    const { status } = open();
    const none = status.activeSiteInfo;
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5, { services: [{ name: 'backend', state: 'ok', pid: 1 }, { name: 'frontend', state: 'bad', pid: 0, reason_code: 'not_running' }] }));
    const some = JSON.stringify(status.activeSiteInfo);
    status.needsToken = true;
    expect([none, some, status.activeSiteInfo].join(' / ')).toBe(' / {"health":"bad","word":"1/2","full":"部分异常 1/2","name":"PLANT-A"} / ');
  });

  it('本机时钟和服务器差得多（超过 90 秒）才记时差', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5, { generated_at: new Date(Date.now() - 30000).toISOString() }));
    const small = status.clockOffset;
    await vi.advanceTimersByTimeAsync(400);
    await reply(snapshot(6, { generated_at: new Date(Date.now() - 200000).toISOString() }));
    expect([small, Math.round(status.clockOffset / 1000)].join('|')).toBe('0|200');
  });
});

describe('没登录', () => {
  it('状态请求被 401 拒绝：记下要登录、弹登录框说明原因、轮询停住；登录以后从头同步', async () => {
    const { status, ui } = open();
    status.restartStatusPoll();
    await settle();
    await reply({}, 401);
    const denied = [status.needsToken, status.connNow, status.connView.text, status.connView.alertText, status.connView.alertBtn, ui.isModalOpen('token-modal'), ui.tokenErr].join(':');
    await vi.advanceTimersByTimeAsync(30000);
    const idle = held.length;
    status.resetAfterLogin();
    status.restartStatusPoll();
    await settle();
    expect([denied, idle, held.map((h) => h.url).join(), status.needsToken].join(' / '))
      .toBe('true:token:需要令牌:拿不到状态：这台服务器要访问令牌。:输入令牌…:true:请先使用账号密码登录（默认 admin / admin） / 0 / /v1/status / false');
  });

  it('告警条上的按钮：要登录时打开登录框（不带报错文字），否则马上重试', async () => {
    const { status, ui } = open();
    status.needsToken = true;
    ui.tokenErr = '旧的';
    status.retryNow();
    const asked = [ui.isModalOpen('token-modal'), ui.tokenErr, held.length].join(':');
    status.needsToken = false;
    status.retryNow();
    await settle();
    expect([asked, held.length].join(' / ')).toBe('true::0 / 1');
  });

  it('立即刷新：POST /v1/refresh，发不出去或被拒绝都不提示', async () => {
    const { status, ui } = open();
    await status.refreshNow();
    vi.stubGlobal('fetch', () => Promise.reject(new TypeError('Failed to fetch')));
    await status.refreshNow();
    vi.stubGlobal('fetch', () => Promise.resolve(json({}, 401)));
    await status.refreshNow();
    expect([sent.join(), ui.toasts.length, ui.isModalOpen('token-modal')].join(' / ')).toBe('POST /v1/refresh / 0 / false');
  });
});

describe('切换目标', () => {
  it('切换后迟到的答复被丢弃：旧服务器的状态不会画到新服务器上，新服务器自己重新问', async () => {
    const { status, fleet } = open();
    status.restartStatusPoll();
    await settle();
    const old = held.shift()!;
    fleet.switchTarget(OTHER);
    await settle();
    // 旧服务器的答复这时才到
    old.answer(json(snapshot(9, { project: { name: 'OLD' } })));
    await settle();
    const afterLate = [status.lastStatus, status.connNow].join(':');
    const asked = held.map((h) => h.url).join();
    await reply(snapshot(2, { project: { name: 'NEW' } }));
    expect([afterLate, asked, status.lastStatus.project.name, sent.includes('POST ' + OTHER + '/v1/refresh')].join(' / ')).toBe(':loading / ' + OTHER + '/v1/status / NEW / true');
  });

  it('换站点以后迟到的答复也丢弃，新的请求路径带着站点', async () => {
    const { status, fleet } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    await vi.advanceTimersByTimeAsync(400);
    const old = held.shift()!;
    fleet.switchTarget('', undefined, 'PLANT-B');
    await settle();
    old.answer(json(snapshot(6, { project: { name: 'OLD' } })));
    await settle();
    expect([status.lastStatus, held.map((h) => h.url).join(), sent.includes('POST /v1/sites/PLANT-B/refresh')].join(' / ')).toBe(' / /v1/sites/PLANT-B/status / true');
  });

  it('换站点 页面上原来那个站点的东西都清掉', async () => {
    const { status, fleet } = open();
    const jobs = useJobsStore();
    fleet.onTargetSwitch({ resetForTarget: jobs.resetForTarget });
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    fleet.agentInfo = { schema: 1 };
    jobs.myJobs.add('1');
    status.needsToken = true;
    fleet.switchTarget('', undefined, 'PLANT-B');
    await settle();
    // 序号从头来：新的请求不带 since
    expect([held[0].url, status.lastStatus, fleet.agentInfo, jobs.myJobs.size, status.needsToken].join('|')).toBe('/v1/sites/PLANT-B/status|||0|false');
  });

  it('正看着的站点不在了：说明原因，回到默认站点，轮询对着默认站点重起', async () => {
    const { status, fleet, toasts } = open();
    fleet.switchTarget('', undefined, 'PLANT-B');
    await settle();
    await reply({ schema: 1, error: 'site_not_found', message: '这台机器上没有叫「PLANT-B」的站点' }, 404);
    expect([toasts(), fleet.curSite, held.map((h) => h.url).join(), status.conn.fails].join(' / ')).toBe('warn|这台机器上没有叫「PLANT-B」的站点。已回到默认站点 /  / /v1/status / 0');
  });
});

// ── M2：历史、问题与结论、通知、服务动作、增量同步开关、服务守护 ──
// 带「旧单测」字样的几组是 tests/web-unit.js 分段 7、20、21 的同名断言：旧的用假的 toast / api / actErrText 顶替全局函数，
// 这里走真的 store，所以提示文字是真实的说法（中文和英文之间带空格）。

const urls = { backend: 'http://10.0.0.5:8022/', rs_server: 'http://10.0.0.5:9098/' };
const rsSvc = (state: string, extra?: Record<string, unknown>) => Object.assign({ name: 'rs_server', title: 'rs-server', state, enabled: true }, extra || {});
const WD_INFO = { schema: 1, caps: ['jobs.v1', 'watchdog.v1'] };

/** 不经轮询，直接放进一份状态，连接算正常 */
function seed(st: Record<string, unknown>): void {
  const status = useStatusStore();
  status.acceptSnapshot({ generated_at: new Date().toISOString(), ...st });
  status.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
}
/** 说过的话：「种类:文字」 */
const said = () => useUiStore().toasts.map((t) => t.kind + ':' + t.text).join(' / ');
/** 发过的写请求；「让代理马上检查一遍」写成「刷新」 */
const calls = () => wrote.map((w) => (w === 'POST /v1/refresh {}' ? '刷新' : w)).join(' / ');

describe('服务行直达 rs-plant（旧单测分段 7）', () => {
  function withOpen() {
    const opened: { u: string; f: string }[] = [];
    vi.stubGlobal('open', (u: string, _t: string, f: string) => { opened.push({ u, f }); return null; });
    return opened;
  }
  it('openServiceWeb rs_server 正常：直接打开 rs-server 地址', () => {
    const { status } = open();
    const opened = withOpen();
    seed({ urls, services: [rsSvc('ok', { port: 9098 })] });
    status.openServiceWeb('rs_server', true);
    expect(opened.map((o) => o.u + ' ' + o.f).join()).toBe('http://10.0.0.5:9098/ noopener,noreferrer');
  });
  it('openServiceWeb rs_server 正常：同步切到 rs_server 日志', () => {
    const { status } = open();
    withOpen();
    seed({ urls, services: [rsSvc('ok', { port: 9098 })] });
    const before = useLogStore().logSource;
    status.openServiceWeb('rs_server', true);
    expect(before + '>' + useLogStore().logSource).toBe('backend>rs_server');
  });
  it('openServiceWeb rs_server 停止：不打开窗口并提示原因', () => {
    const { status } = open();
    const opened = withOpen();
    seed({ urls, services: [rsSvc('stopped', { port: 9098 })] });
    status.openServiceWeb('rs_server', true);
    expect([opened.length, said()].join(' | ')).toBe('0 | warn:rs-server 没在跑，起好后才能打开');
  });
  it('没启用的服务、还没起好的别的服务、地址不安全：都不打开，各说各的原因；不带「顺手换日志」时日志来源不动', () => {
    const { status } = open();
    const opened = withOpen();
    seed({ urls: { frontend: 'javascript:alert(1)' }, services: [rsSvc('disabled', { enabled: false }), { name: 'backend', title: '后端', state: 'waiting', pid: 4 }, { name: 'frontend', title: '前端', state: 'ok', pid: 5, port: 0 }] });
    status.openServiceWeb('rs_server');
    status.openServiceWeb('backend');
    status.openServiceWeb('nothing');
    expect([opened.length, said(), useLogStore().logSource].join(' | ')).toBe('0 | info:rs-server 未启用 / warn:后端 还没起好，起好后才能打开 / info:nothing 未启用 | backend');
  });
  it('右上角「打开网页」：打开前端；状态里没给前端的地址就按它的端口，连端口都没有按 3100', () => {
    const { status } = open();
    const opened = withOpen();
    seed({ urls: { frontend: 'http://10.0.0.5:8088/' }, services: [] });
    status.openFrontend();
    seed({ urls: {}, services: [{ name: 'frontend', port: 8089 }] });
    status.openFrontend();
    seed({ urls: {}, services: [] });
    status.openFrontend();
    expect(opened.map((o) => o.u).join(' ')).toBe('http://10.0.0.5:8088/ http://10.0.0.5:8089/ http://10.0.0.5:3100/');
  });
});

describe('服务守护（规范 045）：开关和恢复发什么请求（旧单测分段 21）', () => {
  const snap = (enabled: boolean) => ({ services: [rsSvc('ok')], watchdog: { enabled, services: [] } });

  it('守护开关 开着点一下发关、关着点一下发开，发完刷新', async () => {
    const { status, fleet } = open();
    fleet.agentInfo = WD_INFO;
    seed(snap(true));
    await status.toggleWatchdog();
    seed(snap(false));
    await status.toggleWatchdog();
    expect(calls()).toBe('PUT /v1/watchdog {"enabled":false} / 刷新 / PUT /v1/watchdog {"enabled":true} / 刷新');
  });
  it('守护开关 状态里没有守护：不发请求', async () => {
    const { status, fleet } = open();
    fleet.agentInfo = WD_INFO;
    seed({ services: [] });
    await status.toggleWatchdog();
    // 代理不会守护（不报 watchdog.v1）时也一样不发
    fleet.agentInfo = { schema: 1, caps: [] };
    seed(snap(true));
    await status.toggleWatchdog();
    expect(wrote.length).toBe(0);
  });
  it('守护恢复 发 POST /v1/watchdog/resume 带服务名，说一声再刷新', async () => {
    const { status } = open();
    seed(snap(true));
    await status.resumeWatchdog('rs_server');
    expect(calls() + ' | ' + said()).toBe('POST /v1/watchdog/resume {"service":"rs_server"} / 刷新 | ok:rs-server 恢复自动重启了：进程不在时接着替它起');
  });
  it('守护 出错照实说', async () => {
    const { status, fleet } = open();
    fleet.agentInfo = WD_INFO;
    answerFor = (_m, url) => (url.includes('/v1/watchdog') ? Promise.resolve(json({}, 500)) : undefined);
    seed(snap(true));
    await status.toggleWatchdog();
    await status.resumeWatchdog('rs_server');
    expect(said() + ' | ' + calls()).toBe('bad:关掉自动重启没做成：服务器返回 HTTP 500 / bad:恢复 rs-server 的自动重启没做成：服务器返回 HTTP 500 | PUT /v1/watchdog {"enabled":false} / POST /v1/watchdog/resume {"service":"rs_server"}');
  });
  it('守护 401 不另外说（填令牌的框已经弹出来）', async () => {
    const { status, fleet, ui } = open();
    fleet.agentInfo = WD_INFO;
    answerFor = (_m, url) => (url.includes('/v1/watchdog') ? Promise.resolve(json({}, 401)) : undefined);
    seed(snap(true));
    await status.toggleWatchdog();
    await status.resumeWatchdog('rs_server');
    expect([ui.toasts.length, ui.isModalOpen('token-modal'), calls().includes('刷新')].join()).toBe('0,true,false');
  });
  it('守护 回话前切了服务器：不说也不刷新', async () => {
    const { status, fleet, ui } = open();
    // 答复还在路上时目标换了：纪元加一
    answerFor = (_m, url) => {
      if (!url.includes('/v1/watchdog/resume')) return undefined;
      fleet.epoch++;
      return Promise.resolve(json({}));
    };
    seed(snap(true));
    await status.resumeWatchdog('rs_server');
    expect(wrote.map((w) => w.split(' ').slice(0, 2).join(' ')).join(' / ') + ' | ' + ui.toasts.length).toBe('POST /v1/watchdog/resume | 0');
  });
});

describe('问题与结论', () => {
  const down = { name: 'backend', title: '后端', state: 'bad', pid: 0, reason_code: 'not_running', enabled: true };
  const fine = { name: 'database', title: '数据库', state: 'ok', pid: 3, enabled: true };

  it('问题条 主按钮切到 queue', () => {
    const { status, ui } = open();
    seed({ services: [], guard: {}, host: {}, drift: [], jobs_summary: { failures_24h: [{ dbnum: 9, message: '写库失败', at: '2026-11-20T16:00:00+08:00' }], done_24h: { failed: 4, ok: 1 } } });
    const fails = status.ctx!.problems.find((p) => p.key === 'fails')!;
    status.runAct(fails.act);
    expect(fails.act!.label + '>' + ui.curView).toBe('看增量任务>queue');
  });
  it('还没拿到过状态：没有上下文；拿到以后给出结论和问题，最要紧的排第一', () => {
    const { status } = open();
    const none = status.ctx;
    seed({ services: [down, fine], guard: {}, host: {}, drift: [{ key: 'a.b', want: 1, have: 2 }] });
    const c = status.ctx!;
    expect([none, c.o.key, c.o.word, c.o.count, c.problems.map((p) => p.key).join(), c.problems[0].act!.kind, c.busy, c.down].join(' | '))
      .toBe(' | partial | 部分异常 | 1/2 | svc:backend,drift | restart-service | false | false');
  });
  it('面板有任务在跑：算忙着，说正在跑什么；别处占着启停的锁也算忙着，说谁在跑', () => {
    const { status } = open();
    seed({ services: [fine], job: { id: 3, kind: 'restart', service: 'backend', label: '重启rs-server', state: 'running' } });
    const a = [status.ctx!.busy, status.ctx!.busyTip, status.ctx!.o.key, !!status.ctx!.extLock].join(':');
    seed({ services: [fine], lock: { held: true, command: 'stack up', pid: 4242 } });
    const b = [status.ctx!.busy, status.ctx!.busyTip, status.ctx!.o.key, !!status.ctx!.job].join(':');
    expect(a + ' / ' + b).toBe('true:正在跑：重启 rs-server:starting:false / true:另一个 stack up 在跑（进程号 4242）:starting:false');
  });
  it('拿不到状态、要登录：页面上留着上一份，结论换成「拿不到状态」「需要访问令牌」，当前站点好不好不给', () => {
    const { status } = open();
    seed({ services: [fine] });
    status.conn = { ...status.conn, fails: 2 };
    const err = [status.ctx!.down, status.ctx!.o.key, status.ctx!.o.word, status.ctx!.o.tone].join(':');
    status.needsToken = true;
    expect([err, status.ctx!.o.word + ':' + status.ctx!.o.icon + ':' + status.ctx!.o.tone, status.activeSiteInfo].join(' / ')).toBe('true:error:拿不到状态:bad / 需要访问令牌:key:warn / ');
  });
  it('自检说过不能启动：问题里多一项「自检有几项没过」，按钮去看那次自检的结果', () => {
    const { status, ui } = open();
    const jobs = useJobsStore();
    seed({ services: [fine] });
    jobs.doctorFinding = { jobId: 12, n: 3 };
    const p = status.ctx!.problems.find((x) => x.key === 'doctor')!;
    status.runAct(p.act);
    expect([p.text, p.act!.label, ui.curView, jobs.selectedJobId].join(' | ')).toBe('自检有 3 项没过 | 看自检结果 | jobs | 12');
  });
  it('按钮是打开一个地址的：安全的在新标签页打开，不安全的不开并说明', () => {
    const { status } = open();
    const opened: string[] = [];
    vi.stubGlobal('open', (u: string) => { opened.push(u); return null; });
    status.runAct({ label: '打开 plant-ui', href: 'http://10.0.0.5:9098/' });
    status.runAct({ label: '坏的', href: 'javascript:alert(1)' });
    status.runAct(null);
    expect(opened.join() + ' | ' + said()).toBe('http://10.0.0.5:9098/ | bad:链接地址不安全或无效');
  });
});

describe('近 15 分钟的历史', () => {
  beforeEach(() => sessionStorage.clear());

  it('收到状态就采第一个点，之后满 5 秒才再采；连接不正常时不采', async () => {
    const { status } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    const first = status.hist.length;
    await vi.advanceTimersByTimeAsync(3000);
    status.tick();
    const early = status.hist.length;
    await vi.advanceTimersByTimeAsync(2000);
    status.tick();
    expect(status.hist.length).toBe(1); // 时间流逝不能造一个趋势点
    await reply(snapshot(6)); // 真正到了一份新样本
    const later = status.hist.length;
    status.needsToken = true;
    await vi.advanceTimersByTimeAsync(6000);
    status.tick();
    expect([first, early, later, status.hist.length, status.hist[1].t - status.hist[0].t].join()).toBe('1,1,2,2,5000');
  });
  it('存进 sessionStorage，每台服务器、每个站点各存各的；切换目标时先存旧的、再读新的，切回来曲线接得上', async () => {
    const { status, fleet } = open();
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5));
    await vi.advanceTimersByTimeAsync(5000);
    await reply(snapshot(6));
    fleet.switchTarget('', undefined, 'PLANT-B');
    await settle();
    const onB = status.hist.length;
    const keys = Array.from({ length: sessionStorage.length }, (_, i) => sessionStorage.key(i)).sort().join();
    fleet.switchTarget('', undefined, '');
    await settle();
    expect([onB, keys, status.hist.length].join(' | ')).toBe('0 | aios_dash_hist:local | 2');
  });
});

describe('通知', () => {
  const notices = (list: unknown[], next: number) => Promise.resolve(json({ schema: 1, notices: list, next }));

  it('打开页面时已有的通知只收进列表不弹；之后新来的逐条说一声，按种类分颜色', async () => {
    const { status } = open();
    let batch = 0;
    answerFor = (_m, url) => {
      if (!url.includes('/v1/notices')) return undefined;
      batch++;
      return batch === 1
        ? notices([{ n: 1, kind: 'warning', title: '旧的', message: '' }], 1)
        : notices([{ n: 2, kind: 'error', title: '自动重启失败', message: 'rs-server 没起来' }, { n: 3, kind: 'success', title: '起好了' }], 3);
    };
    status.restartStatusPoll();
    await settle();
    await reply(snapshot(5, { notice_seq: 1 }));
    const seeded = [status.recentNotices.length, said()].join(':');
    await vi.advanceTimersByTimeAsync(400);
    await reply(snapshot(6, { notice_seq: 3 }));
    expect([seeded, status.recentNotices.map((n) => n.n).join(), said(), sent.filter((s) => s.includes('/v1/notices')).join()].join(' | '))
      .toBe('1: | 1,2,3 | bad:自动重启失败：rs-server 没起来 / ok:起好了 | GET /v1/notices?after=0&max=50,GET /v1/notices?after=1&max=50');
  });
});

describe('服务动作与增量同步开关', () => {
  const backend = (extra: Record<string, unknown>) => Object.assign({ name: 'backend', title: '后端', enabled: true }, extra);
  const jobsSent = () => wrote.filter((w) => w.startsWith('POST /v1/jobs ')).map((w) => { const b = JSON.parse(w.slice('POST /v1/jobs '.length)); return `${b.kind} ${JSON.stringify(b.args)} ${b.confirm}`; }).join(' / ');

  it('增量同步开关：开着点一下暂停、暂停着点一下恢复，发完刷新；后端还没应答时说一声；后端没在跑时不发', async () => {
    const { status } = open();
    seed({ services: [], backend: { queue_paused: false } });
    await status.toggleQueue();
    answerFor = (_m, url) => (url.includes('/v1/queue/') ? Promise.resolve(json({ pending: true })) : undefined);
    seed({ services: [], backend: { queue_paused: true } });
    await status.toggleQueue();
    seed({ services: [] });
    await status.toggleQueue();
    expect(calls() + ' | ' + said()).toBe('POST /v1/queue/pause {} / 刷新 / POST /v1/queue/resume {} / 刷新 | info:已经请求恢复增量同步，后端应答后生效');
  });
  it('重启一个服务：好好跑着的先问一句，已经坏了或停着的直接重启；有进程在才带「确认过」', async () => {
    const { status, ui } = open();
    seed({ services: [backend({ state: 'ok', pid: 7 })] });
    const asking = status.restartSingleService('backend');
    await settle();
    const asked = ui.confirmBox.title + ':' + ui.confirmBox.okLabel + ':' + ui.confirmBox.danger;
    ui.settleConfirm(false);
    await asking;
    const afterNo = wrote.length;
    const again = status.restartSingleService('backend');
    await settle();
    ui.settleConfirm(true);
    await again;
    seed({ services: [backend({ state: 'bad', pid: 0 })] });
    await status.restartSingleService('backend');
    expect([asked, afterNo, jobsSent()].join(' | ')).toBe('重启 后端？:重启:false | 0 | restart {"service":"backend"} true / restart {"service":"backend"} false');
  });
  it('停止一个服务：先问一句（危险操作），确认后下任务，不带强行；后端不支持单独停止时不问、直接说原因', async () => {
    const { status, ui, fleet } = open();
    seed({ services: [backend({ state: 'ok', pid: 7 })] });
    const asking = status.stopSingleService('backend');
    await settle();
    const asked = ui.confirmBox.title + ':' + ui.confirmBox.danger;
    ui.settleConfirm(true);
    await asking;
    fleet.agentInfo = { schema: 1, backend: '真实 stack', caps: [] };
    await status.stopSingleService('backend');
    await status.restartSingleService('backend');
    expect([asked, jobsSent(), ui.isModalOpen('confirm-modal'), ui.toasts.map((t) => t.kind).join()].join(' | '))
      .toBe('停止 后端？:true | stop {"service":"backend","force":false} true | false | bad,bad');
  });
  it('全部停止：先问一句，写明会停掉哪几个、后端还有几个任务在跑；确认后下任务，不带强行', async () => {
    const { status, ui } = open();
    seed({ services: [backend({ state: 'ok', pid: 7 }), { name: 'frontend', title: '前端', state: 'stopped', pid: 0, enabled: true }, { name: 'database', title: '数据库', state: 'waiting', pid: 0, enabled: true }], jobs_summary: { running: 2 } });
    const asking = status.confirmDown();
    await settle();
    const body = ui.confirmBox.body;
    ui.settleConfirm(true);
    await asking;
    expect(body.replace(/^服务器 [^\n]* · 站点 默认站点\n\n/, '') + ' | ' + body.startsWith('服务器 ') + ' | ' + jobsSent()).toBe('会停掉 后端、数据库。停着的时候网页和接口都打不开。\n后端还有 2 个任务在跑，会被打断。 | true | down {"force":false} true');
  });
  it('重新初始化房间模型：先问一句，取消就不发；确认后下任务；拿不到状态时不问也不发', async () => {
    const { status, ui } = open();
    await status.confirmRebuildRooms();
    const deniedOpen = ui.isModalOpen('confirm-modal');
    seed({ services: [backend({ state: 'ok', pid: 7 })] });
    const no = status.confirmRebuildRooms();
    await settle();
    const asked = ui.confirmBox.title + ':' + ui.confirmBox.okLabel;
    ui.settleConfirm(false);
    await no;
    const yes = status.confirmRebuildRooms();
    await settle();
    ui.settleConfirm(true);
    await yes;
    expect(deniedOpen + ' | ' + asked + ' | ' + jobsSent()).toBe('false | 重新初始化房间模型？:重新初始化 | rebuild_rooms {} true');
  });
  it('启动一个服务：直接下任务；从别的机器上打开的面板启动 rs-server，不开等待页，只记下为什么没自动打开', async () => {
    const { status } = open();
    const jobs = useJobsStore();
    const opened: string[] = [];
    vi.stubGlobal('open', (u: string) => { opened.push(u); return null; });
    answerFor = (m, url) => (m === 'POST' && url === '/v1/jobs' ? Promise.resolve(json({ job_id: 31 })) : undefined);
    seed({ services: [rsSvc('stopped')] });
    await status.startSingleService('backend');
    await status.startSingleService('rs_server');
    const p = jobs.plantUiPending.get('31');
    expect([jobsSent(), opened.length, jobs.plantUiPending.size, p && p.tab, /别的机器/.test(String(p && p.blocker))].join(' | '))
      .toBe('start {"service":"backend"} false / start {"service":"rs_server"} false | 0 | 1 |  | true');
  });
});
