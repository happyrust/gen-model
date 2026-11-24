// statusStore 的用例：状态长轮询、连接状态、登录、站点不在了，以及 M1 出口要的「切换目标后迟到的答复被丢弃」。
// 旧单测没有直接测 pollStatus（它和页面绑得太紧），这一组是新加的；只有最后一条「换站点 页面上原来那个站点的东西都清掉」
// 对应旧单测分段 17 的同名断言。时间是假的，请求停在路上等用例放行。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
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

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  history.replaceState(null, '', '/');
  held = [];
  sent = [];
  // 状态请求停在路上等用例答；别的请求马上答
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    const method = String((o && o.method) || 'GET');
    sent.push(method + ' ' + url);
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
