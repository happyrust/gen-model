// jobsStore 的用例。
// 下任务（M1）：前三条移植自旧单测 tests/web-unit.js 分段 15（下任务收到 401），用例名和期望值照抄；后面几条是新加的。
// 任务盯守、任务记录、任务输出（M2）：「startedPlantUiAct …」五条移植自分段 5，其余是新加的（旧单测没有直接测 onJobFinished 这一组）。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: () => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json({ job_id: 7 });
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o }); return answer(); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

function open() {
  const ui = useUiStore();
  const jobs = useJobsStore();
  const last = () => { const t = ui.toasts[ui.toasts.length - 1]; return t ? t.kind + '|' + t.text : ''; };
  return { ui, jobs, last };
}

describe('下任务收到 401：带了令牌是令牌不对，没带是没填令牌，两种说法不混', () => {
  beforeEach(() => { answer = () => json({}, 401); });

  it('下任务 401、带了令牌：不当成功', async () => {
    localStorage.setItem('aios_agent_token', 'tok');
    const { jobs } = open();
    expect(await jobs.runJob('init', {})).toBe(null);
  });
  it('下任务 401、带了令牌：说令牌不对，不说没带令牌', async () => {
    localStorage.setItem('aios_agent_token', 'tok');
    const { jobs, last } = open();
    await jobs.runJob('init', {});
    expect(last()).toBe('bad|生成模型没做成：令牌无效或已过期，请重新输入令牌');
  });
  it('下任务 401、没带令牌：说写操作要带令牌、令牌在哪', async () => {
    const { jobs, last } = open();
    await jobs.runJob('rebuild_rooms', {});
    expect(/^bad\|重新初始化房间模型没做成：没有填令牌，写操作要带令牌（run\\gui\\agent\.token/.test(last())).toBe(true);
  });
});

describe('任务名（domain/status.js 的 JOB_NAME）', () => {
  it('重新初始化必备数据（reinit_meta，ADR-108）：没做成的消息条写任务名，不写代号', async () => {
    answer = () => json({ error: 'busy', message: '另一个任务正在跑' }, 409);
    const { jobs, last } = open();
    await jobs.runJob('reinit_meta', { dbnums: [8191] }, true);
    expect(last()).toBe('bad|重新初始化必备数据没做成：另一个任务正在跑');
  });
});

describe('下任务', () => {
  it('成功：发 POST /v1/jobs，带任务种类、参数、是否已确认；记下这是自己下的任务', async () => {
    const { jobs, ui } = open();
    const res = await jobs.runJob('stop', { service: 'backend', force: false }, true);
    expect([sent[0].url, sent[0].o.method, sent[0].o.body, res.job_id, [...jobs.myJobs].join(), ui.toasts.length].join(' | '))
      .toBe('/v1/jobs | POST | {"kind":"stop","args":{"service":"backend","force":false},"confirm":true,"note":"web-dashboard"} | 7 | 7 | 0');
  });
  it('参数和确认都没给：参数是空对象，没有确认', async () => {
    const { jobs } = open();
    await jobs.runJob('doctor');
    expect(sent[0].o.body).toBe('{"kind":"doctor","args":{},"confirm":false,"note":"web-dashboard"}');
  });
  it('被拒绝：说清是哪个操作、哪个服务（用状态里的中文名）、代理说的原因', async () => {
    const { jobs, last } = open();
    useStatusStore().lastStatus = { services: [{ name: 'rs_server', title: 'rs-server' }] };
    answer = () => json({ error: 'busy', message: '另一个任务正在跑' }, 409);
    const res = await jobs.runJob('restart', { service: 'rs_server' });
    expect([res, last()].join(' / ')).toBe(' / bad|重启 rs-server 没做成：另一个任务正在跑');
  });
  it('连不上：说连不上哪一台；代理没给原因时写状态码', async () => {
    const { jobs, last } = open();
    answer = () => { throw new TypeError('Failed to fetch'); };
    await jobs.runJob('up');
    const a = last();
    answer = () => json({}, 502);
    await jobs.runJob('up');
    expect([a, last()].join(' / ')).toBe('bad|一键启动没做成：连不上 10.0.0.5:8600 / bad|一键启动没做成：服务器返回 HTTP 502');
  });
  it('等答复的时候换了服务器或站点：不当成功，也不提示', async () => {
    const { jobs, ui } = open();
    let release!: () => void;
    answer = () => new Promise((r) => { release = () => r(json({ job_id: 9 })); });
    const p = jobs.runJob('up');
    useFleetStore().switchTarget('http://10.0.0.9:8600');
    release();
    expect([await p, jobs.myJobs.size, ui.toasts.length].join('|')).toBe('|0|0');
  });
});

// ── M2 ──

const urls = { backend: 'http://10.0.0.5:8022/', rs_server: 'http://10.0.0.5:9098/' };
const rsSvc = (state: string, extra?: Record<string, unknown>) => Object.assign({ name: 'rs_server', title: 'rs-server', state, enabled: true }, extra || {});

describe('启动做成以后的「打开 plant-ui」按钮（旧单测分段 5）', () => {
  const act = (j: Record<string, unknown>, st: unknown = { urls, services: [rsSvc('ok')] }) => {
    const { jobs } = open();
    useStatusStore().lastStatus = st;
    return jobs.startedPlantUiAct(j);
  };
  it('startedPlantUiAct 全部启动做成：给按钮', () => expect((act({ kind: 'up' }) || {}).actionLabel).toBe('打开 plant-ui'));
  it('startedPlantUiAct 单独起 rs-server：给按钮', () => expect((act({ kind: 'start', service: 'rs_server' }) || {}).actionLabel).toBe('打开 plant-ui'));
  it('startedPlantUiAct 单独起后端：不给', () => expect(act({ kind: 'start', service: 'backend' })).toBe(undefined));
  it('startedPlantUiAct 停止：不给', () => expect(act({ kind: 'down' })).toBe(undefined));
  it('startedPlantUiAct 没启用 rs-server：不给', () => expect(act({ kind: 'up' }, { urls, services: [rsSvc('disabled', { enabled: false })] })).toBe(undefined));
  it('点这个按钮：在新标签页打开 rs-server 的地址；重启 rs-server 做成也给，参数写在 args 里也认', () => {
    const opened: string[] = [];
    vi.stubGlobal('open', (u: string) => { opened.push(u); return null; });
    const a = act({ kind: 'restart', args: { service: 'rs_server' } });
    a!.onAction!();
    expect(opened.join()).toBe('http://10.0.0.5:9098/');
  });
});

describe('任务盯守、任务记录、任务输出', () => {
  /** 发出去的请求：「方法 地址」，写请求后面跟请求体 */
  let got: string[];
  let route: (method: string, url: string) => unknown;

  beforeEach(() => {
    vi.useFakeTimers();
    got = [];
    route = () => json({});
    vi.stubGlobal('fetch', async (url: string, o?: RequestInit) => {
      const m = String((o && o.method) || 'GET');
      got.push(m + ' ' + url + (o && typeof o.body === 'string' ? ' ' + o.body : ''));
      return route(m, url);
    });
  });
  afterEach(() => vi.useRealTimers());

  const settle = () => vi.advanceTimersByTimeAsync(0);
  const said = () => useUiStore().toasts.map((t) => t.kind + '|' + t.text + (t.actionLabel ? '【' + t.actionLabel + '】' : '')).join(' / ');
  const posted = () => got.filter((g) => g.startsWith('POST /v1/jobs ')).map((g) => { const b = JSON.parse(g.slice('POST /v1/jobs '.length)); return `${b.kind} ${JSON.stringify(b.args)} ${b.confirm}`; }).join(' / ');
  /** 先给一份「起点」，再让一条任务做完。mine：这条任务是这个页面自己下的 */
  async function finish(j: Record<string, unknown>, mine: boolean): Promise<void> {
    const jobs = useJobsStore();
    jobs.noteLastJob({ id: 1, kind: 'up', state: 'done', exit_code: 0 });
    await settle();
    got.length = 0;
    if (mine) jobs.myJobs.add(String(j.id));
    jobs.noteLastJob(j);
    await settle();
  }

  it('第一份状态只记起点（顺便看最近一次自检），不把以前做完的任务当成刚做完；之后最近做完的任务换了一个才算', async () => {
    const { jobs } = open();
    jobs.myJobs.add('5');
    jobs.myJobs.add('6');
    jobs.noteLastJob({ id: 5, kind: 'up', state: 'done', exit_code: 0, message: '一键启动完成' });
    await settle();
    const first = said() + ':' + got.join();
    jobs.noteLastJob({ id: 5, kind: 'up', state: 'done', exit_code: 0, message: '一键启动完成' });
    jobs.noteLastJob(null);
    jobs.noteLastJob({ id: 6, kind: 'down', state: 'done', exit_code: 0, message: '全部停止完成，用时 3.2 秒' });
    await settle();
    expect([first, said(), jobs.myJobs.has('6')].join(' | ')).toBe(':GET /v1/jobs | ok|全部停止完成，用时 3.2 秒 | false');
  });

  it('做成了：自己下的说一声（代理给的话，中文和英文之间补上空格），起的是 rs-server 就带「打开 plant-ui」；别人下的不说；启停以后过 1.5 秒重读版本', async () => {
    open();
    useStatusStore().lastStatus = { urls, services: [rsSvc('ok')] };
    await finish({ id: 7, kind: 'restart', service: 'rs_server', state: 'done', exit_code: 0, message: '重启rs-server完成，用时 2.0 秒' }, true);
    const mine = said();
    useJobsStore().noteLastJob({ id: 8, kind: 'start', service: 'backend', state: 'done', exit_code: 0, message: '启动后端完成' });
    await settle();
    const before = got.filter((g) => g.includes('/v1/services/versions')).length;
    await vi.advanceTimersByTimeAsync(1500);
    expect([mine, said() === mine, before, got.filter((g) => g === 'GET /v1/services/versions').length].join(' | ')).toBe('ok|重启 rs-server 完成，用时 2.0 秒【打开 plant-ui】 | true | 0 | 2');
  });

  it('没做成：谁下的都说，带「看输出」；点了到任务记录页看这条任务', async () => {
    const { ui, jobs } = open();
    await finish({ id: 9, kind: 'up', state: 'done', exit_code: 3, message: '后端没起来' }, false);
    const t = ui.toasts[0];
    t.onAction!();
    await settle();
    expect([said(), ui.curView, jobs.selectedJobId, got.includes('GET /v1/jobs/9')].join(' | ')).toBe('bad|一键启动没做成：后端没起来【看输出】 | jobs | 9 | true');
  });

  it('已取消：自己下的说一声。没收下：有新通知要来时不重复说，没有时自己下的补说一句', async () => {
    open();
    await finish({ id: 11, kind: 'up', state: 'cancelled' }, true);
    const cancelled = said();
    useUiStore().toasts.length = 0;
    const status = useStatusStore();
    status.lastStatus = { services: [], notice_seq: 5 };
    useJobsStore().myJobs.add('12');
    useJobsStore().noteLastJob({ id: 12, kind: 'up', state: 'rejected', message: '另一个任务在跑' });
    await settle();
    const withNotice = said();
    status.lastStatus = { services: [], notice_seq: 0 };
    useJobsStore().myJobs.add('13');
    useJobsStore().noteLastJob({ id: 13, kind: 'up', state: 'rejected', message: '另一个任务在跑' });
    await settle();
    expect([cancelled, withNotice, said()].join(' / ')).toBe('info|一键启动已取消 /  / warn|一键启动未执行：另一个任务在跑');
  });

  it('自检做完：读回结论。不能启动的记下来（首屏据此提醒），这条消息一直留着；能启动的清掉提醒；自己下的才说', async () => {
    const { jobs, ui } = open();
    const doctor = (can: boolean, n: number) => json({ result: { doctor: { can_start: can, problems: new Array(n).fill({}) } } });
    route = (_m, url) => (url === '/v1/jobs/21' ? doctor(false, 2) : url === '/v1/jobs/22' ? doctor(true, 1) : url === '/v1/jobs/23' ? doctor(true, 0) : url === '/v1/jobs/25' ? doctor(false, 4) : json({}));
    await finish({ id: 21, kind: 'doctor', state: 'done', exit_code: 2 }, true);
    const bad = said() + ' ' + JSON.stringify(jobs.doctorFinding);
    await vi.advanceTimersByTimeAsync(60000);
    const still = ui.toasts.length;
    ui.toasts.length = 0;
    jobs.myJobs.add('22');
    jobs.noteLastJob({ id: 22, kind: 'doctor', state: 'done', exit_code: 0 });
    await settle();
    const warn = said() + ' ' + JSON.stringify(jobs.doctorFinding);
    ui.toasts.length = 0;
    jobs.myJobs.add('23');
    jobs.noteLastJob({ id: 23, kind: 'doctor', state: 'done', exit_code: 0 });
    await settle();
    const ok = said();
    ui.toasts.length = 0;
    // 别人下的自检：结论照记，不说
    jobs.noteLastJob({ id: 25, kind: 'doctor', state: 'done', exit_code: 2 });
    await settle();
    expect([bad, still, warn, ok, said() + JSON.stringify(jobs.doctorFinding)].join(' | '))
      .toBe('bad|自检没过：2 项要处理，现在不能启动【看结果】 {"jobId":21,"n":2} | 1 | ok|自检通过，可以启动；另有 1 项要留意【看结果】 null | ok|自检通过，可以启动【看结果】 | {"jobId":25,"n":4}');
  });

  it('自检做完但结论读不回来、或者任务里没有结论：自己下的照实说', async () => {
    const { jobs, ui } = open();
    route = (_m, url) => (url === '/v1/jobs/26' ? json({}, 500) : json({}));
    await finish({ id: 26, kind: 'doctor', state: 'done', exit_code: 0 }, true);
    const lost = said();
    ui.toasts.length = 0;
    jobs.myJobs.add('27');
    jobs.noteLastJob({ id: 27, kind: 'doctor', state: 'done', exit_code: 1, message: '自检程序没跑起来' });
    await settle();
    expect(lost + ' / ' + said()).toBe('bad|自检做完了，结果没读回来【看结果】 / bad|自检程序没跑起来【看结果】');
  });

  it('打开页面时：最近一次自检说不能启动、之后又没有启动成功过，接着提醒；之后启动成功过就不提醒', async () => {
    const failed = { id: 3, kind: 'doctor', state: 'done', result: { doctor: { can_start: false, problems: [1, 2, 3] } } };
    const { jobs } = open();
    route = () => json({ jobs: [{ id: 2, kind: 'up', state: 'done', exit_code: 0 }, failed, { id: 4, kind: 'up', state: 'done', exit_code: 2 }, { id: 5, kind: 'up', state: 'running' }] });
    jobs.noteLastJob(null);
    await settle();
    const remind = JSON.stringify(jobs.doctorFinding);
    setActivePinia(createPinia());
    const fresh = useJobsStore();
    route = () => json({ jobs: [failed, { id: 4, kind: 'restart', state: 'done', exit_code: 0 }] });
    fresh.noteLastJob(null);
    await settle();
    expect(remind + ' | ' + fresh.doctorFinding).toBe('{"jobId":3,"n":3} | null');
  });

  it('全部停止没执行（后端正忙，退出码 6）：自己下的问要不要强行停止，列出后端在做什么；确认后带着强行再下一次', async () => {
    const { ui } = open();
    route = (_m, url) => (url === '/v1/jobs/31' ? json({ busy_reasons: ['库 7997 正在写入', '房间模型在重算'] }) : json({ job_id: 32 }));
    await finish({ id: 31, kind: 'down', state: 'done', exit_code: 6, message: '后端正在忙，什么都没停' }, true);
    const asked = [ui.isModalOpen('confirm-modal'), ui.confirmBox.title, ui.confirmBox.okLabel, ui.confirmBox.danger, ui.confirmBox.body.split('\n\n')[0].replace(/\n/g, '↵')].join(':');
    ui.settleConfirm(true);
    await settle();
    expect([asked, posted(), said()].join(' | ')).toBe('true:后端正在忙，强行停止？:强行停止:true:正在进行：↵• 库 7997 正在写入↵• 房间模型在重算 | down {"force":true} true | ');
  });

  it('停止一个服务没执行：确认后强行停的还是那一个服务；不确认就不停；等人回答的时候换了目标也不停', async () => {
    const { ui } = open();
    const j = (id: number) => ({ id, kind: 'stop', args: { service: 'backend' }, state: 'done', exit_code: 6 });
    await finish(j(41), true);
    ui.settleConfirm(true);
    await settle();
    const yes = posted();
    got.length = 0;
    useJobsStore().myJobs.add('42');
    useJobsStore().noteLastJob(j(42));
    await settle();
    ui.settleConfirm(false);
    await settle();
    useJobsStore().myJobs.add('43');
    useJobsStore().noteLastJob(j(43));
    await settle();
    useFleetStore().epoch++;
    ui.settleConfirm(true);
    await settle();
    expect(yes + ' | ' + posted()).toBe('stop {"service":"backend","force":true} true | ');
  });

  it('别人下的停止没执行：不问，只说一声为什么，带「看输出」', async () => {
    const { ui } = open();
    useStatusStore().lastStatus = { services: [{ name: 'backend', title: '后端' }] };
    route = (_m, url) => (url === '/v1/jobs/51' ? json({ busy_reasons: ['库 7997 正在写入'] }) : json({}, 500));
    await finish({ id: 51, kind: 'stop', service: 'backend', state: 'done', exit_code: 6 }, false);
    const one = said();
    ui.toasts.length = 0;
    // 详情读不到：不列原因，照样说
    useJobsStore().noteLastJob({ id: 52, kind: 'down', state: 'done', exit_code: 6 });
    await settle();
    expect([one, said(), ui.isModalOpen('confirm-modal')].join(' | ')).toBe('bad|停止 后端未执行（后端正在忙：库 7997 正在写入）【看输出】 | bad|全部停止未执行（后端正在忙）【看输出】 | false');
  });

  it('新建站点的任务完了（成没成都一样）：这台服务器上有哪些站点重读一遍', async () => {
    open();
    useFleetStore().agentInfo = { schema: 1, caps: ['sites.v1'] };
    await finish({ id: 61, kind: 'create_site', state: 'done', exit_code: 1, message: '端口被占' }, false);
    expect(got.includes('GET /v1/sites')).toBe(true);
  });

  it('任务记录：编号大的在前；用时取起止时刻，在跑的算到现在，没开始的写「—」；「开始」一列没开始的写排队时刻；结果依次取任务的话、结果里的话、升级结果里的话', async () => {
    const { jobs } = open();
    vi.setSystemTime(new Date('2026-11-25T10:00:30+08:00'));
    route = () => json({ jobs: [
      { id: 1, kind: 'up', state: 'done', exit_code: 0, started_at: '2026-11-25T09:00:00+08:00', finished_at: '2026-11-25T09:00:08.500+08:00', message: '一键启动完成，用时8.5秒' },
      { id: 3, kind: 'restart', label: '重启rs-server', state: 'running', started_at: '2026-11-25T10:00:00+08:00' },
      { id: 2, kind: 'upgrade', state: 'queued', queued_at: '2026-11-25T09:59:00+08:00', result: { upgrade: { message: '等待停服' } } },
      { id: 4, kind: 'doctor', state: 'done', exit_code: 0, result: { message: '可以启动' } }
    ] });
    await jobs.loadJobs();
    expect(jobs.jobs!.map((r) => [r.id, r.label, r.when, r.dur, r.msg].join(',')).join(' | '))
      .toBe('4,自检,—,—,可以启动 | 3,重启 rs-server,10:00,30 秒, | 2,升级,09:59,—,等待停服 | 1,一键启动,09:00,8 秒,一键启动完成，用时 8.5 秒');
  });

  it('任务记录读不到：写明原因，再读到就清掉；没登录（401）时保持原样不写原因', async () => {
    const { jobs } = open();
    route = () => json({ message: '磁盘读不出来' }, 500);
    await jobs.loadJobs();
    const err = jobs.jobsErr + ':' + jobs.jobs;
    route = () => json({}, 401);
    await jobs.loadJobs();
    const denied = jobs.jobsErr;
    route = () => json({ jobs: [] });
    await jobs.loadJobs();
    expect([err, denied, jobs.jobsErr + ':' + jobs.jobs!.length].join(' | ')).toBe('磁盘读不出来:null | 磁盘读不出来 | :0');
  });

  it('看一条任务：先读任务，再一页一页读输出到读完；标题、起止和用时、谁发起的、代理的话、没收下的原因、输出各行', async () => {
    const { jobs } = open();
    route = (_m, url) => {
      if (url === '/v1/jobs/7') return json({ id: 7, kind: 'restart', label: '重启rs-server', state: 'done', exit_code: 1, by: 'web-dashboard', started_at: '2026-11-25T10:00:00+08:00', finished_at: '2026-11-25T10:00:02+08:00', message: '重启rs-server没做成', busy_reasons: ['后端在写库', { code: 7 }], output_file: 'run/gui/jobs/7.log' });
      if (url === '/v1/jobs/7/output?after=0&max=500') return json({ lines: ['第一行', { t: '10:00:01', text: '第二行' }], next: 2, more: true });
      if (url === '/v1/jobs/7/output?after=2&max=500') return json({ lines: [{ text: '第三行' }, { x: 1 }], next: 4, more: false });
      return json({});
    };
    const p = jobs.viewJobOut(7);
    const loading = [jobs.jobOut.phase, jobs.jobOut.title, jobs.selectedJobId].join(':');
    await p;
    const o = jobs.jobOut;
    expect([loading, o.phase, o.title, o.bits.replace(/^\S+ \S+ /, ''), o.msg, o.reasons, o.lines.replace(/\n/g, '↵'), o.none, got.join()].join(' | '))
      .toBe('loading:任务 7:7 | ready | 任务 7 · 重启 rs-server | 开始 · 用时 2 秒 · 来自 web-dashboard · 输出文件 run/gui/jobs/7.log | 重启 rs-server 没做成 | 没收下的原因：后端在写库；{"code":7} | 第一行↵10:00:01 第二行↵第三行↵{"x":1} |  | GET /v1/jobs/7,GET /v1/jobs/7/output?after=0&max=500,GET /v1/jobs/7/output?after=2&max=500');
  });

  it('任务没有输出：在跑或排着的写「还没有输出」，做完的写「这个任务没有输出」；有自检结论、升级结果或预览时不写', async () => {
    const { jobs } = open();
    const of = async (job: Record<string, unknown>) => {
      route = (_m, url) => (url.includes('/output') ? json({ lines: [] }) : json(job));
      await jobs.viewJobOut(1);
      return jobs.jobOut.none + '/' + jobs.jobOut.preview.replace(/\s+/g, '');
    };
    expect([await of({ state: 'running' }), await of({ state: 'done' }), await of({ state: 'done', result: { doctor: {} } }), await of({ state: 'done', result: { preview: { a: 1 } } })].join(' | '))
      .toBe('还没有输出。/ | 这个任务没有输出。/ | / | /{"a":1}');
  });

  it('又点了另一条：前一条还在路上的答复作废；读不到：写明读不到哪一条、为什么', async () => {
    const { jobs } = open();
    let releaseFirst!: () => void;
    route = (_m, url) => {
      if (url === '/v1/jobs/1') return new Promise((r) => { releaseFirst = () => r(json({ id: 1, kind: 'up', state: 'done' })); });
      if (url === '/v1/jobs/2') return json({ id: 2, kind: 'down', state: 'done' });
      if (url === '/v1/jobs/3') return json({ message: '没有这条任务' }, 404);
      return json({ lines: [] });
    };
    const first = jobs.viewJobOut(1);
    await jobs.viewJobOut(2);
    releaseFirst();
    await first;
    const kept = jobs.jobOut.title + ':' + jobs.selectedJobId;
    await jobs.viewJobOut(3);
    expect([kept, jobs.jobOut.phase, jobs.jobOut.title, jobs.jobOut.id, jobs.jobOut.err].join(' | ')).toBe('任务 2 · 全部停止:2 | error | 任务 3 | 3 | 没有这条任务');
  });

  it('正看着任务记录页时有任务做完：列表重读；选中的正是这一条，它的结果也重读', async () => {
    const { jobs, ui } = open();
    ui.switchView('jobs');
    jobs.selectedJobId = '71';
    await finish({ id: 71, kind: 'up', state: 'done', exit_code: 0 }, false);
    expect(got.filter((g) => g === 'GET /v1/jobs' || g === 'GET /v1/jobs/71').join()).toBe('GET /v1/jobs,GET /v1/jobs/71');
  });

  it('切换目标：旧目标上下的任务不再跟，自检的提醒清掉，等着的 plant-ui 等待页写上原因；新目标的第一份状态又只记起点；正看着任务记录页就重读列表', async () => {
    const { jobs, ui } = open();
    const tab = { closed: false, document: { body: { textContent: '等待' } } };
    jobs.noteLastJob({ id: 1, kind: 'up', state: 'done', exit_code: 0 });
    await settle();
    jobs.myJobs.add('2');
    jobs.doctorFinding = { jobId: 1, n: 1 };
    jobs.plantUiPending.set('2', { tab: tab as unknown as Window, blocker: '' });
    jobs.resetForTarget();
    const cleared = [jobs.myJobs.size, jobs.doctorFinding, jobs.plantUiPending.size, tab.document.body.textContent].join(':');
    got.length = 0;
    jobs.myJobs.add('2');
    jobs.noteLastJob({ id: 2, kind: 'up', state: 'done', exit_code: 0, message: '一键启动完成' });
    await settle();
    const quiet = ui.toasts.length;
    got.length = 0;
    jobs.afterSwitch();
    ui.switchView('jobs');
    jobs.afterSwitch();
    await settle();
    expect([cleared, quiet, got.join()].join(' | ')).toBe('0::0:面板换到了别的服务器，这页不再等 rs-server 了。 | 0 | GET /v1/jobs');
  });
});

describe('手动生成时的普华配对', () => {
  const approval = '1'.repeat(64);
  const code = 'abcdefghijkl';
  const setup = () => {
    localStorage.setItem('aios_agent_token', 'monitor-only');
    const stores = open();
    const fleet = useFleetStore();
    fleet.agentInfo = { schema: 1, caps: ['jobs.model_pair'], mock: false };
    answer = () => sent.length === 1 ? json({ approval, code, project: 'T', mdb: 'ALL' }) : json({ job_id: 10 });
    return { ...stores, fleet };
  };
  it('仅把一次性句柄附在任务请求头，不替换监控凭据', async () => {
    const { ui, jobs } = setup();
    const confirm = vi.spyOn(ui, 'askConfirm').mockResolvedValue(true);
    const result = await jobs.runJob('init', { dbnums: [8000] }, true);
    expect(result?.job_id).toBe(10);
    expect(sent.map(v => v.url)).toEqual(['/v1/rs-server/model-pair', '/v1/jobs']);
    expect(sent[0].o.body).toBe(sent[1].o.body);
    expect(sent[1].o.body).not.toContain(approval);
    expect(sent[1].o.headers).toMatchObject({ Authorization: 'Bearer monitor-only', 'X-Plant-Pair': approval });
    expect(sent[1].o.redirect).toBe('error');
    expect(confirm.mock.calls[0]?.[0]).toMatchObject({ body: expect.stringContaining(code) });
    expect(JSON.stringify(confirm.mock.calls)).not.toContain(approval);
    expect(JSON.stringify(localStorage)).not.toContain(approval);
  });
  it.each(['取消', '站点', '范围', '工程'])('配对时发生%s变化不提交', async reason => {
    const { ui, jobs, fleet } = setup();
    let current = true;
    vi.spyOn(ui, 'askConfirm').mockImplementation(async () => {
      if (reason === '范围') current = false;
      if (reason === '站点') fleet.curSite = 'NextSite';
      if (reason === '工程') useStatusStore().lastStatus = { project: { name: 'NEW' } };
      return reason !== '取消';
    });
    expect(await jobs.runJob('init', { dbnums: [8000] }, true, () => current)).toBeNull();
    expect(sent).toHaveLength(1);
  });
  it('数据服务不可用时不降级提交，也不把它解释为监控令牌失效', async () => {
    const { ui, jobs, last } = setup();
    const confirm = vi.spyOn(ui, 'askConfirm');
    answer = () => json({ message: '请核对受信代理和密钥' }, 503);
    expect(await jobs.runJob('init', { dbnums: [8000] }, true)).toBeNull();
    expect(sent).toHaveLength(1);
    expect(last()).toContain('受信代理');
    expect(confirm).not.toHaveBeenCalled();
  });
});
