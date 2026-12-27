<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useDataStore } from '../../stores/dataStore';
import { useDbMigrationStore, type MigrationRow } from '../../stores/dbMigrationStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useJobsStore } from '../../stores/jobsStore';
import { useStatusStore } from '../../stores/statusStore';
import DbMigrationReport from './DbMigrationReport.vue';

const data = useDataStore();
const m = useDbMigrationStore();
const fleet = useFleetStore();
const jobs = useJobsStore();
const status = useStatusStore();
const query = ref('');
const filter = ref('all');
const cancelling = ref(false);
const inputs = [
  ['host', '源库主机', 'text'], ['port', '端口', 'number'], ['ns', '命名空间', 'text'],
  ['db', '数据库', 'text'], ['user', '库级只读账号', 'text'], ['password', '密码', 'password']
];
const sides = ['source', 'target'] as const;
const kinds: Record<string, string> = { normal: '普通', relation: '关系', view: '视图' };
const visible = computed(() => {
  const q = query.value.trim().toLowerCase();
  return m.rows.filter(t => t.name.toLowerCase().includes(q) && (
    filter.value === 'all' || (filter.value === 'selected' ? t.checked : t.category === filter.value)
  ));
});
function toggle(t: MigrationRow) {
  t.checked = !t.checked;
  t.action = !t.checked ? 'skip' : t.target ? '' : 'create_import';
}
function submit(e: Event) {
  void m.connect(e.currentTarget as HTMLFormElement);
}
async function cancel() {
  if (!m.job || cancelling.value) return;
  cancelling.value = true;
  if (!await jobs.cancelJob(m.job.id)) cancelling.value = false;
}

// 仅在本页可见时拉取详情。刷新浏览器后从状态快照找回仍在运行的任务。
const tracked = computed(() => {
  if (m.active) return m.job?.id;
  const current = status.lastStatus?.job;
  if (current?.kind === 'db_migration' && current.id > (m.job?.id || 0) && !m.busy && !m.plan) return current.id;
  return undefined;
});
watch(tracked, (id, _, onCleanup) => {
  if (!id) return;
  cancelling.value = false;
  let stopped = false;
  let timer: ReturnType<typeof setTimeout>;
  onCleanup(() => { stopped = true; clearTimeout(timer); });
  async function poll() {
    await m.progress(id);
    if (!stopped) timer = setTimeout(poll, m.progressError ? 5000 : 1000);
  }
  void poll();
}, { immediate: true });
</script>

<template>
  <div class="db-query db-migration">
    <div class="db-toolbar">
      <b>目标库</b><span>{{ data.targetText() }}</span>
      <template v-if="m.connection">
        <span class="db-spacer"></span><b>源库</b><span>{{ m.connection.source }}</span>
        <button class="btn-sm" :disabled="!!m.busy" @click="m.disconnect()">断开连接</button>
      </template>
    </div>
    <div v-if="!fleet.agentInfo?.caps?.includes('db.migration.v2')" class="db-banner warn">{{ fleet.agentInfo ? '当前代理不支持数据迁移，请升级代理。' : '正在读取代理能力…' }}</div>
    <template v-else>
      <p class="card-note db-note">原样迁移同一工程的业务表。AMS 数据、站点状态和数据库账号不迁移。请先将旧校审附件放到目标站点 run/gui/migration-import/review_attachments/。</p>
      <form v-if="!m.connection && !m.active" autocomplete="off" @submit.prevent="submit">
        <div v-if="fleet.agentInfo.mock" class="db-banner">模拟站点使用内置样例源库，修改只在内存中生效。</div>
        <template v-else>
          <div class="db-source-fields">
            <label v-for="[key, label, type] in inputs" :key="key">{{ label }}
              <input :name="key" :type="type" required :min="type === 'number' ? 1 : undefined" :max="type === 'number' ? 65535 : undefined"
                :autocomplete="type === 'password' ? 'new-password' : 'off'" :disabled="!!m.busy">
            </label>
          </div>
          <p class="card-note">请使用源库已有的 VIEWER 账号。代理通过 HTTP 只读访问源库，请在可信网络操作。密码只在内存中使用，闲置 15 分钟自动断开。</p>
        </template>
        <button class="primary" :disabled="!!m.busy">连接并比对</button>
      </form>
      <div v-if="m.busy || m.error || m.progressError" role="status" class="db-banner" :class="{ warn: m.error || m.progressError }">{{ m.busy || m.error || m.progressError }}</div>
      <template v-if="m.job">
        <div class="db-toolbar" role="status">
          <button class="link-btn" @click="jobs.showJob(m.job.id)">任务 {{ m.job.id }}</button>
          <b>{{ m.job.message || '正在迁移…' }}</b>
          <button v-if="m.active" class="btn-sm" :disabled="cancelling" @click="cancel">{{ cancelling ? '等待当前批次结束…' : '取消剩余批次' }}</button>
        </div>
        <DbMigrationReport v-if="m.job.migration" :report="m.job.migration" />
      </template>
      <div v-if="m.connection && !m.active" class="db-toolbar">
        <button class="btn-sm" :disabled="!!m.busy" @click="m.compare()">重新比对</button>
        <template v-if="m.plan">
          <input v-model="query" type="search" placeholder="搜索表名" aria-label="搜索迁移表">
          <select v-model="filter" class="db-select" aria-label="筛选迁移表">
            <option value="all">全部表</option><option value="selected">已选</option><option value="create">自动建表</option><option value="existing">已有表</option>
            <option value="blocked">结构阻塞</option><option value="protected">受保护</option><option value="target_only">仅目标存在</option>
          </select>
          <button class="btn-sm" :disabled="!!m.busy" @click="m.selectDefaults()">恢复默认</button>
          <button class="btn-sm" :disabled="!!m.busy" @click="m.selectDefaults(true)">清空选择</button>
          <button class="btn-sm" :disabled="!!m.busy" @click="m.existing(false)">跳过已有表</button>
          <button class="btn-sm" :disabled="!!m.busy" @click="m.existing(true)">已有业务表全部清空重导</button>
          <span class="db-spacer"></span>
          <b>已选 {{ m.selected.length }} / {{ m.rows.length }} 张表</b>
          <span v-if="!m.connection.writable || !data.writeAllowed" class="db-note-warn">当前站点只允许比对</span>
          <button v-else-if="!data.writeMode" class="btn-sm" @click="data.enterWriteMode()">进入写模式…</button>
          <span v-else-if="!m.ready && m.selected.length" class="db-note-warn">请为已选的已有表选择操作，并核实未知行数</span>
          <button v-if="m.connection.writable && data.writeAllowed && data.writeMode" class="danger-solid" :disabled="!!m.busy || !m.ready" @click="m.start()">开始迁移…</button>
        </template>
      </div>
      <template v-if="m.plan">
        <p class="card-note db-note">已有表（含空表）须明确选择清空重导或跳过，取消勾选即跳过。批量操作跨筛选结果，未勾选的错误表除外。所选表行数未知时请重新比对。请先备份目标库和附件，暂停两端写入及结构变更。</p>
        <div class="table-scroll db-table-scroll">
          <table class="data-table" aria-label="迁移比对">
            <thead><tr><th>迁移</th><th>表名</th><th>源库 · 行数</th><th>目标库 · 行数</th><th>处理方式</th><th>比对结果</th></tr></thead>
            <tbody>
              <tr v-if="!visible.length"><td colspan="6" class="empty-cell">没有符合条件的表</td></tr>
              <tr v-for="t in visible" :key="t.name" :class="{ selected: t.checked, 'db-null': !t.eligible }">
                <td><input type="checkbox" :checked="t.checked" :disabled="!t.eligible || !!m.busy" :aria-label="'迁移 ' + t.name" @change="toggle(t)"></td>
                <td class="cell-mono">{{ t.name }}</td>
                <td v-for="side in sides" :key="side">
                  <template v-if="t[side]">{{ t[side].count ?? '未知' }}<div class="card-note">{{ kinds[t[side].kind] || t[side].kind }} · {{ t[side].schemafull ? 'FULL' : 'LESS' }}</div></template>
                  <template v-else>无此表</template>
                </td>
                <td>
                  <select v-if="t.eligible && t.target" :value="t.checked ? t.action : 'skip'" class="db-select" :aria-label="t.name + ' 处理方式'" :disabled="!!m.busy"
                    @change="t.action = ($event.target as HTMLSelectElement).value; t.checked = t.action !== 'skip'">
                    <option value="" disabled>请选择</option><option value="skip">整表跳过</option><option value="clear_import">清空重导</option>
                  </select>
                  <template v-else>{{ t.eligible ? (t.checked ? '自动建表并导入' : '跳过') : '—' }}</template>
                </td>
                <td class="cell-wrap" :class="{ 'db-note-warn': t.eligible && !t.selected }">
                  {{ t.reason }}
                  <div v-if="t.fields.length">字段差异　{{ t.fields.join('、') }}</div>
                  <div v-if="t.indexes.length">索引差异　{{ t.indexes.join('、') }}</div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
    </template>
  </div>
</template>
