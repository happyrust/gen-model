// dbnumsStore 的用例（规范 048 M3，接替旧分片 d-dbnums.js）。
// 用例名和旧单测 tests/web-unit.js 一样的是移植过来的，期望值照抄：
//   分段 25：uninitializedDbnums 两条（改签名，测 domain/dbnums.js 里的新签名）、「一键初始化全部」按钮五条；
//   分段 9（房间卡片那一段里生成模型前的门禁）：roomGateText 八条（改签名）。
// 其余是新加的：读列表、勾选、两个按钮的置灰、生成和一键初始化发出的请求和确认框、切换目标。
// 画表和门禁那一块怎么画（分段 25 的两条、分段 9 的 syncRoomGate 七条）在 components/dbnums.test.ts。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { roomGateText, uninitializedDbnums } from '../../src/domain/dbnums.js';
import { formatInitReportJson, formatInitReportText, useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

type Data = Record<string, unknown>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string) => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json({ job_id: 7 });
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

function open() {
  const ui = useUiStore();
  const db = useDbnumsStore();
  const status = useStatusStore();
  const last = () => { const t = ui.toasts[ui.toasts.length - 1]; return t ? t.kind + '|' + t.text : ''; };
  const writes = () => sent.filter((s) => s.o.method && s.o.method !== 'GET').map((s) => s.o.method + ' ' + s.url + ' ' + s.o.body);
  return { ui, db, status, last, writes };
}
const settle = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); };
const desi = (dbnum: number, initialized = false, more?: Data): Data => ({ dbnum, db_type: 'DESI', name: '/D' + dbnum, initialized, ...more });

// =====================================================================================================================
// 改签名的两个函数
// =====================================================================================================================
describe('一键初始化要带哪些库（uninitializedDbnums，列表改成入参）', () => {
  const sample: Data[] = [
    { dbnum: 7998, db_type: 'DESI', name: '/PIPES', file_size: 4096, initialized: true, pieces: 120 },
    { dbnum: 1112, db_type: 'DESI', name: '/EQUIP', file_size: 1024, initialized: false, pieces: 0 },
    { dbnum: 7330, db_type: 'ISOD', name: '/MDS/SPECIALS', file_size: 8192, initialized: true, pieces: 364 },
    { dbnum: 6003, db_type: 'DESI', name: '', file_size: null, initialized: false, pieces: 0 }
  ];
  it('设计库一键初始化 筛选全部未初始化库并升序排列', () => {
    expect(uninitializedDbnums(sample).join(',')).toBe('1112,6003');
  });
  it('设计库一键初始化 丢掉元件库、系统库和字典库', () => {
    const list = sample.concat([
      { dbnum: 500, db_type: 'CATA', name: '/CATA', initialized: false },
      { dbnum: 90, db_type: 'SYST', initialized: false },
      { dbnum: 70, db_type: 'DICT', initialized: false },
      { dbnum: 42, db_type: ' desi ', initialized: false },
      { dbnum: 7, kind: 'ISOD', initialized: false },
      { dbnum: 8, db_type: '', initialized: false }
    ]);
    expect(uninitializedDbnums(list).join(',')).toBe('7,8,42,1112,6003');
  });
});

describe('生成模型前的房间门禁（roomGateText，状态和那个勾改成入参）：在忙就挡，不论 room_status 写的是什么', () => {
  const gateBusy = '房间参照模型正在初始化中，请等待完成后再生成模型';
  const ready = (rooms: number, panels: number) => ({ room_status: 'ready', room_rooms: rooms, room_panels_ready: panels, room_panels_total: panels });
  const receipt = (state: string, more?: Data) => Object.assign({
    state, stage: 'done', started_at: '2026-11-18T14:58:39.647022500+08:00', finished_at: '2026-11-18T15:01:21.489487900+08:00', duration_ms: 161842,
    cleared: true, clear: '房间关系 63,632 行', generate: '215 间房、230 块面板', recompute: '29 个库：成功 29、失败 0', rooms: 215, panels: 230, libraries: 29
  }, more || {});
  const withR = (r: Data) => Object.assign(ready(215, 230), { room_reinit: r });
  const ok = receipt('succeeded');
  const cut = receipt('interrupted', { stage: 'clear', duration_ms: undefined });
  const completing = Object.assign({}, cut, { startup_action: 'recompute' });

  it('roomGateText 回执进行中、状态写着 ready：挡', () => {
    expect(roomGateText(withR({ state: 'running', stage: 'mesh-warm' }), false)).toBe(gateBusy);
  });
  it('roomGateText 重启后补齐中盖过有缺口', () => {
    expect(roomGateText({ room_status: 'degraded', room_reinit: completing }, false)).toBe(gateBusy);
  });
  it('roomGateText 回执进行中盖过未通过', () => {
    expect(roomGateText({ room_status: 'blocked', room_reinit: { state: 'running', stage: 'clear' } }, false)).toBe(gateBusy);
  });
  it('roomGateText 有缺口没勾确认', () => {
    expect(roomGateText({ room_status: 'degraded', room_reinit: cut }, false)).toBe('房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续');
  });
  // 旧用例从这一条起勾一直勾着
  it('roomGateText 有缺口勾了确认', () => {
    expect(roomGateText({ room_status: 'degraded', room_reinit: cut }, true)).toBe('');
  });
  it('roomGateText 就绪、回执做成：放行', () => {
    expect(roomGateText(withR(ok), true)).toBe('');
  });
  it('roomGateText 老后端没报房间状态：放行', () => {
    expect(roomGateText({}, true)).toBe('');
  });
  it('roomGateText 还没有状态：放行', () => {
    expect(roomGateText(null, true)).toBe('');
  });
});

// =====================================================================================================================
// 两个按钮和勾选数
// =====================================================================================================================
describe('「一键初始化全部」按钮（旧的 syncDbnumSel 里那一段）：只算设计库，单次最多 2000 个', () => {
  const look = (db: ReturnType<typeof useDbnumsStore>) => db.initAllBtn.text + '|' + (db.initAllBtn.off ? 'off' : 'on') + '|' + db.initAllBtn.tip;
  beforeEach(() => { useStatusStore().lastStatus = { backend: { room_status: 'ready' } }; });

  it('一键初始化全部不计元件库和系统库', () => {
    const { db } = open();
    db.list = [{ dbnum: 1, db_type: 'DESI', initialized: false }, { dbnum: 2, db_type: 'CATA', initialized: false }, { dbnum: 3, db_type: 'SYST', initialized: false }, { dbnum: 4, db_type: 'DESI', initialized: true }];
    expect(look(db)).toBe('一键初始化全部 (1)…|on|无需勾选，将全部未初始化的设计库排入初始化队列');
  });
  it('一键初始化全部 没有设计库时置灰', () => {
    const { db } = open();
    db.list = [{ dbnum: 2, db_type: 'CATA', initialized: false }];
    expect(look(db)).toBe('一键初始化全部…|off|暂无可初始化的设计库');
  });
  it('一键初始化全部 2000 个设计库仍可提交', () => {
    const { db } = open();
    db.list = Array.from({ length: 2000 }, (_, i) => ({ dbnum: i + 1, db_type: 'DESI', initialized: false }));
    expect(db.initAllBtn.off).toBe(false);
  });
  it('一键初始化全部 超过 2000 个设计库置灰', () => {
    const { db } = open();
    db.list = Array.from({ length: 2001 }, (_, i) => ({ dbnum: i + 1, db_type: 'DESI', initialized: false }));
    expect((db.initAllBtn.off ? 'off' : 'on') + '|' + db.initAllBtn.tip).toBe('off|单次最多 2000 个库，请分批勾选初始化');
  });
  it('一键初始化全部 元件库和系统库不占 2000 名额', () => {
    const { db } = open();
    db.list = Array.from({ length: 2001 }, (_, i) => ({ dbnum: i + 1, db_type: i % 2 ? 'CATA' : 'SYST', initialized: false }))
      .concat([{ dbnum: 9000, db_type: 'DESI', initialized: false }]);
    expect(db.initAllBtn.text + '|' + !db.initAllBtn.off).toBe('一键初始化全部 (1)…|true');
  });
  it('设计库都初始化过了：置灰，写全部已初始化；门禁挡着：置灰，写门禁的话', () => {
    const { db, status } = open();
    db.list = [desi(1, true)];
    const a = look(db);
    db.list = [desi(1)];
    status.lastStatus = { backend: { room_status: 'blocked' } };
    expect(a + ' / ' + look(db)).toBe('一键初始化全部…|off|全部设计库均已初始化 / 一键初始化全部 (1)…|off|房间参照模型初始化未通过，请先执行「重新初始化房间模型」');
  });
});

describe('勾选和「生成所选库的模型」按钮', () => {
  const btn = (db: ReturnType<typeof useDbnumsStore>) => (db.runBtn.off ? '关：' : '开：') + db.runBtn.tip;

  it('没勾：按钮灰着写先勾选；勾了一个：能点，没有提示；勾选数那一句跟着变', () => {
    const { db } = open();
    db.list = [desi(1), desi(2)];
    const a = btn(db) + '|' + db.selText;
    db.toggle(2);
    expect(a + ' / ' + btn(db) + '|' + db.selText).toBe('关：先勾选至少一个库| / 开：|已选 1 个库');
  });
  it('勾了超过 2000 个：勾选数写上限并标红，按钮灰着写取消多余勾选', () => {
    const { db } = open();
    db.list = Array.from({ length: 2001 }, (_, i) => desi(i + 1));
    db.toggleAll(true);
    expect([db.selText, db.selOver, btn(db)].join('|')).toBe('已选 2001 个库（单次上限 2000）|true|关：单次最多 2000 个库，请取消多余勾选');
  });
  it('门禁挡着：勾了也灰着，提示就是门禁的话；有缺口勾了「已知悉」就放行', () => {
    const { db, status } = open();
    db.list = [desi(1)];
    db.toggle(1);
    status.lastStatus = { backend: { room_status: 'degraded' } };
    const a = btn(db);
    db.allowDegraded = true;
    expect(a + ' / ' + btn(db)).toBe('关：房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续 / 开：');
  });
  it('勾选按勾的先后记；点一行是反过来，给了开关就照开关；不在列表里的库号不算', () => {
    const { db } = open();
    db.list = [desi(1), desi(2), desi(3)];
    db.toggle(3);
    db.toggle(1);
    db.toggle(2);
    db.toggle(2);
    db.toggle(1, true);
    db.toggle(99);
    expect([...db.selected].join(',')).toBe('3,1');
  });
  it('全选框只管搜索剩下的那些；全选框的勾、半选、灰着跟着这一屏走', () => {
    const { db } = open();
    db.list = [desi(1, false, { name: '/PIPE' }), desi(2, false, { name: '/EQUI' }), desi(3, false, { name: '/PIPE-B' })];
    db.query = 'pipe';
    db.toggleAll(true);
    const box = () => [db.allBox.checked, db.allBox.indeterminate, db.allBox.disabled].join(',');
    const a = [...db.selected].join(',') + '|' + box();
    db.query = '';
    const b = box();
    db.query = 'zzz';
    expect([a, b, box()].join(' / ')).toBe('1,3|true,false,false / false,true,false / false,false,true');
  });
});

// =====================================================================================================================
// 读列表
// =====================================================================================================================
describe('读列表', () => {
  it.each([200, 503])('后发的清单先到，迟到的旧答复（%s）不覆盖清单和错误状态', async (code) => {
    const { db } = open();
    let release!: (value: unknown) => void;
    answer = () => new Promise(resolve => { release = resolve; });
    const old = db.loadDbnums();
    answer = () => json({ dbnums: [desi(7997, true)] });
    await db.loadDbnums();
    db.toggle(7997);
    release(json({ dbnums: [desi(8000)] }, code));
    await old;
    expect(db.list).toEqual([desi(7997, true)]);
    expect(db.selected.has(7997)).toBe(true);
    expect(db.err).toBe('');
  });
  it('GET /v1/dbnums，读到就换上；列表里已经没有的库不再算勾选', async () => {
    const { db } = open();
    db.list = [desi(1), desi(9)];
    db.toggle(9);
    db.toggle(1);
    answer = () => json({ dbnums: [desi(1), desi(2)] });
    await db.loadDbnums();
    expect([sent.map((s) => (s.o.method || 'GET') + ' ' + s.url).join(), db.list.map((d) => d.dbnum).join(), [...db.selected].join(), db.loaded, db.err].join(' | '))
      .toBe('GET /v1/dbnums | 1,2 | 1 | true | ');
  });
  it('读不到：记下原因，手里的列表留着；下一次读到就清掉原因', async () => {
    const { db } = open();
    db.list = [desi(1)];
    answer = () => json({ error: 'internal', message: '后端答不上来' }, 500);
    await db.loadDbnums();
    const a = db.err + '|' + db.list.length + '|' + db.loaded;
    answer = () => json({ dbnums: [] });
    await db.loadDbnums();
    expect(a + ' / ' + JSON.stringify(db.err)).toBe('后端答不上来|1|true / ""');
  });
  it('401：登录框已经弹了，这一页不改口（还是「正在读取」）', async () => {
    const { db } = open();
    answer = () => json({ error: 'unauthorized' }, 401);
    await db.loadDbnums();
    expect(JSON.stringify(db.err) + '|' + db.loaded).toBe('""|false');
  });
  it('切换目标：库列表和勾选清掉，搜索词和排序留着；正看着这一页就重读，没看着不读', async () => {
    const { db, ui } = open();
    db.list = [desi(1)];
    db.toggle(1);
    db.query = 'x';
    db.sortBy('name');
    db.resetForTarget();
    db.afterSwitch();
    const a = [db.list.length, db.selected.size, db.loaded, db.query, db.sort.key, sent.length].join(',');
    ui.curView = 'dbnums';
    answer = () => json({ dbnums: [] });
    db.afterSwitch();
    await settle();
    expect(a + ' / ' + sent.map((s) => s.url).join()).toBe('0,0,false,x,name,0 / /v1/dbnums');
  });
});

// =====================================================================================================================
// 生成、一键初始化
// =====================================================================================================================
describe('生成所选库的模型、一键初始化全部', () => {
  it('生成：先问一句（库号按库号排），确认后下初始化任务（库号按勾的先后），做成回到概览', async () => {
    const { db, ui, writes } = open();
    db.list = [desi(8000), desi(8012)];
    db.toggle(8012);
    db.toggle(8000);
    ui.curView = 'dbnums';
    const p = db.triggerGenerate();
    const box = [ui.confirmBox.title, ui.confirmBox.body, ui.confirmBox.okLabel, ui.confirmBox.danger].join(' | ');
    ui.settleConfirm(true);
    await p;
    expect([box, writes().join(), ui.curView].join(' / '))
      .toBe('生成 2 个库的模型？ | 库号：8000、8012\n生成模型时会自动计算房间关系。 | 开始生成 | false / POST /v1/jobs {"kind":"init","args":{"dbnums":[8012,8000]},"confirm":true,"note":"web-dashboard"} / overview');
  });
  it('生成：勾了 40 个以上，确认框里只列前 40 个，后面写「等 N 个」', async () => {
    const { db, ui } = open();
    db.list = Array.from({ length: 41 }, (_, i) => desi(100 - i));
    db.toggleAll(true);
    const p = db.triggerGenerate();
    const body = ui.confirmBox.body;
    ui.settleConfirm(false);
    await p;
    expect(body.split('\n')[0]).toBe('库号：' + Array.from({ length: 40 }, (_, i) => 60 + i).join('、') + ' 等 41 个');
  });
  it('取消确认：不发请求，留在这一页', async () => {
    const { db, ui, writes } = open();
    db.list = [desi(1)];
    db.toggle(1);
    ui.curView = 'dbnums';
    const p = db.triggerGenerate();
    ui.settleConfirm(false);
    await p;
    expect(writes().length + '|' + ui.curView).toBe('0|dbnums');
  });
  it('没勾就点生成：说一声，不问也不发', async () => {
    const { db, last, writes } = open();
    db.list = [desi(1)];
    await db.triggerGenerate();
    expect(last() + '|' + writes().length).toBe('bad|请先勾选至少 1 个设计库|0');
  });
  it('门禁挡着：不问不发，说一声（未通过用红色，在忙用黄色）', async () => {
    const { db, status, last, writes } = open();
    db.list = [desi(1)];
    db.toggle(1);
    status.lastStatus = { backend: { room_status: 'blocked' } };
    await db.triggerGenerate();
    const a = last();
    status.lastStatus = { backend: { room_status: 'ready', room_reinit: { state: 'running', stage: 'clear' } } };
    await db.triggerInitAll();
    expect([a, last(), writes().length].join(' / ')).toBe('bad|房间参照模型初始化未通过，请先执行「重新初始化房间模型」 / warn|房间参照模型正在初始化中，请等待完成后再生成模型 / 0');
  });
  it('有缺口、勾了「已知悉」：请求里带上 allow_degraded_rooms', async () => {
    const { db, ui, status, writes } = open();
    db.list = [desi(5)];
    db.toggle(5);
    status.lastStatus = { backend: { room_status: 'degraded' } };
    db.allowDegraded = true;
    const p = db.triggerGenerate();
    ui.settleConfirm(true);
    await p;
    expect(writes().join()).toBe('POST /v1/jobs {"kind":"init","args":{"dbnums":[5],"allow_degraded_rooms":true},"confirm":true,"note":"web-dashboard"}');
  });
  it('任务没收下：留在这一页（原因由下任务那一步说）', async () => {
    const { db, ui, last } = open();
    db.list = [desi(5)];
    db.toggle(5);
    ui.curView = 'dbnums';
    answer = () => json({ error: 'busy', message: '另一个任务正在跑' }, 409);
    const p = db.triggerGenerate();
    ui.settleConfirm(true);
    await p;
    expect(ui.curView + '|' + last()).toBe('dbnums|bad|生成模型没做成：另一个任务正在跑');
  });
  it('一键初始化全部：先问一句（写跳过了几个已生成的），确认后带上全部未初始化的设计库（库号升序），留在设计库页看内嵌进度', async () => {
    const { db, ui, writes } = open();
    ui.curView = 'dbnums';
    db.list = [desi(8012), desi(7352, true), { dbnum: 3, db_type: 'CATA', initialized: false }, desi(8000), desi(1112, true)];
    const p = db.triggerInitAll();
    const box = [ui.confirmBox.title, ui.confirmBox.body, ui.confirmBox.okLabel].join(' | ');
    ui.settleConfirm(true);
    await p;
    expect([box, writes().join(), ui.curView, db.initPanelVisible].join(' / '))
      .toBe('一键初始化全部 2 个设计库？ | 将以下全部未初始化设计库排入初始化队列（已跳过 2 个已生成的库）：\n库号：8000、8012\n生成模型时会自动计算房间关系。 | 全部入队初始化 / POST /v1/jobs {"kind":"init","args":{"dbnums":[8000,8012]},"confirm":true,"note":"web-dashboard"} / dbnums / true');
  });
  it('一键初始化全部：一个都没生成过时不写「跳过」；没有设计库、全都初始化过、超过 2000 个时只说一声', async () => {
    const { db, ui, last, writes } = open();
    db.list = [desi(2), desi(1)];
    const p = db.triggerInitAll();
    const head = ui.confirmBox.body.split('\n')[0];
    ui.settleConfirm(false);
    await p;
    const said: string[] = [];
    db.list = [{ dbnum: 3, db_type: 'CATA' }];
    await db.triggerInitAll();
    said.push(last());
    db.list = [desi(1, true)];
    await db.triggerInitAll();
    said.push(last());
    db.list = Array.from({ length: 2001 }, (_, i) => desi(i + 1));
    await db.triggerInitAll();
    said.push(last());
    expect([head, ...said, writes().length].join(' / ')).toBe('将以下全部未初始化设计库排入初始化队列： / bad|当前没有可初始化的设计库 / ok|全部设计库均已初始化，无需重复入队 / bad|单次最多初始化 2000 个库（当前待初始化 2001 个），请分批勾选 / 0');
  });
});

describe('一键初始化进度恢复、容错交互与报告导出', () => {
  const sampleJob = {
    id: 42,
    kind: 'init',
    state: 'done',
    exit_code: 7,
    message: '部分完成：成功 1 个，跳过异常 2 个',
    queued_at: '2026-12-09T01:00:00+08:00',
    started_at: '2026-12-09T01:00:01+08:00',
    finished_at: '2026-12-09T01:00:25+08:00',
    init: {
      outcome: 'partial',
      total: 3,
      succeeded: 1,
      already_initialized: 0,
      partial: 0,
      failed: 1,
      blocked: 1,
      skipped_by_user: 0,
      cancelled: 0,
      running: 0,
      queued: 0,
      pending: 0,
      entries: [
        { dbnum: 7997, name: '/A', state: 'succeeded', task_id: 't-7997', pieces: 48, elapsed_ms: 1000 },
        { dbnum: 8000, name: '/B', state: 'failed', stage: 'data_ingest', task_id: 't-8000', failure_id: 'bf-8000-1', error: '页头损坏', elapsed_ms: 2100 },
        { dbnum: 9999, name: '', state: 'blocked', stage: 'preflight', error: '不在列表里' }
      ]
    }
  };

  it('慢网络下状态快照和手动刷新共享轮询，终态仍能落地并停止轮询', async () => {
    vi.useFakeTimers();
    const { db, status } = open();
    try {
      const running = { ...sampleJob, state: 'running' };
      let reads = 0;
      answer = (url) => {
        if (url === '/v1/dbnums') return json({ dbnums: [desi(7997, true)] });
        if (++reads === 1) return json({ job: running });
        return new Promise(resolve => setTimeout(() => resolve(json({ job: sampleJob })), 2100));
      };
      await db.refreshInitJob(42);
      await vi.advanceTimersByTimeAsync(1500);
      status.lastStatus = { job: { ...running, progress: { done: 3 } } };
      const manual = db.refreshInitJob('42');
      await vi.advanceTimersByTimeAsync(1600);
      expect(reads).toBe(2);
      expect(db.initActive).toBe(true);
      await vi.advanceTimersByTimeAsync(500);
      await manual;
      expect(db.initActive).toBe(false);
      expect(db.list).toEqual([desi(7997, true)]);
      await vi.advanceTimersByTimeAsync(5000);
      expect(reads).toBe(2);
    } finally {
      db.resetForTarget();
      vi.useRealTimers();
    }
  });

  it('旧任务或旧站点的答复晚到，当前任务仍可独立轮询并在短暂失败后恢复', async () => {
    vi.useFakeTimers();
    const { db, status } = open();
    try {
      const stale: ((value: unknown) => void)[] = [];
      answer = () => new Promise(resolve => { stale.push(resolve); });
      const oldSite = db.refreshInitJob(43);
      db.resetForTarget();
      const oldJob = db.refreshInitJob(42);
      const next = { ...sampleJob, id: 43 };
      answer = () => json({ job: { ...next, state: 'running' } });
      await db.refreshInitJob(43);
      status.lastStatus = { last_job: sampleJob };
      await settle();
      stale[0](json({ job: next }));
      stale[1](json({ job: sampleJob }));
      await Promise.all([oldSite, oldJob]);
      expect(db.initJob?.id).toBe(43);
      expect(db.initActive).toBe(true);
      answer = () => json({}, 503);
      await vi.advanceTimersByTimeAsync(1500);
      expect(db.initActive).toBe(true);
      answer = () => json({ job: next });
      await vi.advanceTimersByTimeAsync(1500);
      expect(db.initActive).toBe(false);
      expect(db.initJob?.id).toBe(43);
    } finally {
      db.resetForTarget();
      vi.useRealTimers();
    }
  });

  it('刷新后收到状态快照自动从 /v1/jobs?limit=10 恢复最近一轮 InitReport', async () => {
    const { db, status } = open();
    answer = (url) => {
      if (url.startsWith('/v1/jobs?limit=10')) return json({ jobs: [{ id: 42, kind: 'init', init: { outcome: 'partial', total: 3, entries: [] } }] });
      if (url.startsWith('/v1/jobs/42')) return json({ job: sampleJob });
      return json({});
    };
    status.lastStatus = { job: null, last_job: { id: 10, kind: 'doctor', state: 'done' }, backend: { room_status: 'ready' } };
    await settle();
    await settle();
    expect(db.initPanelVisible).toBe(true);
    expect(db.initJob?.id).toBe(42);
    expect(db.initIssueDbnums).toEqual([8000, 9999]);
  });

  it('一键仅重试异常库、手动跳过停滞库、取消剩余库均向正确端点发请求', async () => {
    const { db, ui, writes } = open();
    db.initJob = { ...sampleJob, state: 'running', exit_code: null, init: { ...sampleJob.init, outcome: 'running', current_dbnum: 8000, running: 1 } };
    const pSkip = db.skipStalledInit(8000);
    ui.settleConfirm(true);
    await pSkip;
    const pCancel = db.cancelActiveInit();
    ui.settleConfirm(true);
    await pCancel;
    db.initJob = sampleJob;
    const pRetry = db.retryFailedInit();
    ui.settleConfirm(true);
    await pRetry;
    expect(writes()).toEqual([
      'POST /v1/jobs/42/skip {"dbnum":8000}',
      'POST /v1/jobs/42/cancel {}',
      'POST /v1/jobs {"kind":"init","args":{"dbnums":[8000,9999]},"confirm":true,"note":"web-dashboard"}'
    ]);
  });

  it('部分完成退出码 7 触发黄色 warn 提示；纯函数正确格式化 JSON 与文本排障报告', () => {
    const { ui, last } = open();
    const jobs = useJobsStore();
    jobs.noteLastJob({ id: 41, kind: 'up', state: 'done', exit_code: 0 });
    jobs.noteLastJob({ id: 42, kind: 'init', state: 'done', exit_code: 7, message: '部分完成：成功 1 个，跳过异常 2 个' });
    expect(last()).toBe('warn|部分完成：成功 1 个，跳过异常 2 个');
    expect(ui.toasts[ui.toasts.length - 1].actionLabel).toBe('看进度与错误');

    const txt = formatInitReportText(sampleJob);
    expect(txt).toContain('部分完成');
    expect(txt).toContain('库 8000 (/B)');
    expect(txt).toContain('task_id: t-8000');
    expect(txt).toContain('failure_id: bf-8000-1');
    expect(txt).toContain('页头损坏');

    const parsed = JSON.parse(formatInitReportJson(sampleJob));
    expect(parsed.job_id).toBe(42);
    expect(parsed.report.entries).toHaveLength(3);
  });

  it('已关闭的同 ID 面板不被在途刷新强行重开，首次收到 progress 变更触发刷新', async () => {
    const { db, status } = open();
    let resolveInflight!: (res: unknown) => void;
    answer = (url) => {
      if (url.startsWith('/v1/jobs/42')) {
        return new Promise((r) => { resolveInflight = r; });
      }
      return json({ job: { ...sampleJob, id: 43 } });
    };
    db.initJob = sampleJob;
    const pendingRefresh = db.refreshInitJob(42);
    db.dismissInitPanel();
    expect(db.initPanelVisible).toBe(false);
    resolveInflight(json({ job: sampleJob }));
    await pendingRefresh;
    expect(db.initPanelVisible).toBe(false);

    await db.refreshInitJob(43);
    expect(db.initPanelVisible).toBe(true);

    let hits = 0;
    answer = () => {
      hits++;
      return json({ job: { ...sampleJob, id: 44, state: 'done', init: { ...sampleJob.init, outcome: 'partial' } } });
    };
    db.initJob = { id: 44, kind: 'init', state: 'running', init: { ...sampleJob.init, outcome: 'running' } };
    status.lastStatus = { job: { id: 44, kind: 'init', state: 'running', progress: { done: 1, total: 3, step: '库 7997' } } };
    await settle();
    expect(hits).toBeGreaterThanOrEqual(1);
  });

  it('确认弹窗等待期间切换站点（fleet.epoch 变化），不再向新站点发送旧任务控制请求', async () => {
    const { db, ui, writes } = open();
    const fleet = useFleetStore();
    db.initJob = { ...sampleJob, state: 'running', exit_code: null, init: { ...sampleJob.init, outcome: 'running', current_dbnum: 8000, running: 1 } };

    const pCancel = db.cancelActiveInit();
    fleet.epoch += 1;
    ui.settleConfirm(true);
    await pCancel;

    const pSkip = db.skipStalledInit(8000);
    fleet.epoch += 1;
    ui.settleConfirm(true);
    await pSkip;

    const pRetry = db.retryFailedInit();
    fleet.epoch += 1;
    ui.settleConfirm(true);
    await pRetry;

    expect(writes()).toEqual([]);
  });
});

it('登录拒绝不导出原始报文，能按库号排查', () => {
  const error = 'HTTP 401 site_access.login test-private-message';
  const job = { id: 83, state: 'done', exit_code: 4, message: error, init: { outcome: 'failed',
    global_abort_reason: error, entries: [{ dbnum: 8000, state: 'blocked', error }] } };
  for (const report of [formatInitReportJson(job), formatInitReportText(job)]) {
    expect(report).toContain('8000');
    expect(report).toContain('请重新登录');
    expect(report).not.toContain('test-private-message');
  }
});
