import { reactive } from 'vue';
import type { ApiData } from '../services/apiClient';

export const fields = [
  { key: 'database_memory_limit_mb', title: '数据库硬上限', unit: 'MiB', min: 0, max: 2147483647, hint: 'SurrealDB 进程上限，0 表示不限制。超限可能退出。' },
  { key: 'backend_memory_budget_mb', title: '模型后端预算', unit: 'MiB', min: 1, max: 2147483647, hint: 'aios-database 可短时超过预算，正在执行的任务会继续。' },
  { key: 'model_root_inflight_max', title: '模型生成并发上限', unit: '根', min: 1, max: 8, hint: '按每站核心数和内存限制同时生成的根数，范围 1～8。' },
  { key: 'memory_enforce', title: '自动降载', unit: '', min: 0, max: 1, hint: '开启后按压力清缓存、减少后续并发、暂停派发新批次。关闭后只监测。' },
  { key: 'geometry_workers', title: '几何计算并发', unit: '线程', min: 1, max: 2147483647, hint: '未设置时由后端按物理核心数决定。' },
  { key: 'data_batch_workers', title: '数据入库并发', unit: '批次', min: 1, max: 8, hint: '范围 1～8。小内存主机建议串行入库。' },
  { key: 'model_read_connections', title: '模型读取连接数', unit: '条', min: 0, max: 16, hint: '范围 0～16。填 0 只用共享连接。' }
] as const;
export type Key = typeof fields[number]['key'];
type Values = Partial<Record<Key, number | boolean>>;
export interface Advice {
  registered_sites: number;
  simultaneous_sites: number;
  cores: number | null;
  total_mb: number | null;
  commit_free_mb: number | null;
  share_mb: number | null;
  available_mb: number | null;
  core_share: number;
  managed_database: boolean;
  cache_overrides: boolean;
  legacy_model: boolean;
  reduced: boolean;
  recommended: Values;
}
export function display(value: number | boolean | undefined) {
  if (typeof value === 'boolean') return value ? '开' : '关';
  return value == null ? '自动' : String(value);
}
export const gib = (mb: number | null) => mb == null ? '未知' : (mb / 1024).toFixed(1) + ' GiB';
export const resourceCap = (info: ApiData) => !!info?.caps?.includes('config.resources.v1');

export function resourceForm() {
  const manual = new Set<Key>();
  const state = reactive({
    manual,
    advice: null as Advice | null, current: {} as Values, values: {} as Values,
    count: 1, loading: false, error: '', fresh: false
  });
  let revision = 0;
  function reset(config?: ApiData, fresh = false) {
    revision++;
    manual.clear();
    const advice: Advice | null = config?.resource_advice ?? null;
    state.advice = advice;
    state.current = { ...config?.resources };
    state.values = { ...(fresh ? advice?.recommended : state.current) };
    state.count = advice?.simultaneous_sites ?? 1;
    state.loading = false;
    state.error = '';
    state.fresh = fresh;
  }
  async function refresh(fetch: (count: number) => Promise<ApiData>) {
    const id = ++revision;
    state.loading = false;
    state.error = '';
    if (!Number.isInteger(state.count) || state.count < 1 || state.count > 4294967295) {
      state.error = '预计同时运行站点数应为正整数';
      return;
    }
    state.loading = true;
    try {
      const data = await fetch(state.count);
      if (revision !== id) return;
      const advice: Advice | undefined = data?.resource_advice;
      if (!advice) throw new Error();
      const old = state.advice;
      state.advice = advice;
      // Keep the operator's edits. Only untouched new-site defaults follow a new sample.
      for (const { key } of fields) {
        if (key === 'database_memory_limit_mb' && !advice.managed_database) {
          delete state.values[key];
        } else if (state.fresh && !manual.has(key) && state.values[key] === old?.recommended[key] && advice.total_mb != null) {
          state.values[key] = advice.recommended[key];
        } else if (key === 'database_memory_limit_mb' && !old?.managed_database && advice.managed_database) {
          state.values[key] = state.current[key] ?? advice.recommended[key];
        }
      }
    } catch {
      if (revision === id) state.error = '未取得新建议，已保留原值。请重新检测主机。';
    } finally {
      if (revision === id) state.loading = false;
    }
  }
  function append(payload: Record<string, unknown>): string {
    const advice = state.advice;
    if (!advice) return '';
    if (state.loading) return '正在检测目标主机，请稍候。';
    if (!Number.isInteger(state.count) || state.count < 1 || state.count > 4294967295) return '预计同时运行站点数应为正整数';
    const patch: Values = {};
    for (const f of fields) {
      if (f.key === 'database_memory_limit_mb' && !advice.managed_database) continue;
      const value = state.values[f.key];
      if (!state.fresh && value === state.current[f.key]) continue;
      if (f.key === 'memory_enforce' ? typeof value !== 'boolean' :
        typeof value !== 'number' || !Number.isInteger(value) || value < f.min || value > f.max) {
        return '请检查' + f.title + (f.max < 100 ? '，允许 ' + f.min + '～' + f.max + ' 的整数' : '，请填写不小于 ' + f.min + ' 的整数');
      }
      patch[f.key] = value;
    }
    if (Object.keys(patch).length) payload.resources = patch;
    return '';
  }
  function summary(): string {
    return fields.filter(f => state.values[f.key] != null && (f.key !== 'database_memory_limit_mb' || state.advice?.managed_database))
      .map(f => f.title + ' ' + display(state.values[f.key]) + f.unit).join(' · ');
  }
  return { state, reset, refresh, append, summary };
}

export type ResourceForm = ReturnType<typeof resourceForm>['state'];
export function onlyMemoryFailure(error: unknown) {
  const job = (error as { job?: ApiData })?.job;
  const problems = job?.result?.doctor?.problems;
  return job?.exit_code === 4 && Array.isArray(problems) && problems.length === 1 && problems[0]?.field === 'guard.min_commit_free_gb';
}
