// 会话与计划只活在本页内存里。切换目标前先向原站点断开，已经接收的任务独立执行。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { api, isStale, type ApiError } from '../services/apiClient';
import { useDataStore } from './dataStore';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';

interface Side { kind: string; count: number | null; schemafull: boolean }
interface Table {
  name: string; source: Side | null; target: Side | null; eligible: boolean; selected: boolean;
  reason: string; fields: string[]; indexes: string[];
}
interface Connection { session: string; source: string; target: string; writable: boolean; idle_seconds: number }
export interface MigrationRow extends Table { checked: boolean; replace: boolean }
export interface MigrationReport {
  tables: {
    name: string; replace: boolean; created: boolean; state: string; message: string; total: number | null;
    inserted: number; replaced: number; skipped: number;
  }[];
}
interface Job { id: number; state: string; message: string; migration?: MigrationReport }

const path = '/v1/db/migration/';
const post = (action: string, body: object) => api(path + action, { method: 'POST', body: JSON.stringify(body) });
const errText = (e: unknown) => e instanceof Error ? e.message : String(e);

export const useDbMigrationStore = defineStore('dbMigration', () => {
  const data = useDataStore();
  const fleet = useFleetStore();
  const connection = shallowRef<Connection | null>(null);
  const rows = ref<MigrationRow[]>([]);
  const selected = computed(() => rows.value.filter(t => t.eligible && t.checked));
  const plan = ref('');
  const busy = ref('');
  const error = ref('');
  const job = shallowRef<Job | null>(null);
  const active = computed(() => job.value?.state === 'running' || job.value?.state === 'queued');
  const canWrite = computed(() => !!connection.value?.writable && data.writeAllowed && data.writeMode);
  const progressError = ref('');
  let expiry: ReturnType<typeof setTimeout> | undefined;
  let poll = 0;

  function clearPlan() {
    plan.value = '';
    rows.value = [];
  }
  function disconnect() {
    if (data.ask.migration) data.settleAsk(false);
    ++poll;
    const old = connection.value;
    connection.value = null;
    clearTimeout(expiry);
    clearPlan();
    error.value = '';
    if (old) {
      void api(path + 'disconnect', { method: 'POST', body: JSON.stringify({ session: old.session }), silentAuth: true, keepalive: true })
        .catch(() => { /* 断网时由代理自动回收。 */ });
    }
  }
  function resetForTarget() {
    disconnect();
    job.value = null;
    busy.value = progressError.value = '';
  }
  function renew() {
    clearTimeout(expiry);
    if (connection.value) expiry = setTimeout(() => {
      disconnect();
      error.value = '源库连接已闲置 15 分钟，请重新连接。';
    }, connection.value.idle_seconds * 1000);
  }
  async function run(label: string, action: () => Promise<void>) {
    if (busy.value || active.value) return;
    const epoch = fleet.epoch;
    error.value = '';
    busy.value = label;
    try {
      await action();
    } catch (e) {
      if (isStale(e) || epoch !== fleet.epoch) return;
      if ((e as ApiError).code === 'migration_session_expired') disconnect();
      error.value = errText(e);
    } finally {
      if (epoch === fleet.epoch) busy.value = '';
    }
  }
  async function loadPlan() {
    const c = connection.value;
    if (!c) return;
    ++poll;
    clearPlan();
    busy.value = '正在比对表结构和行数…';
    renew();
    const result = await post('compare', { session: c.session });
    if (connection.value !== c) return;
    plan.value = result.plan;
    rows.value = result.tables.map((t: Table) => ({ ...t, checked: t.eligible && t.selected, replace: false }));
    job.value = null;
    progressError.value = '';
    renew();
  }

  function connect(form: HTMLFormElement) {
    // 不将密码放入响应式状态或作为 Pinia 动作参数。发送前就清掉输入框。
    const fields = new FormData(form);
    const password = form.querySelector<HTMLInputElement>('input[type=password]');
    if (password) password.value = '';
    return run('正在验证源库只读账号…', async () => {
      if (connection.value) return;
      const args = fleet.agentInfo?.mock ? {} : { ...Object.fromEntries(fields), port: Number(fields.get('port')) };
      const result = post('connect', args);
      fields.delete('password');
      if ('password' in args) delete args.password;
      connection.value = await result;
      await loadPlan();
    });
  }
  function compare() { return run('正在比对…', loadPlan); }
  function selectDefaults(clear = false) {
    for (const t of rows.value) {
      t.checked = !clear && t.eligible && t.selected;
      t.replace = false;
    }
  }
  function start() {
    return run('等待确认…', async () => {
      const c = connection.value, id = plan.value;
      if (!c || !id || !selected.value.length || !canWrite.value) return;
      const tables = selected.value.map(t => ({ name: t.name, replace: !!t.target && t.replace }));
      const actions = selected.value.map(t => t.name + ' · ' + (!t.target ? '建表并新增' : t.replace ? '新增并整条替换同 ID' : '仅新增，跳过同 ID'));
      const warning = [
        '从 ' + c.source + ' 导入到 ' + c.target + '。请先暂停源库写入并备份目标库。',
        tables.some(t => t.replace) ? '同 ID 整条替换会移除目标记录独有的字段。' : '',
        selected.value.some(t => !t.selected) ? '所选错误表会影响当前健康状态。' : '',
        '仅在目标库存在的记录会保留。取消或失败时已提交的批次会保留。'
      ].join('');
      data.touchWrite();
      const ok = await data.askWrite('确认跨库迁移', actions, warning, true);
      if (!ok || connection.value !== c || id !== plan.value || !canWrite.value) return;
      busy.value = '正在重新核对表结构…';
      data.touchWrite();
      renew();
      const accepted = await post('start', { session: c.session, plan: id, tables, confirm: true });
      clearPlan();
      job.value = accepted.job;
      useJobsStore().myJobs.add(String(accepted.job_id));
      data.touchWrite();
      renew();
    });
  }
  async function progress(id: number) {
    const current = ++poll;
    try {
      const result = await api('/v1/jobs/' + encodeURIComponent(id));
      if (current !== poll || result.kind !== 'db_migration' || result.id !== id || (job.value && job.value.id > id)) return;
      const finished = active.value && result.state !== 'running' && result.state !== 'queued';
      job.value = result;
      progressError.value = '';
      if (finished) {
        void data.loadInfo();
        void data.loadTables();
        if (data.active) data.refreshTable();
      }
    } catch (e) {
      if (current === poll && !isStale(e)) progressError.value = '未能更新迁移进度。' + errText(e);
    }
  }
  return { connection, rows, selected, plan, busy, error, job, active, canWrite, progressError,
    connect, disconnect, compare, start, selectDefaults, progress, resetForTarget };
});
