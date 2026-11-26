// 数据管理页（ADR-109）的纯函数：带类型标记的值怎么显示、怎么写成 SurrealQL、列怎么排、语句怎么切和生成。
// 代理发来的值是协议 6.15 的「带类型标记的 JSON」：普通值照常，SurrealDB 特有的类型是 { $surreal, q, v }。
// 写法的规矩和代理（deploy-agent/src/surreal_cbor.rs）一致：字符串双引号、JSON 那一套转义；对象键是简单标识符就不加引号；
// 表名不是简单标识符就用 ⟨…⟩。

export const MARK = '$surreal';

/** 带类型标记的一个值 */
export interface Typed {
  $surreal: string;
  /** SurrealQL 写法；没有就是写不回去（unknown） */
  q?: string;
  /** SurrealDB 的 JSON 写法 */
  v?: unknown;
  /** 种类是 object：用户数据里本身就带 $surreal 键的对象，内容在这里 */
  o?: Record<string, unknown>;
}

export function isTyped(v: unknown): v is Typed {
  return !!v && typeof v === 'object' && !Array.isArray(v) && typeof (v as Record<string, unknown>)[MARK] === 'string';
}

const isPlainObject = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v) && !isTyped(v);

/** 对象的内容：包了一层的（object 种类）拆开，不是对象给 null */
export function objectOf(v: unknown): Record<string, unknown> | null {
  if (isTyped(v)) return v.$surreal === 'object' && v.o ? v.o : null;
  return isPlainObject(v) ? v : null;
}

/** 写不回库里的值（NaN、无穷大、区间、不认识的标签） */
export class NotWritable extends Error {
  constructor(what: string) {
    super(`这条记录里有写不回去的值（${what}），不能在这里编辑`);
    this.name = 'NotWritable';
  }
}

const IDENT = /^[A-Za-z_][A-Za-z0-9_]*$/;
const RESERVED = new Set(['true', 'false', 'null', 'none']);
const isIdent = (s: string): boolean => IDENT.test(s) && !RESERVED.has(s.toLowerCase());

/** 字符串的 SurrealQL 写法 */
export function stringLiteral(s: string): string {
  let out = '"';
  for (const ch of s) {
    const c = ch.codePointAt(0) as number;
    if (ch === '"') out += '\\"';
    else if (ch === '\\') out += '\\\\';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else if (c === 8) out += '\\b';
    else if (c === 12) out += '\\f';
    else if (c < 0x20 || c === 0x7f) out += '\\u' + c.toString(16).padStart(4, '0');
    else out += ch;
  }
  return out + '"';
}

const keyLiteral = (k: string): string => (isIdent(k) ? k : stringLiteral(k));

function escapeAngle(s: string): string {
  return '⟨' + s.replace(/\\/g, '\\\\').replace(/⟩/g, '\\⟩') + '⟩';
}

/** 表名的写法 */
export function tableIdent(name: string): string {
  return isIdent(name) ? name : escapeAngle(name);
}

function numberLiteral(n: number): string {
  if (!Number.isFinite(n)) throw new NotWritable(String(n));
  return String(n);
}

export interface SurqlOptions {
  /** 分行缩进（短的对象和数组仍写在一行） */
  pretty?: boolean;
  /** 写不回去的值不抛错，写成给人看的文字（只用来显示） */
  lenient?: boolean;
}

const INLINE_MAX = 72;

/** 一个值的 SurrealQL 写法。里面有写不回去的值时抛 NotWritable（lenient 时不抛） */
export function surql(v: unknown, opts: SurqlOptions = {}, indent = ''): string {
  if (v === null || v === undefined) return 'NULL';
  if (typeof v === 'boolean') return v ? 'true' : 'false';
  if (typeof v === 'number') return numberLiteral(v);
  if (typeof v === 'string') return stringLiteral(v);
  if (isTyped(v)) {
    if (v.$surreal === 'object') return writeObject(v.o || {}, opts, indent);
    if (typeof v.q === 'string') return v.q;
    if (opts.lenient) return '‹' + String(v.v ?? v.$surreal) + '›';
    throw new NotWritable(String(v.v ?? v.$surreal));
  }
  if (Array.isArray(v)) {
    const items = v.map((x) => surql(x, opts, indent + '  '));
    return wrap('[', ']', items, opts, indent);
  }
  return writeObject(v as Record<string, unknown>, opts, indent);
}

function writeObject(o: Record<string, unknown>, opts: SurqlOptions, indent: string): string {
  const keys = Object.keys(o);
  if (!keys.length) return '{}';
  const items = keys.map((k) => keyLiteral(k) + ': ' + surql(o[k], opts, indent + '  '));
  return wrap('{', '}', items, opts, indent);
}

function wrap(open: string, close: string, items: string[], opts: SurqlOptions, indent: string): string {
  if (!items.length) return open + close;
  const pad = open === '{' ? ' ' : '';
  const inline = open + pad + items.join(', ') + pad + close;
  if (!opts.pretty || (inline.length <= INLINE_MAX && !inline.includes('\n'))) return inline;
  const inner = indent + '  ';
  return open + '\n' + items.map((s) => inner + s).join(',\n') + '\n' + indent + close;
}

/** 给 JSON 看法和导出用的普通 JSON：特殊值换成 SurrealDB 的 JSON 写法 */
export function toPlain(v: unknown): unknown {
  if (isTyped(v)) {
    if (v.$surreal === 'object') return toPlain(v.o || {});
    return v.v === undefined ? null : v.v;
  }
  if (Array.isArray(v)) return v.map(toPlain);
  if (isPlainObject(v)) {
    const out: Record<string, unknown> = {};
    for (const k of Object.keys(v)) out[k] = toPlain(v[k]);
    return out;
  }
  return v;
}

/** 记录 ID（带类型标记的 record）的写法；不是记录 ID 给 null */
export function recordIdOf(v: unknown): string | null {
  return isTyped(v) && v.$surreal === 'record' && typeof v.q === 'string' ? v.q : null;
}

const CELL_MAX = 80;
const clip = (s: string, n = CELL_MAX): string => (s.length > n ? s.slice(0, n - 1) + '…' : s);

/** 表格里一个格子的文字：短、一行；对象和数组只说有几项 */
export function cellText(v: unknown): string {
  if (v === undefined) return '';
  if (v === null) return 'NULL';
  if (typeof v === 'string') return clip(v.replace(/\s+/g, ' '));
  if (typeof v === 'number' || typeof v === 'boolean') return String(v);
  if (Array.isArray(v)) return v.length ? `[${v.length} 项]` : '[]';
  if (isTyped(v)) {
    switch (v.$surreal) {
      case 'object': return `{${Object.keys(v.o || {}).length} 个字段}`;
      case 'decimal': return String(v.v) + 'dec';
      case 'none': return 'NONE';
      case 'bytes': return `字节 ×${Array.isArray(v.v) ? v.v.length : 0}`;
      case 'record': case 'float': case 'geometry': return clip(String(v.q ?? v.v));
      case 'unknown': return '‹' + String(v.v) + '›';
      default: return clip(String(v.v ?? v.q ?? ''));
    }
  }
  const n = Object.keys(v as object).length;
  return n ? `{${n} 个字段}` : '{}';
}

/** 格子的提示：完整的写法（太长的截掉） */
export function cellTip(v: unknown): string {
  if (v === undefined) return '';
  const full = surql(v, { pretty: true, lenient: true });
  return full.length > 2000 ? full.slice(0, 2000) + '\n…' : full;
}

/** 列：字段定义 ∪ 这一页出现的键；id、in、out 在前，其余按名字（照 Surrealist 的 DataTable） */
export function columnsOf(rows: unknown[], defined: string[] = []): string[] {
  const seen = new Set<string>(defined.filter((d) => d && !d.includes('.') && !d.includes('[')));
  for (const r of rows) {
    const o = objectOf(r);
    if (o) for (const k of Object.keys(o)) seen.add(k);
  }
  const front = ['id', 'in', 'out'].filter((k) => seen.has(k));
  const rest = [...seen].filter((k) => !front.includes(k)).sort((a, b) => a.localeCompare(b, 'en', { sensitivity: 'base' }) || (a < b ? -1 : a > b ? 1 : 0));
  return front.concat(rest);
}

export type SortDir = 'asc' | 'desc';
export interface SortState { col: string; dir: SortDir }

/** 列头点一下：不排 → 升序 → 降序 → 不排；换了一列从升序开始 */
export function nextSort(cur: SortState | null, col: string): SortState | null {
  if (!cur || cur.col !== col) return { col, dir: 'asc' };
  return cur.dir === 'asc' ? { col, dir: 'desc' } : null;
}

export interface StatementSpan {
  /** 在原文里的起点（跳过了前面的空白） */
  start: number;
  text: string;
}

/** 按分号切语句：字符串、⟨…⟩、反引号、括号、注释里的分号不算；空语句不要 */
export function splitStatements(sql: string): StatementSpan[] {
  const out: StatementSpan[] = [];
  let depth = 0, quote = '', start = 0;
  const push = (end: number): void => {
    const raw = sql.slice(start, end);
    const lead = raw.length - raw.trimStart().length;
    const text = raw.trim();
    if (stripComments(text).trim()) out.push({ start: start + lead, text });
  };
  for (let i = 0; i < sql.length; i++) {
    const c = sql[i];
    if (quote) {
      if (c === '\\') i++;
      else if ((quote === '⟨' && c === '⟩') || c === quote) quote = '';
      continue;
    }
    if (c === '-' && sql[i + 1] === '-') {
      const nl = sql.indexOf('\n', i);
      i = nl < 0 ? sql.length : nl;
      continue;
    }
    if (c === '/' && sql[i + 1] === '*') {
      const end = sql.indexOf('*/', i + 2);
      i = end < 0 ? sql.length : end + 1;
      continue;
    }
    if (c === '"' || c === "'" || c === '`' || c === '⟨') quote = c;
    else if (c === '{' || c === '[' || c === '(') depth++;
    else if (c === '}' || c === ']' || c === ')') depth--;
    else if (c === ';' && depth <= 0) {
      push(i);
      start = i + 1;
    }
  }
  push(sql.length);
  return out;
}

function stripComments(s: string): string {
  return s.replace(/--[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '');
}

/** 语句的开头词（大写，跳过注释） */
export function leadWord(statement: string): string {
  const m = /^[\s(]*([A-Za-z]+)/.exec(stripComments(statement));
  return m ? m[1].toUpperCase() : '';
}

const WRITE_WORDS = new Set(['CREATE', 'UPDATE', 'UPSERT', 'DELETE', 'INSERT', 'RELATE', 'DEFINE', 'REMOVE', 'ALTER']);

/** 这条语句会改库（只读账号下它不生效） */
export const isWriteStatement = (statement: string): boolean => WRITE_WORDS.has(leadWord(statement));

/** 只读时执行前要问一句的：没有 LIMIT、不是 ONLY、不是数总数、目标不是一条记录的 SELECT */
export function selectsWithoutLimit(sql: string): string[] {
  return splitStatements(sql)
    .map((s) => s.text)
    .filter((t) => {
      if (leadWord(t) !== 'SELECT') return false;
      const bare = stripComments(t).replace(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|⟨(?:[^⟩\\]|\\.)*⟩/g, '""');
      if (/\bLIMIT\b/i.test(bare) || /\bFROM\s+ONLY\b/i.test(bare) || /\bGROUP\s+ALL\b/i.test(bare)) return false;
      const target = /\bFROM\s+([^\s,;]+)/i.exec(bare);
      return !(target && /^[A-Za-z_][A-Za-z0-9_]*:/.test(target[1]));
    });
}

/** 第 line 行第 col 列（都从 1 数）在原文里的位置；超出就落在最近的合法位置 */
export function offsetOf(text: string, line: number, col: number): number {
  let at = 0;
  for (let l = 1; l < line; l++) {
    const nl = text.indexOf('\n', at);
    if (nl < 0) return text.length;
    at = nl + 1;
  }
  const lineEnd = text.indexOf('\n', at);
  const end = lineEnd < 0 ? text.length : lineEnd;
  return Math.min(at + Math.max(0, col - 1), end);
}

/** 一条记录去掉 id 以后的 SurrealQL 写法（编辑框里的内容）。有写不回去的值时抛 NotWritable */
export function recordContent(record: unknown): string {
  const o = objectOf(record);
  if (!o) throw new NotWritable('不是一个对象');
  const rest: Record<string, unknown> = {};
  for (const k of Object.keys(o)) if (k !== 'id') rest[k] = o[k];
  return surql(rest, { pretty: true });
}

export const updateStatement = (id: string, content: string): string => `UPDATE ${id} CONTENT ${content.trim()};`;
export const createStatement = (table: string, content: string): string => `CREATE ${tableIdent(table)} CONTENT ${content.trim()};`;
export const deleteStatement = (ids: string[]): string => `DELETE ${ids.join(', ')};`;

/** 两次读到的同一条记录一样不一样（按写法比，键的先后不算） */
export function sameRecord(a: unknown, b: unknown): boolean {
  return surql(sortKeys(a), { lenient: true }) === surql(sortKeys(b), { lenient: true });
}

function sortKeys(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(sortKeys);
  const o = objectOf(v);
  if (!o || isTyped(v)) return v;
  const out: Record<string, unknown> = {};
  for (const k of Object.keys(o).sort()) out[k] = sortKeys(o[k]);
  return out;
}

export interface HistoryItem { sql: string; at: number }

/** 执行过的语句记进历史：同样的挪到最前，最多留 max 条 */
export function pushHistory(list: HistoryItem[], sql: string, at: number, max = 50): HistoryItem[] {
  const text = sql.trim();
  if (!text) return list;
  return [{ sql: text, at }].concat(list.filter((h) => h.sql !== text)).slice(0, max);
}

function csvCell(v: unknown): string {
  const p = toPlain(v);
  const s = p === undefined || p === null ? '' : typeof p === 'string' ? p : typeof p === 'object' ? JSON.stringify(p) : String(p);
  return /[",\r\n]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s;
}

/** 一组行导出成 CSV（带 BOM，Excel 打开中文不乱码） */
export function toCsv(rows: unknown[], columns: string[]): string {
  const lines = [columns.map(csvCell).join(',')];
  for (const r of rows) {
    const o = objectOf(r);
    lines.push(o ? columns.map((c) => csvCell(o[c])).join(',') : csvCell(r));
  }
  return '\uFEFF' + lines.join('\r\n') + '\r\n';
}

/** 表清单按种类分组（普通表、关系表、视图），置顶的单独一组放最前；组里按名字 */
export interface TableRow { name: string; kind: string; define: string }
export interface TableGroup { key: string; label: string; rows: TableRow[] }
const GROUPS: [string, string][] = [['normal', '普通表'], ['relation', '关系表'], ['view', '视图']];
export function groupTables(tables: TableRow[], query: string, pinned: string[]): TableGroup[] {
  const q = query.trim().toLowerCase();
  const hit = tables.filter((t) => !q || t.name.toLowerCase().includes(q));
  const out: TableGroup[] = [];
  const pins = hit.filter((t) => pinned.includes(t.name));
  if (pins.length) out.push({ key: 'pinned', label: '置顶', rows: pins });
  for (const [key, label] of GROUPS) {
    const rows = hit.filter((t) => !pinned.includes(t.name) && (t.kind === key || (key === 'normal' && !GROUPS.some(([k]) => k === t.kind))));
    if (rows.length) out.push({ key, label, rows });
  }
  return out;
}
