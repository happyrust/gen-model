<script setup lang="ts">
import { computed, onMounted, onUnmounted, watch } from 'vue';
import { useFleetStore } from '../stores/fleetStore';
import { useHistoryArchive, actions, controls, states, interruptible } from '../stores/historyArchive';

const store = useHistoryArchive();
const fleet = useFleetStore();
onMounted(() => { void store.enter(); });
watch(() => fleet.epoch, () => { void store.enter(); }, { flush: 'post' });
onUnmounted(store.stop);

const counts = computed(() => {
  const rows = store.databases;
  return {
    enabled: rows.filter(r => r.enabled).length,
    gaps: rows.reduce((n, r) => n + r.gaps, 0),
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
  : ['error', 'failed'].includes(key) ? 'bad' : ['partial', 'paused'].includes(key) ? 'warn'
    : ['running', 'queued'].includes(key) ? 'busy' : 'off';
const operations = ['verify', 'backup'] as const;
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
      <p v-if="store.status.offline" class="note" role="status">当前服务仅供离线回放，归档任务不可用。</p>
      <p v-else-if="!store.status.enabled" class="note" role="status">服务尚未启用历史归档。请检查模型服务的归档目录和运行配置，然后刷新。</p>
      <p v-else-if="store.status.read_only" class="note" role="status">当前部署仅允许查看归档。</p>
      <template v-if="store.status.enabled || store.status.offline">
        <div class="panel-card">
          <header><h3>数据库</h3><span class="note">已启用 {{ counts.enabled }} / {{ store.databases.length }} 个库</span>
            <span :class="counts.gaps ? 'warning' : 'note'">待补录 {{ counts.gaps }} 次</span>
            <span class="note">{{ counts.bytes < 0 ? '容量待统计' : '合计 ' + capacity(counts.bytes) }}</span>
          </header>
          <div v-if="store.databases.length" class="scroll">
            <table>
              <thead><tr><th>库号</th><th>源库最新保存</th><th>已归档至</th><th>待补录</th><th>占用</th><th>状态</th><th>当前世代</th></tr></thead>
              <tbody>
                <tr v-for="r in store.databases" :key="r.dbnum" :class="{ selected: store.selected === r.dbnum }">
                  <td><button type="button" class="link-btn" :aria-pressed="store.selected === r.dbnum" @click="store.selected = r.dbnum">{{ r.dbnum }}</button></td>
                  <td>{{ r.latest_sesno || '—' }}</td><td>{{ r.archived_sesno || '—' }}</td>
                  <td :class="{ warning: r.gaps }">{{ r.gaps }}</td><td>{{ !r.bytes && r.archived_sesno ? '—' : capacity(r.bytes) }}</td>
                  <td><span class="st-pill" :class="tone(r.state)">{{ !r.enabled && !r.generation && r.state === 'idle' ? '未启用' : states[r.state] || r.state }}</span></td><td class="wrap-text">{{ r.generation || '—' }}</td>
                </tr>
              </tbody>
            </table>
          </div>
          <p v-else class="note">暂无数据库，请检查当前站点是否已载入工程。</p>
          <template v-if="store.db">
            <p v-if="store.db.error" class="alert" role="alert">{{ store.db.error }}</p>
            <header>
              <h3>库 {{ store.selected }}</h3>
              <button v-if="!store.db.enabled" type="button" class="primary" :disabled="!store.canStart" @click="store.submit('initialize')">首次归档</button>
              <template v-else>
                <button type="button" class="primary" :disabled="!store.canStart" @click="store.submit('backfill')">补录</button>
                <button type="button" :disabled="!store.canStart" @click="store.submit('verify')">校验</button>
                <button type="button" :disabled="!store.canStart" @click="store.submit('backup')">备份</button>
                <button type="button" :disabled="!store.canStart" @click="store.submit('compact')">合并小文件</button>
                <button type="button" :disabled="!store.canStart" @click="store.submit('rebuild')">重建</button>
              </template>
            </header>
          </template>
        </div>
        <div class="panel-card">
          <header><h3>归档任务</h3><span class="note">全部数据库</span></header>
          <p v-if="store.notice" role="status">{{ store.notice }}</p>
          <div v-if="store.jobs.length" class="scroll">
            <table>
              <thead><tr><th>任务编号</th><th>库号</th><th>操作</th><th>进度</th><th>状态</th><th>控制 / 结果</th></tr></thead>
              <tbody><tr v-for="job in store.jobs" :key="job.id">
                <td class="wrap-text">{{ job.id }}</td><td>{{ job.dbnum }}</td><td>{{ actions[job.action] || job.action }}</td>
                <td><progress v-if="job.total > 0" :value="job.done" :max="job.total" :aria-label="'任务进度 ' + job.id" /> {{ job.done }} / {{ job.total || '—' }}</td>
                <td><span class="st-pill" :class="tone(job.state)">{{ states[job.state] || job.state }}</span></td>
                <td class="wrap-text">
                  <template v-if="interruptible(job)">
                    <button v-if="job.state === 'paused'" type="button" :disabled="store.locked" @click="store.control(job, 'resume')">{{ controls.resume }}</button>
                    <button v-else type="button" :disabled="store.locked" @click="store.control(job, 'pause')">{{ controls.pause }}</button>
                    <button type="button" :disabled="store.locked" @click="store.control(job, 'cancel')">{{ controls.cancel }}</button>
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
              <thead><tr><th>世代</th><th>保存范围</th><th>保存次数</th><th>SITE</th><th>操作</th></tr></thead>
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
