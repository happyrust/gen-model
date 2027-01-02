<script setup lang="ts">
import { computed, onMounted, onUnmounted, watch } from 'vue';
import { useFleetStore } from '../stores/fleetStore';
import { useHistoryArchive, actions, controls, states, interruptible, type Db } from '../stores/historyArchive';

const store = useHistoryArchive();
const fleet = useFleetStore();
onMounted(() => { void store.enter(); });
watch(() => fleet.epoch, () => { void store.enter(); }, { flush: 'post' });
onUnmounted(store.stop);

const counts = computed(() => {
  const rows = store.databases, active = rows.filter(r => r.enabled);
  return {
    enabled: active.length,
    gaps: store.status?.gaps_total !== undefined ? store.status.gaps_total : active.some(r => r.gaps == null || r.reconcile_error)
      ? null : active.reduce((n, r) => n + (r.gaps ?? 0), 0),
    bytes: rows.some(r => !r.bytes && r.archived_sesno) ? -1 : rows.reduce((n, r) => n + r.bytes, 0)
  };
});
function capacity(size: number) {
  if (!Number.isFinite(size) || size < 0) return '—';
  const index = Math.min(4, Math.floor(Math.log(Math.max(1, size)) / Math.log(1024)));
  return (size / 1024 ** index).toLocaleString('zh-CN', { maximumFractionDigits: 1 })
    + ' ' + ['B', 'KiB', 'MiB', 'GiB', 'TiB'][index];
}
const tone = (key: string) => ['succeeded', 'ready', 'current'].includes(key) ? 'ok'
  : ['error', 'failed'].includes(key) ? 'bad' : ['partial', 'paused', 'pending', 'unknown'].includes(key) ? 'warn'
    : ['running', 'queued'].includes(key) ? 'busy' : 'off';
function dbState(r: Db) {
  if (r.coverage) return r.coverage;
  if (!r.enabled) return 'disabled';
  if (r.reconcile_error) return 'error';
  return r.gaps == null ? 'unknown' : r.gaps ? 'pending' : 'current';
}
const jobControls = (state: string) => [state === 'paused' ? 'resume' : 'pause', 'cancel'] as const;
const operations = ['verify', 'backup'] as const;
const tasks = [...operations, 'compact', 'rebuild'] as const;
</script>

<template>
  <section id="view-history-archive" class="archive">
    <header>
      <h2>历史归档管理</h2>
      <span class="note">按库查看保存进度及离线可用的历史世代</span>
      <button type="button" class="refresh" :disabled="store.loading || store.submitting" @click="store.refresh()">{{ store.loading ? '读取中…' : '刷新' }}</button>
    </header>
    <p v-if="store.error" class="alert" role="alert">{{ store.error }} <span v-if="store.status">下方为上次读取的数据，操作已停用。</span></p>
    <template v-if="store.status">
      <p v-if="!store.status.enabled && (store.status.configured || store.status.startup_error)" class="alert" role="alert">历史归档启动失败，请核对运行库、工程身份、归档目录权限及可用空间。</p>
      <p v-else-if="store.status.offline || !store.status.enabled || store.status.read_only" class="note" role="status">{{ store.status.offline ? '当前服务仅供离线回放，归档任务不可用。' : !store.status.enabled ? '服务尚未启用历史归档，请在设置页的后端分组启用。' : store.status.maintenance_active ? '维护期间仅可查看，完成后自动刷新。' : '当前部署仅允许查看归档。' }}</p>
      <template v-if="store.status.enabled || store.status.offline">
        <div class="panel-card">
          <header><h3>数据库</h3><span class="note">已启用 {{ counts.enabled }} / {{ store.databases.length }} 个库</span>
            <span :class="counts.gaps ? 'warning' : 'note'">{{ counts.gaps == null ? '待补录：待核对' : '待补录 ' + counts.gaps + ' 次' }}</span>
            <span class="note">{{ counts.bytes < 0 ? '容量待统计' : '合计 ' + capacity(counts.bytes) }}</span>
          </header>
          <div v-if="store.databases.length" class="scroll">
            <table>
              <thead><tr><th v-for="label in ['库号','源库最新保存','已应用至','待应用','已归档至','待补录','占用','状态','当前世代']" :key="label">{{ label }}</th></tr></thead>
              <tbody>
                <tr v-for="r in store.databases" :key="r.dbnum" :class="{ selected: store.selected === r.dbnum }">
                  <td><button type="button" class="link-btn" :aria-pressed="store.selected === r.dbnum" @click="store.selected = r.dbnum">{{ r.dbnum }}</button></td>
                  <td>{{ r.latest_sesno || '—' }}</td><td>{{ r.applied_sesno || '—' }}</td>
                  <td>{{ r.enabled ? r.pending_apply ?? '—' : '—' }}</td><td>{{ r.archived_sesno || '—' }}</td>
                  <td :class="{ warning: r.enabled && r.gaps }">{{ r.enabled ? r.gaps ?? '—' : '—' }}</td><td>{{ !r.bytes && r.archived_sesno ? '—' : capacity(r.bytes) }}</td>
                  <td><span class="st-pill" :class="tone(dbState(r))">{{ states[dbState(r)] || r.state }}</span></td><td class="wrap-text">{{ r.generation || '—' }}</td>
                </tr>
              </tbody>
            </table>
          </div>
          <p v-else class="note">暂无数据库，请检查当前站点是否已载入工程。</p>
          <template v-if="store.db">
            <p v-if="store.db.reconcile_error || store.db.error" class="alert" role="alert">{{ store.db.reconcile_error || store.db.error }}</p>
            <header>
              <h3>库 {{ store.selected }}</h3>
              <button type="button" class="primary" :disabled="!store.canStart" @click="store.submit(store.db.enabled ? 'backfill' : 'initialize')">{{ store.db.enabled ? '补录' : store.db.generation ? '恢复自动补录' : '首次归档' }}</button>
              <button v-for="action in store.db.enabled ? tasks : []" :key="action" type="button" :disabled="!store.canStart" @click="store.submit(action)">{{ actions[action] }}</button>
            </header>
          </template>
        </div>
        <div class="panel-card">
          <header><h3>归档任务</h3><span class="note">全部数据库</span></header>
          <p v-if="store.notice" role="status">{{ store.notice }}</p>
          <div v-if="store.jobs.length" class="scroll">
            <table>
              <thead><tr><th v-for="label in ['任务编号','库号','操作','进度','状态','控制 / 结果']" :key="label">{{ label }}</th></tr></thead>
              <tbody><tr v-for="job in store.jobs" :key="job.id">
                <td class="wrap-text">{{ job.id }}</td><td>{{ job.dbnum }}</td><td>{{ actions[job.action] || job.action }}</td>
                <td><progress v-if="job.total > 0" :value="job.done" :max="job.total" :aria-label="'任务进度 ' + job.id" /> {{ job.done }} / {{ job.total || '—' }}</td>
                <td><span class="st-pill" :class="tone(job.state)">{{ states[job.state] || job.state }}</span></td>
                <td class="wrap-text">
                  <template v-if="interruptible(job)">
                    <button v-for="action in jobControls(job.state)" :key="action" type="button" :disabled="store.locked" @click="store.control(job, action)">{{ controls[action] }}</button>
                  </template>
                  <span v-else-if="job.state === 'running'" class="note">执行期间不可中断</span>
                  <span v-if="job.error" class="failed">{{ job.error }}</span>
                </td>
              </tr></tbody>
            </table>
          </div>
          <p v-else class="note">暂无归档任务。</p>
        </div>
        <div v-if="store.db" class="panel-card">
          <header><h3>历史世代 · 库 {{ store.selected }}</h3><span class="note">在 plant.UI 的版本历史中选择世代回放。</span></header>
          <div v-if="store.history.length" class="scroll">
            <table>
              <thead><tr><th v-for="label in ['世代','保存范围','保存次数','SITE','操作']" :key="label">{{ label }}</th></tr></thead>
              <tbody><tr v-for="g in store.history" :key="g.generation">
                <td class="wrap-text"><span class="st-pill" :class="g.current ? 'ok' : 'off'">{{ g.current ? '当前' : '历史' }}</span> {{ g.generation }}</td>
                <td>{{ g.first_sesno }} – {{ g.last_sesno }}</td><td>{{ g.sessions }}</td>
                <td><details v-if="g.sites.length"><summary>{{ g.sites.length }} 个 SITE</summary>
                  <div v-for="s in g.sites" :key="s.refno" class="wrap-text">{{ s.name }} · {{ s.refno }}</div></details><span v-else>—</span></td>
                <td><button v-for="action in operations" :key="action" type="button" :disabled="!store.canStart" @click="store.submit(action, g.generation)">{{ actions[action] }}</button></td>
              </tr></tbody>
            </table>
          </div>
          <p v-else class="note">该库暂无已发布的历史世代。</p>
        </div>
      </template>
    </template>
  </section>
</template>
