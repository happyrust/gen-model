// 「数据管理」页（ADR-109）：照 Surrealist 浏览表、查询；读走 /v1/db/*（代理用库里的只读账号），
// 写模式下走 POST /v1/db/write（root），每次执行前弹写确认框列出全部语句和目标。
// 进页才读，不进状态轮询；切换服务器或站点时全部清掉、写模式退出、没答的写确认框当作取消。
// 查询标签页、历史、收藏、置顶的表、每页行数存在浏览器里，按服务器 + 站点分开。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef } from 'vue';
import { hostOf } from '../domain/core.js';
import { api, type ApiData } from '../services/apiClient';
import { copyText } from '../services/clipboard';
import {
  NotWritable, createStatement, deleteStatement, nextSort, offsetOf, pushHistory, recordContent, sameRecord, selectsWithoutLimit, splitStatements,
  updateStatement, type HistoryItem, type SortState, type TableRow
} from './dataModel';
import { useFleetStore } from './fleetStore';
import { guarded } from './guarded';
import { DATA_PAGE_KEY_PREFIX } from './storageKeys';
import { useUiStore } from './uiStore';

/** 写模式闲置多久自动退出 */
export const WRITE_IDLE_MS = 15 * 60 * 1000;
export const PAGE_SIZES = [25, 50, 100, 200] as const;
/** 一个查询标签页最多存多少字（浏览器存储有限） */
const TAB_SAVE_MAX = 64 * 1024;

export interface DbInfo {
  state: string; reason: string; version: string; ns: string; db: string; viewer_ready: boolean; write_allowed: boolean; tables: number;
}
export interface DbPage {
  state: string; reason: string; table: string; start: number; limit: number; has_more: boolean; sorted: boolean; rows: unknown[]; time: string;
}
export interface DbStatement { status: string; time: string; result: unknown; rows: number | null; truncated: boolean }
export interface DbQueryResult {
  state: string; reason: string; mode: string; statements: DbStatement[]; truncated: boolean; error_line: number | null; error_column: number | null; elapsed_ms: number;
}
export interface QueryTab { id: number; name: string; sql: string }
export interface Favorite { name: string; sql: string }
export type DataSection = 'explore' | 'query' | 'migration' | 'legacy-export';

interface Saved { tabs: QueryTab[]; activeTab: number; history: HistoryItem[]; favorites: Favorite[]; pinned: string[]; limit: number }

const enc = encodeURIComponent;
const errText = (e: unknown): string => (e instanceof Error ? e.message : String(e));
const firstTab = (): QueryTab => ({ id: 1, name: '查询 1', sql: 'INFO FOR DB;' });

export const useDataStore = defineStore('data', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  const section = ref<DataSection>('explore');

  // =========================================================================
  // 库的概况与表清单
  // =========================================================================
  const info = ref<DbInfo | null>(null);
  const infoErr = ref('');
  const tables = ref<TableRow[]>([]);
  const tablesLoaded = ref(false);
  const tablesErr = ref('');
  const tableQuery = ref('');
  const pinned = ref<string[]>([]);

  /** 页面顶上那一句：库用不了的原因；能用是 '' */
  const problem = computed<string>(() => {
    if (infoErr.value) return '读不到数据库的情况：' + infoErr.value;
    const i = info.value;
    if (!i || i.state === 'ok') return '';
    const what: Record<string, string> = {
      not_configured: '站点还没配置好数据库',
      db_down: '连不上数据库（多半没在跑）',
      auth_failed: '数据库不认账号',
      timeout: '数据库没有答复'
    };
    return (what[i.state] || '数据库用不了') + (i.reason ? '：' + i.reason : '');
  });
  const writeAllowed = computed(() => !!info.value && info.value.write_allowed);

  async function loadInfo(): Promise<void> {
    await guarded(async () => {
      info.value = (await api('/v1/db/info')) as DbInfo;
      infoErr.value = '';
    }, (e) => { infoErr.value = errText(e); });
  }

  async function loadTables(): Promise<void> {
    await guarded(async () => {
      const d: ApiData = await api('/v1/db/tables');
      tables.value = d.tables || [];
      tablesErr.value = d.state === 'ok' ? '' : d.reason || d.state;
      tablesLoaded.value = true;
    }, (e) => { tablesErr.value = errText(e); tablesLoaded.value = true; });
  }

  function togglePin(name: string): void {
    pinned.value = pinned.value.includes(name) ? pinned.value.filter((n) => n !== name) : pinned.value.concat(name);
    persist();
  }

  // =========================================================================
  // 表浏览
  // =========================================================================
  const active = ref('');
  const page = shallowRef<DbPage | null>(null);
  const pageErr = ref('');
  const pageLoading = ref(false);
  /** 过滤框里的字（回车才生效）和已经生效的那一段 */
  const filterText = ref('');
  const filter = ref('');
  const sort = ref<SortState | null>(null);
  const start = ref(0);
  const limit = ref<number>(50);
  const count = ref<number | null>(null);
  const countNote = ref('');
  const fields = ref<string[]>([]);
  const selected = ref<string[]>([]);
  let pageSeq = 0;
  let countSeq = 0;

  function openTable(name: string): void {
    active.value = name;
    filterText.value = '';
    filter.value = '';
    sort.value = null;
    start.value = 0;
    selected.value = [];
    page.value = null;
    count.value = null;
    fields.value = [];
    void loadFields(name);
    void loadPage();
    void loadCount();
  }

  async function loadFields(name: string): Promise<void> {
    await guarded(async () => {
      const d: ApiData = await api('/v1/db/table?name=' + enc(name));
      if (active.value === name) fields.value = (d.fields || []).map((f: ApiData) => String(f.name));
    }, () => undefined);
  }

  function recordsPath(): string {
    let p = `/v1/db/records?table=${enc(active.value)}&start=${start.value}&limit=${limit.value}`;
    if (sort.value) p += `&order=${enc(sort.value.col)}&dir=${sort.value.dir}`;
    if (filter.value) p += '&filter=' + enc(filter.value);
    return p;
  }

  async function loadPage(): Promise<void> {
    if (!active.value) return;
    const seq = ++pageSeq;
    pageLoading.value = true;
    await guarded(async () => {
      const d = (await api(recordsPath())) as DbPage;
      if (seq !== pageSeq) return;
      page.value = d;
      pageErr.value = d.state === 'ok' ? '' : d.reason || d.state;
      selected.value = [];
    }, (e) => { if (seq === pageSeq) pageErr.value = errText(e); });
    if (seq === pageSeq) pageLoading.value = false;
  }

  async function loadCount(): Promise<void> {
    if (!active.value) return;
    const seq = ++countSeq;
    count.value = null;
    countNote.value = '正在数…';
    await guarded(async () => {
      const d: ApiData = await api(`/v1/db/count?table=${enc(active.value)}` + (filter.value ? '&filter=' + enc(filter.value) : ''));
      if (seq !== countSeq) return;
      count.value = typeof d.count === 'number' ? d.count : null;
      countNote.value = d.state === 'ok' ? '' : d.state === 'timeout' ? '总数没数出来（超时）' : '总数没数出来';
    }, () => { if (seq === countSeq) countNote.value = '总数没数出来'; });
  }

  function setSort(col: string): void {
    sort.value = nextSort(sort.value, col);
    start.value = 0;
    void loadPage();
  }

  function applyFilter(): void {
    filter.value = filterText.value.trim();
    start.value = 0;
    void loadPage();
    void loadCount();
  }

  function goPage(delta: number): void {
    start.value = Math.max(0, start.value + delta * limit.value);
    void loadPage();
  }

  function setLimit(n: number): void {
    limit.value = n;
    start.value = 0;
    persist();
    void loadPage();
  }

  function refreshTable(): void {
    void loadPage();
    void loadCount();
  }

  function toggleSelected(id: string, on?: boolean): void {
    const has = selected.value.includes(id);
    const want = on === undefined ? !has : on;
    if (want && !has) selected.value = selected.value.concat(id);
    else if (!want && has) selected.value = selected.value.filter((x) => x !== id);
  }

  // =========================================================================
  // 记录抽屉
  // =========================================================================
  const drawer = reactive({
    open: false,
    id: '',
    record: null as unknown,
    loading: false,
    err: '',
    view: 'surql' as 'surql' | 'json',
    mode: 'view' as 'view' | 'edit' | 'create',
    /** 编辑或新建时编辑器里的内容 */
    text: '',
    /** 新建到哪张表 */
    table: ''
  });
  let recordSeq = 0;

  async function openRecord(id: string): Promise<void> {
    Object.assign(drawer, { open: true, id, record: null, loading: true, err: '', mode: 'view', text: '', table: '' });
    const seq = ++recordSeq;
    await guarded(async () => {
      const d: ApiData = await api('/v1/db/record?id=' + enc(id));
      if (seq !== recordSeq) return;
      drawer.record = d.record ?? null;
      drawer.err = d.state !== 'ok' ? d.reason || d.state : d.record ? '' : '库里没有这条记录';
    }, (e) => { if (seq === recordSeq) drawer.err = errText(e); });
    if (seq === recordSeq) drawer.loading = false;
  }

  function closeDrawer(): void {
    recordSeq++;
    Object.assign(drawer, { open: false, id: '', record: null, loading: false, err: '', mode: 'view', text: '', table: '' });
  }

  // =========================================================================
  // 查询
  // =========================================================================
  const tabs = ref<QueryTab[]>([firstTab()]);
  const activeTab = ref(1);
  const history = ref<HistoryItem[]>([]);
  const favorites = ref<Favorite[]>([]);
  const running = ref(false);
  const result = shallowRef<DbQueryResult | null>(null);
  /** 产生这份结果的语句原文（给结果卡片配上各自的语句） */
  const resultSql = ref('');
  const resultErr = ref('');
  /** 语法错误在编辑器里的位置；执行的是选中的一段时不标（位置对不上整篇） */
  const errorAt = ref<number | null>(null);
  let querySeq = 0;

  const currentTab = computed<QueryTab>(() => tabs.value.find((t) => t.id === activeTab.value) || tabs.value[0]);
  const resultStatements = computed<string[]>(() => splitStatements(resultSql.value).map((s) => s.text));

  function setSql(sql: string): void {
    const tab = currentTab.value;
    if (!tab || tab.sql === sql) return;
    tab.sql = sql;
    persist();
  }

  function addTab(sql = ''): void {
    const id = tabs.value.reduce((m, t) => Math.max(m, t.id), 0) + 1;
    tabs.value = tabs.value.concat({ id, name: `查询 ${id}`, sql });
    activeTab.value = id;
    persist();
  }

  function closeTab(id: number): void {
    const left = tabs.value.filter((t) => t.id !== id);
    tabs.value = left.length ? left : [firstTab()];
    if (!tabs.value.some((t) => t.id === activeTab.value)) activeTab.value = tabs.value[tabs.value.length - 1].id;
    persist();
  }

  function selectTab(id: number): void {
    activeTab.value = id;
    persist();
  }

  function renameTab(id: number, name: string): void {
    const tab = tabs.value.find((t) => t.id === id);
    if (tab && name.trim()) {
      tab.name = name.trim().slice(0, 40);
      persist();
    }
  }

  /** 把一段语句放进查询编辑器：当前标签页是空的就放这里，否则新开一页；切到「查询」 */
  function putInQuery(sql: string): void {
    if (currentTab.value && !currentTab.value.sql.trim()) setSql(sql);
    else addTab(sql);
    section.value = 'query';
  }

  function useInQuery(id: string): void {
    putInQuery(`SELECT * FROM ${id};`);
    closeDrawer();
  }

  function addFavorite(name: string, sql: string): void {
    const n = name.trim() || sql.trim().split('\n')[0].slice(0, 40);
    if (!sql.trim()) return;
    favorites.value = [{ name: n, sql: sql.trim() }].concat(favorites.value.filter((f) => f.name !== n));
    persist();
  }

  function removeFavorite(name: string): void {
    favorites.value = favorites.value.filter((f) => f.name !== name);
    persist();
  }

  function showResult(d: DbQueryResult, sql: string, selectionOnly: boolean): void {
    result.value = d;
    resultSql.value = sql;
    resultErr.value = '';
    errorAt.value = d.error_line && d.error_column && !selectionOnly ? offsetOf(sql, d.error_line, d.error_column) : null;
  }

  /** 执行：只读时用只读账号（没有 LIMIT 的 SELECT 先问一句）；写模式下走写确认框、用 root。text 不给就是整个标签页 */
  async function runQuery(text?: string, selectionOnly = false): Promise<void> {
    const sql = (text ?? (currentTab.value ? currentTab.value.sql : '')).trim();
    if (!sql || running.value) return;
    history.value = pushHistory(history.value, sql, Date.now());
    persist();
    if (writeMode.value) {
      const d = await executeWrite(sql);
      if (d) showResult(d, sql, selectionOnly);
      return;
    }
    const noLimit = selectsWithoutLimit(sql);
    if (noLimit.length) {
      const shown = noLimit.slice(0, 3).map((s) => (s.length > 120 ? s.slice(0, 119) + '…' : s)).join('\n') + (noLimit.length > 3 ? `\n…还有 ${noLimit.length - 3} 条` : '');
      const ok = await ui.askConfirm({ title: '没有 LIMIT 的 SELECT', body: `下面的 SELECT 没写 LIMIT，结果可能很大。页面每条语句最多显示 1000 行，但库那边还是会把整个结果算完，会占站点库的资源：\n\n${shown}\n\n照样执行吗？`, okLabel: '执行' });
      if (!ok) return;
    }
    const seq = ++querySeq;
    running.value = true;
    await guarded(async () => {
      const d = (await api('/v1/db/query', { method: 'POST', body: JSON.stringify({ sql }) })) as DbQueryResult;
      if (seq === querySeq) showResult(d, sql, selectionOnly);
    }, (e) => {
      if (seq !== querySeq) return;
      result.value = null;
      resultErr.value = errText(e);
    });
    if (seq === querySeq) running.value = false;
  }

  // =========================================================================
  // 写模式
  // =========================================================================
  const writeMode = ref(false);
  let lastWrite = 0;
  let idleTimer: ReturnType<typeof setTimeout> | undefined;

  /** 写确认框的内容（DbWriteConfirm 画） */
  const ask = reactive({ title: '', target: '', statements: [] as string[], warn: '', migration: false, actionLabel: '' });
  let askResolve: ((ok: boolean) => void) | null = null;

  function targetText(): string {
    const server = fleet.activeBase ? hostOf(fleet.activeBase) : `本页所在的服务器（${fleet.pageHost}）`;
    const site = fleet.curSite ? `站点「${fleet.curSite}」` : '默认站点';
    const db = info.value && info.value.ns ? `${info.value.ns} / ${info.value.db}` : '';
    return [server, site, db].filter(Boolean).join(' · ');
  }

  function scheduleIdle(): void {
    if (idleTimer) clearTimeout(idleTimer);
    idleTimer = setTimeout(() => {
      if (writeMode.value && Date.now() - lastWrite >= WRITE_IDLE_MS) exitWriteMode('写模式闲置 15 分钟，已经自动退出');
      else if (writeMode.value) scheduleIdle();
    }, Math.max(1000, WRITE_IDLE_MS - (Date.now() - lastWrite)));
  }

  function touchWrite(): void {
    lastWrite = Date.now();
    if (writeMode.value) scheduleIdle();
  }

  async function enterWriteMode(): Promise<void> {
    if (writeMode.value) return;
    if (!writeAllowed.value) {
      ui.toast('这台服务器的代理关掉了写模式（agent.toml 的 db_write = false）', 'warn');
      return;
    }
    const epoch = fleet.epoch;
    const ok = await ui.askConfirm({
      title: '进入写模式',
      body: section.value === 'legacy-export'
        ? '旧库导出只读取当前站点，写入预览指定的独立旧库。开启后，其他数据管理页签也可修改当前站点库。每次写入都需再次确认，并记入审计。'
        : `写模式用站点数据库的 root 账号直接改数据：\n${targetText()}\n\n这是站点在用的库，后端可能同时在写。每次执行前都会再列出语句让你确认，并记进审计。闲置 15 分钟、切换服务器或站点、刷新页面都会自动退出。`,
      okLabel: '进入写模式',
      danger: true
    });
    if (!ok || epoch !== fleet.epoch || !writeAllowed.value) return;
    writeMode.value = true;
    touchWrite();
  }

  function exitWriteMode(why?: string): void {
    if (!writeMode.value) return;
    if (askResolve) settleAsk(false);
    writeMode.value = false;
    if (idleTimer) clearTimeout(idleTimer);
    idleTimer = undefined;
    if (drawer.mode !== 'view') Object.assign(drawer, { mode: 'view', text: '' });
    if (!drawer.record) closeDrawer();
    selected.value = [];
    if (why) ui.toast(why, 'info');
  }

  function askWrite(title: string, statements: string[], warn: string, migration = false, actionLabel = '', target = targetText()): Promise<boolean> {
    if (askResolve) settleAsk(false);
    Object.assign(ask, { title, target, statements, warn, migration, actionLabel });
    return new Promise((resolve) => {
      askResolve = resolve;
      ui.showModal('db-write-modal', '#db-write-cancel');
    });
  }

  function settleAsk(ok: boolean): void {
    const r = askResolve;
    askResolve = null;
    ui.hideModal('db-write-modal');
    if (ask.migration || ask.actionLabel) Object.assign(ask, { migration: false, title: '', target: '', statements: [], warn: '', actionLabel: '' });
    if (r) r(ok);
  }

  /** 用 root 执行一段写：先弹写确认框，确定了才发。返回结果；没执行（取消、切换了、出错）是 null */
  async function executeWrite(sql: string, warn = '', title = '用 root 执行'): Promise<DbQueryResult | null> {
    if (!writeMode.value) {
      ui.toast('先进入写模式', 'warn');
      return null;
    }
    touchWrite();
    const statements = splitStatements(sql).map((s) => s.text);
    const ok = await askWrite(title, statements.length ? statements : [sql], warn);
    if (!ok || !writeMode.value) return null;
    running.value = true;
    const d = await guarded(async () => (await api('/v1/db/write', { method: 'POST', body: JSON.stringify({ sql, confirm: true }) })) as DbQueryResult,
      (e) => { ui.toast('没执行：' + errText(e), 'bad'); return null; });
    running.value = false;
    touchWrite();
    return d ?? null;
  }

  /** 写的结果好不好：整次执行了、每条都 OK */
  const writeOk = (d: DbQueryResult | null): boolean => !!d && d.state === 'ok' && d.statements.every((s) => s.status === 'OK');
  const writeFailText = (d: DbQueryResult): string => d.state !== 'ok' ? d.reason || d.state : String((d.statements.find((s) => s.status !== 'OK') || { result: '' }).result);

  function editRecord(): void {
    if (!writeMode.value || !drawer.record) return;
    try {
      drawer.text = recordContent(drawer.record);
      drawer.mode = 'edit';
      touchWrite();
    } catch (e) {
      ui.toast(e instanceof NotWritable ? e.message : errText(e), 'bad');
    }
  }

  function newRecord(): void {
    if (!writeMode.value || !active.value) return;
    Object.assign(drawer, { open: true, id: '', record: null, loading: false, err: '', mode: 'create', text: '{\n  \n}', table: active.value });
    touchWrite();
  }

  function cancelEdit(): void {
    if (drawer.mode === 'create') closeDrawer();
    else Object.assign(drawer, { mode: 'view', text: '' });
  }

  async function saveDrawer(): Promise<void> {
    if (drawer.mode === 'create') {
      const table = drawer.table;
      const d = await executeWrite(createStatement(table, drawer.text), '', `在 ${table} 里新建一条记录`);
      if (!d) return;
      if (!writeOk(d)) { ui.toast('没建成：' + writeFailText(d), 'bad'); return; }
      ui.toast('已新建', 'ok');
      closeDrawer();
      if (active.value === table) refreshTable();
      return;
    }
    if (drawer.mode !== 'edit') return;
    const id = drawer.id;
    const opened = drawer.record;
    let warn = '';
    const fresh = await guarded(async () => ((await api('/v1/db/record?id=' + enc(id))) as ApiData).record ?? null, () => undefined);
    if (fresh === null) warn = '这条记录在你打开以后被删掉了：UPDATE 不会把它建回来。';
    else if (fresh !== undefined && !sameRecord(fresh, opened)) warn = '这条记录在你打开以后被改过（可能是后端在写）：保存会把那些改动盖掉。';
    const d = await executeWrite(updateStatement(id, drawer.text), warn, `保存 ${id}`);
    if (!d) return;
    if (!writeOk(d)) { ui.toast('没保存：' + writeFailText(d), 'bad'); return; }
    ui.toast('已保存', 'ok');
    void openRecord(id);
    refreshTable();
  }

  async function deleteRecords(ids: string[]): Promise<void> {
    if (!ids.length) return;
    const d = await executeWrite(deleteStatement(ids), '', ids.length > 1 ? `删除 ${ids.length} 条记录` : `删除 ${ids[0]}`);
    if (!d) return;
    if (!writeOk(d)) { ui.toast('没删成：' + writeFailText(d), 'bad'); return; }
    ui.toast(ids.length > 1 ? `已删除 ${ids.length} 条` : '已删除', 'ok');
    if (drawer.open && ids.includes(drawer.id)) closeDrawer();
    selected.value = [];
    refreshTable();
  }

  // =========================================================================
  // 本机保存、进页、切换目标
  // =========================================================================
  let savedKey = '';
  const keyNow = (): string => DATA_PAGE_KEY_PREFIX + (fleet.activeBase || 'local') + '|' + (fleet.curSite || '');

  function loadSaved(): void {
    savedKey = keyNow();
    let s: Partial<Saved> = {};
    try { s = JSON.parse(localStorage.getItem(savedKey) || '{}') || {}; } catch (_) { s = {}; }
    tabs.value = Array.isArray(s.tabs) && s.tabs.length ? s.tabs.filter((t) => t && typeof t.sql === 'string' && typeof t.id === 'number') : [firstTab()];
    if (!tabs.value.length) tabs.value = [firstTab()];
    activeTab.value = tabs.value.some((t) => t.id === s.activeTab) ? (s.activeTab as number) : tabs.value[0].id;
    history.value = Array.isArray(s.history) ? s.history.filter((h) => h && typeof h.sql === 'string').slice(0, 50) : [];
    favorites.value = Array.isArray(s.favorites) ? s.favorites.filter((f) => f && typeof f.sql === 'string') : [];
    pinned.value = Array.isArray(s.pinned) ? s.pinned.filter((p) => typeof p === 'string') : [];
    limit.value = (PAGE_SIZES as readonly number[]).includes(s.limit as number) ? (s.limit as number) : 50;
  }

  function persist(): void {
    if (!savedKey) return;
    const saved: Saved = {
      tabs: tabs.value.map((t) => ({ id: t.id, name: t.name, sql: t.sql.slice(0, TAB_SAVE_MAX) })),
      activeTab: activeTab.value,
      history: history.value,
      favorites: favorites.value,
      pinned: pinned.value,
      limit: limit.value
    };
    try { localStorage.setItem(savedKey, JSON.stringify(saved)); } catch (_) { /* 存不下就不存，不影响使用 */ }
  }

  /** 进页：第一次（或换了目标以后）读本机存的东西，再读库的概况和表清单；正看着一张表就重读它 */
  function enter(): void {
    if (savedKey !== keyNow()) loadSaved();
    void loadInfo();
    void loadTables();
    if (active.value) refreshTable();
  }

  /** 切换服务器或站点：这一页的东西全部清掉，写模式退出，没答的写确认框当作取消 */
  function resetForTarget(): void {
    if (askResolve) settleAsk(false);
    exitWriteMode(writeMode.value ? '切换了服务器或站点，写模式已经退出' : undefined);
    pageSeq++;
    countSeq++;
    querySeq++;
    info.value = null;
    infoErr.value = '';
    tables.value = [];
    tablesLoaded.value = false;
    tablesErr.value = '';
    active.value = '';
    page.value = null;
    pageErr.value = '';
    pageLoading.value = false;
    filterText.value = '';
    filter.value = '';
    sort.value = null;
    start.value = 0;
    count.value = null;
    countNote.value = '';
    fields.value = [];
    selected.value = [];
    closeDrawer();
    running.value = false;
    result.value = null;
    resultSql.value = '';
    resultErr.value = '';
    errorAt.value = null;
    savedKey = '';
  }

  function afterSwitch(): void {
    if (ui.curView === 'data') enter();
  }

  async function copy(text: string, what: string): Promise<void> {
    if (await copyText(text)) ui.toast(`已复制${what}`, 'ok');
    else ui.toast('复制不了：浏览器不让写剪贴板，请手动选中复制', 'warn');
  }

  return {
    section, info, infoErr, problem, writeAllowed, tables, tablesLoaded, tablesErr, tableQuery, pinned, loadInfo, loadTables, togglePin,
    active, page, pageErr, pageLoading, filterText, filter, sort, start, limit, count, countNote, fields, selected,
    openTable, loadPage, loadCount, setSort, applyFilter, goPage, setLimit, refreshTable, toggleSelected,
    drawer, openRecord, closeDrawer, useInQuery, editRecord, newRecord, cancelEdit, saveDrawer, deleteRecords,
    tabs, activeTab, currentTab, history, favorites, running, result, resultSql, resultErr, resultStatements, errorAt,
    setSql, addTab, closeTab, selectTab, renameTab, putInQuery, addFavorite, removeFavorite, runQuery,
    writeMode, ask, enterWriteMode, exitWriteMode, askWrite, settleAsk, executeWrite, touchWrite, targetText,
    enter, resetForTarget, afterSwitch, copy
  };
});
