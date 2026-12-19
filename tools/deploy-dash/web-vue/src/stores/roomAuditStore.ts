// 「房间 · 计算复核」（DbOption 的 room_audit 开关）：读 GET /v1/rooms/audit，按库列出生产判据与网格复核结果对不上的地方；
// 开关写 PUT /v1/rooms/audit（重启后端生效），「复核整库」发 POST /v1/rooms/audit/run。在房间页和概览页时读（概览卡片的角标），
// 复核进行中且看着房间页时每 5 秒再读一次。问题表可导出 CSV，每行能跳到 plant-ui 的房间树。
import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { toCsv } from './dataModel';
import { useFleetStore } from './fleetStore';
import { useUiStore } from './uiStore';

export const AUDIT_POLL_MS = 5000;

export type AuditClassKey = 'false_negative' | 'false_positive' | 'undecidable' | 'strength_distorted';
export const AUDIT_CLASSES: { key: AuditClassKey; label: string; tip: string }[] = [
  { key: 'false_negative', label: '漏判', tip: '判定器说构件与房间相交或在房间内，生产没有写归属' },
  { key: 'false_positive', label: '误判', tip: '生产写了归属，判定器说构件与房间不相交' },
  { key: 'undecidable', label: '判不了', tip: '房间面板网格不闭合，或构件网格建不成三角网，判定器给不出结论' },
  { key: 'strength_distorted', label: '比例失真', tip: '生产存的重叠体积比例与判定器体积求交相差超过 0.001' }
];
const CLASS_LABEL: Record<string, string> = Object.fromEntries(AUDIT_CLASSES.map((c) => [c.key, c.label]));

/** 构件的最终类：一个构件够得上几类时取最靠前的（后端按这个次序定）。 */
export type ElementClassKey = 'room_model_failed' | 'element_model_missing' | 'wrong' | 'stale_edge' | 'undecidable' | 'no_room' | 'correct';
export const ELEMENT_CLASSES: { key: ElementClassKey; label: string; tip: string }[] = [
  { key: 'room_model_failed', label: '房间模型生成失败', tip: '构件挂着或对着的房间面板在房间模型里坏了（网格不闭合、没有几何），这块面板上的归属都不可信' },
  { key: 'element_model_missing', label: '构件模型缺失', tip: '构件自己的网格读不出、包围盒不可用或建不成三角网，没法复核' },
  { key: 'wrong', label: '计算错误', tip: '漏判、误判或比例失真：生产判据和网格复核结果对不上' },
  { key: 'stale_edge', label: '库里的边过期', tip: '库里存的房间归属和按当前房间模型算出来的不一样：初始化或增量没刷到、写库失败' },
  { key: 'undecidable', label: '判不了', tip: '判定器给不出结论（网格对不受支持等）' },
  { key: 'no_room', label: '未匹配房间', tip: '构件不在任何有号房间里。室外、管廊上的构件本来就没有房间；房间号为空或不合命名规则的房间也不算归属' },
  { key: 'correct', label: '已核项一致', tip: '每块候选面板上生产判据与判定器都一致，且属于至少一个有号的房间' }
];
const ELEMENT_LABEL: Record<string, string> = Object.fromEntries(ELEMENT_CLASSES.map((c) => [c.key, c.label]));
const ELEMENT_ORDER: Record<string, number> = Object.fromEntries(ELEMENT_CLASSES.map((c, i) => [c.key, i]));
const SUB_LABEL: Record<string, string> = { ...CLASS_LABEL, outside: '不在房间内', room_identity: '房间登记待核', stored_fields: '存储字段不符' };

export type AuditView = 'elements' | 'units' | 'pairs';
export const AUDIT_VIEWS: { key: AuditView; label: string; tip: string }[] = [
  { key: 'elements', label: '按构件', tip: '每个有问题的构件一行，最要紧的类排前面' },
  { key: 'units', label: '按最小交付单元', tip: '每个生成根（BRAN / HANG / SUPPO / EQUI 等）一行，点一行展开它的问题构件' },
  { key: 'pairs', label: '按面板对', tip: '计算错误的明细：每个（构件, 面板）对一行，带生产判据和判定器的原话' }
];

const reasonLabels: Record<string, string> = {
  source_unverified: '无法核对源模型与持久化实例', budget_time: '积分时间耗尽', budget_depth: '细分深度上限', budget_cells: '单元数量上限',
  budget_queue: '细分队列上限', invalid_interval: '区间无效', invalid_intersection: '求交失败',
  invalid_solid: '构件实体无效', invalid_room: '房间实体无效', missing_panel: '面板无可用几何',
  unconfirmed_contact: '零体积接触未定', uncertain_interval: '比例区间未定',
  incomplete_input: '输入不全', shadow_primary: '主房间待核', empty_root: '空根未获豁免',
  read_failure: '读取失败', source_without_instance: '源树候选无独立实例', no_room: '未匹配房间',
  undecidable: '几何未定', unnumbered_panel: '无号面板', unaccounted_edge: '来源未核实',
  query_unavailable: '查询不可用', protected_edge: '受保护的旧边', bounds_conflict: '记录盒冲突',
  stored_unchecked: '未检查存储', room_model_failed: '房间模型不可用'
};

/** 仅描述对应任务的 V2 结果。试算与源目录问题独立展示。 */
export function currentRoomAudit(run: ApiData): boolean {
  return !!run && !run.legacy_read_only && run.schema_version === 4 &&
    run.oracle_version === 'winding-union-column-v7' && run.predicate_version === 'room-predicate-exact-mesh-v2.2';
}

export function v2Acceptance(run: ApiData): string {
  if (!currentRoomAudit(run) || run?.status !== 'completed') return '';
  if (run.v2_verdict === 'failed' || run.issues > 0) return 'V2 归属验收未通过';
  const complete = run.confidence === 'complete' && run.v2_verdict === 'passed' && run.verdict !== 'failed' &&
    run.unchecked === 0 && run.issues === 0 && run.failed_roots === 0 && run.observed_failures === 0 &&
    run.provisional_changes === 0 && run.root_coverage === 1 && run.roots > 0 &&
    run.processed === run.roots && run.scanned_roots === run.roots &&
    run.evidence_counts?.root_replay === run.roots && run.evidence_counts?.source_replay === 1 &&
    run.distinct_elements > 0 && run.evidence_counts?.shadow_primary === run.distinct_elements &&
    run.evidence_counts?.room_union > 0 && !run.evidence_counts?.pair && !run.evidence_counts?.stored_fields &&
    Number.isSafeInteger(run.watermark?.state_revision) && run.watermark.state_revision >= 0 &&
    run.generation && run.watermark?.model_room_generation === run.generation &&
    run.watermark.model_sesno > 0 && run.watermark.applied_sesno === run.watermark.model_sesno;
  return complete ? 'V2 归属验收通过' : 'V2 归属验收未完成';
}

export function runCoverage(run: ApiData): string {
  const ratio = run.root_coverage;
  return typeof ratio === 'number' && Number.isFinite(ratio) && ratio >= 0 && ratio <= 1
    ? (ratio * 100).toFixed(2) + '%' : '未知';
}

export function runReasons(run: ApiData): string[] {
  return Object.entries(run.reason_counts || {})
    .filter(([, value]) => Number(value) > 0)
    .sort((a, b) => Number(b[1]) - Number(a[1]))
    .map(([key, n]) => (reasonLabels[key] || key) + ' ' + n);
}

export interface AuditHead {
  /** 一句话结论 */
  text: string;
  tone: '' | 'warn' | 'bad' | 'ok';
  /** 开关勾着没有（配置里写的，下次启动后端生效） */
  configured: boolean;
  /** 配置和后端此刻生效的不一样：要重启后端 */
  restart: boolean;
  /** 能不能手动复核（「复核整库」「复核全部库」）；不看 room_audit 开关，只要后端连得上 */
  canRun: boolean;
}

/** 一句话结论与开关状态（纯函数）。 */
export function auditHead(d: ApiData): AuditHead {
  if (!d) return { text: '正在读取复核结果…', tone: '', configured: false, restart: false, canRun: false };
  const configured = !!d.configured;
  if (d.reachable === false) return { text: d.reason || '读不到复核结果', tone: 'warn', configured, restart: false, canRun: false };
  const enabled = !!d.enabled;
  const restart = configured !== enabled;
  if (!enabled && (!d.state || d.state === 'disabled')) {
    return configured
      ? { text: '房间计算复核已打开，重启后端后生效。也可以点「复核全部库」手动复核已算完的房间', tone: 'warn', configured, restart, canRun: true }
      : { text: '计算过程中的自动复核未开启。可以点「复核全部库」或选一个库，手动复核已算完的房间归属', tone: '', configured, restart, canRun: true };
  }
  const tail = !enabled ? '（手动复核；自动复核未开启）' : restart ? '（已关闭，重启后端后停止复核）' : '';
  if (d.state === 'running') return { text: `复核进行中，排队 ${d.queued || 0} 批${tail}`, tone: '', configured, restart, canRun: true };
  if (d.state === 'empty') return { text: `复核已开启，还没有结果：生成模型后、或点「复核整库」后这里会出结果${tail}`, tone: '', configured, restart, canRun: true };
  const rootErrors = dbList(d).reduce((sum, x) => sum + (Number(x.root_errors) || 0), 0);
  const n = Math.max(0, (Number(d.problems) || 0) - rootErrors);
  if (rootErrors) return {
    text: `复核出错 ${rootErrors} 个生成根，另有 ${n} 个问题构件，请查看单元明细${tail}`,
    tone: 'bad', configured, restart, canRun: true
  };
  const skipped = d.skipped_batches ? `；队列满跳过 ${d.skipped_batches} 批` : '';
  const noRoom = dbList(d).reduce((s, x) => s + (Number(x.classes && x.classes.no_room) || 0), 0);
  const incomplete = d.queued || d.skipped_batches || d.last_error || d.missing_panels || d.unnumbered_room_panels ||
    dbList(d).some((x) => x.stored_unchecked_roots > 0 || x.failures_total > 0 || (x.expected_roots != null && x.roots !== x.expected_roots)) ||
    d.last_runs?.some((x: ApiData) => x.verdict !== 'passed') || d.verification_scope === 'diagnostic';
  if (n === noRoom && !d.last_error && !d.skipped_batches && !d.queued && !d.missing_panels &&
      !d.unnumbered_room_panels && d.last_runs?.length && d.last_runs.every((r: ApiData) => v2Acceptance(r) === 'V2 归属验收通过')) {
    const note = n ? '当前诊断中有 ' + n + ' 个构件未匹配房间。' : '当前诊断未发现差异。';
    return { text: note + '各库的验收范围与待复查项见下方整库报告。' + tail, tone: '', configured, restart, canRun: true };
  }
  if (n && n === noRoom) return { text: `复核发现 ${n} 个构件未匹配房间，室外或管廊构件可能无需归属。${incomplete ? '部分结果待核对。' : ''}${skipped}${tail}`,
    tone: 'warn', configured, restart, canRun: true };
  if (!n && incomplete) return { text: '已核项未发现差异，尚未通过完整验收' + skipped + tail, tone: 'warn', configured, restart, canRun: true };
  const only = noRoom ? `（其中未匹配房间 ${noRoom} 个）` : '';
  const unit = dbList(d).some((x) => x.classes) ? '个构件有问题' : '处问题';
  return n
    ? { text: `复核发现 ${n} ${unit}${only}${skipped}${tail}`, tone: 'bad', configured, restart, canRun: true }
    : { text: `复核结果全部一致${skipped}${tail}`, tone: 'ok', configured, restart, canRun: true };
}

const dbList = (d: ApiData): ApiData[] => (d && d.reachable !== false && Array.isArray(d.dbnums) ? d.dbnums : []);

/** 概览卡片的角标（纯函数）：复核开着、有问题或复核失败才有，数的是全部库的问题数加复核失败数。
 *  「房间号缺失」不算：室外、管廊上的构件本来就没有房间，房间页的一句话结论里照样会说。 */
export function auditBadge(d: ApiData): { n: number; text: string; tip: string } | null {
  if (!d || d.reachable === false || !d.enabled) return null;
  const dbs = dbList(d);
  if (dbs.some((x) => x.classes)) {
    const counts: (readonly [string, number])[] = ELEMENT_CLASSES.filter((c) => c.key !== 'correct' && c.key !== 'no_room').map((c) => [c.label, dbs.reduce((s, x) => s + (Number(x.classes && x.classes[c.key]) || 0), 0)] as const);
    const rootErrors = dbs.reduce((sum, x) => sum + (Number(x.root_errors) || 0), 0);
    if (rootErrors) counts.push(['生成根复核出错', rootErrors]);
    const n = counts.reduce((s, [, k]) => s + k, 0);
    if (!n) return null;
    const tip = '房间计算复核：' + counts.filter(([, k]) => k).map(([l, k]) => `${l} ${k}`).join('、') + '。点一下到房间页看明细';
    return { n, text: `复核问题 ${n}`, tip };
  }
  const problems = dbs.reduce((s, x) => s + (Number(x.problems_total) || 0), 0);
  const failures = dbs.reduce((s, x) => s + (Number(x.failures_total) || 0), 0);
  const n = problems + failures;
  if (!n) return null;
  const tip = `房间计算复核：${problems} 处问题` + (failures ? `、${failures} 件复核失败` : '') + '。点一下到房间页看明细';
  return { n, text: `复核问题 ${n}`, tip };
}

export interface AuditDbRow {
  dbnum: number;
  pairs: number;
  agree: number;
  counts: Record<AuditClassKey, number>;
  problems: number;
  failures: number;
  at: string;
  /** 复核过的构件数；老后端没有构件级结论时是 null */
  elements: number | null;
  classes: Record<ElementClassKey, number>;
  /** 「已复核 / 应复核」生成根，应复核不知道（没点过复核整库）时只给已复核 */
  rootsText: string;
  /** 有几根没查库里的边（mem 档或读库失败） */
  storedUnchecked: number;
}

const pad = (n: number) => String(n).padStart(2, '0');
function fmtAt(ms: number): string {
  if (!ms) return '—';
  const d = new Date(ms);
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** 每库一行（纯函数）。 */
export function auditDbRows(d: ApiData): AuditDbRow[] {
  return dbList(d).map((x: ApiData) => {
    const c = x.counts || {};
    return {
      dbnum: Number(x.dbnum),
      pairs: Number(x.pairs) || 0,
      agree: Number(c.agree) || 0,
      counts: Object.fromEntries(AUDIT_CLASSES.map((k) => [k.key, Number(c[k.key]) || 0])) as Record<AuditClassKey, number>,
      problems: Number(x.problems_total) || 0,
      failures: Number(x.failures_total) || 0,
      at: fmtAt(Number(x.audited_at_ms) || 0),
      elements: x.classes ? Number(x.elements) || 0 : null,
      classes: Object.fromEntries(ELEMENT_CLASSES.map((k) => [k.key, Number(x.classes && x.classes[k.key]) || 0])) as Record<ElementClassKey, number>,
      rootsText: x.expected_roots != null ? `${Number(x.roots) || 0} / ${x.expected_roots}` : String(Number(x.roots) || 0),
      storedUnchecked: Number(x.stored_unchecked_roots) || 0
    };
  });
}

export interface AuditElementRow {
  dbnum: number;
  root: string;
  /** 所属最小交付单元，显示用：类型 + 名字，没有名字时是 refno */
  unit: string;
  element: string;
  label: string;
  cls: ElementClassKey;
  clsLabel: string;
  sub: string;
  rooms: string;
  detail: string;
}

const unitText = (noun: string, name: string, root: string) => (name ? `${noun ? noun + ' ' : ''}${name}` : `${noun ? noun + ' ' : ''}${root}`);

/** 构件级问题行（纯函数）：按库、按最终类筛；`root` 给了只要这个单元的。 */
export function auditElementRows(d: ApiData, dbnum: number | null, cls: string, root?: string): AuditElementRow[] {
  const rows: AuditElementRow[] = [];
  for (const db of dbList(d).filter((x: ApiData) => dbnum == null || Number(x.dbnum) === dbnum)) {
    for (const p of db.element_problems || []) {
      if (root && p.root !== root) continue;
      rows.push({
        dbnum: Number(db.dbnum),
        root: p.root,
        unit: unitText(p.unit_noun || '', p.unit_name || '', p.root),
        element: p.element,
        label: p.name || p.label || p.element,
        cls: p.class,
        clsLabel: ELEMENT_LABEL[p.class] || p.class,
        sub: p.sub ? SUB_LABEL[p.sub] || p.sub : '',
        rooms: (p.room_nums || []).join('、') || '—',
        detail: p.detail || ''
      });
    }
  }
  rows.sort((a, b) => (ELEMENT_ORDER[a.cls] ?? 99) - (ELEMENT_ORDER[b.cls] ?? 99));
  return cls ? rows.filter((r) => r.cls === cls) : rows;
}

export interface AuditUnitRow {
  dbnum: number;
  root: string;
  noun: string;
  name: string;
  elements: number;
  classes: Record<ElementClassKey, number>;
  worst: ElementClassKey | '';
  worstLabel: string;
  at: string;
  note: string;
}

/** 最小交付单元行（纯函数）：最差类排前面；`cls` 给了只要含这一类构件的单元；`all` 为假时不列全部正确的单元。 */
export function auditUnitRows(d: ApiData, dbnum: number | null, cls: string, all: boolean): AuditUnitRow[] {
  const rows: AuditUnitRow[] = [];
  for (const db of dbList(d).filter((x: ApiData) => dbnum == null || Number(x.dbnum) === dbnum)) {
    for (const u of db.units || []) {
      const c = u.classes || {};
      const row: AuditUnitRow = {
        dbnum: Number(db.dbnum),
        root: u.root,
        noun: u.noun || '',
        name: u.name || '',
        elements: Number(u.elements) || 0,
        classes: Object.fromEntries(ELEMENT_CLASSES.map((k) => [k.key, Number(c[k.key]) || 0])) as Record<ElementClassKey, number>,
        worst: u.worst || '',
        worstLabel: u.worst ? ELEMENT_LABEL[u.worst] || u.worst : u.note ? '复核出错' : '没有构件',
        at: fmtAt(Number(u.audited_at_ms) || 0),
        note: u.note || ''
      };
      if (cls ? row.classes[cls as ElementClassKey] > 0 : all || row.note || (row.worst && row.worst !== 'correct')) rows.push(row);
    }
  }
  rows.sort((a, b) => (a.worst ? ELEMENT_ORDER[a.worst] ?? 99 : -1) - (b.worst ? ELEMENT_ORDER[b.worst] ?? 99 : -1) || a.root.localeCompare(b.root));
  return rows;
}

/** 构件行导出成 CSV（纯函数）。 */
export function auditElementCsv(rows: AuditElementRow[]): string {
  const cols = ['库', '最小交付单元', '单元编号', '类别', '子类', '构件', '构件编号', '房间号', '说明'];
  return toCsv(
    rows.map((r) => ({ 库: r.dbnum, 最小交付单元: r.unit, 单元编号: r.root, 类别: r.clsLabel, 子类: r.sub, 构件: r.label, 构件编号: r.element, 房间号: r.rooms === '—' ? '' : r.rooms, 说明: r.detail })),
    cols
  );
}

/** 单元行导出成 CSV（纯函数）。 */
export function auditUnitCsv(rows: AuditUnitRow[]): string {
  const cols = ['库', '单元编号', '类型', '名字', '构件数', '最差类', ...ELEMENT_CLASSES.map((c) => c.label), '复核时刻', '说明'];
  return toCsv(
    rows.map((r) => ({
      库: r.dbnum, 单元编号: r.root, 类型: r.noun, 名字: r.name, 构件数: r.elements, 最差类: r.worstLabel,
      ...Object.fromEntries(ELEMENT_CLASSES.map((c) => [c.label, r.classes[c.key]])),
      复核时刻: r.at, 说明: r.note
    })),
    cols
  );
}

export interface AuditProblemRow {
  dbnum: number;
  label: string;
  element: string;
  /** 房间号（显示用） */
  room: string;
  /** 房间的 refno（跳 plant-ui 房间树用）；复核失败行、老后端的行是空串 */
  roomRefno: string;
  panel: string;
  cls: string;
  clsLabel: string;
  production: string;
  oracle: string;
}

const pct = (f: unknown) => (typeof f === 'number' ? ` · 重叠 ${(f * 100).toFixed(1)}%` : '');

/** 问题行（纯函数）：`dbnum` 为 null 时是全部库，否则只那个库；可按类别筛。每库里复核不下去的记录排在最后，类别记作「复核失败」。 */
export function auditProblemRows(d: ApiData, dbnum: number | null, cls: string): AuditProblemRow[] {
  const dbs = dbList(d).filter((x: ApiData) => dbnum == null || Number(x.dbnum) === dbnum);
  const rows: AuditProblemRow[] = [];
  for (const db of dbs) {
    const n = Number(db.dbnum);
    for (const p of db.problems || []) {
      const prod = p.production;
      rows.push({
        dbnum: n,
        label: p.name || p.label || p.element,
        element: p.element,
        room: p.room_num || '—',
        roomRefno: p.room || '',
        panel: p.panel,
        cls: p.class,
        clsLabel: CLASS_LABEL[p.class] || p.class,
        production: prod ? `${prod.relation || '在内点 ' + prod.inside_count}${pct(prod.overlap_fraction)}` : '未写归属',
        oracle: `${p.relation}${pct(p.overlap_fraction)}${p.panel_closed === false ? ' · 面板不闭合' : ''}${p.overlap_error ? ' · ' + p.overlap_error : ''}`
      });
    }
    for (const f of db.failures || []) {
      rows.push({ dbnum: n, label: f.label, element: '', room: '—', roomRefno: '', panel: '', cls: 'failure', clsLabel: '复核失败', production: '—', oracle: f.error });
    }
  }
  return cls ? rows.filter((r) => r.cls === cls) : rows;
}

/** 问题行导出成 CSV（纯函数；带 BOM，Excel 直接打开不乱码）。 */
export function auditCsv(rows: AuditProblemRow[]): string {
  const cols = ['库', '类别', '构件', '构件编号', '房间号', '房间编号', '面板', '生产判据', '判定器'];
  return toCsv(
    rows.map((r) => ({
      库: r.dbnum,
      类别: r.clsLabel,
      构件: r.label,
      构件编号: r.element,
      房间号: r.room === '—' ? '' : r.room,
      房间编号: r.roomRefno,
      面板: r.panel,
      生产判据: r.production,
      判定器: r.oracle
    })),
    cols
  );
}

function downloadText(filename: string, content: string): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') return;
  const href = URL.createObjectURL(new Blob([content], { type: filename.endsWith('.json') ? 'application/json' : 'text/csv;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = href;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(href), 1000);
}

export const useRoomAuditStore = defineStore('roomAudit', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const why = (e: unknown) => errWhy(e, fleet.activeBase, fleet.pageHost);
  const data = ref<ApiData>(null);
  /** 问题表看哪个库；null 是全部库 */
  const selected = ref<number | null>(null);
  const cls = ref('');
  /** 问题表的视图：按构件 / 按最小交付单元 / 按面板对；后端没有构件级结论时只有面板对 */
  const view = ref<AuditView>('elements');
  /** 单元视图里也列全部正确的单元 */
  const showAll = ref(false);
  /** 单元视图里展开的那个单元（生成根 refno） */
  const expanded = ref('');
  const msg = ref('');
  const busy = ref(false);
  let timer: ReturnType<typeof setTimeout> | null = null;

  const head = computed(() => auditHead(data.value));
  const badge = computed(() => auditBadge(data.value));
  const dbRows = computed(() => auditDbRows(data.value));
  /** 后端给了构件级结论（新后端） */
  const hasElements = computed(() => dbRows.value.some((r) => r.elements != null));
  const curView = computed<AuditView>(() => (hasElements.value ? view.value : 'pairs'));
  const problems = computed(() => auditProblemRows(data.value, selected.value, curView.value === 'pairs' ? cls.value : ''));
  const elementRows = computed(() => auditElementRows(data.value, selected.value, curView.value === 'elements' ? cls.value : ''));
  const unitRows = computed(() => auditUnitRows(data.value, selected.value, curView.value === 'units' ? cls.value : '', showAll.value));
  const expandedRows = computed(() => (expanded.value ? auditElementRows(data.value, null, '', expanded.value) : []));
  /** 眼下这张表有几行 */
  const shown = computed(() => (curView.value === 'elements' ? elementRows.value.length : curView.value === 'units' ? unitRows.value.length : problems.value.length));

  let sequence = 0;
  const previewLimited = computed(() => dbList(data.value)
    .filter((db) => selected.value == null || Number(db.dbnum) === selected.value)
    .some((db) => curView.value === 'pairs'
      ? db.problems_total > (db.problems || []).length || db.failures_total > (db.failures || []).length
      : db.element_problems_total > (db.element_problems || []).length));

  async function load(): Promise<void> {
    const reading = ++sequence;
    if (timer) clearTimeout(timer);
    timer = null;
    try {
      const result = await api('/v1/rooms/audit');
      if (reading !== sequence) return;
      data.value = result;
    } catch (e) {
      if (reading !== sequence || isStale(e)) return;
      data.value = { reachable: false, reason: '读不到复核结果：' + why(e), configured: data.value ? data.value.configured : false };
    }
    if (selected.value != null && !dbRows.value.some((r) => r.dbnum === selected.value)) selected.value = null;
    if (data.value && data.value.state === 'running' && ui.curView === 'rooms') timer = setTimeout(() => void load(), AUDIT_POLL_MS);
  }

  async function setEnabled(on: boolean): Promise<void> {
    busy.value = true;
    try {
      const r = await api('/v1/rooms/audit', { method: 'PUT', body: JSON.stringify({ enabled: on }) });
      msg.value = r && r.note ? r.note : '';
    } catch (e) {
      if (isStale(e)) return;
      msg.value = '保存失败：' + why(e);
    } finally {
      busy.value = false;
    }
    await load();
  }

  async function submit(dbnum?: number): Promise<void> {
    if (busy.value) return;
    busy.value = true;
    const scope = dbnum == null ? '全部库' : '库 ' + dbnum;
    msg.value = '正在准备复核' + scope + '，大库可能需要一些时间。';
    try {
      try {
        const r = await api('/v1/rooms/audit/run', { method: 'POST', body: JSON.stringify({ dbnum }) });
        const n = dbnum == null && Array.isArray(r?.dbnums) ? r.dbnums.length : 0;
        const rejected = Object.keys(r?.rejected || {});
        msg.value = rejected.length
          ? `已受理 ${n} 个库，未受理 ${rejected.length} 个库（${rejected.join('、')}），请仅重试未受理的库。`
          : `已开始复核${scope}（${n ? n + ' 个库，' : ''}${r?.roots ?? '?'} 个生成根）`;
      } catch (e) {
        if (isStale(e)) return;
        const status = (e as ApiError)?.status;
        msg.value = dbnum != null && status && status >= 400 && status < 500 && status !== 408
          ? '复核没有开始：' + why(e)
          : '尚未确认复核是否开始，请先刷新查看进度，避免重复提交。' + why(e);
      }
      await load();
    } finally {
      busy.value = false;
    }
  }
  const runDbnum = (dbnum: number) => submit(dbnum);
  const runAll = () => submit();

  const history = ref<ApiData[]>([]);
  const plan = ref<ApiData>(null);
  const difference = ref<ApiData>(null);
  const runsPath = '/v1/rooms/audit/runs';
  watch(() => fleet.epoch, () => {
    sequence++;
    if (timer) clearTimeout(timer);
    timer = null;
    selected.value = null;
    expanded.value = '';
    cls.value = '';
    history.value = [];
    plan.value = null;
    difference.value = null;
    data.value = null;
    msg.value = '';
    if (ui.curView === 'rooms' || ui.curView === 'overview') void load();
  });
  async function reportAction(action: 'history' | 'cancel' | 'plan' | 'repair' | 'diff' | 'download', id = '') {
    if (busy.value) return;
    const path = runsPath + '/' + id;
    busy.value = true;
    msg.value = '';
    try {
      if (action === 'history') {
        history.value = await api(runsPath);
        if (!history.value.length) msg.value = '暂无整库复核报告';
      } else if (action === 'cancel') {
        await api(path + '/cancel', { method: 'POST' });
        msg.value = '已请求取消，等待当前计算结束';
      } else if (action === 'plan') {
        difference.value = null;
        plan.value = await api(path + '/repair-plan');
      } else if (action === 'repair') {
        if (plan.value?.run_id !== id || !plan.value.can_recompute || plan.value.repair) return;
        const dbnum = plan.value.dbnum;
        const epoch = fleet.epoch;
        const confirmed = await ui.askConfirm({
          title: '重算整库房间关系',
          body: `将写入库 ${dbnum} 的全部房间关系，成功后自动复验。确认继续？`,
          danger: true, okLabel: '确认重算'
        });
        if (!confirmed || epoch !== fleet.epoch || plan.value?.run_id !== id) return;
        plan.value.repair = await api(path + '/repair', { method: 'POST', body: JSON.stringify({ dbnum, confirm_run: id }) });
        msg.value = '已提交重算，可重新打开修复清单查看进度';
      } else if (action === 'diff') {
        difference.value = await api(path + '/diff');
      } else {
        const summary = await api(path);
        const items: ApiData[] = [];
        for (;;) {
          const page = await api(path + '/findings?limit=500&offset=' + items.length);
          items.push(...page.items);
          if (!page.has_more) break;
          if (!page.items.length) throw new Error('明细分页中断，请重新读取报告');
        }
        if (summary.findings_rows != null && summary.findings_rows !== items.length) {
          throw new Error('明细行数与摘要不符，已停止下载');
        }
        downloadText('房间复核-' + id + '.json', JSON.stringify({ summary, items }));
      }
    } catch (e) {
      if (!isStale(e)) msg.value = '报告操作失败：' + why(e);
    } finally {
      busy.value = false;
    }
    if (action === 'cancel' || action === 'repair') await load();
  }

  /** 点库那一行：只看这个库；再点一次回到全部库 */
  function select(dbnum: number): void {
    selected.value = selected.value === dbnum ? null : dbnum;
  }
  function setClass(key: string): void {
    cls.value = key;
  }
  /** 换视图：类别口径不同（构件 / 单元用七类，面板对用判定器四类），筛选清掉 */
  function setView(v: AuditView): void {
    if (view.value === v) return;
    view.value = v;
    cls.value = '';
    expanded.value = '';
  }
  function toggleUnit(root: string): void {
    expanded.value = expanded.value === root ? '' : root;
  }

  /** 把眼下表里的行（按库、类别筛过的）存成 CSV；随视图换口径 */
  function exportCsv(): void {
    const d = new Date();
    const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
    const scope = (selected.value == null ? '全部库' : `库${selected.value}`) + (previewLimited.value && curView.value !== 'units' ? '-预览' : '');
    if (curView.value === 'elements') downloadText(`房间复核-按构件-${scope}-${stamp}.csv`, auditElementCsv(elementRows.value));
    else if (curView.value === 'units') downloadText(`房间复核-按最小交付单元-${scope}-${stamp}.csv`, auditUnitCsv(unitRows.value));
    else downloadText(`房间复核问题-${scope}-${stamp}.csv`, auditCsv(problems.value));
  }

  /** 概览角标：切到房间页，问题表放开到全部库、全部类别，滚到复核区 */
  function focus(): void {
    selected.value = null;
    cls.value = '';
    ui.switchView('rooms');
    requestAnimationFrame(() => {
      const el = document.getElementById('room-audit');
      if (el && typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'start', behavior: 'smooth' });
    });
  }

  watch(
    () => ui.curView,
    (v) => {
      if (v === 'rooms' || v === 'overview') void load();
      else if (timer) {
        clearTimeout(timer);
        timer = null;
      }
    }
  );

  return {
    previewLimited, data, selected, cls, view, showAll, expanded, msg, busy, head, badge, dbRows, hasElements, curView, problems, elementRows, unitRows, expandedRows, shown,
    history, plan, difference, reportAction, load, setEnabled, runDbnum, runAll, select, setClass, setView, toggleUnit, exportCsv, focus
  };
});
