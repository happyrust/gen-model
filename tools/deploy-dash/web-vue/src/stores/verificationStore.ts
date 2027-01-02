import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef, watch } from 'vue';
import { api, isStale } from '../services/apiClient';
import { errWhy } from '../domain/status.js';
import { toCsv } from './dataModel';
import { useFleetStore } from './fleetStore';

const base = '/v1/increment-verifications';
export const pageSize = 25;
export const states: Record<string, string> = {
  capturing: '采集证据', pending: '排队中', running: '校核中', passed: '通过', different: '有差异',
  incomplete: '证据不足', failed: '执行失败', skipped: '无净变更'
};
export const diagnosis: Record<string, string> = {
  pending: '待诊断', increment: '增量更新', persistence: '持久化', generator: '生成规则',
  parser: '源解析', unverified: '无法归因', three_way_conflict: '三方不一致'
};
export const categories: Record<string, string> = { geometry: '几何', attributes: '属性', storage: '落库' };
export const phases: Record<string, string> = {
  not_required: '无需重算', complete: '重算完成', partial: '部分未归因', unavailable: '暂无法归因'
};
export const active = (s: string) => ['pending', 'running', 'capturing'].includes(s);
export const tone = (s: string) => s === 'passed' ? 'ok' : s === 'different' || s === 'failed' ? 'bad' : s === 'incomplete' ? 'warn' : active(s) ? 'accent' : '';

type Scope = 'selected' | 'monitored';
interface Policy {
  scope_mode?: Scope;
  enabled: boolean;
  revision: number;
  dbnums: number[];
  position_mm: number;
  angle_deg: number;
  number: number;
  surface_p95_mm: number;
  surface_max_mm: number;
}
export interface Audit {
  expected: number; registered: number; passed: number; missing: number; duplicates: number; unknown: number;
  partial: number; deferred: number; skipped: number; pending: number; different: number; incomplete: number; failed: number;
  expected_roots: number; verified_roots: number; oldest_pending_ms: number;
  evidence_bytes: number | null; free_bytes: number | null; backlog_alert: boolean; space_alert: boolean;
  window_limit: number; issues: { task_id: string; dbnum: number; reason: string }[];
}
interface Settings {
  supported?: boolean; can_write?: boolean; last_export_ms?: number | null; audit?: Audit; audit_error?: string | null;
  project: string; mdb: string; durable: boolean; rvm_verify: boolean; preflight: string;
  data_face: string; rvm_increment_verify: Policy;
}
export interface Counts { checked: number; different: number; unavailable: number }
interface Summary {
  geometry: Counts; attributes: Counts; storage: Counts;
  verified_objects: number; objects: number; elapsed_ms: number; diagnosis_status: string;
  rvm_files?: number;
  geometry_verdict?: 'passed' | 'different' | 'incomplete' | 'skipped' | 'not_applicable';
  expected_roots?: number; verified_roots?: number;
  export_ms?: number; compare_ms?: number; rebuild_ms?: number; evidence_bytes?: number | null;
}
interface Attempt { attempt: number; status: string; note?: string; summary?: Summary; report_hash?: string; finished_ms?: number }
export interface Job extends Attempt {
  job_key: string; task_id: string; dbnum: number; start_sesno: number; end_sesno: number;
  created_ms: number; captured_ms?: number; started_ms?: number; finished_ms?: number; revision: number;
}
export interface Finding {
  refno: string; noun: string; category: string; field: string; reason: string;
  expected: unknown; actual: unknown; rebuilt: unknown; diagnosis: string; gap: boolean;
}
interface Detail {
  job: Job; attempts: Attempt[]; attempt: number; summary?: Summary; items: Finding[]; total: number;
  manifest?: { base: number; sessions: number[]; policy: Policy; rules: string; source_sha256?: string; net_changed?: number; roots?: string[] };
}
export const print = (v: unknown) => v == null ? '—' : typeof v === 'string' ? v : JSON.stringify(v);
export const counts = (v?: Counts) => v ? v.different + ' / ' + v.checked + (v.unavailable ? ' · 缺 ' + v.unavailable : '') : '—';

export function verificationCsv(rows: Finding[]) {
  const safe = (v: unknown) => {
    const text = print(v);
    return /^\s*[=+@-]/u.test(text) ? "'" + text : text;
  };
  return toCsv(rows.map(r => ({
    参考号: safe(r.refno), 类型: safe(r.noun), 类别: safe(categories[r.category] || r.category), 字段: safe(r.field),
    判定: r.gap ? '缺证' : '有差异', 原因: safe(r.reason), 参考值: safe(r.expected), 实际值: safe(r.actual),
    重算值: safe(r.rebuilt), 归因: r.gap ? '—' : safe(diagnosis[r.diagnosis] || r.diagnosis)
  })), ['参考号', '类型', '类别', '字段', '判定', '原因', '参考值', '实际值', '重算值', '归因']);
}

function params(fields: Record<string, string | number>) {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(fields)) if (String(v).trim() !== '') q.set(k, String(v).trim());
  return '?' + q.toString();
}

function download(filename: string, content: string, mime: string) {
  const a = document.createElement('a');
  const href = URL.createObjectURL(new Blob([content], { type: mime + ';charset=utf-8' }));
  a.href = href;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(href), 1000);
}

export function databases(input: string) {
  const parts = input.trim().split(/[,，\s]+/).filter(Boolean);
  if (parts.some(s => !/^\d+$/.test(s) || +s <= 0 || +s > 262143)) return null;
  return [...new Set(parts.map(Number))].sort((a, b) => a - b);
}

export function rate(n?: number, total?: number) {
  if (n == null || total == null) return '未记录';
  if (!total) return 'N/A';
  const percent = Math.floor(n * 1000 / total) / 10;
  return percent + '%（' + n + ' / ' + total + '）';
}
export const bytes = (n?: number | null) => n == null ? '未记录' : n < 1024 ? n + ' B'
  : n < 1048576 ? (n / 1024).toFixed(1) + ' KiB' : (n / 1048576).toFixed(1) + ' MiB';
export const duration = (n?: number) => n == null ? '未记录' : n < 1000 ? n + ' ms' : (n / 1000).toFixed(1) + ' s';
export const geometry = (s?: Summary) => {
  const verdict = s?.geometry_verdict;
  return !verdict ? '未记录' : verdict === 'not_applicable' ? '不适用' : verdict === 'skipped' ? '跳过' : states[verdict];
};

const newQuery = () => ({ dbnum: '', sesno: '', task_id: '', status: '', date: '' });
const newFilters = () => ({ refno: '', category: '', gap: '', diagnosis: '', field: '', reason: '' });
export const useVerificationStore = defineStore('incrementVerifications', () => {
  const fleet = useFleetStore();
  const settings = shallowRef<Settings | null>(null);
  const policy = computed(() => settings.value?.rvm_increment_verify);
  const saved = computed(() => ({
    revision: policy.value?.revision, scope: policy.value?.scope_mode ?? 'selected',
    dbs: policy.value?.dbnums.join(', ') ?? ''
  }));
  // 草稿绑定开始编辑时的版本。轮询只替换服务器快照，不把陈旧编辑悄悄套在新版本上。
  const draft = ref<typeof saved.value | null>(null);
  const configError = ref('');
  const unavailable = ref('');
  function resetDraft() { draft.value = null; configError.value = ''; }
  function edit(changes: Partial<typeof saved.value>) {
    const next = { ...(draft.value ?? saved.value), ...changes };
    draft.value = next.scope === saved.value.scope && next.dbs === saved.value.dbs ? null : next;
    message.value = configError.value = '';
  }
  const dbs = computed({ get: () => (draft.value ?? saved.value).dbs, set: (dbs: string) => edit({ dbs }) });
  const scope = computed({ get: () => (draft.value ?? saved.value).scope, set: (scope: Scope) => edit({ scope }) });
  const conflict = computed(() => !!draft.value && draft.value.revision !== saved.value.revision);
  const scopeLabel = computed(() => saved.value.scope === 'monitored' ? '跟随监控范围' : saved.value.dbs ? '指定库 ' + saved.value.dbs : '未指定库号');
  const needsScope = computed(() => saved.value.scope === 'selected' && !saved.value.dbs);
  const linkedTask = ref('');
  const jobs = shallowRef<Job[]>([]);
  const total = ref(0);
  const query = reactive(newQuery());
  const filters = reactive(newFilters());
  const page = ref(0);
  const detailPage = ref(0);
  const key = ref('');
  const detail = shallowRef<Detail | null>(null);
  const attempt = ref(0);
  const error = ref('');
  const message = ref('');
  const busy = ref(false);
  const reading = ref(false);
  let reads = 0, details = 0, snapshots = 0;
  const selected = computed(() => detail.value?.attempts.find(r => r.attempt === detail.value?.attempt));
  const capability = computed(() => {
    const s = settings.value;
    if (unavailable.value || !s) return unavailable.value || '正在读取设置…';
    if (!s.durable) return '需要持久化 RocksDB，当前无法启用校核。';
    if (!s.rvm_verify || s.supported === false) return '当前平台或服务不支持 RVM 校核。';
    if (s.data_face !== 'ingest') return '需要开启数据入库（ingest）。';
    if (s.rvm_increment_verify.scope_mode !== undefined && !['monitored', 'selected'].includes(s.rvm_increment_verify.scope_mode)) return '无法识别当前校核范围，请升级面板。';
    return '';
  });
  const blocked = computed(() => capability.value || (settings.value?.can_write === false ? '当前为只读，不能修改或重验。' : ''));
  const disabled = computed(() => !!blocked.value);
  const stateLabel = computed(() => {
    const s = settings.value;
    if (!s || unavailable.value) return '状态未知';
    if (!policy.value?.enabled) return '已关闭';
    if (capability.value) return '已开启 · 不可用';
    if (s.preflight) return '已开启 · 导出未就绪';
    if (s.last_export_ms) return '已开启 · 已实际导出';
    return s.preflight === '' ? '已开启 · 预检通过' : '已开启 · 预检未知';
  });
  function fail(e: unknown) { if (!isStale(e)) error.value = errWhy(e, fleet.activeBase, fleet.pageHost); }
  function close() {
    ++details;
    linkedTask.value = '';
    detail.value = null;
    key.value = '';
    attempt.value = detailPage.value = 0;
    Object.assign(filters, newFilters());
  }
  function clearBatches() {
    close();
    ++reads;
    reading.value = false;
    error.value = '';
    total.value = page.value = 0;
    jobs.value = [];
    Object.assign(query, newQuery());
  }
  function focusTask(task: string) {
    clearBatches();
    query.task_id = linkedTask.value = task;
  }
  function clear() {
    clearBatches();
    ++snapshots;
    busy.value = false;
    settings.value = null;
    resetDraft();
    message.value = unavailable.value = '';
  }
  watch(() => fleet.epoch, clear, { flush: 'sync' });

  async function open(id: string, n = 0, p = 0, task?: string) {
    if (key.value !== id) close();
    const mine = ++details;
    key.value = id;
    attempt.value = n;
    detailPage.value = p;
    error.value = '';
    const url = base + '/' + id + params({ ...filters, attempt: n || '', limit: pageSize, offset: p * pageSize });
    try {
      const data: Detail = await api(url);
      if (mine !== details) return;
      if (task && data.job.task_id !== task) {
        close();
        error.value = '明细任务号不匹配，未打开该批次。';
        return;
      }
      detail.value = data;
    } catch (e) { if (mine === details) { detail.value = null; fail(e); } }
  }
  function accept(data: Settings) {
    const previous = settings.value;
    if (!data.rvm_increment_verify || !Array.isArray(data.rvm_increment_verify.dbnums)) throw new Error('设置格式无效');
    if (previous && (previous.project !== data.project || previous.mdb !== data.mdb)) {
      clearBatches();
      resetDraft();
    }
    if (previous?.rvm_increment_verify.revision !== data.rvm_increment_verify.revision) message.value = '';
    settings.value = data;
    unavailable.value = '';
  }
  async function refresh(silentAuth = false) {
    const mine = ++snapshots;
    try {
      const data: Settings = await api(base + '/settings', { silentAuth, signal: AbortSignal.timeout(15000) });
      if (mine !== snapshots) return false;
      accept(data);
      return true;
    } catch (e) {
      if (mine === snapshots && !isStale(e)) unavailable.value = '无法读取校核设置：' + errWhy(e, fleet.activeBase, fleet.pageHost);
      return false;
    }
  }
  async function load(config = false, p = page.value) {
    const mine = ++reads;
    reading.value = true;
    error.value = '';
    try {
      if ((config || !settings.value) && !await refresh()) return;
      if (mine !== reads) return;
      if (!settings.value?.durable) {
        jobs.value = [];
        total.value = 0;
        close();
        return;
      }
      const { date, ...fields } = query;
      const day = date ? new Date(date + 'T00:00:00') : null;
      const since = day?.getTime() ?? '';
      const until = day ? day.setDate(day.getDate() + 1) - 1 : '';
      const result = await api(base + params({ ...fields, since_ms: since, until_ms: until, limit: pageSize, offset: p * pageSize }));
      if (mine !== reads) return;
      jobs.value = result.items;
      total.value = result.total;
      page.value = p;
      if (linkedTask.value && linkedTask.value === query.task_id) {
        if (jobs.value.some(j => j.task_id !== linkedTask.value)) {
          jobs.value = [];
          total.value = 0;
          error.value = '列表任务号不匹配，未打开该批次。';
          return;
        }
        if (result.total === 1 && jobs.value.length === 1) {
          const task = linkedTask.value;
          linkedTask.value = '';
          await open(jobs.value[0].job_key, 0, 0, task);
          return;
        }
      }
      const current = jobs.value.find(j => j.job_key === key.value);
      if (key.value && detail.value && (active(detail.value.job.status) || (current && current.attempt !== detail.value.job.attempt))) {
        await open(key.value, attempt.value, detailPage.value);
      }
    } catch (e) { if (mine === reads) fail(e); }
    finally { if (mine === reads) reading.value = false; }
  }
  async function save(enabled: boolean, quick = false) {
    const current = policy.value;
    if (!current || busy.value || disabled.value) return;
    const applyDraft = enabled && !quick;
    if (applyDraft && conflict.value) return;
    const next = { ...current, enabled };
    if (applyDraft) {
      // 旧服务拒绝未知字段，不能把空列表解释为全范围。
      if (current.scope_mode !== undefined) next.scope_mode = scope.value;
      if (next.scope_mode === 'monitored') next.dbnums = [];
      else {
        const ids = databases(dbs.value);
        if (!ids?.length) { configError.value = '请输入有效库号，用逗号分隔'; return; }
        next.dbnums = ids;
      }
    }
    if (enabled && next.scope_mode !== 'monitored' && !next.dbnums.length) return;
    busy.value = true;
    const epoch = fleet.epoch;
    ++snapshots;
    configError.value = message.value = '';
    try {
      const data: Settings = await api(base + '/settings', { method: 'PUT', body: JSON.stringify(next) });
      if (fleet.epoch !== epoch) return;
      ++snapshots;
      accept(data);
      if (applyDraft) resetDraft();
      else if (draft.value?.revision === current.revision) draft.value.revision = data.rvm_increment_verify.revision;
      message.value = enabled ? '已保存，下一个增量批次生效' : '已关闭，已登记的任务将继续执行';
    } catch (e) {
      if (fleet.epoch !== epoch || isStale(e)) return;
      configError.value = errWhy(e, fleet.activeBase, fleet.pageHost);
      const { status, code } = e as { status?: number; code?: string };
      if (status === 409 && code !== 'backend_down') {
        configError.value = '配置版本冲突，已请求最新设置。请核对后再操作。';
        await refresh();
      }
    } finally { if (fleet.epoch === epoch) busy.value = false; }
  }
  async function retry() {
    if (busy.value || disabled.value || !key.value || !detail.value || active(detail.value.job.status)) return;
    const id = key.value, epoch = fleet.epoch;
    busy.value = true;
    try {
      await api(base + '/' + id + '/retry', { method: 'POST', body: '{}' });
      if (fleet.epoch !== epoch) return;
      if (id === key.value) await open(id);
      await load();
    } catch (e) { fail(e); }
    finally { if (fleet.epoch === epoch) busy.value = false; }
  }
  async function exportFile(format: 'report' | 'samples' | 'csv') {
    const id = key.value, n = detail.value?.attempt;
    if (!id || !n || busy.value || !selected.value?.report_hash) return;
    const epoch = fleet.epoch;
    busy.value = true;
    try {
      const file = await api(base + '/' + id + (format === 'samples' ? '/samples' : '/report') + params({ attempt: n }));
      if (epoch !== fleet.epoch || id !== key.value || n !== detail.value?.attempt) return;
      const name = 'RVM-' + id.slice(0, 12) + '-' + n + '-' + format;
      if (format === 'csv') download(name + '.csv', verificationCsv(file.report.findings), 'text/csv');
      else download(name + '.json', JSON.stringify(file, null, 2), 'application/json');
    } catch (e) { fail(e); }
    finally { if (fleet.epoch === epoch) busy.value = false; }
  }
  return { settings, policy, disabled, blocked, capability, stateLabel, configError, unavailable, dbs, scope, scopeLabel, needsScope,
    conflict, draft, resetDraft, refresh, clearBatches, focusTask, total, jobs, query, filters, page, detail, selected, key, attempt, detailPage,
    error, message, busy, reading, close, open, load, save, retry, exportFile, clear };
});
