// roomAuditStore 的用例：「房间 · 计算复核」的一句话结论、每库计数、问题行筛选，以及开关和「复核整库」发出的请求。
import { useUiStore } from '../../src/stores/uiStore';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { auditBadge, auditCsv, auditDbRows, auditElementCsv, auditElementRows, auditHead, auditProblemRows, auditUnitCsv, auditUnitRows, useRoomAuditStore } from '../../src/stores/roomAuditStore';

type Data = Record<string, any>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json({});
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const writes = () => sent.filter((s) => s.o.method && s.o.method !== 'GET').map((s) => s.o.method + ' ' + s.url.replace(/^https?:\/\/[^/]+/, '') + ' ' + s.o.body);

const db7997: Data = {
  dbnum: 7997, roots: 3, audited_at_ms: 0, records: 10, pairs: 12,
  counts: { agree: 9, false_negative: 1, false_positive: 1, undecidable: 0, strength_distorted: 1 },
  problems_total: 3,
  problems: [
    { element: '17_1', label: '/P-1', panel: '20_1', room: '9_1', room_num: 'A101', class: 'false_negative', production: null, relation: 'Inside', panel_closed: true, overlap_fraction: 1 },
    { element: '17_2', name: '/P-2/TUBI 1', label: '/P-2', panel: '20_1', room_num: 'A101', class: 'false_positive', production: { relation: 'Intersect', overlap_fraction: 0.25 }, relation: 'Disjoint', panel_closed: true, overlap_fraction: 0 },
    { element: '17_3', label: '/P-3', panel: '20_2', room_num: 'A102', class: 'strength_distorted', production: { relation: 'Intersect', overlap_fraction: 0.5 }, relation: 'Intersect', panel_closed: true, overlap_fraction: 0.4 }
  ],
  failures_total: 1,
  failures: [{ label: '/P-9', error: '读不出网格' }]
};
const okData = (more?: Data): Data => ({ reachable: true, configured: true, enabled: true, state: 'ok', queued: 0, skipped_batches: 0, problems: 3, dbnums: [db7997], ...more });

describe('一句话结论（auditHead）', () => {
  it('没读到、读不到、未开启、已勾选待重启', () => {
    expect([
      auditHead(null).text,
      auditHead({ reachable: false, reason: '后端没在跑', configured: false }).text,
      auditHead({ reachable: true, configured: false, enabled: false }).text.slice(0, 13),
      auditHead({ reachable: true, configured: true, enabled: false }).restart
    ].join('|')).toBe('正在读取复核结果…|后端没在跑|计算过程中的自动复核未开启|true');
  });
  it('自动复核没开也能手动复核；手动复核出了结果照常显示', () => {
    const off = auditHead({ reachable: true, configured: false, enabled: false, state: 'disabled' });
    const manual = auditHead(okData({ configured: false, enabled: false }));
    const down = auditHead({ reachable: false, reason: '后端没在跑', configured: false });
    expect([off.canRun, manual.canRun, manual.text, down.canRun].join('|'))
      .toBe('true|true|复核发现 3 处问题（手动复核；自动复核未开启）|false');
  });
  it('开着：有问题是红，未覆盖时告警，进行中可点复核，关掉待重启要说', () => {
    const bad = auditHead(okData());
    const ok = auditHead(okData({ problems: 0, skipped_batches: 2 }));
    const run = auditHead(okData({ state: 'running', queued: 4 }));
    const off = auditHead(okData({ configured: false, problems: 0, dbnums: [{ ...db7997, failures_total: 0, problems_total: 0 }] }));
    expect([bad.tone, bad.text, ok.tone, ok.text, run.text, run.canRun, off.restart, off.text].join('|'))
      .toBe('bad|复核发现 3 处问题|warn|已核项未发现差异，尚未通过完整验收；队列满跳过 2 批|复核进行中，排队 4 批|true|true|复核结果全部一致（已关闭，重启后端后停止复核）');
  });
});

describe('每库一行与问题行（auditDbRows / auditProblemRows）', () => {
  it('每库计数照搬，读不到时没有行', () => {
    const [r] = auditDbRows(okData());
    expect([r.dbnum, r.pairs, r.agree, r.counts.false_negative, r.counts.undecidable, r.problems, r.failures].join(',')).toBe('7997,12,9,1,0,3,1');
    expect(auditDbRows({ reachable: false, dbnums: [db7997] }).length).toBe(0);
  });
  it('问题行写清生产判据与判定器，失败记录排最后，可按类别筛', () => {
    const all = auditProblemRows(okData(), 7997, '');
    expect(all.map((r) => r.clsLabel).join(',')).toBe('漏判,误判,比例失真,复核失败');
    expect([all[0].production, all[1].production, all[1].oracle, all[3].oracle].join('|')).toBe('未写归属|Intersect · 重叠 25.0%|Disjoint · 重叠 0.0%|读不出网格');
    expect(auditProblemRows(okData(), 7997, 'false_positive').map((r) => r.label).join(',')).toBe('/P-2/TUBI 1');
    expect(auditProblemRows(okData(), 1234, '').length).toBe(0);
  });
  it('dbnum 为 null 是全部库：每行带库号，房间 refno 带出来（老后端没有就是空串）', () => {
    const db8000: Data = { dbnum: 8000, problems_total: 1, failures_total: 0, problems: [{ element: '30_1', label: '/E-1', panel: '40_1', room: '9_7', room_num: 'B201', class: 'undecidable', production: null, relation: 'Undecidable("open")', panel_closed: false }], failures: [] };
    const rows = auditProblemRows(okData({ dbnums: [db7997, db8000] }), null, '');
    expect(rows.map((r) => `${r.dbnum}:${r.label}:${r.roomRefno}`).join(',')).toBe('7997:/P-1:9_1,7997:/P-2/TUBI 1:,7997:/P-3:,7997:/P-9:,8000:/E-1:9_7');
    expect(auditProblemRows(okData({ dbnums: [db7997, db8000] }), null, 'undecidable').map((r) => r.dbnum).join()).toBe('8000');
  });
  it('导出 CSV：带 BOM，表头是中文列名，失败行房间号留空', () => {
    const csv = auditCsv(auditProblemRows(okData(), 7997, ''));
    const lines = csv.split('\r\n');
    expect([csv.charCodeAt(0) === 0xfeff, lines[0].slice(1), lines[1], lines[4]].join('\n')).toBe([
      'true',
      '库,类别,构件,构件编号,房间号,房间编号,面板,生产判据,判定器',
      '7997,漏判,/P-1,17_1,A101,9_1,20_1,未写归属,Inside · 重叠 100.0%',
      '7997,复核失败,/P-9,,,,,—,读不出网格'
    ].join('\n'));
  });
});

describe('概览角标（auditBadge）', () => {
  it('开着且有问题才有：数全部库的问题加复核失败；关着、读不到、全一致都没有', () => {
    const b = auditBadge(okData());
    expect([b && b.text, b && b.tip].join('|')).toBe('复核问题 4|房间计算复核：3 处问题、1 件复核失败。点一下到房间页看明细');
    expect([
      auditBadge(null),
      auditBadge(okData({ enabled: false })),
      auditBadge({ reachable: false, enabled: true, dbnums: [db7997] }),
      auditBadge(okData({ dbnums: [{ ...db7997, problems_total: 0, failures_total: 0 }] }))
    ].join(',')).toBe(',,,');
  });
});

describe('开关与「复核整库」发出的请求', () => {
  it('读取后默认看全部库，点库只看它、再点回到全部库；勾开关发 PUT、点复核整库发 POST，并记下回话', async () => {
    answer = (url, o) => {
      if (o.method === 'PUT') return json({ configured: true, restart_required: true, note: '已写入配置，重启后端后生效' });
      if (o.method === 'POST') return json({ roots: 3 }, 202);
      return json(okData());
    };
    const s = useRoomAuditStore();
    await s.load();
    const picks = [s.selected];
    s.select(7997);
    picks.push(s.selected);
    s.select(7997);
    picks.push(s.selected);
    expect(picks.join()).toBe(',7997,');
    await s.setEnabled(true);
    const note = s.msg;
    await s.runDbnum(7997);
    expect([...writes(), note, s.msg].join('\n')).toBe([
      'PUT /v1/rooms/audit {"enabled":true}',
      'POST /v1/rooms/audit/run {"dbnum":7997}',
      '已写入配置，重启后端后生效',
      '已开始复核库 7997（3 个生成根）'
    ].join('\n'));
  });
  it('点概览角标：切到房间页，问题表放开到全部库、全部类别，滚到复核区', async () => {
    answer = () => json(okData());
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => { fn(0); return 1; });
    const { useUiStore } = await import('../../src/stores/uiStore');
    const s = useRoomAuditStore();
    s.select(7997);
    s.setClass('false_positive');
    s.focus();
    expect([useUiStore().curView, s.selected, s.cls].join('|')).toBe('rooms||');
  });
  it('后端回 409（开关没生效）：写清复核没有开始', async () => {
    answer = (url, o) => (o.method === 'POST' ? json({ error: 'disabled' }, 409) : json(okData()));
    const s = useRoomAuditStore();
    await s.runDbnum(7997);
    expect(s.msg.startsWith('复核没有开始：')).toBe(true);
  });
  it('准备大库时显示进度并防止重复提交，超时后只查状态，不断言任务未开始', async () => {
    let finish!: () => void;
    answer = (_, o) => o.method === 'POST'
      ? new Promise(resolve => { finish = () => resolve(json({ message: '等待后端响应超时' }, 502)); })
      : json(okData());
    const s = useRoomAuditStore();
    const pending = s.runDbnum(7997);
    expect(s.busy).toBe(true);
    expect(s.msg).toContain('正在准备');
    void s.runAll();
    void s.runDbnum(7997);
    finish();
    await pending;
    expect(writes()).toHaveLength(1);
    expect(s.msg).toContain('未确认');
    expect(s.msg).not.toContain('没有开始');
    expect(s.busy).toBe(false);
    expect(sent.at(-1)?.url).toMatch(/rooms\/audit$/);
  });
  it('复核全部库的网络中断也不自动重发，仍能读到后台进度', async () => {
    answer = (_, o) => {
      if (o.method === 'POST') throw new TypeError('network');
      return json(okData({ state: 'running' }));
    };
    const s = useRoomAuditStore();
    await s.runAll();
    expect(s.data.state).toBe('running');
    expect(s.msg).not.toContain('没有开始');
    expect(s.msg).toContain('未确认');
    expect(writes()).toEqual(['POST /v1/rooms/audit/run {}']);
  });
});
describe('构件七类与最小交付单元（新后端）', () => {
  const db: Data = {
    ...db7997,
    roots: 3, expected_roots: 5, elements: 6, stored_unchecked_roots: 1,
    classes: { room_model_failed: 1, element_model_missing: 0, wrong: 1, stale_edge: 1, undecidable: 0, no_room: 1, correct: 2 },
    element_problems_total: 4,
    element_problems: [
      { root: '17/2', unit_noun: 'EQUI', unit_name: '/E-1', element: '17_5', label: '/E-1 BOX', class: 'no_room', sub: 'outside', room_nums: [], detail: '不在任何有号房间的面板内' },
      { root: '17/1', unit_noun: 'BRAN', unit_name: '/P/B1', element: '17_1', label: '/P-1', class: 'wrong', sub: 'false_negative', room_nums: [], detail: '面板 20_1（房间 A101）' },
      { root: '17/1', unit_noun: 'BRAN', unit_name: '', element: '17_2', label: '/P-2', class: 'room_model_failed', sub: null, room_nums: ['A101'], detail: '库里挂在坏面板 20_9 上' },
      { root: '17/3', element: '17_7', name: '/P-7/TUBI 2', label: '/P-7', class: 'stale_edge', sub: null, room_nums: ['A102'], detail: '库里存的面板 20_1；按当前房间模型应为 20_2' }
    ],
    units: [
      { root: '17/1', noun: 'BRAN', name: '/P/B1', elements: 3, classes: { room_model_failed: 1, wrong: 1, correct: 1 }, worst: 'room_model_failed', audited_at_ms: 0, note: null },
      { root: '17/2', noun: 'EQUI', name: '/E-1', elements: 1, classes: { no_room: 1 }, worst: 'no_room', audited_at_ms: 0, note: null },
      { root: '17/4', noun: 'HANG', name: '/H-1', elements: 1, classes: { correct: 1 }, worst: 'correct', audited_at_ms: 0, note: null },
      { root: '17/3', noun: '', name: '', elements: 1, classes: { stale_edge: 1 }, worst: 'stale_edge', audited_at_ms: 0, note: null }
    ]
  };
  const data = (more?: Data) => okData({ problems: 4, dbnums: [db], ...more });

  it('每库一行带七类计数、「已复核 / 应复核」根数和没查库边的根数；老后端没有构件数', () => {
    const [r] = auditDbRows(data());
    expect([r.elements, r.rootsText, r.storedUnchecked, r.classes.room_model_failed, r.classes.no_room, r.classes.correct].join(',')).toBe('6,3 / 5,1,1,1,2');
    expect([auditDbRows(okData())[0].elements, auditDbRows(okData())[0].rootsText].join(',')).toBe(',3');
  });
  it('构件行按类的先后排，可按类筛、按单元筛；单元没名字时显示 refno', () => {
    const rows = auditElementRows(data(), null, '');
    expect(rows.map((r) => r.clsLabel).join(',')).toBe('房间模型生成失败,计算错误,库里的边过期,未匹配房间');
    expect([rows[0].unit, rows[1].unit, rows[1].sub, rows[3].sub, rows[0].rooms, rows[1].rooms].join('|')).toBe('BRAN 17/1|BRAN /P/B1|漏判|不在房间内|A101|—');
    expect(auditElementRows(data(), 7997, 'stale_edge').map((r) => r.element).join()).toBe('17_7');
    expect([rows[2].label, rows[1].label].join('|')).toBe('/P-7/TUBI 2|/P-1');
    expect(auditElementRows(data(), null, '', '17/1').map((r) => r.element).join()).toBe('17_2,17_1');
  });
  it('单元行：最差类排前面，默认不列全部正确的单元，勾上才列；按类筛只要含这一类的', () => {
    expect(auditUnitRows(data(), null, '', false).map((u) => u.root).join()).toBe('17/1,17/3,17/2');
    expect(auditUnitRows(data(), null, '', true).map((u) => `${u.root}:${u.worstLabel}`).join()).toBe('17/1:房间模型生成失败,17/3:库里的边过期,17/2:未匹配房间,17/4:已核项一致');
    expect(auditUnitRows(data(), null, 'wrong', false).map((u) => u.root).join()).toBe('17/1');
  });
  it('一句话结论按构件说，只有未匹配房间时是黄；角标不算未匹配房间', () => {
    const onlyNoRoom = data({ problems: 1, dbnums: [{ ...db, roots: 5, failures_total: 0, stored_unchecked_roots: 0,
      problems_total: 0, classes: { no_room: 1, correct: 5 } }] });
    expect(auditHead({ ...onlyNoRoom, last_error: 'private' }).text).toContain('部分结果待核对');
    expect(auditHead({ ...onlyNoRoom, last_error: 'private' }).text).not.toContain('private');
    expect([auditHead(data()).text, auditHead(data()).tone, auditHead(onlyNoRoom).text, auditHead(onlyNoRoom).tone].join('|'))
      .toBe('复核发现 4 个构件有问题（其中未匹配房间 1 个）|bad|复核发现 1 个构件未匹配房间，室外或管廊构件可能无需归属。|warn');
    const b = auditBadge(data());
    expect([b && b.text, b && b.tip].join('|')).toBe('复核问题 3|房间计算复核：房间模型生成失败 1、计算错误 1、库里的边过期 1。点一下到房间页看明细');
    expect(auditBadge(data({ dbnums: [{ ...db, classes: { correct: 6 } }] }))).toBe(null);
    expect(auditBadge(onlyNoRoom)).toBe(null);
  });
  it('CSV：构件与单元两种表头', () => {
    const el = auditElementCsv(auditElementRows(data(), null, '')).split('\r\n');
    const un = auditUnitCsv(auditUnitRows(data(), null, '', false)).split('\r\n');
    expect([el[0].slice(1), el[1], un[0].slice(1), un[1]].join('\n')).toBe([
      '库,最小交付单元,单元编号,类别,子类,构件,构件编号,房间号,说明',
      '7997,BRAN 17/1,17/1,房间模型生成失败,,/P-2,17_2,A101,库里挂在坏面板 20_9 上',
      '库,单元编号,类型,名字,构件数,最差类,房间模型生成失败,构件模型缺失,计算错误,库里的边过期,判不了,未匹配房间,已核项一致,复核时刻,说明',
      '7997,17/1,BRAN,/P/B1,3,房间模型生成失败,1,0,1,0,0,0,1,—,'
    ].join('\n'));
  });
  it('store：默认按构件；换视图清掉类别和展开；展开单元列出它的问题构件；老后端只有面板对', async () => {
    answer = () => json(data());
    const s = useRoomAuditStore();
    await s.load();
    const seen: (string | number)[] = [s.curView, s.shown];
    s.setClass('wrong');
    seen.push(s.shown);
    s.setView('units');
    seen.push(s.curView + ':' + s.cls, s.shown);
    s.toggleUnit('17/1');
    seen.push(s.expandedRows.length);
    s.showAll = true;
    seen.push(s.shown);
    s.setView('pairs');
    seen.push(s.expanded, s.shown);
    expect(seen.join(',')).toBe('elements,4,1,units:,3,2,4,,4');
    answer = () => json(okData());
    await s.load();
    s.setView('elements');
    expect(s.curView).toBe('pairs');
  });
});
describe('整库任务与修复', () => {
  it('只读诊断或未检查存储不能显示完整通过', () => {
    for (const patch of [
      { verification_scope: 'diagnostic' }, { queued: 1 }, { missing_panels: 1 }, { unnumbered_room_panels: 1 },
      { dbnums: [{ stored_unchecked_roots: 1 }] }, { dbnums: [{ failures_total: 1 }] },
      { dbnums: [{ roots: 0, expected_roots: 1 }] }, { last_runs: [{ verdict: 'incomplete' }] }
    ]) {
      expect(auditHead(okData({ problems: 0, dbnums: [], ...patch })).tone).toBe('warn');
    }
  });
  it('人工确认必须对应同一份任务和同一数据库', async () => {
    const s = useRoomAuditStore();
    answer = (path) => json(path.endsWith('repair-plan')
      ? { run_id: '123', dbnum: 7997, can_recompute: true, repair: null, stale_elements: ['9_1'] }
      : { status: 'running' });
    await s.reportAction('plan', '123');
    const confirm = vi.spyOn(useUiStore(), 'askConfirm').mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    try {
      await s.reportAction('repair', '456');
      await s.reportAction('repair', '123');
      expect(sent.filter((r) => r.o.method === 'POST')).toHaveLength(0);
      await s.reportAction('repair', '123');
      await s.reportAction('repair', '123');
      const writes = sent.filter((r) => r.o.method === 'POST');
      expect(writes).toHaveLength(1);
      expect(writes[0].url).toContain('/runs/123/repair');
      expect(JSON.parse(String(writes[0].o.body))).toEqual({ dbnum: 7997, confirm_run: '123' });
    } finally {
      confirm.mockRestore();
    }
  });
});

describe('复核诊断与任务范围', () => {
  it('同站后发请求优先，旧答复不能覆盖进行中的任务', async () => {
    let finish!: () => void;
    answer = () => new Promise(resolve => { finish = () => resolve(json(okData())); });
    const s = useRoomAuditStore();
    const old = s.load();
    answer = () => json(okData({state:'running'}));
    await s.load();
    finish();
    await old;
    expect(s.data.state).toBe('running');
  });
  it('部分入队给出未受理库，旧版多库拒绝不声称全未开始', async () => {
    const s = useRoomAuditStore();
    answer = (_, o) => o.method === 'POST' ? json({status:'partial', dbnums:[1], rejected:{2:'queue_full'}}, 202) : json(okData());
    await s.runAll();
    expect(s.msg).toContain('未受理 1 个库（2）');
    answer = (_, o) => o.method === 'POST' ? json({error:'queue_full'},429) : json(okData({state:'running'}));
    await s.runAll();
    expect(s.msg).not.toContain('没有开始');
    expect(s.data.state).toBe('running');
  });
  it('失败根不算问题构件，截断明细不能声称没有问题', async () => {
    const d = okData({problems:1, dbnums:[{dbnum:1, classes:{}, elements:0, root_errors:1}]});
    expect(auditHead(d).text).toContain('1 个生成根');
    expect(auditHead(d).text).not.toContain('1 个问题构件');
    expect(auditBadge(d)?.tip).toContain('生成根复核出错 1');
    const s = useRoomAuditStore();
    answer = () => json(okData({dbnums:[{dbnum:1,elements:501,classes:{wrong:500,stale_edge:1},element_problems_total:501,
      element_problems:Array.from({length:500},(_,i)=>({element:String(i),class:'wrong'}))}]}));
    await s.load();
    s.setClass('stale_edge');
    expect(s.shown).toBe(0);
    expect(s.previewLimited).toBe(true);
  });
});
