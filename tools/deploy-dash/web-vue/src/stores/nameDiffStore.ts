// 增量任务页的视图切换和「按名称」的数据（ADR-098 名称口径：同一个库里名称相同就认作同一个构件，
// 不看参考号）。选的哪一档记在浏览器里。「按名称」一档点一批、或者手工填库号和会话才去读（GET /v1/name-diff），不进状态轮询；
// 只读，不触发入库或生成。切换服务器或站点时结果清掉、在飞的读取回来时作废，选的哪一档不动。判定和文字都在 nameDiffModel 里。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import {
  NAME_AGENT_OLD, NAME_UNIT_ROWS, nameBaselineText, nameBatches, nameDiffPath, nameExtras, nameFilterChips, nameManualQuery, namePager, nameQueryTitle,
  nameRowMatches, nameRulesText, nameSummary, nameUnavailable, nameUnitList,
  type NameBatch, type NameFilter, type NameNote, type NameQuery, type NameReport, type NameRow
} from './nameDiffModel';
import { useStatusStore } from './statusStore';
import { QUEUE_MODE_KEY } from './storageKeys';

/** 增量任务页看的是哪一档 */
export type QueueMode = 'batch' | 'names' | 'verify';

function savedMode(): QueueMode {
  try {
    const saved = localStorage.getItem(QUEUE_MODE_KEY);
    return saved === 'names' || saved === 'verify' ? saved : 'batch';
  } catch (_) {
    return 'batch';
  }
}

/** 一行在表里的键：同名不同类型时一个名称有删除、新增两行 */
export const nameRowKey = (r: NameRow): string => [r.name, r.noun, r.category].join('|');

export const useNameDiffStore = defineStore('nameDiff', () => {
  const fleet = useFleetStore();
  const status = useStatusStore();

  // =========================================================================
  // 两档切换
  // =========================================================================
  const mode = ref<QueueMode>(savedMode());
  const on = computed(() => mode.value === 'names');

  function setMode(m: QueueMode): void {
    mode.value = m === 'names' || m === 'verify' ? m : 'batch';
    try { localStorage.setItem(QUEUE_MODE_KEY, mode.value); } catch (_) { /* 存不了就只在这一次 */ }
  }

  // =========================================================================
  // 比什么：点中的那一批，或者手工填的库号和会话
  // =========================================================================
  /** 最近做完的增量批次：和「最近完成」是同一份数据（状态里的 jobs_summary.recent） */
  const batches = computed<NameBatch[]>(() => {
    const st: ApiData = status.lastStatus;
    return nameBatches(st && st.jobs_summary ? st.jobs_summary.recent : null);
  });

  const query = shallowRef<NameQuery | null>(null);
  /** 点中的那一批；手工填的是 '' */
  const picked = ref('');
  const filter = ref<NameFilter>('');
  /** 当前页本地筛选：关键字与仅看换号 */
  const search = ref('');
  const renumberedOnly = ref(false);
  /** 走过的每一页用的 cursor，最后一个是当前页；第一页是 '' */
  const cursors = ref<string[]>(['']);
  /** 展开看全部变化的那一行 */
  const detail = ref('');

  /** 手工入口的三个框和填得不对时的那句话 */
  const formDb = ref('');
  const formA = ref('');
  const formB = ref('');
  const formErr = ref('');

  // =========================================================================
  // 结果
  // =========================================================================
  const report = shallowRef<NameReport | null>(null);
  const note = shallowRef<NameNote | null>(null);
  const loading = ref(false);
  let reads = 0;

  const rawRows = computed<NameRow[]>(() => (report.value && Array.isArray(report.value.rows) ? report.value.rows : []));
  const localFiltered = computed(() => Boolean(search.value.trim() || renumberedOnly.value));
  const rows = computed<NameRow[]>(() => (localFiltered.value ? rawRows.value.filter((r) => nameRowMatches(r, search.value, renumberedOnly.value)) : rawRows.value));
  const page = computed(() => cursors.value.length - 1);
  const title = computed(() => nameQueryTitle(query.value));
  const summary = computed(() => (loading.value && !report.value ? '正在对比…' : nameSummary(report.value)));
  const baselineText = computed(() => nameBaselineText(report.value));
  const rulesText = computed(() => nameRulesText(report.value));
  const chips = computed(() => nameFilterChips(report.value));
  const pager = computed(() => namePager(page.value, rawRows.value.length, report.value));
  const unitLimit = ref(NAME_UNIT_ROWS);
  const units = computed(() => nameUnitList(report.value, unitLimit.value));
  function moreUnits() {
    unitLimit.value += NAME_UNIT_ROWS;
  }
  const extras = computed(() => nameExtras(report.value));
  const detailRow = computed<NameRow | null>(() => rows.value.find((r) => nameRowKey(r) === detail.value) || null);

  /** 表里一行都没有时那一格写什么 */
  const emptyText = computed(() => {
    if (!query.value) return '在左边点一批，或者填库号和会话直接比';
    if (loading.value) return '正在对比…整库头一次比要读两侧的库文件，可能要等一会儿';
    if (!report.value) return '—';
    if (rawRows.value.length && localFiltered.value) return '当前页没有匹配筛选条件的行';
    if (filter.value) return '这一类没有行';
    return '没有新增、删除、修改的有名构件，也没有换号的';
  });

  async function load(): Promise<void> {
    const q = query.value;
    if (!q) return;
    const info = fleet.agentInfo;
    // 面板服务太旧（/v1/info 的能力表里没有 name_diff）：不发请求，直接写那句话
    if (info && Array.isArray(info.caps) && !info.caps.includes('name_diff')) {
      reads++;
      report.value = null;
      loading.value = false;
      note.value = { text: NAME_AGENT_OLD, tone: 'warn', retry: false };
      return;
    }
    const mine = ++reads;
    loading.value = true;
    note.value = null;
    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api(nameDiffPath(q, filter.value, cursors.value[cursors.value.length - 1] || ''));
    } catch (e) {
      // 等答复的时候换了服务器或站点：这一档已经在切换时清过，丢掉
      if (isStale(e)) return;
      fail = (e || {}) as ApiError;
    }
    // 后面又读过一次（换了一批、换了类别、翻了页）：只认最后那一次
    if (mine !== reads) return;
    loading.value = false;
    detail.value = '';
    if (fail && fail.status === 401) {
      // 登录框已经由 api 弹出来了，这里只留一句，登录以后点「重试」
      report.value = null;
      note.value = { text: '要登录才能看', tone: 'warn', retry: true };
    } else if (fail) {
      report.value = null;
      note.value = fail.status === 404
        ? { text: NAME_AGENT_OLD, tone: 'warn', retry: false }
        : { text: errWhy(fail, fleet.activeBase, fleet.pageHost), tone: 'bad', retry: true };
    } else if (!res || res.state !== 'ok' || !res.report) {
      report.value = null;
      note.value = nameUnavailable(res);
    } else {
      unitLimit.value = NAME_UNIT_ROWS;
      report.value = res.report as NameReport;
    }
  }

  /** 换一次对比：类别、页、展开和本地筛选都回到头，上一次的结果不留在新标题下面 */
  function start(q: NameQuery, batchKey: string): void {
    query.value = q;
    picked.value = batchKey;
    filter.value = '';
    search.value = '';
    renumberedOnly.value = false;
    cursors.value = [''];
    detail.value = '';
    report.value = null;
    void load();
  }

  function pickBatch(b: NameBatch): void {
    formErr.value = '';
    start({ kind: 'window', dbnum: b.dbnum, from: b.from, b: b.to }, b.key);
  }

  /** 手工入口点「对比」 */
  function runManual(): void {
    const m = nameManualQuery(formDb.value, formA.value, formB.value);
    formErr.value = m.error;
    if (m.query) start(m.query, '');
  }

  function setFilter(f: NameFilter): void {
    if (!query.value || f === filter.value) return;
    filter.value = f;
    cursors.value = [''];
    void load();
  }

  function setSearch(text: string): void {
    search.value = text;
  }

  function toggleRenumbered(): void {
    renumberedOnly.value = !renumberedOnly.value;
  }

  function clearLocalFilter(): void {
    search.value = '';
    renumberedOnly.value = false;
  }

  /** 翻页：后端只给下一页的 cursor，往回翻靠记下来的那几个 */
  function goPage(delta: number): void {
    const r = report.value;
    if (delta > 0) {
      if (!r || !r.truncated || !r.next_cursor) return;
      cursors.value = cursors.value.concat(r.next_cursor);
    } else {
      if (cursors.value.length <= 1) return;
      cursors.value = cursors.value.slice(0, -1);
    }
    void load();
  }

  /** 点一行：展开它的全部变化；再点一次（或点「收起」）收起 */
  function showRow(key: string): void {
    detail.value = detail.value === key ? '' : key || '';
  }

  /** 切换服务器或站点：这一档的结果和填的框全部清掉；选的哪一档不动 */
  function resetForTarget(): void {
    reads++;
    query.value = null;
    picked.value = '';
    filter.value = '';
    search.value = '';
    renumberedOnly.value = false;
    cursors.value = [''];
    detail.value = '';
    formDb.value = '';
    formA.value = '';
    formB.value = '';
    formErr.value = '';
    report.value = null;
    note.value = null;
    loading.value = false;
  }

  return {
    mode, on, setMode,
    batches, query, picked, filter, search, renumberedOnly, localFiltered, cursors, detail, formDb, formA, formB, formErr,
    report, note, loading, rawRows, rows, page, title, summary, baselineText, rulesText, chips, pager, units, moreUnits, extras, detailRow, emptyText,
    load, pickBatch, runManual, setFilter, setSearch, toggleRenumbered, clearLocalFilter, goPage, showRow, resetForTarget
  };
});
