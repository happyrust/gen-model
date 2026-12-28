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
  category: 'create' | 'existing' | 'blocked' | 'protected' | 'target_only'; reason: string; fields: string[]; indexes: string[];
}
interface Connection { session: string; source: string; target: string; writable: boolean; idle_seconds: number }
export interface MigrationRow extends Table { checked: boolean; action: string }
export interface Acceptance {
  checked_at: string; passed: boolean; message: string; expected: number; matched: number;
  tables?: { name: string; actual: number | null; passed: boolean; message: string }[];
  apis?: { path: string; status: number | null; rows: number | null; passed: boolean; message: string }[];
}
export interface MigrationReport {
  target_digest?: string;
  files?: string[]; pending_file?: string; outstanding?: string[];
  tables: {
    action?: string; cleared?: number; batches?: number; name: string; replace: boolean; created: boolean; state: string; message: string; total: number | null;
    inserted: number; replaced: number; skipped: number;
  }[];
}
export interface MigrationJob {
  id: number; state: string; exit_code?: number | null; message: string;
  migration?: MigrationReport; migration_acceptance?: Acceptance;
}

const path = '/v1/db/migration/';
const post = (action: string, body: object) => api(path + action, { method: 'POST', body: JSON.stringify(body) });
const errText = (e: unknown) => e instanceof Error ? e.message : String(e);

export const useDbMigrationStore = defineStore('dbMigration', () => {
  const data = useDataStore();
  const fleet = useFleetStore();
  const connection = shallowRef<Connection | null>(null);
  const rows = ref<MigrationRow[]>([]);
  const selected = computed(() => rows.value.filter(t => t.eligible && t.checked));
  const ready = computed(() => selected.value.length > 0 && selected.value.every(t =>
    t.source?.count != null && (!t.target || (t.action === 'clear_import' && t.target.count != null))
  ));
  const plan = ref('');
  const busy = ref('');
  const error = ref('');
  const job = shallowRef<MigrationJob | null>(null);
  const active = computed(() => job.value?.state === 'running' || job.value?.state === 'queued');
  const canWrite = computed(() => !!connection.value?.writable && data.writeAllowed && data.writeMode);
  const progressError = ref('');
  const verifying = ref<number | null>(null);
  const checkError = ref<{ id: number; message: string } | null>(null);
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
    verifying.value = checkError.value = null;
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
    if (busy.value || active.value || verifying.value !== null) return;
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
    rows.value = result.tables.map((t: Table) => ({ ...t, checked: t.eligible && t.selected, action: t.target ? '' : 'create_import' }));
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
      t.action = t.target ? '' : 'create_import';
    }
  }
  function existing(clear: boolean) {
    for (const t of rows.value) {
      if (!t.target || !t.eligible || (!t.selected && !t.checked)) continue;
      t.checked = clear;
      t.action = clear ? 'clear_import' : 'skip';
    }
  }
  function start() {
    return run('正在预检表、关系和校审附件…', async () => {
      const c = connection.value, id = plan.value;
      if (!c || !id || !ready.value || !canWrite.value) return;
      const candidates = rows.value.filter(t => t.eligible);
      const tables = candidates.map(t => ({ name: t.name, action: t.checked ? t.action : 'skip' }));
      const args = { session: c.session, plan: id, tables };
      data.touchWrite();
      renew();
      const check = await post('preflight', args);
      if (connection.value !== c || id !== plan.value || !canWrite.value) return;
      if (check.blocked.length) throw new Error('无法迁移，请处理后重新预检：' + check.blocked.join('；'));
      const actions = candidates.map(t => t.name + ' · ' + (!t.checked ? '整表跳过' : !t.target ? '建表并导入 ' + t.source?.count + ' 行'
        : '清空 ' + t.target.count + ' 行，重新导入 ' + t.source?.count + ' 行' + (t.source?.count === 0 ? '（源表为空，清空后无记录）' : '')));
      const clear = selected.value.filter(t => t.target);
      const warning = [
        '从 ' + c.source + ' 导入到 ' + c.target + '。建表 ' + (selected.value.length - clear.length) + ' 张，清空 ' + clear.length +
          ' 张（' + clear.reduce((n, t) => n + (t.target?.count ?? 0), 0) + ' 行），跳过 ' + (tables.length - selected.value.length) +
          ' 张，结构阻塞 ' + rows.value.filter(t => t.category === 'blocked').length + ' 张。',
        '校审附件 ' + check.files + ' 个（复用 ' + check.reuse + '，新增 ' + check.bytes + ' 字节）。',
        selected.value.some(t => !t.selected) ? '所选错误表会影响当前健康状态。' : '',
        '清空会删除目标独有记录，失败或取消不会自动回滚，须人工恢复。'
      ].join('');
      busy.value = '等待确认…';
      renew();
      const ok = await data.askWrite('确认跨库迁移', actions, warning, true);
      if (!ok || connection.value !== c || id !== plan.value || !canWrite.value) return;
      busy.value = '正在复核迁移计划…';
      data.touchWrite();
      renew();
      const accepted = await post('start', { ...args, preflight: check.preflight, backup_and_paused: true, confirm: true });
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
  async function verify(id: number) {
    if (verifying.value !== null || busy.value) return;
    const epoch = fleet.epoch;
    const jobs = useJobsStore();
    verifying.value = id;
    checkError.value = null;
    if (job.value?.id === id) job.value = { ...job.value, migration_acceptance: undefined };
    jobs.updateMigration(id);
    try {
      const result = await post('verify', { job_id: id });
      if (epoch !== fleet.epoch) return;
      if (result.kind !== 'db_migration' || result.id !== id || typeof result.migration_acceptance?.passed !== 'boolean') {
        throw new Error('未收到本次任务的验收结果');
      }
      if (job.value?.id === id) job.value = result;
      jobs.updateMigration(id, result.migration_acceptance);
    } catch (e) {
      if (epoch === fleet.epoch && !isStale(e)) checkError.value = { id, message: errText(e) };
    } finally {
      if (epoch === fleet.epoch) verifying.value = null;
    }
  }
  return { connection, rows, selected, ready, existing, plan, busy, error, job, active, canWrite, progressError, verify, verifying, checkError,
    connect, disconnect, compare, start, selectDefaults, progress, resetForTarget };
});
