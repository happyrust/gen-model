// projectStore 的用例（项目管理页，ADR-108）：进页读什么、自动选 SYST、切库、按类型筛、搜索、翻页、属性展开，
// 元素明细 401 只在页内说（不弹登录框）、面板服务没有项目管理接口、切换目标作废、重新初始化的确认框与任务。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { PROJECT_AGENT_OLD, useProjectStore } from '../../src/stores/projectStore';
import { useUiStore } from '../../src/stores/uiStore';

type Data = Record<string, any>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

const lib = (dbnum: number, db_type: string, more?: Data): Data => ({
  dbnum, db_type, project: 'AvevaMarineSample', file_name: 'ams' + dbnum, file_path: 'D:/E3D/ams000/ams' + dbnum,
  file_latest_sesno: 10, applied_sesno: 10, initialized: true, write_state: { status: 'finished', finished_at: '2026-11-26T03:31:02Z' },
  queue: [], excluded: false, elements: 5, nouns: [{ noun: 'USER', rows: 2 }, { noun: 'DB', rows: 3 }], ...more
});
const meta = (more?: Data): Data => ({
  schema: 1, state: 'ok', reason: '', project: 'AvevaMarineSample', mdb: '/ALL', data_face: 'ingest', queue_paused: false,
  libraries: [lib(8002, 'DICT'), lib(8191, 'SYST', { elements: 47 })], warnings: [], ...more
});
const elems = (more?: Data): Data => ({
  schema: 1, state: 'ok', reason: '', dbnum: 8191, start: 0, limit: 50, total: 2, redacted: [], truncated: [],
  items: [
    { refno: '8191_11', name: '/ALICE', noun: 'USER', sesno: 1500, owner: '8191_1', attributes: { TEAM: ['8191_3'], DESC: '管道设计', NAME: '/ALICE', TYPE: 'USER' } },
    { refno: '8191_12', name: '/BOB', noun: 'USER', sesno: null, owner: '8191_1', attributes: { NAME: '/BOB' } }
  ],
  ...more
});

function defaultAnswer(url: string): unknown {
  if (url.includes('/v1/project/elements')) return json(elems());
  if (url.includes('/v1/project')) return json(meta());
  if (url.includes('/v1/jobs')) return json({ job_id: 9 });
  return json({});
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = defaultAnswer;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const settle = async () => { await new Promise((r) => setTimeout(r, 0)); };
const path = (url: string) => decodeURIComponent(url.replace(/^https?:\/\/[^/]+/, ''));
function open() {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const project = useProjectStore();
  const gets = () => sent.filter((s) => !s.o.method || s.o.method === 'GET').map((s) => path(s.url));
  const metaReads = () => gets().filter((u) => u === '/v1/project');
  const elemReads = () => gets().filter((u) => u.startsWith('/v1/project/elements'));
  const writes = () => sent.filter((s) => s.o.method && s.o.method !== 'GET').map((s) => s.o.method + ' ' + path(s.url) + ' ' + s.o.body);
  const last = () => { const t = ui.toasts[ui.toasts.length - 1]; return t ? t.kind + '|' + t.text : ''; };
  return { ui, fleet, project, gets, metaReads, elemReads, writes, last };
}

// =====================================================================================================================
// 进页与选库
// =====================================================================================================================
describe('进页与选库', () => {
  it('进页读必备数据库的状态，自动选 SYST（不在第一个也选它），再读它的第一页元素', async () => {
    const { project, gets } = open();
    project.enter();
    await settle();
    expect([gets().join(' '), project.sel, project.items.length, project.selLib!.db_type].join(' | '))
      .toBe('/v1/project /v1/project/elements?dbnum=8191&limit=50 | 8191 | 2 | SYST');
  });

  it('没有 SYST 时选第一个没被排除的；重读时选中的库还在就不动，不在了重新选', async () => {
    const { project } = open();
    const three = [lib(9, 'SYST', { excluded: true }), lib(8002, 'DICT'), lib(8003, 'DICT')];
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({ libraries: three })));
    await project.loadProject();
    const first = project.sel;
    project.selectLib(8003);
    project.setNoun('USER');
    await settle();
    await project.loadProject();
    const kept = [project.sel, project.noun].join();
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({ libraries: three.slice(0, 2) })));
    await project.loadProject();
    expect([first, kept, project.sel + ',' + project.noun].join(' / ')).toBe('8002 / 8003,USER / 8002,');
  });

  it('切库：读那个库的第一页，类型、起点、展开都清掉；点已选中的库不重读', async () => {
    const { project, elemReads } = open();
    project.enter();
    await settle();
    project.setNoun('USER');
    await settle();
    project.showElement('8191_11');
    project.selectLib(8002);
    await settle();
    const after = [elemReads().pop(), project.noun, project.start, project.detail].join(' | ');
    const n = elemReads().length;
    project.selectLib(8002);
    await settle();
    expect(after + ' / ' + (elemReads().length - n)).toBe('/v1/project/elements?dbnum=8002&limit=50 |  | 0 |  / 0');
  });
});

// =====================================================================================================================
// 元素页
// =====================================================================================================================
describe('元素页', () => {
  it('按类型筛、搜索（去掉首尾空格，同一个词不重读）都回到第一页', async () => {
    const { project, elemReads } = open();
    answer = (url) => (url.includes('/elements') ? json(elems({ total: 120 })) : defaultAnswer(url));
    project.enter();
    await settle();
    project.goPage(1);
    await settle();
    project.setNoun('USER');
    await settle();
    project.setQuery('  a b ');
    await settle();
    project.setQuery('a b');
    await settle();
    expect(elemReads().slice(1).join(' ')).toBe(
      '/v1/project/elements?dbnum=8191&start=50&limit=50 /v1/project/elements?dbnum=8191&noun=USER&limit=50 /v1/project/elements?dbnum=8191&noun=USER&q=a+b&limit=50'
    );
  });

  it('翻页：一页 50 行，到头不再翻；翻页时收起展开的属性', async () => {
    const { project, elemReads } = open();
    answer = (url) => (url.includes('/elements') ? json(elems({ total: 120 })) : defaultAnswer(url));
    project.enter();
    await settle();
    project.goPage(-1);
    project.showElement('8191_11');
    project.goPage(1);
    const collapsed = project.detail;
    await settle();
    project.goPage(1);
    await settle();
    project.goPage(1);
    await settle();
    project.goPage(-1);
    await settle();
    expect(collapsed + '|' + elemReads().slice(1).map((u) => /start=(\d+)/.exec(u)?.[1] ?? '0').join()).toBe('|50,100,50');
  });

  it('属性展开：点一行看全部属性（名称、类型、父在前），再点一次收起；翻页那句和隐去、截短的说明', async () => {
    const { project } = open();
    answer = (url) => (url.includes('/elements') ? json(elems({ total: 4, limit: 2, redacted: ['PASEXT', 'PASS'], truncated: ['UCURD'] })) : defaultAnswer(url));
    project.enter();
    await settle();
    project.showElement('8191_11');
    const rows = project.detailRows.map((r) => r[0] + '=' + r[1]).join(' ');
    const pager = project.pager!;
    const notes = project.elemNotes.map((n) => n.text + '/' + n.action).join(' | ');
    project.showElement('8191_11');
    expect([rows, pager.text, pager.prevOff, pager.nextOff, notes, project.detailItem].join(' # ')).toBe(
      'NAME=/ALICE TYPE=USER DESC=管道设计 TEAM=8191_3 # 第 1–2 条，共 4 条 # true # false # '
      + '已隐去 PASEXT、PASS（口令一类的属性不出服务器）/ | UCURD 的值太长，只显示开头（数组前 64 项、文字前 2000 字）/ # '
    );
  });

  it('元素明细 401：页内说要登录、给「登录」，不弹登录框；状态表那次 401 才弹，页上不改口', async () => {
    const { project, ui } = open();
    answer = (url) => (url.includes('/elements') ? json({ error: 'unauthorized' }, 401) : defaultAnswer(url));
    project.enter();
    await settle();
    const page = [project.pageErr, project.elemNotes.map((n) => n.text + '/' + n.tone + '/' + n.action).join(), project.elemsEmptyText, ui.tokenOpenSeq].join(' | ');
    answer = () => json({ error: 'unauthorized' }, 401);
    await project.loadProject();
    expect(page + ' / ' + [ui.tokenOpenSeq, JSON.stringify(project.err), project.meta!.project].join(' | '))
      .toBe('login | 元素明细要登录才能看（SYST 里有账户信息）/warn/login | — | 0 / 1 | "" | AvevaMarineSample');
  });

  it('元素页读不到：说原因、给重试；库还没入过库时空表说的是这个', async () => {
    const { project } = open();
    answer = (url) => (url.includes('/elements') ? json({ state: 'error', reason: '超时' }) : defaultAnswer(url));
    project.enter();
    await settle();
    const failed = [project.pageErr, project.elemNotes.map((n) => n.tone + '/' + n.action).join()].join(' | ');
    answer = (url) => (url.includes('/elements') ? json(elems({ items: [], total: 0 })) : json(meta({ libraries: [lib(8191, 'SYST', { initialized: false, applied_sesno: 0 })] })));
    await project.loadProject();
    await settle();
    expect(failed + ' / ' + [project.elemsEmptyText, project.pager].join(' | ')).toBe('读不到必备数据：超时 | bad/retry / 这个库还没入过库 | ');
  });
});

// =====================================================================================================================
// 状态表、读不到的时候
// =====================================================================================================================
describe('状态表', () => {
  it('摘要与说明：暂停中、后端告警；按类型的片行多的在前；全部重新初始化在没读到或全被排除时不能点', async () => {
    const { project } = open();
    const before = project.reinitAllOff;
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({
      queue_paused: true,
      warnings: ['COMM 8190：元素数没数出来（读库超过 15 秒）'],
      libraries: [lib(8191, 'SYST', { elements: 47 }), lib(8190, 'COMM', { initialized: false, applied_sesno: 0 }), lib(8002, 'DICT', { applied_sesno: 8 })]
    })));
    await project.loadProject();
    const shown = [
      project.summary,
      project.notes.map((n) => n.text + '/' + n.tone).join(' | '),
      project.nounChips.map((c) => c.label + (c.rows == null ? '' : c.rows)).join(),
      JSON.stringify(project.reinitAllOff)
    ].join(' # ');
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({ libraries: [lib(9, 'SYST', { excluded: true })] })));
    await project.loadProject();
    expect([before, shown, project.reinitAllOff].join(' # ')).toBe(
      '还没读到必备数据状态 # AvevaMarineSample · /ALL · 3 个必备数据库 · 1 个已入库 · 1 个未入库 · 1 个落后 # '
      + '增量同步暂停中：从没入过库的必备数据和人工点的重新初始化照样执行，已入库的库的增量等打开增量同步/ | COMM 8190：元素数没数出来（读库超过 15 秒）/warn # '
      + '全部47,DB3,USER2 # "" # 没有可重新初始化的必备数据库'
    );
  });

  it('读透形态：说一句，状态表是空的、不读元素', async () => {
    const { project, elemReads } = open();
    answer = () => json(meta({ data_face: 'read-through', libraries: [] }));
    project.enter();
    await settle();
    expect([project.notes.map((n) => n.tone).join(), project.notes[0].text, project.libsEmptyText, elemReads().length].join(' | ')).toBe(
      'warn | 读透形态（store_mode = mem）不摄入数据：库里没有必备数据可看，也没有可重新初始化的 | 登记表里还没有必备数据库（后端启动重扫做完之后再看） | 0'
    );
  });

  it('读不到：后端没在跑说原因并给重试；面板服务太旧（404）；能力表里没有 project 就不发请求', async () => {
    const { project, fleet, metaReads } = open();
    answer = () => json({ state: 'backend_down', reason: '' });
    await project.loadProject();
    const down = [project.err, project.notes.map((n) => n.tone + '/' + n.action).join(), project.meta].join(' | ');
    answer = () => json({ error: 'not_found' }, 404);
    await project.loadProject();
    const old404 = project.err;
    const n = metaReads().length;
    fleet.agentInfo = { schema: 1, caps: ['rooms', 'jobs.v1'] };
    await project.loadProject();
    expect([down, old404 === PROJECT_AGENT_OLD, project.err === PROJECT_AGENT_OLD, metaReads().length - n].join(' / '))
      .toBe('后端没在跑：先一键启动 | bad/retry |  / true / true / 0');
  });
});

// =====================================================================================================================
// 切换目标、后发为准
// =====================================================================================================================
describe('切换目标与作废', () => {
  it('切换服务器：这一页全部清掉（搜索框也清空），在飞的读取回来时作废；正看着这一页才重读', async () => {
    const { project, fleet, ui, metaReads, elemReads } = open();
    fleet.onTargetSwitch({ resetForTarget: project.resetForTarget });
    await project.loadProject();
    await settle();
    project.filterText = 'ALICE';
    let release: () => void = () => undefined;
    answer = (url) => (url.includes('/elements') ? json(elems()) : new Promise((r) => { release = () => r(json(meta())); }));
    const pending = project.loadProject();
    fleet.switchTarget('http://10.0.0.9:8600');
    release();
    await pending;
    await settle();
    const cleared = [project.meta, project.sel, project.loading, project.filterText, project.page, elemReads().length].join('|');
    answer = defaultAnswer;
    ui.curView = 'overview';
    project.afterSwitch();
    await settle();
    const away = metaReads().length;
    ui.curView = 'project';
    project.afterSwitch();
    await settle();
    expect([cleared, away, metaReads().length, project.sel].join(' / ')).toBe('||false|||1 / 2 / 3 / 8191');
  });

  it('后发的为准：先发的读取晚回来，丢掉', async () => {
    const { project } = open();
    let release: () => void = () => undefined;
    answer = (url) => (url.includes('/elements') ? json(elems()) : new Promise((r) => { release = () => r(json(meta({ project: '先发的' }))); }));
    const first = project.loadProject();
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({ project: '后发的' })));
    await project.loadProject();
    release();
    await first;
    expect(project.meta!.project).toBe('后发的');
  });
});

// =====================================================================================================================
// 重新初始化
// =====================================================================================================================
describe('重新初始化', () => {
  it('单个库：危险确认，确定后发 reinit_meta（带库号），做成跳到「增量任务」', async () => {
    const { project, ui, writes } = open();
    await project.loadProject();
    ui.curView = 'project';
    const p = project.confirmReinit([8191]);
    const box = [ui.confirmBox.title, ui.confirmBox.okLabel, ui.confirmBox.danger].join(' | ');
    ui.settleConfirm(true);
    await p;
    expect([box, writes().join(), ui.curView].join(' / '))
      .toBe('重新初始化 SYST 8191？ | 重新初始化 | true / POST /v1/jobs {"kind":"reinit_meta","args":{"dbnums":[8191]},"confirm":true,"note":"web-dashboard"} / queue');
  });

  it('全部：不带库号；暂停中确认框里说人工点的照样执行', async () => {
    const { project, ui, writes } = open();
    answer = (url) => (url.includes('/v1/jobs') ? json({ job_id: 9 }) : url.includes('/elements') ? json(elems()) : json(meta({ queue_paused: true })));
    await project.loadProject();
    const p = project.confirmReinit(null);
    const box = ui.confirmBox.title + '|' + ui.confirmBox.body.includes('人工点的重新初始化照样执行');
    ui.settleConfirm(true);
    await p;
    expect(box + ' / ' + writes().join()).toBe('重新初始化全部 2 个必备数据库？|true / POST /v1/jobs {"kind":"reinit_meta","args":{},"confirm":true,"note":"web-dashboard"}');
  });

  it('取消不发；任务没下成留在这一页；还没读到状态时只说一句、不问', async () => {
    const { project, ui, writes, last } = open();
    const cold = project.confirmReinit([8191]);
    await cold;
    const notLoaded = last() + '|' + writes().length;
    await project.loadProject();
    ui.curView = 'project';
    const cancelled = project.confirmReinit([8191]);
    ui.settleConfirm(false);
    await cancelled;
    const afterCancel = writes().length + '|' + ui.curView;
    answer = (url) => (url.includes('/v1/jobs') ? json({ error: 'busy', message: '另一个任务正在跑' }, 409) : defaultAnswer(url));
    const failed = project.confirmReinit([8191]);
    ui.settleConfirm(true);
    await failed;
    expect([notLoaded, afterCancel, writes().length + '|' + ui.curView + '|' + last().split('|')[0]].join(' / '))
      .toBe('warn|还没读到必备数据状态|0 / 0|project / 1|project|bad');
  });
});
