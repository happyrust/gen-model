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

interface Policy {
  enabled: boolean;
  revision: number;
  dbnums: number[];
  position_mm: number;
  angle_deg: number;
  number: number;
  surface_p95_mm: number;
  surface_max_mm: number;
}
interface Settings {
  project: string; mdb: string; durable: boolean; rvm_verify: boolean; preflight: string;
  data_face: string; rvm_increment_verify: Policy;
}
export interface Counts { checked: number; different: number; unavailable: number }
interface Summary {
  geometry: Counts; attributes: Counts; storage: Counts;
  verified_objects: number; objects: number; elapsed_ms: number; diagnosis_status: string;
  rvm_files?: number;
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

const newQuery = () => ({ dbnum: '', sesno: '', task_id: '', status: '', date: '' });
const newFilters = () => ({ refno: '', category: '', gap: '', diagnosis: '', field: '', reason: '' });
export const useVerificationStore = defineStore('incrementVerifications', () => {
  const fleet = useFleetStore();
  const settings = shallowRef<Settings | null>(null);
  const dbs = ref('');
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
  let reads = 0, details = 0;
  const policy = computed(() => settings.value?.rvm_increment_verify);
  const selected = computed(() => detail.value?.attempts.find(r => r.attempt === detail.value?.attempt));
  const disabled = computed(() => !settings.value?.durable || !settings.value.rvm_verify || settings.value.data_face !== 'ingest');
  function fail(e: unknown) { if (!isStale(e)) error.value = errWhy(e, fleet.activeBase, fleet.pageHost); }
  function close() {
    ++details;
    detail.value = null;
    key.value = '';
    attempt.value = detailPage.value = 0;
    Object.assign(filters, newFilters());
  }
  function clear() {
    close();
    ++reads;
    reading.value = busy.value = false;
    settings.value = null;
    dbs.value = message.value = error.value = '';
    total.value = page.value = 0;
    jobs.value = [];
    Object.assign(query, newQuery());
  }
  watch(() => fleet.epoch, clear, { flush: 'sync' });

  async function open(id: string, n = 0, p = 0) {
    if (key.value !== id) close();
    const mine = ++details;
    key.value = id;
    attempt.value = n;
    detailPage.value = p;
    error.value = '';
    const url = base + '/' + id + params({ ...filters, attempt: n || '', limit: pageSize, offset: p * pageSize });
    try {
      const data: Detail = await api(url);
      if (mine === details) detail.value = data;
    } catch (e) { if (mine === details) { detail.value = null; fail(e); } }
  }
  async function load(config = false, p = page.value) {
    const mine = ++reads;
    reading.value = true;
    error.value = '';
    try {
      if (config || !settings.value) {
        const data: Settings = await api(base + '/settings');
        if (mine !== reads) return;
        settings.value = data;
        dbs.value = data.rvm_increment_verify.dbnums.join(', ');
      }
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
      const current = jobs.value.find(j => j.job_key === key.value);
      if (key.value && detail.value && (active(detail.value.job.status) || (current && current.attempt !== detail.value.job.attempt))) {
        await open(key.value, attempt.value, detailPage.value);
      }
    } catch (e) { if (mine === reads) fail(e); }
    finally { if (mine === reads) reading.value = false; }
  }
  async function save(enabled: boolean) {
    const dbnums = enabled ? databases(dbs.value) : policy.value?.dbnums;
    if (!dbnums || (enabled && !dbnums.length)) { error.value = '请输入有效库号，用逗号分隔'; return; }
    if (!policy.value || busy.value || (enabled && disabled.value)) return;
    busy.value = true;
    const epoch = fleet.epoch;
    error.value = message.value = '';
    try {
      const data = await api(base + '/settings', { method: 'PUT', body: JSON.stringify({ ...policy.value, enabled, dbnums }) });
      if (fleet.epoch !== epoch) return;
      settings.value = data;
      dbs.value = data.rvm_increment_verify.dbnums.join(', ');
      message.value = enabled ? '已保存，下一个增量批次生效' : '已关闭，已登记的任务将继续执行';
    } catch (e) { fail(e); }
    finally { if (fleet.epoch === epoch) busy.value = false; }
  }
  async function retry() {
    if (busy.value || !key.value || !detail.value || active(detail.value.job.status)) return;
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
  return { settings, policy, disabled, dbs, total, jobs, query, filters, page, detail, selected, key, attempt, detailPage,
    error, message, busy, reading, close, open, load, save, retry, exportFile, clear };
});
