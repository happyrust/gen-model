import { roomKeywordsError } from './config.js';
import { knownCounts, type GuideRoom, type roomDiagnostics } from './deployment';

type Diagnostics = ReturnType<typeof roomDiagnostics>;
export type Rule = { panel_depth: number; room_noun: string; extract_rule?: string; name_rule?: string };
type Sample = { refno: string; name: string; room_num: string; panels: number };
type Preview = { rule?: Rule; samples?: Sample[] };
const isId = (v: string) => /^\d+_\d+$/.test(v);
export const maxDepth = 8;

// 一次最多 16 个关键字。仅用名称缩小只读扫描范围，不能把这些关键字保存到项目规则。
export function depthProbes(rows: GuideRoom[], rule?: Rule) {
  if (!rule || typeof rule.room_noun !== 'string' || !/^[A-Z0-9_]{1,16}$/.test(rule.room_noun) ||
      (rule.name_rule != null && typeof rule.name_rule !== 'string') ||
      (rule.extract_rule != null && typeof rule.extract_rule !== 'string') || !Number.isInteger(rule.panel_depth) ||
      rule.panel_depth < 1 || rule.panel_depth >= maxDepth) return [];
  const targets = new Map<string, GuideRoom[]>();
  for (const row of rows) {
    if (!isId(row.refno) || row.panel_count !== 0 || !row.name.trim()) continue;
    const name = [...row.name.trim()].slice(-32).join('');
    if (roomKeywordsError([name])) continue;
    if (!targets.has(name)) targets.set(name, []);
    targets.get(name)!.push(row);
  }
  const names = [...targets.keys()];
  const batches = [];
  for (let i = 0; i < names.length; i += 16) {
    const key_words = names.slice(i, i + 16);
    batches.push({
      rows: key_words.flatMap(word => targets.get(word)!),
      body: { key_words, panel_depth: maxDepth, room_noun: rule.room_noun,
        name_rule: rule.name_rule || '', extract_rule: rule.extract_rule || '' }
    });
  }
  return batches;
}

export function matchProbe(batch: ReturnType<typeof depthProbes>[number], data: Preview) {
  const matches = new Map<string, number>();
  const rule = data?.rule;
  if (!rule || rule.room_noun !== batch.body.room_noun || rule.panel_depth !== maxDepth ||
    (rule.name_rule || '') !== batch.body.name_rule || (rule.extract_rule || '') !== batch.body.extract_rule ||
    !Array.isArray(data.samples)) return matches;
  for (const row of batch.rows) {
    const hits = data.samples.filter(s => s?.refno === row.refno);
    const s = hits[0];
    if (hits.length === 1 && s.name === row.name && s.room_num === row.room_num &&
      Number.isSafeInteger(s.panels) && s.panels >= 0) matches.set(row.refno, s.panels);
  }
  return matches;
}

// 状态或日志只提供原因线索，房间与面板的关联始终以当前清单为准。
const reasons = [
  ['panel mesh is not closed', '面板网格未闭合'],
  ['panel mesh indices are malformed', '面板网格索引无效'],
  ['panel mesh has no non-degenerate triangle', '面板没有有效三角形']
] as const;
type PanelFinding = { reason: number; log: boolean };
export function panelEvidence(rows: GuideRoom[], raw: unknown, fromLog = false) {
  const missing = new Map<string, number>();
  for (const row of rows) {
    if (!row.dbnum) continue;
    for (const id of row.missing_panel_refnos || []) {
      missing.set(id, missing.has(id) && missing.get(id) !== row.dbnum ? -1 : row.dbnum);
    }
  }
  const found = new Map<string, PanelFinding>();
  if (!Array.isArray(raw)) return found;
  let current = !fromLog;
  for (const line of raw) {
    const text = fromLog ? line?.text : line;
    if (typeof text !== 'string') continue;
    if (fromLog && /(?:phase=room_preload_plan|stage=essential-data event=begin)\b/.test(text)) {
      found.clear();
      current = true;
    }
    if (!current) continue;
    const hit = /(?:^|[\s：])dbnum=(\d+)\s+panel=(\d+_\d+)\s+stage=([a-z-]+)\s/.exec(text);
    if (!hit || missing.get(hit[2]) !== Number(hit[1])) continue;
    const id = hit[2];
    found.delete(id);
    if (hit[3] !== 'mesh-warm') continue;
    const reason = reasons.findIndex(([pattern]) => text.includes(pattern));
    if (reason >= 0) found.set(id, { reason, log: fromLog });
  }
  return found;
}

export interface RepairEvidence {
  panels: Map<string, PanelFinding>;
  depth: Map<string, number>;
  audit: string;
  notes: string[];
}

export function describeEvidence(kind: string, row: GuideRoom, evidence: RepairEvidence) {
  if (kind === 'geometry') return (row.missing_panel_refnos || []).filter(isId).map(id => {
    const hit = evidence.panels.get(id);
    const reason = hit && reasons[hit.reason]?.[1];
    return id + ' · ' + (reason ? reason + (hit.log ? '（日志线索）' : '') : '原因待核实');
  }).join('、');
  if (kind !== 'rules') return '';
  const count = evidence.depth.get(row.refno);
  if (count == null || !Number.isSafeInteger(count) || count < 0) return '未取得该房间的有效预览';
  return count ? '预览至 8 层可找到 ' + count + ' 块面板' : '预览至 8 层仍未找到面板';
}

export function depthSummary(evidence: RepairEvidence, total: number) {
  const n = evidence.depth.size;
  if (!n) return '';
  const found = [...evidence.depth.values()].filter(v => v > 0).length;
  return '8 层试算覆盖 ' + n + '/' + total + ' 间。' + (found
    ? found + ' 间能找到面板，建议用原关键字预览更深层级，核对全工程后再决定是否保存。'
    : '已覆盖的房间仍无面板。请核对源模型的房间节点和下级边界面板（PANE）。');
}

interface AuditResult {
  state?: string;
  generation?: string;
  reachable?: boolean;
  skipped_batches?: number;
  queued?: number;
  last_error?: unknown;
  dbnums?: Array<{ dbnum: number; roots: number; expected_roots?: number; failures_total?: number;
    stored_unchecked_roots?: number; problems_total?: number; classes?: Record<string, number> }>;
}

export function auditSummary(data: AuditResult, generation: string, selected: number[]) {
  if (!data || data.reachable === false) return '暂时无法读取计算复核结果。';
  if (data.state === 'empty' || data.state === 'disabled') return '还没有复核记录，可到计算复核区手动复核所选库。';
  if (!generation || data.generation !== generation) return '复核记录与当前房间模型版本无法核对，请重新复核。';
  const ids = new Set(selected);
  const dbs = Array.isArray(data.dbnums) ? data.dbnums.filter(d => d && ids.has(d.dbnum)) : [];
  if (data.state === 'running' || data.queued) {
    const progress = dbs.filter(d => Number.isSafeInteger(d.roots) && Number.isSafeInteger(d.expected_roots))
      .map(d => '库 ' + d.dbnum + ' 已复核 ' + d.roots + '/' + d.expected_roots + ' 个生成根');
    return '归属复核进行中，完成后请重新检查。' + progress.join('，');
  }
  if (data.state !== 'ok') return '复核结果不可用。';
  const incomplete = '所选库的复核记录不完整，请在计算复核区核对。';
  if (data.last_error || data.skipped_batches !== 0 || !ids.size || dbs.length !== ids.size) return incomplete;
  let pairs = 0, noRoom = 0, other = 0;
  for (const db of dbs) {
    if (!ids.delete(db.dbnum) || !Number.isSafeInteger(db.roots) || db.roots <= 0 ||
      db.expected_roots !== db.roots || db.failures_total !== 0 || db.stored_unchecked_roots !== 0 ||
      db.problems_total == null || !Number.isSafeInteger(db.problems_total) || db.problems_total < 0) return incomplete;
    pairs += db.problems_total;
    for (const key of ['no_room', 'room_model_failed', 'element_model_missing', 'wrong', 'stale_edge', 'undecidable']) {
      const n = db.classes?.[key];
      if (n == null || !Number.isSafeInteger(n) || n < 0) return incomplete;
      if (key === 'no_room') noRoom += n;
      else other += n;
    }
  }
  return '同版房间模型已复核 ' + selected.length + ' 个所选库，发现 ' + pairs +
    ' 处构件与面板判定差异。' + noRoom + ' 个构件无房间号，另有 ' + other +
    ' 个构件需核对。复核仅覆盖已生成的构件，不能据此认定空房。';
}

export function repairBaseline(diagnostics: Diagnostics) {
  return diagnostics.groups.flatMap(g => g.rows.map(r => ({
    kind: g.kind, id: r.refno, dbnum: r.dbnum, number: r.room_num,
    panels: g.kind === 'geometry' ? r.missing_panel_refnos || [] : []
  })));
}

// 只计同一房间、同一登记面板的正向证据。房间被过滤、换号、字段缺失都不算修复。
export function compareRepairs(before: ReturnType<typeof repairBaseline>, rows: GuideRoom[],
  previews: GuideRoom[], membersReady: boolean, panelsConsistent: boolean) {
  const current = new Map<string, GuideRoom | null>();
  for (const r of rows) current.set(r.refno, current.has(r.refno) ? null : r);
  const visible = new Set(previews.map(r => r.refno));
  let recovered = 0, uncertain = 0, pending = 0;
  for (const item of before) {
    const r = current.get(item.id);
    if (!r || !isId(item.id) || r.dbnum !== item.dbnum || r.room_num !== item.number) { uncertain++; continue; }
    if (item.kind === 'geometry') {
      if (!item.panels.length || !r.missing_panel_refnos || !item.panels.every(id => r.panel_refnos?.includes(id))) { uncertain++; continue; }
      if (item.panels.some(id => r.missing_panel_refnos!.includes(id))) { pending++; continue; }
      if (!panelsConsistent) { uncertain++; continue; }
    } else if (item.kind === 'rules') {
      if (r.panel_count == null) { uncertain++; continue; }
      if (!r.panel_count) { pending++; continue; }
      if (r.panel_refnos?.length !== r.panel_count) { uncertain++; continue; }
    } else {
      if (!membersReady || !knownCounts(r) || r.panel_count == null) { uncertain++; continue; }
      if (!visible.has(item.id)) { pending++; continue; }
    }
    recovered++;
  }
  return '复查原有 ' + before.length + ' 项 · 已恢复 ' + recovered + ' 项 · 仍待处理 ' + pending + ' 项 · 无法核实 ' + uncertain + ' 项';
}
