// 增量任务页「按名称」一档（ADR-098 名称口径）的纯函数：最近做完的批次里哪些能按名称看、请求地址怎么拼、
// 应答怎么写成页上的字。读和状态在 nameDiffStore。字段照后端 GET /api/v1/name-diff 的应答（规格 web-service-api §4.17）：
// 面板服务原样转发（GET /v1/name-diff，PROTOCOL §6.17），外面包一层 state / reason / code。

/** 元素行一页多少行 */
export const NAME_PAGE = 100;
/** 交付单元每次展开的行数：units[] 不分页，整库对比时可能上万条 */
export const NAME_UNIT_ROWS = 200;
/** 元素行的「变化」那一格先写几条摘要，其余点开这一行再看 */
export const NAME_CHANGE_LINES = 3;

export type NameCategory = 'added' | 'deleted' | 'modified' | 'unchanged';
/** 按类别筛：'' 是变化及换号（未修改的只出换了号的） */
export type NameFilter = '' | NameCategory;

export interface NameUnitRef {
  refno: string;
  noun: string;
  name: string;
}

export interface NameChange {
  kind?: string;
  text?: string;
}

/** 一个有名构件一行 */
export interface NameRow {
  name: string;
  noun: string;
  category: NameCategory;
  old_refno?: string | null;
  new_refno?: string | null;
  renumbered?: boolean;
  never_published?: boolean;
  unit?: NameUnitRef | null;
  /** unit 为空的原因：no_unit（不在任何单元里）、unit_unnamed（所在单元没有真实名字） */
  unit_scope?: string | null;
  changes?: NameChange[];
  changes_truncated?: boolean;
  renamed_from?: string | null;
  renamed_to?: string | null;
  noun_changed?: boolean;
}

/** 一个有真实名字的最小交付单元一条汇总 */
export interface NameUnit {
  refno: string;
  noun: string;
  name: string;
  category: NameCategory;
  old_refno?: string | null;
  new_refno?: string | null;
  renumbered?: boolean;
  never_published?: boolean;
  renamed_from?: string | null;
  renamed_to?: string | null;
  /** 下面四格只在「以上一次提资为基准」时有值 */
  baseline_sesno?: number | null;
  baseline_source?: string | null;
  baseline_problem?: string | null;
  superseded_refno?: string | null;
  changes?: string[];
  row_counts?: Partial<Record<NameCategory, number>>;
}

export interface NameReadManifest {
  repo?: string;
  commit?: string;
  path?: string;
}

export interface NameRulesEcho {
  auto_name_prefixes?: string[];
  pure_metadata?: string;
  read_manifest?: NameReadManifest | null;
}

export interface NameReport {
  dbnum: number;
  /** sessions（两个会话比）或 published（以上一次提资为基准） */
  baseline: string;
  a: number | null;
  target_sesno: number;
  rules?: NameRulesEcho | null;
  counts?: Partial<Record<NameCategory | 'renumbered' | 'never_published', number>>;
  units?: NameUnit[];
  stale_predecessors?: string[];
  rows?: NameRow[];
  duplicates?: Array<{ name: string; side: string; refnos: string[] }>;
  same_name_elsewhere?: Array<{ name: string; dbnum: number; refno: string }>;
  skipped?: { unnamed?: number; auto_named?: number; unnamed_units?: number };
  truncated?: boolean;
  next_cursor?: string | null;
  elapsed_ms?: number;
  stats?: Record<string, number>;
  warnings?: string[];
}

/** 面板服务的答复（PROTOCOL §6.17） */
export interface NameDiffAnswer {
  state?: string;
  reason?: string | null;
  code?: string | null;
  report?: NameReport | null;
}

/** 一次对比：一批增量的会话区间（from 到 b）、两个会话（a 到 b）、以上一次提资为基准（只有库号） */
export type NameQuery =
  | { kind: 'window'; dbnum: number; from: number; b: number }
  | { kind: 'sessions'; dbnum: number; a: number; b: number }
  | { kind: 'published'; dbnum: number };

/** 最近做完的一批增量 */
export interface NameBatch {
  key: string;
  dbnum: number;
  from: number;
  to: number;
  ok: boolean;
  applied?: boolean;
  at: string;
}

/** 页上的一句说明：retry 是句末要不要「重试」 */
export interface NameNote {
  text: string;
  tone: '' | 'warn' | 'bad';
  retry: boolean;
}

export const NAME_AGENT_OLD = '面板服务版本较旧，没有按名称对比的接口：先升级面板服务';

const isNum = (v: unknown): v is number => typeof v === 'number' && isFinite(v);

// 最近做完的批次（jobs_summary.recent）里能按名称看的：增量批次、带会话区间。首次导入和整库重建的区间从会话链的头上开始，
// 前面没有可比的基准；只生成模型的批次不动数据。顺序照 recent（新的在前）。
export function nameBatches(recent: unknown): NameBatch[] {
  const out: NameBatch[] = [];
  for (const d of Array.isArray(recent) ? recent : []) {
    if (!d || d.intent !== '增量' || !isNum(d.dbnum) || !isNum(d.start_sesno) || !isNum(d.end_sesno)) continue;
    if (d.dbnum <= 0 || d.start_sesno <= 1 || d.start_sesno > d.end_sesno) continue;
    const at = typeof d.at === 'string' ? d.at : '';
    out.push({ key: [d.dbnum, d.start_sesno, d.end_sesno, at].join('|'), dbnum: d.dbnum, from: d.start_sesno, to: d.end_sesno, ok: !!d.ok, applied: d.data_applied ?? !!d.ok, at });
  }
  return out;
}

// 请求地址。点了「未修改」把没换号的也列出来，其余时候未修改的只出换了号的（后端的缺省）。
export function nameDiffPath(q: NameQuery, filter: NameFilter, cursor: string, limit: number = NAME_PAGE): string {
  const p: string[] = ['dbnum=' + q.dbnum];
  if (q.kind === 'window') p.push('from=' + q.from, 'b=' + q.b);
  else if (q.kind === 'sessions') p.push('a=' + q.a, 'b=' + q.b);
  if (filter) p.push('category=' + filter);
  if (filter === 'unchanged') p.push('unchanged=all');
  p.push('limit=' + limit);
  if (cursor) p.push('cursor=' + encodeURIComponent(cursor));
  return '/v1/name-diff?' + p.join('&');
}

// 手工入口的三个框：库号必填；两个会话都填是两个会话比，都不填是以上一次提资为基准。填得不对回一句话。
export function nameManualQuery(dbnum: string, a: string, b: string): { query: NameQuery | null; error: string } {
  const num = (s: string): number | null => {
    const t = String(s == null ? '' : s).trim();
    if (!t) return null;
    return /^\d+$/.test(t) && Number(t) > 0 ? Number(t) : NaN;
  };
  const d = num(dbnum), x = num(a), y = num(b);
  if (d == null) return { query: null, error: '先填库号' };
  if (isNaN(d)) return { query: null, error: '库号要填正整数' };
  if (x == null && y == null) return { query: { kind: 'published', dbnum: d }, error: '' };
  if (x == null || y == null) return { query: null, error: '两个会话要么都填，要么都不填' };
  if (isNaN(x) || isNaN(y)) return { query: null, error: '会话号要填正整数' };
  if (x >= y) return { query: null, error: '基准会话要早于目标会话' };
  return { query: { kind: 'sessions', dbnum: d, a: x, b: y }, error: '' };
}

/** 结果卡片的标题：比的是什么 */
export function nameQueryTitle(q: NameQuery | null): string {
  if (!q) return '按名称对比';
  if (q.kind === 'window') return `库 ${q.dbnum} · 批次 ${q.from} → ${q.b}`;
  if (q.kind === 'sessions') return `库 ${q.dbnum} · 会话 ${q.a} → ${q.b}`;
  return `库 ${q.dbnum} · 以上一次提资为基准`;
}

function tookText(ms: number): string {
  return ms < 60000 ? (ms / 1000).toFixed(1) + ' s' : Math.floor(ms / 60000) + ' 分 ' + Math.round((ms % 60000) / 1000) + ' 秒';
}

/** 标题后面那一句：各类行数、换号数、用时 */
export function nameSummary(r: NameReport | null): string {
  if (!r) return '';
  const c = r.counts || {};
  const n = (k: NameCategory | 'renumbered' | 'never_published'): number => Number(c[k]) || 0;
  return [
    `新增 ${n('added')}`, `删除 ${n('deleted')}`, `修改 ${n('modified')}`, `未修改 ${n('unchanged')}`, `换号 ${n('renumbered')}`,
    r.baseline === 'published' ? `从未提资 ${n('never_published')}` : '',
    isNum(r.elapsed_ms) ? `用时 ${tookText(r.elapsed_ms)}` : ''
  ].filter(Boolean).join(' · ');
}

/** 基准是什么：两个会话比写基准和目标会话；以上一次提资为基准写目标会话和各种基准来源各几个单元 */
export function nameBaselineText(r: NameReport | null): string {
  if (!r) return '';
  if (r.baseline !== 'published') return `基准会话 ${r.a == null ? '—' : r.a}，目标会话 ${r.target_sesno}`;
  const count: Record<string, number> = {};
  for (const u of Array.isArray(r.units) ? r.units : []) {
    const k = u.never_published ? 'never' : u.baseline_problem || u.baseline_source || 'none';
    count[k] = (count[k] || 0) + 1;
  }
  const words: Array<[string, string]> = [
    ['published_sesno', '提资时记的会话'], ['fingerprint_sesno', '指纹里的会话'], ['superseded_record', '接替旧单元'],
    ['no_baseline', '没有基准'], ['baseline_not_on_chain', '基准会话不在会话链上'], ['never', '从未提资']
  ];
  const parts = words.filter(([k]) => count[k]).map(([k, w]) => `${w} ${count[k]} 个`);
  const groups = r.stats && isNum(r.stats.baseline_groups) ? r.stats.baseline_groups : null;
  return [`目标会话 ${r.target_sesno}（这个库现在入库到的会话）`, parts.length ? '各单元的基准：' + parts.join(' · ') : '', groups == null ? '' : `分 ${groups} 组对比`]
    .filter(Boolean).join('；');
}

/** 按类别筛的片：rows 是这一类的行数（筛选、翻页之前的），null 不写 */
export function nameFilterChips(r: NameReport | null): Array<{ filter: NameFilter; label: string; rows: number | null }> {
  const c = (r && r.counts) || {};
  const n = (k: NameCategory): number | null => (isNum(c[k]) ? (c[k] as number) : null);
  return [
    { filter: '', label: '变化及换号', rows: null },
    { filter: 'added', label: '新增', rows: n('added') },
    { filter: 'deleted', label: '删除', rows: n('deleted') },
    { filter: 'modified', label: '修改', rows: n('modified') },
    { filter: 'unchanged', label: '未修改', rows: n('unchanged') }
  ];
}

export function nameCategoryWord(c: string): string {
  return ({ added: '新增', deleted: '删除', modified: '修改', unchanged: '未修改' } as Record<string, string>)[c] || c || '';
}

export function nameCategoryTone(c: string): string {
  return ({ added: 'ok', deleted: 'bad', modified: 'warn' } as Record<string, string>)[c] || '';
}

/** 参考号那一格：换了号写「旧 → 新」，没换写现在的（删除的写旧的） */
export function nameRefText(r: { old_refno?: string | null; new_refno?: string | null; renumbered?: boolean }): string {
  const o = r.old_refno || '', n = r.new_refno || '';
  if (r.renumbered && o && n) return `${o} → ${n}`;
  return n || o || '—';
}

/** 所属单元那一格：own 是这一行自己就是单元 */
export function nameUnitText(r: NameRow): { text: string; own: boolean } {
  if (r.unit && r.unit.name) return { text: r.unit.name, own: r.unit.name === r.name && r.unit.noun === r.noun };
  if (r.unit_scope === 'no_unit') return { text: '不在单元里', own: false };
  if (r.unit_scope === 'unit_unnamed') return { text: '所在单元没有名字', own: false };
  return { text: '—', own: false };
}

/** 一行的全部变化：改名、同名不同类型、从未提资这几句在前，后面是后端给的摘要 */
export function nameChangeLines(r: NameRow): string[] {
  const out: string[] = [];
  if (r.renamed_from) out.push(`由 ${r.renamed_from} 改名而来`);
  if (r.renamed_to) out.push(`改名为 ${r.renamed_to}`);
  if (r.noun_changed) out.push('同名不同类型：不配对，旧的算删除、新的算新增');
  if (r.never_published) out.push('从未提资');
  for (const c of Array.isArray(r.changes) ? r.changes : []) if (c && c.text) out.push(String(c.text));
  return out;
}

/** 「变化」那一格：先写前几条，多出来的写「等 n 条」 */
export function nameChangeBrief(r: NameRow, max: number = NAME_CHANGE_LINES): string {
  const all = nameChangeLines(r);
  if (!all.length) return '';
  return all.slice(0, max).join('；') + (all.length > max || r.changes_truncated ? ` 等 ${all.length}${r.changes_truncated ? '+' : ''} 条` : '');
}

/** 交付单元的基准那一格（只在以上一次提资为基准时有值） */
export function nameUnitBaseline(u: NameUnit): string {
  if (u.never_published) return '从未提资';
  const problem = ({ no_baseline: '没有基准', baseline_not_on_chain: '基准会话不在会话链上' } as Record<string, string>)[u.baseline_problem || ''] || u.baseline_problem || '';
  if (problem) return problem;
  if (u.baseline_sesno == null) return '';
  const source = ({ published_sesno: '提资时记的', fingerprint_sesno: '指纹里的', superseded_record: '接替旧单元' } as Record<string, string>)[u.baseline_source || ''] || u.baseline_source || '';
  return `会话 ${u.baseline_sesno}` + (source ? `（${source}）` : '');
}

/** 属于这个单元的各类行数，只写不是 0 的 */
export function nameUnitRows(u: NameUnit): string {
  const c = u.row_counts || {};
  return (['added', 'deleted', 'modified', 'unchanged'] as NameCategory[])
    .filter((k) => Number(c[k]) > 0).map((k) => `${nameCategoryWord(k)} ${c[k]}`).join(' · ');
}

// 交付单元那张表：有变化的、换了号的、基准有问题的排在前面（各自保持名称序），首次展示 NAME_UNIT_ROWS 行。
export function nameUnitList(r: NameReport | null, limit = NAME_UNIT_ROWS): { total: number; notable: number; shown: NameUnit[] } {
  const units = r && Array.isArray(r.units) ? r.units : [];
  const notable = units.filter((u) => u.category !== 'unchanged' || u.renumbered || u.baseline_problem);
  const rest = units.filter((u) => !(u.category !== 'unchanged' || u.renumbered || u.baseline_problem));
  return { total: units.length, notable: notable.length, shown: notable.concat(rest).slice(0, limit) };
}

/** 折叠在表下面的几样：重名、别的库里的同名、被跳过的数量、告警 */
export function nameExtras(r: NameReport | null): { summary: string; duplicates: string[]; elsewhere: string[]; skipped: string; warnings: string[] } {
  const dups = r && Array.isArray(r.duplicates) ? r.duplicates : [];
  const else_ = r && Array.isArray(r.same_name_elsewhere) ? r.same_name_elsewhere : [];
  const warnings = r && Array.isArray(r.warnings) ? r.warnings.map(String) : [];
  const s = (r && r.skipped) || {};
  const skipped = `没有名字的元素 ${Number(s.unnamed) || 0} 个 · 自动命名的元素 ${Number(s.auto_named) || 0} 个 · 没有真实名字的单元 ${Number(s.unnamed_units) || 0} 个`;
  return {
    summary: `重名 ${dups.length} · 别的库里同名 ${else_.length} · 告警 ${warnings.length}`,
    duplicates: dups.map((d) => `${d.name}（${d.side === 'base' ? '基准一侧' : '目标一侧'}：${(Array.isArray(d.refnos) ? d.refnos : []).join('、')}）`),
    elsewhere: else_.map((e) => `${e.name}：库 ${e.dbnum} 的 ${e.refno}`),
    skipped,
    warnings
  };
}

/** 规则口径：是否启用 rs-server 提资读取清单跳过纯元数据 */
export function nameRulesText(r: NameReport | null): string {
  const rules = r && r.rules;
  if (!rules || !rules.pure_metadata) return '';
  if (rules.pure_metadata === 'manifest') {
    const m = rules.read_manifest;
    const shortCommit = m && m.commit ? String(m.commit).slice(0, 12) : '';
    const src = [m && m.repo ? String(m.repo) : '', shortCommit].filter(Boolean).join('@');
    return '规则：按提资读取清单跳过纯元数据' + (src ? `（${src}）` : '');
  }
  if (rules.pure_metadata === 'stamps_only') {
    return '规则：仅跳过时间戳与维护字段（未启用提资读取清单）';
  }
  return '规则：纯元数据判定 ' + String(rules.pure_metadata);
}

/** 当前页本地筛选：支持按「仅换号」与关键字（名称、类型、参考号、所属单元、变化）过滤 */
export function nameRowMatches(r: NameRow, search: string, renumberedOnly: boolean): boolean {
  if (renumberedOnly && !r.renumbered) return false;
  const q = String(search || '').trim().toLowerCase();
  if (!q) return true;
  const hay = [
    r.name || '',
    r.noun || '',
    nameRefText(r),
    nameUnitText(r).text,
    nameChangeLines(r).join(' ')
  ].join('\n').toLowerCase();
  return hay.includes(q);
}

/** 翻页：只有一页时是 null */
export function namePager(page: number, rows: number, r: NameReport | null): { text: string; prevOff: boolean; nextOff: boolean } | null {
  if (!r) return null;
  const more = !!(r.truncated && r.next_cursor);
  if (page <= 0 && !more) return null;
  return { text: `第 ${page + 1} 页 · 本页 ${rows} 行` + (more ? '' : ' · 最后一页'), prevOff: page <= 0, nextOff: !more };
}

// 后端判定「这个问题没法答」的几种（不是系统出了错）：会话不在链上、基准不在目标之前、库还没入库、范围节点不存在。
const NAME_CANNOT_ANSWER = ['INVALID_VERSION_PAIR', 'SESSION_NOT_FOUND', 'REFNO_NOT_FOUND', 'DB_NOT_INGESTED'];

// 比不出来时页上那一句。后端太旧（没有这条接口）不算出错。
export function nameUnavailable(res: NameDiffAnswer | null | undefined): NameNote {
  const reason = res && res.reason ? String(res.reason) : '';
  const state = res && res.state;
  if (state === 'backend_down') return { text: reason || '后端没在跑：先一键启动', tone: 'warn', retry: true };
  if (state === 'backend_too_old') return { text: '这个后端还不支持按名称对比：升级后端以后再看', tone: '', retry: false };
  if (state === 'not_provided') return { text: reason || '这套部署不提供按名称对比', tone: '', retry: false };
  if (res && res.code && NAME_CANNOT_ANSWER.includes(String(res.code))) return { text: reason || '这两个会话比不了', tone: 'warn', retry: false };
  return { text: '比不出来' + (reason ? '：' + reason : ''), tone: 'bad', retry: true };
}
