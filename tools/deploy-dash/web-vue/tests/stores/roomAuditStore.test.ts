// roomAuditStore 的用例：「房间 · 计算复核」的一句话结论、每库计数、问题行筛选，以及开关和「复核整库」发出的请求。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { auditBadge, auditCsv, auditDbRows, auditHead, auditProblemRows, useRoomAuditStore } from '../../src/stores/roomAuditStore';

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
    { element: '17_2', label: '/P-2', panel: '20_1', room_num: 'A101', class: 'false_positive', production: { relation: 'Intersect', overlap_fraction: 0.25 }, relation: 'Disjoint', panel_closed: true, overlap_fraction: 0 },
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
      auditHead({ reachable: true, configured: false, enabled: false }).text.slice(0, 9),
      auditHead({ reachable: true, configured: true, enabled: false }).restart
    ].join('|')).toBe('正在读取复核结果…|后端没在跑|房间计算复核未开启|true');
  });
  it('开着：有问题是红，全一致是绿，进行中可点复核，关掉待重启要说', () => {
    const bad = auditHead(okData());
    const ok = auditHead(okData({ problems: 0, skipped_batches: 2 }));
    const run = auditHead(okData({ state: 'running', queued: 4 }));
    const off = auditHead(okData({ configured: false, problems: 0 }));
    expect([bad.tone, bad.text, ok.tone, ok.text, run.text, run.canRun, off.restart, off.text].join('|'))
      .toBe('bad|复核发现 3 处问题|ok|复核结果全部一致；队列满跳过 2 批|复核进行中，排队 4 批|true|true|复核结果全部一致（已关闭，重启后端后停止复核）');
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
    expect(auditProblemRows(okData(), 7997, 'false_positive').map((r) => r.label).join(',')).toBe('/P-2');
    expect(auditProblemRows(okData(), 1234, '').length).toBe(0);
  });
  it('dbnum 为 null 是全部库：每行带库号，房间 refno 带出来（老后端没有就是空串）', () => {
    const db8000: Data = { dbnum: 8000, problems_total: 1, failures_total: 0, problems: [{ element: '30_1', label: '/E-1', panel: '40_1', room: '9_7', room_num: 'B201', class: 'undecidable', production: null, relation: 'Undecidable("open")', panel_closed: false }], failures: [] };
    const rows = auditProblemRows(okData({ dbnums: [db7997, db8000] }), null, '');
    expect(rows.map((r) => `${r.dbnum}:${r.label}:${r.roomRefno}`).join(',')).toBe('7997:/P-1:9_1,7997:/P-2:,7997:/P-3:,7997:/P-9:,8000:/E-1:9_7');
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
});
