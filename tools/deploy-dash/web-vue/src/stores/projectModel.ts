// 项目管理页（ADR-108）的纯函数：必备数据库（SYST / COMM / MISC / GLB / GLOB / DICT）此刻的状态、默认选哪个库、
// 属性怎么排、重新初始化确认框的文字、元素页的查询串与说明、写入时间怎么显示。
// 数据是协议 6.16 的 GET /v1/project 与 GET /v1/project/elements（样例见 deploy-dash-proto/tests/fixtures/project-*.json）。
// 判定和文字与旧网页的项目管理页一致（ADR-108「没做的」第 3 条），函数体只加了类型标注。

export const PROJ_PAGE = 50;

/** 一个库在数据队列里的一行（libraries[].queue[]） */
export interface ProjQueueRow {
  task_id?: string;
  state: string;
  intent?: string;
  /** 重新初始化是谁发起的：manual 是人工点的（暂停中照样出队） */
  reinit_trigger?: string | null;
  start_sesno?: number | null;
  end_sesno?: number | null;
}

/** 一个库最近一次写入；status 是 writing 就是上次没写完 */
export interface ProjWriteState {
  status: string;
  intent?: string;
  start_sesno?: number | null;
  end_sesno?: number | null;
  /** 后端给的是 UTC（带 Z），显示前经 projTime 换成本机时间 */
  started_at?: string | null;
  finished_at?: string | null;
}

/** 一个必备数据库（GET /v1/project 的 libraries[]） */
export interface ProjLib {
  dbnum: number;
  db_type?: string;
  /** 文件属于哪个工程；和站点的工程不同时（外部引用的库）在文件名后面注一句 */
  project?: string;
  file_name?: string;
  file_path?: string;
  file_latest_sesno?: number | null;
  applied_sesno?: number | null;
  applied_sesno_time?: string | null;
  initialized?: boolean;
  write_state?: ProjWriteState | null;
  queue?: ProjQueueRow[];
  excluded?: boolean;
  excluded_reason?: string | null;
  excluded_detail?: string | null;
  /** 库里的元素数；null 是没数出来（见 warnings） */
  elements?: number | null;
  nouns?: { noun: string; rows: number }[];
}

/** GET /v1/project 的答复 */
export interface ProjMeta {
  state: string;
  reason?: string;
  project?: string;
  mdb?: string;
  namespace?: string;
  /** ingest 或 read-through（读透形态不摄入，libraries 是空的） */
  data_face?: string;
  queue_paused?: boolean;
  libraries?: ProjLib[];
  warnings?: string[];
}

/** 元素页的一行 */
export interface ProjElement {
  refno: string;
  name?: string | null;
  noun?: string;
  sesno?: number | null;
  owner?: string | null;
  attributes?: Record<string, unknown>;
}

/** GET /v1/project/elements 的答复 */
export interface ProjElementsPage {
  state: string;
  reason?: string;
  dbnum?: number;
  db_type?: string;
  noun?: string | null;
  q?: string | null;
  start?: number;
  limit?: number;
  total?: number;
  items?: ProjElement[];
  /** 后端隐去的属性（口令一类不出服务器） */
  redacted?: string[];
  /** 值太长、只给了开头的属性 */
  truncated?: string[];
}

/** 一个库此刻的状态：tone 是 chip 的样式（ok / accent / warn / bad / 空） */
export interface ProjLibState {
  key: string;
  text: string;
  tone: string;
}

// 一个必备数据库此刻的状态：{ key, text, tone }。tone 是 chip 的样式（ok / accent / warn / bad / 空）。
// 暂停中照样出队的只有两种：从没入过库的首载（ADR-107）和人工点的重新初始化（ADR-108），其余排着的行等打开增量同步。
export function projLibState(lib: ProjLib | null | undefined, paused: boolean): ProjLibState {
  if (!lib) return { key: 'unknown', text: '—', tone: '' };
  if (lib.excluded) return { key: 'excluded', text: '不在本期范围', tone: '' };
  const rows = Array.isArray(lib.queue) ? lib.queue : [];
  const running = rows.find(r => r.state === 'running');
  const waiting = rows.find(r => r.state === 'queued' || r.state === 'held');
  if (running) return { key: 'running', text: running.intent === 'reinitialize' ? '正在重新初始化' : '正在写入', tone: 'accent' };
  if (lib.write_state && lib.write_state.status === 'writing') return { key: 'torn', text: '上次没写完，下次开工前回退重跑', tone: 'warn' };
  if (waiting) {
    const reinit = waiting.intent === 'reinitialize';
    const released = (reinit && waiting.reinit_trigger === 'manual') || (waiting.intent === 'apply_window' && Number(waiting.start_sesno) === 1);
    if (paused && !released) return { key: 'held', text: '排队中，打开增量同步后执行', tone: 'warn' };
    return { key: 'queued', text: reinit ? '排队等重新初始化' : '排队中', tone: 'accent' };
  }
  const applied = Number(lib.applied_sesno) || 0;
  const latest = Number(lib.file_latest_sesno) || 0;
  if (!lib.initialized || applied <= 0) return { key: 'missing', text: '未入库', tone: 'bad' };
  if (latest > applied) return { key: 'behind', text: `落后 ${latest - applied} 个会话`, tone: 'warn' };
  // 库里比文件新：文件被换成了旧的（回退）。路径迁移等别的文件身份异常要拿登记身份对现场文件，这一页的接口不带。
  if (latest > 0 && applied > latest) return { key: 'anomaly', text: `异常：库里到会话 ${applied}，文件只到 ${latest}（文件回退了？）`, tone: 'bad' };
  return { key: 'ok', text: '已入库', tone: 'ok' };
}

// 默认选中的库：有 SYST 选 SYST，否则第一个没被排除的。
export function projDefaultLib(libs: ProjLib[] | null | undefined): number | null {
  const list = (Array.isArray(libs) ? libs : []).filter(l => !l.excluded);
  const syst = list.find(l => String(l.db_type || '').toUpperCase() === 'SYST');
  return syst ? syst.dbnum : (list.length ? list[0].dbnum : null);
}

// 属性一行一个：名称、类型、父这几样在前，其余按键名；数组连成一串，对象原样写成 JSON。
export const PROJ_ATTR_FIRST = ['NAME', 'TYPE', 'OWNER', 'REFNO', 'DESC'];
export function projAttrText(v: unknown): string {
  if (v == null) return '—';
  if (Array.isArray(v)) return v.map(projAttrText).join(', ');
  if (typeof v === 'object') return JSON.stringify(v);
  return String(v);
}
export function projAttrRows(attrs: Record<string, unknown> | null | undefined): [string, string][] {
  const rank = (k: string) => { const i = PROJ_ATTR_FIRST.indexOf(k); return i < 0 ? PROJ_ATTR_FIRST.length : i; };
  return Object.keys(attrs || {})
    .sort((a, b) => rank(a) - rank(b) || (a < b ? -1 : a > b ? 1 : 0))
    .map((k): [string, string] => [k, projAttrText(attrs![k])]);
}

// 读不到时说给人听的那句（面板服务答复里的 state / reason）。
export function projUnavailableText(res: { state?: string; reason?: string | null } | null | undefined): string {
  const reason = res && res.reason ? String(res.reason) : '';
  const state = res && res.state;
  if (state === 'backend_down') return reason || '后端没在跑：先一键启动';
  if (state === 'backend_too_old') return reason || '这个版本的后端没有项目管理接口，先升级后端';
  if (state === 'not_provided') return reason || '这套部署不提供项目管理';
  return '读不到必备数据' + (reason ? '：' + reason : '');
}

// 重新初始化的确认框：dbnums 为 null 是全部（没被排除的）必备数据库。
export function projReinitText(libs: ProjLib[] | null | undefined, dbnums: number[] | null, paused: boolean): { title: string; body: string } {
  const list = (Array.isArray(libs) ? libs : []).filter(l => !l.excluded);
  const picked = dbnums == null ? list : list.filter(l => dbnums.includes(l.dbnum));
  const names = picked.map(l => `${l.db_type} ${l.dbnum}`);
  const title = picked.length === 1 && dbnums != null
    ? `重新初始化 ${names[0]}？`
    : `重新初始化${dbnums == null ? '全部' : ''} ${picked.length} 个必备数据库？`;
  const lines = [
    picked.length > 1 ? '库：' + names.slice(0, 20).join('、') + (names.length > 20 ? ` 等 ${names.length} 个` : '') : '',
    '会清掉这些库在数据库里的数据（元素、属性、父子关系和水位），再按当前文件重新解析入库；设计库不动。',
    '排进数据队列，必备数据先跑；提交后到「增量任务」看进度，任务记录里也有一行。',
    paused ? '增量同步现在是暂停的：人工点的重新初始化照样执行，其余排着的增量仍等打开增量同步。' : ''
  ].filter(Boolean);
  return { title, body: lines.join('\n') };
}

export function projElementsPath(dbnum: number, noun: string, q: string, start: number, limit?: number): string {
  const p = new URLSearchParams();
  p.set('dbnum', String(dbnum));
  if (noun) p.set('noun', noun);
  if (q) p.set('q', q);
  if (start) p.set('start', String(start));
  p.set('limit', String(limit || PROJ_PAGE));
  return '/v1/project/elements?' + p.toString();
}

// 元素页上方的说明：后端隐去了哪些属性、哪些属性的值太长只给了开头。
export function projElemNoteTexts(page: Pick<ProjElementsPage, 'redacted' | 'truncated'> | null | undefined): string[] {
  const out = [];
  if (page && Array.isArray(page.redacted) && page.redacted.length) out.push(`已隐去 ${page.redacted.join('、')}（口令一类的属性不出服务器）`);
  if (page && Array.isArray(page.truncated) && page.truncated.length) out.push(`${page.truncated.join('、')} 的值太长，只显示开头（数组前 64 项、文字前 2000 字）`);
  return out;
}

// 后端的写状态时间是 UTC（带 Z）：换成本机时间再显示；解不开的原样给。
export function projTime(t: string | null | undefined): string {
  if (!t) return '';
  const ms = Date.parse(t);
  if (isNaN(ms)) return String(t);
  const d = new Date(ms);
  const p2 = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${p2(d.getHours())}:${p2(d.getMinutes())}`;
}
