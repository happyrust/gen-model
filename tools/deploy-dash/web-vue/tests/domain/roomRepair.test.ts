import { expect, it } from 'vitest';
import { auditSummary, compareRepairs, depthProbes, depthSummary, describeEvidence, matchProbe, panelEvidence, repairBaseline } from '../../src/domain/roomRepair';
import { classifyRooms, previewRooms, roomDiagnostics, type GuideRoom } from '../../src/domain/deployment';

const rule = { room_noun: 'FRMW', panel_depth: 2, name_rule: 'R.*' };
const row: GuideRoom = { room_num: 'R01', name: 'ROOM-R01', refno: '10_1', panel_count: 0, dbnum: 123 };
const registered = { ...row, panel_count: 1, panel_refnos: ['10_8'], missing_panel_refnos: ['10_8'], member_counts_by_dbnum: {} };
const sample = { ...row, panels: 2 };
const evidence = { panels: new Map(), depth: new Map(), notes: [], audit: '' };

it('每批按至多 16 个名称试算，保留当前节点与正则，不改动规则，跳过不安全的关键字', () => {
  const rows = Array.from({ length: 17 }, (_, i) => ({ ...row, refno: '10_' + i, name: '区'.repeat(40) + i }));
  const batches = depthProbes([...rows, registered, { ...row, name: 'a"b' }, { ...row, name: '' }], rule);
  expect(batches.map(b => b.rows.length)).toEqual([16, 1]);
  expect(batches[0].body).toMatchObject({ room_noun: 'FRMW', name_rule: 'R.*', panel_depth: 8 });
  expect([...batches[0].body.key_words[0]]).toHaveLength(32);
  expect(rule.panel_depth).toBe(2);
  expect(depthProbes([row], { ...rule, panel_depth: 8 })).toEqual([]);
  expect(depthProbes([row], undefined)).toEqual([]);
});

it('同名房间按编号、名称和房号交叉核对，预览样本缺失、重复、规则漂移时保留未知', () => {
  const batch = depthProbes([row, { ...row, refno: '10_2' }], rule)[0];
  const body = { rule: batch.body, samples: [sample] };
  expect(matchProbe(batch, body)).toEqual(new Map([['10_1', 2]]));
  for (const samples of [[], [sample, sample], [{ ...sample, panels: -1 }], [{ ...sample, name: 'another' }],
    [{ ...sample, room_num: '' }], [{ ...sample, refno: '10_99' }]]) {
    expect(matchProbe(batch, { ...body, samples }).size).toBe(0);
  }
  expect(matchProbe(batch, { ...body, rule }).size).toBe(0);
  const result = { ...evidence, depth: matchProbe(batch, body) };
  expect(depthSummary(result, 2)).toContain('1/2');
  expect(describeEvidence('rules', row, result)).toContain('2 块');
  result.depth.set(row.refno, 0);
  expect(describeEvidence('rules', row, result)).toContain('仍未找到');
  expect(depthSummary(result, 2)).toContain('PANE');
});

it('仅采信最近一次启动或预热后的同库同面板日志，错误改写和历史日志均不延用', () => {
  const boundary = { text: 'phase=room_preload_plan' };
  const log = { text: '警告：dbnum=123 panel=10_8 stage=mesh-warm reason=private.mesh: panel mesh is not closed' };
  const read = (lines: unknown[]) => panelEvidence([registered], lines, true);
  expect(read([log]).size).toBe(0);
  expect(read([boundary, log, { text: 'stage=essential-data event=begin' }]).size).toBe(0);
  expect(read([boundary, log, { text: log.text.replace('mesh-warm', 'later') }]).size).toBe(0);
  expect(read([boundary, { text: log.text.replace('123', '1234') }, { text: log.text.replace('10_8', '10_88') }]).size).toBe(0);
  expect(panelEvidence([{ ...registered, dbnum: null }], [log.text]).size).toBe(0);
  const result = { ...evidence, panels: read([null, boundary, log]) };
  expect(describeEvidence('geometry', registered, result)).toBe('10_8 · 面板网格未闭合（日志线索）');
  expect(describeEvidence('geometry', registered, { ...evidence, panels: panelEvidence([registered], [log.text]) })).toBe('10_8 · 面板网格未闭合');
});

const db = { dbnum: 123, roots: 12, expected_roots: 12, failures_total: 0, stored_unchecked_roots: 0, problems_total: 0,
  classes: { no_room: 27, room_model_failed: 0, element_model_missing: 0, wrong: 0, stale_edge: 1, undecidable: 0 } };
const audit = { state: 'ok', generation: 'v2', dbnums: [db], skipped_batches: 0 };
it('复核只合计所选库，区分无房间号的构件、面板对差异和其他问题', () => {
  const text = auditSummary({ ...audit, dbnums: [db, { ...db, dbnum: 456, problems_total: 15 }] }, 'v2', [123]);
  expect(text).toContain('0 处构件与面板判定差异');
  expect(text).toContain('27 个构件无房间号');
  expect(text).toContain('另有 1 个');
  expect(auditSummary({ ...audit, state: 'running' }, 'v2', [123])).toContain('12/12');
  expect(auditSummary(audit, 'v1', [123])).toContain('版本');
  expect(auditSummary(audit, 'v2', [123, 456])).toContain('不完整');
});
it.each([{ roots: 1 }, { failures_total: 1 }, { stored_unchecked_roots: 1 }, { problems_total: -1 }, { classes: undefined }])(
  '不把不完整的复核说成无差异 %#', change => {
    expect(auditSummary({ ...audit, dbnums: [{ ...db, ...change }] }, 'v2', [123])).toContain('不完整');
  });
it('唯一面板缺失时先修几何，部分面板可用的房间仍排查归属', () => {
  const rows = [registered, { ...registered, refno: '10_2', panel_count: 2, panel_refnos: ['10_8', '10_9'] }];
  const groups = roomDiagnostics(classifyRooms(rows, []), rows, { ready: 1, total: 2 }, true).groups;
  expect(groups.map(g => [g.kind, g.rows.length])).toEqual([['geometry', 2], ['empty', 1]]);
});
const baseline = (rows: GuideRoom[]) => repairBaseline(roomDiagnostics(classifyRooms(rows, []), rows, null, true));
const repaired = { ...registered, missing_panel_refnos: [], member_counts_by_dbnum: { '123': 1 } };
it('复查只认原房间和原面板的正向证据，删除、换号、重复、缺字段和总数冲突均不能报恢复', () => {
  const before = baseline([registered]);
  for (const rows of [[], [repaired, repaired], [{ ...repaired, room_num: 'R03' }], [{ ...repaired, dbnum: 892 }],
    [{ ...repaired, panel_refnos: ['10_9'] }], [{ ...repaired, missing_panel_refnos: undefined }]]) {
    expect(compareRepairs(before, rows, [], true, true)).toContain('无法核实 1');
  }
  expect(compareRepairs(before, [repaired], [], true, false)).toContain('无法核实 1');
  expect(compareRepairs(before, [registered], [], true, true)).toContain('仍待处理 1');
  expect(compareRepairs(before, [repaired], [], true, true)).toContain('已恢复 1');
  expect(compareRepairs(baseline([row]), [repaired], [], true, true)).toContain('已恢复 1');
});
it('未知统计或欠重算时无法证实归属恢复，仅同范围实际可预览时确认', () => {
  const before = baseline([{ ...registered, missing_panel_refnos: [] }]);
  const previews = previewRooms([repaired], [123]).map(p => p.room);
  expect(compareRepairs(before, [repaired], previews, false, true)).toContain('无法核实 1');
  expect(compareRepairs(before, [repaired], [], true, true)).toContain('仍待处理 1');
  expect(compareRepairs(before, [repaired], previews, true, true)).toContain('已恢复 1');
});
