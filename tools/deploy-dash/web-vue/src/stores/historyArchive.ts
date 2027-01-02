import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { api, isStale, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useUiStore } from './uiStore';

export const actions = {
  initialize: '首次归档', backfill: '补录', verify: '校验', rebuild: '重建',
  compact: '合并小文件', backup: '备份全工程'
} as const;
export const controls = { pause: '暂停', resume: '继续', cancel: '取消' } as const;
export const states: Record<string, string> = {
  queued: '排队中', running: '执行中', paused: '已暂停', cancelled: '已取消',
  succeeded: '已完成', failed: '失败', ready: '已就绪', idle: '空闲', disabled: '未启用',
  partial: '未完成', pending: '待补录', error: '对账异常', current: '已追至水位', unknown: '待核对'
};
type Action = keyof typeof actions;
type Control = keyof typeof controls;
type Job = { id: string; dbnum: number; action: Action; state: string; done: number; total: number; error?: string };
export type Db = {
  dbnum: number; generation: string; latest_sesno: number; archived_sesno: number;
  coverage?: string; applied_sesno?: number; pending_apply?: number | null; reconcile_error?: string | null;
  gaps: number | null; bytes: number; enabled: boolean; state: string; error?: string | null;
};
type Status = { configured?: boolean; startup_error?: string | null; gaps_total?: number | null; generations?: Generation[]; maintenance_active?: boolean; read_only?: boolean; enabled: boolean; offline: boolean; dbnums: Db[]; jobs: Job[] };
export type Generation = {
  dbnum: number; generation: string; current: boolean; first_sesno: number; last_sesno: number;
  sessions: number; revision: string; sites: { refno: string; name: string; noun: string }[];
};

const prefix = '/v1/history-archive/';
const active = (job: Job) => ['running', 'queued', 'paused'].includes(job.state);
export const interruptible = (job: Job) => active(job) &&
  (job.state !== 'running' || !['verify', 'backup', 'compact'].includes(job.action));
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;
const validId = (id: string) => typeof id === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(id);
const problem = (e: unknown) => (e as ApiError)?.status === 404 && (e as ApiError)?.code !== 'rejected'
  ? '当前部署未提供历史归档，请核对面板与模型服务版本。'
  : (e as ApiError)?.message || '读取归档失败，请重试。';

export const useHistoryArchive = defineStore('historyArchive', () => {
  const fleet = useFleetStore(), ui = useUiStore();
  const status = shallowRef<Status>();
  const generations = shallowRef<Generation[]>([]);
  const selected = ref(0), loading = ref(false), submitting = ref(false), error = ref(''), notice = ref('');
  const databases = computed(() => status.value?.dbnums ?? []);
  const db = computed(() => databases.value.find(r => r.dbnum === selected.value));
  const history = computed(() => generations.value.filter(g => g.dbnum === selected.value));
  const jobs = computed(() => status.value?.jobs ?? []);
  const locked = computed(() => !!error.value || !status.value?.enabled || status.value.offline || status.value.read_only === true || submitting.value);
  const canStart = computed(() => !locked.value && !!db.value && !jobs.value.some(j => j.dbnum === selected.value && active(j)));
  let timer: ReturnType<typeof setTimeout> | undefined;
  let read: AbortController | undefined;
  let epoch = 0;
  let open = false;

  function stop() {
    open = false;
    epoch++;
    clearTimeout(timer);
    read?.abort();
    status.value = undefined;
    generations.value = [];
    selected.value = 0;
    submitting.value = loading.value = false;
    notice.value = error.value = '';
  }

  async function refresh() {
    if (!open || submitting.value) return;
    clearTimeout(timer);
    read?.abort();
    const request = new AbortController();
    read = request;
    loading.value = true;
    const signal = AbortSignal.any([request.signal, AbortSignal.timeout(35000)]);
    try {
      const next: Status = await api(prefix + 'status', { signal });
      if (request.signal.aborted) return;
      if (typeof next?.enabled !== 'boolean' || typeof next.offline !== 'boolean'
        || (next.gaps_total != null && !count(next.gaps_total))
        || !Array.isArray(next.dbnums) || !Array.isArray(next.jobs)) throw new Error('无法识别历史归档状态，请核对服务版本。');
      const data = next.generations !== undefined ? next
        : next.enabled || next.offline ? await api(prefix + 'generations', { signal }) : { generations: [] };
      if (request.signal.aborted) return;
      if (!Array.isArray(data?.generations)
        || data.generations.some((g: Generation) => !Array.isArray(g?.sites) || !g.generation || !Number.isInteger(g.dbnum))
        || next.jobs.some(j => !validId(j?.id) || !Number.isInteger(j.dbnum))
        || next.dbnums.some(r => !Number.isInteger(r?.dbnum) || r.dbnum <= 0 || typeof r.enabled !== 'boolean'
           || !count(r.latest_sesno) || !count(r.archived_sesno) || !count(r.bytes)
           || (r.gaps !== null && !count(r.gaps)) || (r.pending_apply != null && !count(r.pending_apply))
           || (r.applied_sesno != null && !count(r.applied_sesno)))) throw new Error('归档服务返回的数据不完整。');
      status.value = next;
      generations.value = data.generations;
      if (!next.dbnums.some(r => r.dbnum === selected.value)) selected.value = next.dbnums[0]?.dbnum ?? 0;
      error.value = '';
    } catch (e) {
      if (!request.signal.aborted && !isStale(e)) error.value = problem(e);
    } finally {
      if (!request.signal.aborted && open) {
        loading.value = false;
        if (!error.value && status.value?.enabled && !status.value.offline) {
          timer = setTimeout(refresh, jobs.value.some(active) ? 4000 : 20000);
        }
      }
    }
  }

  function enter() {
    stop();
    open = true;
    return refresh();
  }

  async function post(path: string, body: object, dbnum: number, action: string, message: string, danger = false) {
    if (locked.value) return;
    const target = epoch, site = fleet.epoch;
    submitting.value = true;
    clearTimeout(timer);
    read?.abort();
    loading.value = false;
    notice.value = '';
    try {
      const accepted = await ui.askConfirm({
        title: action + ' · 库 ' + dbnum, body: (fleet.curSite || '默认站点') + ' · ' + message, okLabel: action, danger
      });
      if (!accepted || !open || target !== epoch || site !== fleet.epoch || ui.curView !== 'history-archive') return;
      const result: Job = await api(prefix + path, {
        method: 'POST', body: JSON.stringify(body), signal: AbortSignal.timeout(35000)
      });
      if (target !== epoch || site !== fleet.epoch) return;
      if (!validId(result?.id) || result.dbnum !== dbnum || (path !== 'jobs' && path !== 'jobs/' + result.id + '/control')) throw new Error('任务回执与目标库不一致，请刷新任务列表。');
      notice.value = '库 ' + dbnum + ' · ' + action + '请求已受理，任务 ' + result.id;
    } catch (e) {
      if (target === epoch && site === fleet.epoch && !isStale(e)) ui.toast(problem(e), 'bad');
    } finally {
      if (target === epoch && site === fleet.epoch) {
        submitting.value = false;
        await refresh();
      }
    }
  }

  function submit(action: Action, generation?: string) {
    const row = db.value;
    if (!row || !canStart.value) return;
    if (generation && (!['verify', 'backup'].includes(action) || !history.value.some(g => g.generation === generation))) return;
    if (!generation && (action === 'initialize' ? row.enabled : !row.enabled)) return;
    const hint = {
      initialize: '采集已应用的保存，启用自动补录。已发布的历史将保留，生成历史模型会占用磁盘空间。',
      backfill: '核对已有记录，补齐缺失的保存和明细。',
      verify: '检查已归档的记录和模型资产。',
      rebuild: '重新采集当前库的历史，可能需要较长时间。请先确认空间充足。',
      compact: '合并归档小文件，执行期间会占用额外磁盘空间。',
      backup: '备份整个工程的全部世代、网格与订阅。恢复后自动补录，不恢复任务队列。'
    };
    return post('jobs', { dbnum: row.dbnum, action, generation }, row.dbnum, actions[action],
      (generation ? '世代 ' + generation + '。' : '') + hint[action], action === 'rebuild');
  }

  function control(job: Job, action: Control) {
    if (!validId(job.id) || !jobs.value.includes(job) || !interruptible(job)) return;
    if ((action === 'resume' && job.state !== 'paused') || (action === 'pause' && job.state === 'paused')) return;
    return post('jobs/' + job.id + '/control', { action }, job.dbnum, controls[action],
      '任务 ' + job.id + ' · ' + (actions[job.action] || job.action)
        + (action === 'cancel' && ['initialize', 'backfill', 'rebuild'].includes(job.action)
          ? '。取消后将停用该库的自动补录，已归档的保存不会删除。' : ''), action === 'cancel');
  }

  return { status, databases, selected, db, history, jobs, loading, submitting, error, notice, locked, canStart,
    refresh, enter, stop, submit, control };
});
