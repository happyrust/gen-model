// 「项目管理」页（ADR-108）：必备数据库（SYST 等）在库里的状态（GET /v1/project）、选中那个库在库里的元素
// （GET /v1/project/elements）、手动重新初始化（任务 reinit_meta）。同房间页：进页才读，不进状态轮询；
// 切换服务器或站点时全部清掉，在飞的读取回来时作废。元素明细免令牌模式也要令牌：读的时候 401 不弹登录框，
// 页内说一句、给「登录」，状态表照常能看。判定和文字都在 projectModel 里。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';
import {
  PROJ_PAGE, projAttrRows, projDefaultLib, projElementsPath, projElemNoteTexts, projLibState, projReinitText, projUnavailableText,
  type ProjElement, type ProjElementsPage, type ProjLib, type ProjMeta
} from './projectModel';
import { useUiStore } from './uiStore';

export const PROJECT_AGENT_OLD = '面板服务版本较旧，没有项目管理接口：先升级面板服务';

/** 页上的一句说明：action 是句末的按钮（retry 重试、login 登录） */
export interface ProjectNote {
  text: string;
  tone: '' | 'warn' | 'bad';
  action: '' | 'retry' | 'login';
}

/** 按类型筛的一片：noun 是 '' 的那片是「全部」；rows 是 null 就不写行数 */
export interface ProjectNounChip {
  noun: string;
  label: string;
  rows: number | null;
}

export const useProjectStore = defineStore('project', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  // =========================================================================
  // 必备数据库的状态
  // =========================================================================
  const meta = shallowRef<ProjMeta | null>(null);
  const err = ref('');
  const loading = ref(false);
  let reads = 0;

  const libs = computed<ProjLib[]>(() => (meta.value && Array.isArray(meta.value.libraries) ? meta.value.libraries : []));
  const paused = computed(() => !!(meta.value && meta.value.queue_paused));

  /** 状态表上方的几句：读不到的原因（带重试）、读透形态、暂停中、后端的告警 */
  const notes = computed<ProjectNote[]>(() => {
    const m = meta.value;
    const out: ProjectNote[] = [];
    if (err.value) out.push({ text: err.value, tone: 'bad', action: 'retry' });
    if (m && m.data_face === 'read-through') out.push({ text: '读透形态（store_mode = mem）不摄入数据：库里没有必备数据可看，也没有可重新初始化的', tone: 'warn', action: '' });
    if (m && paused.value) out.push({ text: '增量同步暂停中：从没入过库的必备数据和人工点的重新初始化照样执行，已入库的库的增量等打开增量同步', tone: '', action: '' });
    for (const w of m && Array.isArray(m.warnings) ? m.warnings : []) out.push({ text: w, tone: 'warn', action: '' });
    return out;
  });

  /** 卡片头那一句：工程、MDB、库数，已入库 / 未入库 / 落后 / 异常各几个 */
  const summary = computed<string>(() => {
    const m = meta.value;
    if (loading.value && !m) return '正在读取…';
    if (!m) return '';
    const counts: Record<string, number> = {};
    for (const l of libs.value) {
      const k = projLibState(l, paused.value).key;
      counts[k] = (counts[k] || 0) + 1;
    }
    return [
      m.project, m.mdb, `${libs.value.length} 个必备数据库`,
      counts.ok ? `${counts.ok} 个已入库` : '', counts.missing ? `${counts.missing} 个未入库` : '',
      counts.behind ? `${counts.behind} 个落后` : '', counts.anomaly ? `${counts.anomaly} 个异常` : ''
    ].filter(Boolean).join(' · ');
  });

  /** 「重新初始化全部必备数据…」不能点的原因；能点是 '' */
  const reinitAllOff = computed<string>(() => {
    if (!meta.value) return '还没读到必备数据状态';
    return libs.value.some((l) => !l.excluded) ? '' : '没有可重新初始化的必备数据库';
  });

  /** 状态表一行都没有时那一格写什么 */
  const libsEmptyText = computed(() => (loading.value ? '正在读取…' : meta.value ? '登记表里还没有必备数据库（后端启动重扫做完之后再看）' : '—'));

  async function loadProject(): Promise<void> {
    const info = fleet.agentInfo;
    // 面板服务太旧（/v1/info 的能力表里没有 project）：不发请求，直接写那句话
    if (info && Array.isArray(info.caps) && !info.caps.includes('project')) {
      reads++;
      meta.value = null;
      loading.value = false;
      err.value = PROJECT_AGENT_OLD;
      return;
    }
    const mine = ++reads;
    loading.value = true;
    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api('/v1/project');
    } catch (e) {
      // 等答复的时候换了服务器或站点：这一页已经在切换时清过，丢掉
      if (isStale(e)) return;
      fail = (e || {}) as ApiError;
    }
    // 后面又读过一次：只认最后那一次
    if (mine !== reads) return;
    loading.value = false;
    if (fail && fail.status === 401) {
      // 令牌的事交给登录框（api 已经弹出来了），这一页不改口
    } else if (fail) {
      meta.value = null;
      err.value = fail.status === 404 ? PROJECT_AGENT_OLD : errWhy(fail, fleet.activeBase, fleet.pageHost);
    } else if (!res || res.state !== 'ok') {
      meta.value = null;
      err.value = projUnavailableText(res);
    } else {
      meta.value = res as ProjMeta;
      err.value = '';
      if (!libs.value.some((l) => l.dbnum === sel.value)) {
        sel.value = projDefaultLib(libs.value);
        noun.value = '';
        start.value = 0;
        detail.value = '';
      }
    }
    if (meta.value && sel.value != null) void loadElements();
  }

  // =========================================================================
  // 选中的库与它的元素页
  // =========================================================================
  const sel = ref<number | null>(null);
  const noun = ref('');
  /** 搜索框里的字（回车或改完才生效）和已经生效的那一段 */
  const filterText = ref('');
  const query = ref('');
  const start = ref(0);
  const page = shallowRef<ProjElementsPage | null>(null);
  /** 读元素页没成的原因；'login' 是要登录 */
  const pageErr = ref('');
  const pageLoading = ref(false);
  let pageReads = 0;
  /** 展开属性的那个元素的编号 */
  const detail = ref('');

  const selLib = computed<ProjLib | null>(() => libs.value.find((l) => l.dbnum === sel.value) || null);
  const items = computed<ProjElement[]>(() => (page.value && Array.isArray(page.value.items) ? page.value.items : []));

  /** 按类型筛的片：「全部」带库里的元素数，其余按行数从多到少、一样多按名字 */
  const nounChips = computed<ProjectNounChip[]>(() => {
    const lib = selLib.value;
    if (!lib) return [];
    const nouns = (Array.isArray(lib.nouns) ? lib.nouns : []).slice().sort((a, b) => (b.rows - a.rows) || (a.noun < b.noun ? -1 : a.noun > b.noun ? 1 : 0));
    return [{ noun: '', label: '全部', rows: lib.elements == null ? null : lib.elements }, ...nouns.map((n) => ({ noun: n.noun, label: n.noun, rows: n.rows }))];
  });

  /** 元素页上方的几句：要登录（带登录）、读不到（带重试）、后端隐去和截短了哪些属性 */
  const elemNotes = computed<ProjectNote[]>(() => {
    const out: ProjectNote[] = [];
    if (pageErr.value === 'login') out.push({ text: '元素明细要登录才能看（SYST 里有账户信息）', tone: 'warn', action: 'login' });
    else if (pageErr.value) out.push({ text: pageErr.value, tone: 'bad', action: 'retry' });
    for (const text of projElemNoteTexts(page.value)) out.push({ text, tone: '', action: '' });
    return out;
  });

  /** 元素表一行都没有时那一格写什么 */
  const elemsEmptyText = computed(() => {
    if (pageLoading.value) return '正在读取…';
    if (pageErr.value) return '—';
    return selLib.value && selLib.value.initialized ? '没有符合的元素' : '这个库还没入过库';
  });

  /** 翻页：第几条到第几条、共几条，前后两页能不能点；没有元素时是 null */
  const pager = computed<{ text: string; prevOff: boolean; nextOff: boolean } | null>(() => {
    const p = page.value;
    const total = p ? Number(p.total) || 0 : 0;
    if (!p || !total) return null;
    const from = Number(p.start) || 0;
    const n = items.value.length;
    return { text: `第 ${from + 1}–${from + n} 条，共 ${total} 条`, prevOff: from <= 0, nextOff: from + n >= total };
  });

  const detailItem = computed<ProjElement | null>(() => items.value.find((r) => r.refno === detail.value) || null);
  const detailRows = computed<[string, string][]>(() => (detailItem.value ? projAttrRows(detailItem.value.attributes) : []));

  async function loadElements(): Promise<void> {
    const dbnum = sel.value;
    if (dbnum == null) return;
    const mine = ++pageReads;
    pageLoading.value = true;
    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      // 没登录时这里只在页内说一句，不弹登录框：状态表照常能看
      res = await api(projElementsPath(dbnum, noun.value, query.value, start.value, PROJ_PAGE), { silentAuth: true });
    } catch (e) {
      if (isStale(e)) return;
      fail = (e || {}) as ApiError;
    }
    if (mine !== pageReads) return;
    pageLoading.value = false;
    if (fail && fail.status === 401) {
      page.value = null;
      pageErr.value = 'login';
    } else if (fail) {
      page.value = null;
      pageErr.value = errWhy(fail, fleet.activeBase, fleet.pageHost);
    } else if (!res || res.state !== 'ok') {
      page.value = null;
      pageErr.value = projUnavailableText(res);
    } else {
      page.value = res as ProjElementsPage;
      pageErr.value = '';
    }
  }

  function selectLib(dbnum: number): void {
    if (sel.value === dbnum) return;
    sel.value = dbnum;
    noun.value = '';
    start.value = 0;
    page.value = null;
    pageErr.value = '';
    detail.value = '';
    void loadElements();
  }

  function setNoun(n: string): void {
    noun.value = n || '';
    start.value = 0;
    detail.value = '';
    void loadElements();
  }

  function setQuery(q: string): void {
    const v = String(q || '').trim();
    if (v === query.value) return;
    query.value = v;
    start.value = 0;
    detail.value = '';
    void loadElements();
  }

  function goPage(delta: number): void {
    const total = page.value ? Number(page.value.total) || 0 : 0;
    const next = Math.max(0, start.value + delta * PROJ_PAGE);
    if (next === start.value || (delta > 0 && next >= total)) return;
    start.value = next;
    detail.value = '';
    void loadElements();
  }

  /** 点一行：展开它的属性；再点一次（或点「收起」）收起 */
  function showElement(refno: string): void {
    detail.value = detail.value === refno ? '' : refno || '';
  }

  // =========================================================================
  // 重新初始化：危险确认 → 任务 reinit_meta（dbnums 不给是全部）→ 跳到「增量任务」
  // =========================================================================
  async function confirmReinit(dbnums: number[] | null): Promise<void> {
    const m = meta.value;
    if (!m || m.state !== 'ok') {
      ui.toast('还没读到必备数据状态', 'warn');
      return;
    }
    const t = projReinitText(m.libraries, dbnums, !!m.queue_paused);
    const ok = await ui.askConfirm({ title: t.title, body: t.body, okLabel: '重新初始化', danger: true });
    if (!ok) return;
    const res = await useJobsStore().runJob('reinit_meta', dbnums == null ? {} : { dbnums }, true);
    if (res) ui.switchView('queue');
  }

  // =========================================================================
  // 进页与切换目标
  // =========================================================================
  function enter(): void {
    void loadProject();
  }

  /** 切换服务器或站点：这一页的状态全部清掉，搜索框也清空 */
  function resetForTarget(): void {
    reads++;
    pageReads++;
    meta.value = null;
    err.value = '';
    loading.value = false;
    sel.value = null;
    noun.value = '';
    filterText.value = '';
    query.value = '';
    start.value = 0;
    page.value = null;
    pageErr.value = '';
    pageLoading.value = false;
    detail.value = '';
  }

  function afterSwitch(): void {
    if (ui.curView === 'project') enter();
  }

  return {
    meta, err, loading, libs, paused, notes, summary, reinitAllOff, libsEmptyText, loadProject,
    sel, noun, filterText, query, start, page, pageErr, pageLoading, detail,
    selLib, items, nounChips, elemNotes, elemsEmptyText, pager, detailItem, detailRows,
    loadElements, selectLib, setNoun, setQuery, goPage, showElement, confirmReinit,
    enter, resetForTarget, afterSwitch
  };
});
