// 「设计库」页：库列表、搜索、表头排序、勾选、生成模型前的房间门禁、一键初始化、本轮进度与错误账本。
// 接替旧分片 d-dbnums.js，以及 c1-core.js 里的 dbnumsList、selectedDbnums 两个顶层变量。
// 门禁、勾选数、两个按钮和全选框都是算出来的：旧的 syncDbnumSel / syncRoomGate 在状态、列表、勾选变化时手动重画，这里跟着数据自己变。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef, watch } from 'vue';
import { fmtSpan, parseTs, srvNow } from '../domain/core.js';
import { compareDbnums, isDesignDb, roomGateText, uninitializedDbnums } from '../domain/dbnums.js';
import { errWhy, jobIdOf, roomBusy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useJobsStore } from './jobsStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

/** 单次初始化或生成最多带多少个库（和代理那边的上限一样） */
export const MAX_DBNUMS = 2000;

/** 表头能排的几列 */
export type DbnumSortKey = 'dbnum' | 'type' | 'name' | 'size' | 'model';

export type InitOutcome = 'running' | 'succeeded' | 'partial' | 'failed' | 'cancelled' | 'unknown';

export type InitDbState =
  | 'pending'
  | 'already_initialized'
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'partial'
  | 'failed'
  | 'blocked'
  | 'skipped_by_user'
  | 'cancelled'
  | 'unknown';

export type InitFailureStage =
  | 'preflight'
  | 'enqueue'
  | 'prerequisite'
  | 'data_ingest'
  | 'model_gen'
  | 'room_align'
  | 'user_skipped'
  | 'backend_abort'
  | 'unknown';

export interface InitDbRecord {
  dbnum: number;
  name: string;
  state: InitDbState;
  stage?: InitFailureStage | null;
  task_id?: string | null;
  failure_id?: string | null;
  error?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  elapsed_ms?: number | null;
  pieces?: number | null;
  model_verdict?: string | null;
}

export interface InitReport {
  outcome: InitOutcome;
  total: number;
  succeeded: number;
  already_initialized: number;
  partial: number;
  failed: number;
  blocked: number;
  skipped_by_user: number;
  cancelled: number;
  running: number;
  queued: number;
  pending: number;
  current_dbnum?: number | null;
  current_stage?: string | null;
  stalled_secs?: number | null;
  queue_temporarily_resumed?: boolean;
  global_abort_reason?: string | null;
  entries: InitDbRecord[];
}

export type InitEntryFilter = 'all' | 'issues' | 'active' | 'done';

/** 设计库页顶上的房间门禁那一块和下面那句说明 */
export interface DbnumGate {
  shown: boolean;
  /** 初始化未通过：标红 */
  bad: boolean;
  /** 有缺口：标黄，给出「已知悉缺口」的勾 */
  warn: boolean;
  text: string;
  allowShown: boolean;
  /** 一趟重新初始化正在做：再点后端也不收，按钮收起来 */
  rebuildHidden: boolean;
  note: string;
}

/** 置灰的按钮：off 为真时写 aria-disabled，tip 是悬停提示（空串就是没有） */
export interface DbnumButton {
  off: boolean;
  tip: string;
}

const ISSUE_STATES = new Set<InitDbState>(['partial', 'failed', 'blocked', 'skipped_by_user']);
const ACTIVE_STATES = new Set<InitDbState>(['running', 'queued', 'pending']);
const DONE_STATES = new Set<InitDbState>(['succeeded', 'already_initialized']);

export function needsSiteLogin(text?: string | null): boolean {
  return /site_access\.login\b|HTTP\s*401\b|需要有效的普华登录授权/i.test(text || '');
}

function initReason(text?: string | null) {
  return needsSiteLogin(text) ? '普华登录授权失败（HTTP 401，site_access.login）。请重新登录后手动重试。' : text;
}

function safeInitReport(job: ApiData): InitReport {
  const rep = job.init || job.result?.init || {};
  return { ...rep, global_abort_reason: initReason(rep.global_abort_reason),
    entries: (Array.isArray(rep.entries) ? rep.entries : []).map((e: InitDbRecord) => ({ ...e, error: initReason(e.error) })) };
}

export function isInitIssueState(state: string): boolean {
  return ISSUE_STATES.has(state as InitDbState);
}

export function initStateLabel(state: string): string {
  switch (state) {
    case 'pending': return '等待入队';
    case 'already_initialized': return '已初始化';
    case 'queued': return '排队中';
    case 'running': return '执行中';
    case 'succeeded': return '成功';
    case 'partial': return '部分完成';
    case 'failed': return '失败跳过';
    case 'blocked': return '被挡跳过';
    case 'skipped_by_user': return '人工跳过';
    case 'cancelled': return '已取消';
    default: return state || '未知';
  }
}

export function initStateTone(state: string): string {
  switch (state) {
    case 'succeeded':
    case 'already_initialized': return 'ok';
    case 'running':
    case 'queued': return 'accent';
    case 'partial':
    case 'skipped_by_user':
    case 'blocked': return 'warn';
    case 'failed': return 'bad';
    default: return '';
  }
}

export function initStageLabel(stage: string | null | undefined): string {
  switch (stage) {
    case 'preflight': return '预检缺失';
    case 'enqueue': return '入队被挡';
    case 'prerequisite': return '前置库阻塞';
    case 'data_ingest': return '解析保存';
    case 'model_gen': return '模型生成';
    case 'room_align': return '房间对齐';
    case 'user_skipped': return '人工跳过';
    case 'backend_abort': return '全局中止';
    default: return stage || '—';
  }
}

export function initOutcomeMeta(job: ApiData | null): { text: string; tone: string } {
  if (!job) return { text: '', tone: '' };
  const rep: InitReport | null = job.init || (job.result && job.result.init) || null;
  if (job.state === 'running' || job.state === 'queued') {
    return { text: '执行中', tone: 'accent' };
  }
  if (job.state === 'cancelled' || (rep && rep.outcome === 'cancelled')) {
    return { text: '已取消', tone: '' };
  }
  if (job.state === 'lost') {
    return { text: '代理重启中断', tone: 'warn' };
  }
  if (rep && (rep.outcome === 'partial' || job.exit_code === 7)) {
    return { text: '部分完成', tone: 'warn' };
  }
  if (job.state === 'done' && rep?.outcome === 'succeeded' && job.exit_code === 0 && Array.isArray(rep.entries) &&
      rep.entries.length === rep.total && rep.total > 0 &&
      rep.entries.every(e => DONE_STATES.has(e.state))) {
    return rep.entries.every(e => e.model_verdict === 'in_sync')
      ? { text: '模型已同步', tone: 'ok' } : { text: '任务结束，模型同步待核对', tone: 'warn' };
  }
  return { text: '失败', tone: 'bad' };
}

export function formatInitReportJson(job: ApiData): string {
  const rep = safeInitReport(job);
  return JSON.stringify({
    job_id: job.id,
    state: job.state,
    exit_code: job.exit_code ?? null,
    message: initReason(job.message) || '',
    queued_at: job.queued_at || null,
    started_at: job.started_at || null,
    finished_at: job.finished_at || null,
    report: rep,
  }, null, 2);
}

export function formatInitReportText(job: ApiData): string {
  const rep = safeInitReport(job);
  const outcome = initOutcomeMeta(job).text;
  const lines: string[] = [
    `一键初始化排障报告 (任务 #${job.id ?? '?'})`,
    `状态：${outcome}（退出码 ${job.exit_code ?? '—'}）`,
    `摘要：${initReason(job.message) || '—'}`,
    `开始：${job.started_at || job.queued_at || '—'} | 结束：${job.finished_at || '进行中'}`,
    `统计：总计 ${rep.total || 0}，成功 ${rep.succeeded || 0}，原已初始化 ${rep.already_initialized || 0}，部分完成 ${rep.partial || 0}，失败 ${rep.failed || 0}，被挡 ${rep.blocked || 0}，人工跳过 ${rep.skipped_by_user || 0}，取消 ${rep.cancelled || 0}`,
  ];
  if (rep.global_abort_reason) {
    lines.push(`全局中止原因：${rep.global_abort_reason}`);
  }
  const issues = (rep.entries || []).filter((e) => isInitIssueState(e.state));
  lines.push('');
  lines.push(`=== 异常与跳过清单 (${issues.length}) ===`);
  if (!issues.length) {
    lines.push('无异常库。');
  } else {
    for (const e of issues) {
      const dur = e.elapsed_ms != null ? fmtSpan(e.elapsed_ms) : '—';
      lines.push(
        `库 ${e.dbnum}${e.name ? ` (${e.name})` : ''} | 状态: ${initStateLabel(e.state)} | 阶段: ${initStageLabel(e.stage)} | task_id: ${e.task_id || '—'} | failure_id: ${e.failure_id || '—'} | 耗时: ${dur} | 原因: ${e.error || '—'}`
      );
    }
  }
  return lines.join('\n') + '\n';
}

export function downloadBlobFile(filename: string, content: string, mime: string): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') return;
  const blob = new Blob([content], { type: mime });
  const href = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = href;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(href), 1000);
}

export const useDbnumsStore = defineStore('dbnums', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  /** 库列表（GET /v1/dbnums 的 dbnums，含元件库、系统库；页面只列设计库） */
  const list = shallowRef<ApiData[]>([]);
  /** 读不到列表时的原因。和旧实现一样切换目标时不清，下一次读到才换掉 */
  const err = ref('');
  /** 读过一次以后为真；之前表里写「正在读取…」 */
  const loaded = ref(false);
  /** 搜索框里的字（跟着输入框的 input 事件改） */
  const query = ref('');
  const sort = reactive<{ key: DbnumSortKey; desc: boolean }>({ key: 'dbnum', desc: false });
  /** 勾选的库号，次序是勾的先后：生成模型时请求里的库号就是这个次序 */
  const selected = ref(new Set<number>());
  /** 「已知悉房间模型缺口，允许继续生成模型」那个勾 */
  const allowDegraded = ref(false);

  /** 本轮一键初始化或生成模型任务的详情（含 init: InitReport），刷新不丢失 */
  const initJob = shallowRef<ApiData | null>(null);
  const initCollapsed = ref(false);
  const initDismissed = ref(false);
  const initFilter = ref<InitEntryFilter>('all');
  const initBusyAction = ref(false);
  let initPollTimer: ReturnType<typeof setTimeout> | null = null;
  let inFlight: { id: string; done: Promise<void> } | null = null;
  let listReqSeq = 0;
  let restoredOnce = false;
  let initReqSeq = 0;

  const design = computed(() => list.value.filter(isDesignDb));
  /** 表里这一屏要列的库：设计库里库号或名称带着搜索词的，按表头选的列排 */
  const rows = computed(() => {
    const q = query.value.trim().toLowerCase();
    return design.value
      .filter((d) => !q || String(d.dbnum).includes(q) || String(d.name || '').toLowerCase().includes(q))
      .slice()
      .sort((a, b) => compareDbnums(a, b, sort.key, sort.desc));
  });

  const backend = computed<ApiData | null>(() => (status.lastStatus && status.lastStatus.backend) || null);
  /** 挡住生成的原因；放行是空串 */
  const gateText = computed<string>(() => roomGateText(backend.value, allowDegraded.value));
  const gate = computed<DbnumGate>(() => {
    const b = backend.value;
    const st: string = (b && b.room_status) || '';
    const busy: boolean = roomBusy(b);
    const degraded = st === 'degraded' && !busy;
    const hard = busy || st === 'blocked';
    return {
      shown: hard || degraded,
      bad: st === 'blocked' && !busy,
      warn: degraded,
      text: gateText.value || (degraded ? '房间参照模型存在缺口。勾选确认后可以继续生成。' : ''),
      allowShown: degraded,
      rebuildHidden: !!(b && b.room_reinit && b.room_reinit.state === 'running'),
      note: st === 'disabled' ? '本站点没有启用房间计算，生成模型时不算房间关系。' : '生成模型时会自动计算房间关系。'
    };
  });

  const selCount = computed(() => selected.value.size);
  /** 勾选数那一句；超过上限时标红 */
  const selText = computed(() => {
    const n = selCount.value;
    return n > MAX_DBNUMS ? `已选 ${n} 个库（单次上限 2000）` : n ? `已选 ${n} 个库` : '';
  });
  const selOver = computed(() => selCount.value > MAX_DBNUMS);
  /** 「生成所选库的模型…」 */
  const runBtn = computed<DbnumButton>(() => {
    const n = selCount.value;
    const g = gateText.value;
    return {
      off: n === 0 || n > MAX_DBNUMS || !!g,
      tip: n === 0 ? '先勾选至少一个库' : n > MAX_DBNUMS ? '单次最多 2000 个库，请取消多余勾选' : g
    };
  });
  /** 「一键初始化全部…」：不用勾选，带上全部还没初始化的设计库；元件库、系统库不算也不占名额 */
  const initAllBtn = computed<DbnumButton & { text: string }>(() => {
    const total = design.value.length;
    const targets = design.value.filter((d) => !d.initialized).length;
    const g = gateText.value;
    const why = !total
      ? '暂无可初始化的设计库'
      : !targets
        ? '全部设计库均已初始化'
        : targets > MAX_DBNUMS
          ? '单次最多 2000 个库，请分批勾选初始化'
          : g;
    return {
      text: targets ? `一键初始化全部 (${targets})…` : '一键初始化全部…',
      off: !targets || targets > MAX_DBNUMS || !!g,
      tip: why || '无需勾选，将全部未初始化的设计库排入初始化队列'
    };
  });
  /** 全选框：只看表里这一屏列出来的库 */
  const allBox = computed(() => {
    const r = rows.value;
    const sel = r.filter((d) => selected.value.has(d.dbnum)).length;
    return { checked: r.length > 0 && sel === r.length, indeterminate: sel > 0 && sel < r.length, disabled: r.length === 0 };
  });

  const initReport = computed<InitReport | null>(() => {
    const j = initJob.value;
    if (!j) return null;
    return j.init || j.result?.init ? safeInitReport(j) : null;
  });

  const initActive = computed<boolean>(() => {
    const j = initJob.value;
    return !!(j && (j.state === 'running' || j.state === 'queued'));
  });

  const initIssueDbnums = computed<number[]>(() => {
    const rep = initReport.value;
    if (!rep || !Array.isArray(rep.entries)) return [];
    return rep.entries.filter((e) => isInitIssueState(e.state)).map((e) => e.dbnum);
  });

  const initEntriesFiltered = computed<InitDbRecord[]>(() => {
    const rep = initReport.value;
    if (!rep || !Array.isArray(rep.entries)) return [];
    const listEntries = rep.entries;
    switch (initFilter.value) {
      case 'issues': return listEntries.filter((e) => isInitIssueState(e.state));
      case 'active': return listEntries.filter((e) => ACTIVE_STATES.has(e.state));
      case 'done': return listEntries.filter((e) => DONE_STATES.has(e.state));
      default: return listEntries;
    }
  });

  const initPanelVisible = computed<boolean>(() => {
    return !initDismissed.value && !!initJob.value && !!initReport.value;
  });

  /** 正在跑的那一行队列数据（复用 QueueRunningCard 展示三段进度） */
  const initRunningQueueRow = computed<ApiData | null>(() => {
    const rep = initReport.value;
    const st = status.lastStatus;
    if (!initActive.value || !rep || rep.current_dbnum == null || !st || !st.jobs_summary) return null;
    const qRows: ApiData[] = st.jobs_summary.rows || [];
    return qRows.find((r) => r.state === 'running' && Number(r.dbnum) === Number(rep.current_dbnum)) || null;
  });

  function stopInitPoll(): void {
    if (initPollTimer !== null) {
      clearTimeout(initPollTimer);
      initPollTimer = null;
    }
  }

  async function refreshInitJob(jobId: unknown): Promise<void> {
    if (!jobId) return;
    // 状态快照、向导和定时器共享同一份请求。慢响应也能落地，完成后才开始下一轮计时。
    const id = String(jobId);
    if (inFlight?.id === id) return inFlight.done;
    stopInitPoll();
    const seq = ++initReqSeq;
    const prevActive = initActive.value;
    const done = guarded(async () => {
      const detail = await api('/v1/jobs/' + encodeURIComponent(id));
      if (seq !== initReqSeq) return;
      const job = detail && (detail.job || detail);
      if (!job || job.kind !== 'init' || String(job.id) !== id) return;
      if (!job.init && !(job.result && job.result.init)) return;
      const prevId = initJob.value ? String(initJob.value.id) : null;
      initJob.value = job;
      if (prevId !== String(job.id)) {
        initDismissed.value = false;
      }
      if (prevActive && !initActive.value) void loadDbnums();
    }, keepAsIs).finally(() => {
      if (seq !== initReqSeq) return;
      inFlight = null;
      if (!initActive.value) return;
      const current = initJob.value?.id;
      initPollTimer = setTimeout(() => {
        initPollTimer = null;
        if (initActive.value && initJob.value?.id === current) void refreshInitJob(current);
      }, 1500);
    });
    inFlight = { id, done };
    await done;
  }

  async function restoreLatestInitJob(): Promise<void> {
    if (restoredOnce) return;
    restoredOnce = true;
    const seq = initReqSeq;
    await guarded(async () => {
      const res = await api('/v1/jobs?limit=10');
      if (seq !== initReqSeq || initJob.value) return;
      const items: ApiData[] = res.jobs || [];
      const latest = items.find((j) => j.kind === 'init' && (j.init || (j.result && j.result.init)));
      if (latest && latest.id != null) {
        await refreshInitJob(latest.id);
      }
    }, keepAsIs);
  }

  watch(() => status.lastStatus, (st) => {
    if (!st) return;
    const aj = st.job;
    const lj = st.last_job;
    if (aj && aj.kind === 'init') {
      restoredOnce = true;
      const cur = initJob.value;
      const sameId = cur && String(cur.id) === String(aj.id);
      const changed = !sameId
        || cur.state !== aj.state
        || cur.progress?.done !== aj.progress?.done
        || cur.progress?.step !== aj.progress?.step
        || initPollTimer === null;
      if (changed) {
        void refreshInitJob(aj.id);
      }
      return;
    }
    if (lj && lj.kind === 'init') {
      restoredOnce = true;
      const cur = initJob.value;
      // 新任务刚提交，快照可能仍只列出上一轮的结果。
      if (initActive.value && String(cur?.id) !== String(lj.id)) return;
      if (!cur || String(cur.id) !== String(lj.id) || (cur.state !== lj.state)) {
        void refreshInitJob(lj.id);
      }
      return;
    }
    if (!restoredOnce && !initJob.value) {
      void restoreLatestInitJob();
    }
  });

  async function loadDbnums(): Promise<void> {
    const seq = ++listReqSeq;
    await guarded(async () => {
      const res = await api('/v1/dbnums');
      if (seq !== listReqSeq) return;
      list.value = res.dbnums || [];
      err.value = '';
      loaded.value = true;
      // 列表里已经没有的库不再算勾选
      const have = new Set(list.value.map((d) => d.dbnum));
      for (const n of [...selected.value]) if (!have.has(n)) selected.value.delete(n);
    }, (e) => {
      if (seq !== listReqSeq) return;
      const er = e as ApiError;
      // 没登录：已经弹了登录框，表里保持原样
      if (er && er.status === 401) return;
      err.value = errWhy(er, fleet.activeBase, fleet.pageHost);
      loaded.value = true;
    });
  }

  /** 点表头：换一列按正向排，同一列再点一次反向 */
  function sortBy(key: DbnumSortKey): void {
    if (sort.key === key) sort.desc = !sort.desc;
    else {
      sort.key = key;
      sort.desc = false;
    }
  }

  /** 勾上或取消一个库；on 不给就是反过来 */
  function toggle(dbnum: number, on?: boolean): void {
    const d = list.value.find((x) => String(x.dbnum) === String(dbnum));
    if (!d) return;
    const want = on === undefined ? !selected.value.has(d.dbnum) : on;
    if (want) selected.value.add(d.dbnum);
    else selected.value.delete(d.dbnum);
  }

  /** 全选框：只管表里这一屏列出来的库（搜索筛掉的不动） */
  function toggleAll(on: boolean): void {
    for (const d of rows.value) {
      if (on) selected.value.add(d.dbnum);
      else selected.value.delete(d.dbnum);
    }
  }

  /** 门禁挡着时说一声：未通过用红色，其余黄色 */
  function gateToast(g: string): void {
    ui.toast(g, g.indexOf('未通过') >= 0 ? 'bad' : 'warn');
  }
  /** 有缺口、勾了「已知悉」时，请求里带上 allow_degraded_rooms */
  function initArgs(arr: number[]): Record<string, unknown> {
    const b = backend.value;
    const args: Record<string, unknown> = { dbnums: arr };
    if (b && b.room_status === 'degraded' && allowDegraded.value) args.allow_degraded_rooms = true;
    return args;
  }

  function seedInitJobFromAccepted(res: ApiData, arr: number[]): void {
    const jid = jobIdOf(res);
    if (jid == null) return;
    initDismissed.value = false;
    initCollapsed.value = false;
    initFilter.value = 'all';
    const job = res.job && res.job.kind === 'init' ? res.job : null;
    if (job && (job.init || (job.result && job.result.init))) {
      initJob.value = job;
    } else {
      const entries: InitDbRecord[] = arr.map((dbnum) => {
        const meta = list.value.find((d) => Number(d.dbnum) === dbnum);
        return { dbnum, name: (meta && meta.name) || '', state: 'pending' };
      });
      initJob.value = {
        id: jid,
        kind: 'init',
        state: (job && job.state) || 'running',
        queued_at: (job && job.queued_at) || null,
        started_at: (job && job.started_at) || null,
        init: {
          outcome: 'running',
          total: entries.length,
          succeeded: 0,
          already_initialized: 0,
          partial: 0,
          failed: 0,
          blocked: 0,
          skipped_by_user: 0,
          cancelled: 0,
          running: 0,
          queued: 0,
          pending: entries.length,
          entries,
        },
      };
    }
    if (status.lastStatus) {
      void refreshInitJob(jid);
    }
  }

  /** 「一键初始化全部…」：全部还没初始化的设计库排进初始化队列，留在设计库页内嵌面板实时看进度与错误账本 */
  async function triggerInitAll(): Promise<void> {
    const all = design.value;
    const arr: number[] = uninitializedDbnums(list.value);
    if (!all.length) {
      ui.toast('当前没有可初始化的设计库', 'bad');
      return;
    }
    if (!arr.length) {
      ui.toast('全部设计库均已初始化，无需重复入队', 'ok');
      return;
    }
    if (arr.length > MAX_DBNUMS) {
      ui.toast(`单次最多初始化 2000 个库（当前待初始化 ${arr.length} 个），请分批勾选`, 'bad');
      return;
    }
    const g = gateText.value;
    if (g) { gateToast(g); return; }
    const doneCount = all.length - arr.length;
    const ep = fleet.epoch;
    const skipNote = doneCount > 0 ? `（已跳过 ${doneCount} 个已生成的库）` : '';
    const ok = await ui.askConfirm({
      title: `一键初始化全部 ${arr.length} 个设计库？`,
      body: `将以下全部未初始化设计库排入初始化队列${skipNote}：\n库号：` + arr.slice(0, 40).join('、') + (arr.length > 40 ? ` 等 ${arr.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
      okLabel: '全部入队初始化'
    });
    if (!ok || fleet.epoch !== ep) return;
    const res = await useJobsStore().runJob('init', initArgs(arr), true, () => !gateText.value && !initActive.value && uninitializedDbnums(list.value).join() === arr.join());
    if (res) seedInitJobFromAccepted(res, arr);
  }

  // 向导有自己的选择范围和确认框，提交后复用设计库页的任务跟踪。
  async function startGuidedInit(arr: number[], current?: () => boolean): Promise<string> {
    if (!arr.length || arr.length > MAX_DBNUMS || gateText.value || initActive.value) return '';
    const ep = fleet.epoch;
    const res = await useJobsStore().runJob('init', initArgs(arr), true, current);
    if (!res || ep !== fleet.epoch || jobIdOf(res) == null) return '';
    seedInitJobFromAccepted(res, arr);
    return String(jobIdOf(res));
  }

  /** 「生成所选库的模型…」：勾选的库按勾的先后下一个初始化任务，做成以后回到概览 */
  async function triggerGenerate(): Promise<void> {
    const arr = [...selected.value];
    if (arr.length < 1) {
      ui.toast('请先勾选至少 1 个设计库', 'bad');
      return;
    }
    if (arr.length > MAX_DBNUMS) {
      ui.toast(`单次最多生成 2000 个库的模型（当前已选 ${arr.length} 个），请取消部分勾选后再试`, 'bad');
      return;
    }
    const g = gateText.value;
    if (g) { gateToast(g); return; }
    // 确认框里的库号按库号排，请求里的还是勾的先后
    const ep = fleet.epoch;
    const shown = arr.slice().sort((a, b) => a - b);
    const ok = await ui.askConfirm({
      title: `生成 ${arr.length} 个库的模型？`,
      body: '库号：' + shown.slice(0, 40).join('、') + (shown.length > 40 ? ` 等 ${shown.length} 个` : '') + '\n生成模型时会自动计算房间关系。',
      okLabel: '开始生成'
    });
    if (!ok || fleet.epoch !== ep) return;
    const res = await useJobsStore().runJob('init', initArgs(arr), true, () => !gateText.value && !initActive.value && [...selected.value].join() === arr.join());
    if (res) {
      seedInitJobFromAccepted(res, arr);
      ui.switchView('overview');
    }
  }

  /** 一键仅重试本轮失败和被跳过的库 */
  async function retryFailedInit(): Promise<void> {
    if (initActive.value || initBusyAction.value) return;
    const id = initJob.value?.id;
    const arr = initIssueDbnums.value;
    if (!arr.length) {
      ui.toast('本轮没有需要重试的异常库', 'ok');
      return;
    }
    const g = gateText.value;
    if (g) { gateToast(g); return; }
    const ep = fleet.epoch;
    const shown = arr.slice().sort((a, b) => a - b);
    const ok = await ui.askConfirm({
      title: `仅重试 ${arr.length} 个异常设计库？`,
      body: (initReport.value?.entries.some(e => needsSiteLogin(e.error)) ? '请先在普华登录，随后在账号菜单确认本次配对。\n' : '') +
        '将重新初始化以下失败或跳过的库：\n库号：' + shown.slice(0, 40).join('、') + (shown.length > 40 ? ` 等 ${shown.length} 个` : ''),
      okLabel: '仅重试异常库'
    });
    if (!ok || fleet.epoch !== ep || initJob.value?.id !== id || initActive.value || gateText.value ||
        initIssueDbnums.value.join() !== arr.join()) return;
    const res = await useJobsStore().runJob('init', initArgs(arr), true, () => !gateText.value && !initActive.value && initJob.value?.id === id && initIssueDbnums.value.join() === arr.join());
    if (res) seedInitJobFromAccepted(res, arr);
  }

  /** 运行中安全取消剩余未执行库 */
  async function cancelActiveInit(): Promise<void> {
    const j = initJob.value;
    if (!j || !initActive.value || initBusyAction.value) return;
    const ep = fleet.epoch;
    const ok = await ui.askConfirm({
      title: '取消剩余未执行的初始化库？',
      body: '已完成的库保留不变；当前正在后端写库的批次不强杀，只停止继续提交剩余未执行的设计库。',
      okLabel: '取消剩余库',
      danger: true
    });
    if (!ok || fleet.epoch !== ep) return;
    initBusyAction.value = true;
    try {
      await useJobsStore().cancelJob(j.id);
      if (ep === fleet.epoch && initJob.value?.id === j.id) await refreshInitJob(j.id);
    } finally {
      initBusyAction.value = false;
    }
  }

  /** 停滞或久未完成时手动跳过当前等待库 */
  async function skipStalledInit(dbnum?: number): Promise<void> {
    const j = initJob.value;
    if (!j || !initActive.value || initBusyAction.value) return;
    const ep = fleet.epoch;
    const target = dbnum ?? (initReport.value && initReport.value.current_dbnum) ?? undefined;
    const ok = await ui.askConfirm({
      title: target != null ? `跳过等待库 ${target}？` : '跳过当前正在等待的库？',
      body: '跳过后将把该库记为「人工跳过」，立即推进下一个设计库；已在后端运行的任务不会强杀。',
      okLabel: '跳过并继续'
    });
    if (!ok || fleet.epoch !== ep) return;
    initBusyAction.value = true;
    try {
      await useJobsStore().skipInitDbnum(j.id, target);
      if (ep === fleet.epoch && initJob.value?.id === j.id) await refreshInitJob(j.id);
    } finally {
      initBusyAction.value = false;
    }
  }

  function exportInitReport(format: 'json' | 'text'): void {
    const j = initJob.value;
    if (!j) return;
    const id = j.id ?? 'latest';
    if (format === 'json') {
      downloadBlobFile(`init-report-job-${id}.json`, formatInitReportJson(j), 'application/json;charset=utf-8');
    } else {
      downloadBlobFile(`init-report-job-${id}.txt`, formatInitReportText(j), 'text/plain;charset=utf-8');
    }
  }

  function dismissInitPanel(): void {
    if (!initActive.value) initDismissed.value = true;
  }

  const initElapsedText = computed<string>(() => {
    const j = initJob.value;
    if (!j) return '';
    const t0 = parseTs(j.started_at || j.queued_at);
    const t1 = parseTs(j.finished_at);
    if (isNaN(t0)) return '';
    if (!isNaN(t1)) return fmtSpan(Math.max(0, t1 - t0)) as string;
    return fmtSpan(Math.max(0, srvNow(status.clockOffset) - t0)) as string;
  });

  /** 切换目标时（S4）：旧目标的库列表和勾选不再算；搜索词、排序和那个勾留着 */
  function resetForTarget(): void {
    stopInitPoll();
    restoredOnce = false;
    initReqSeq++;
    inFlight = null;
    listReqSeq++;
    err.value = '';
    initJob.value = null;
    initDismissed.value = false;
    selected.value = new Set();
    allowDegraded.value = false;
    list.value = [];
    loaded.value = false;
  }
  /** 切换目标以后：正看着这一页就重读 */
  function afterSwitch(): void {
    if (ui.curView === 'dbnums') {
      void loadDbnums();
      if (status.lastStatus && !initJob.value) void restoreLatestInitJob();
    }
  }

  return {
    list, err, loaded, query, sort, selected, allowDegraded,
    design, rows, gateText, gate, selCount, selText, selOver, runBtn, initAllBtn, allBox,
    initJob, initReport, initActive, initCollapsed, initFilter, initBusyAction, initPanelVisible,
    initIssueDbnums, initEntriesFiltered, initRunningQueueRow, initElapsedText,
    loadDbnums, sortBy, toggle, toggleAll, triggerInitAll, triggerGenerate, startGuidedInit,
    refreshInitJob, restoreLatestInitJob, retryFailedInit, cancelActiveInit, skipStalledInit,
    exportInitReport, dismissInitPanel,
    resetForTarget, afterSwitch
  };
});
