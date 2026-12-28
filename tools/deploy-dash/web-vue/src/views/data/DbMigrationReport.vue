<script setup lang="ts">
import { computed } from 'vue';
import { useDbMigrationStore, type MigrationJob } from '../../stores/dbMigrationStore';
import { useFleetStore } from '../../stores/fleetStore';

const props = defineProps<{ job: MigrationJob }>();
const report = computed(() => props.job.migration!);
const m = useDbMigrationStore();
const fleet = useFleetStore();
const busy = computed(() => m.verifying === props.job.id);
const check = computed(() => props.job.migration_acceptance);
const rows = computed(() => {
  const counts = new Map(check.value?.tables?.map(row => [row.name, row]));
  return report.value.tables.map(t => ({ ...t, count: counts.get(t.name) }));
});
const v2 = computed(() => report.value.tables[0]?.action);
const canCheck = computed(() => props.job.state === 'done' && [0, 7].includes(props.job.exit_code ?? -1)
  && report.value.tables.every(t => t.state === 'succeeded') && !report.value.pending_file);
const available = computed(() => report.value.target_digest && fleet.agentInfo?.caps?.includes('db.migration.verify.v1'));
const summary = computed(() => {
  if (!available.value) return '历史任务或旧版代理不支持自动验收。';
  if (busy.value) return '正在核对目标库和 rs-server 孔洞接口…';
  if (m.checkError?.id === props.job.id) return '验收未完成：' + m.checkError.message;
  const c = check.value;
  if (!c) return '已写入，待验收。保持停写，启动本站点 rs-server 后再检查。';
  return (c.passed ? '验收通过' : '验收未通过：' + c.message) + ' · 表及行数一致 ' + c.matched + '/' + c.expected + ' 张 · ' + c.checked_at;
});
const states: Record<string, string> = { pending: '待处理', running: '迁移中', succeeded: '成功', failed: '失败', cancelled: '已取消' };
</script>

<template>
  <div v-if="canCheck" class="db-banner" :class="{ warn: !check?.passed }" role="status">
    <button v-if="available" class="btn-sm primary" :disabled="m.verifying !== null || !!m.busy" @click="m.verify(job.id)">
      {{ busy ? '检查中…' : check ? '重新检查' : '验收检查' }}
    </button>
    {{ summary }}
    <div v-for="api in check?.apis" :key="api.path" :class="{ 'db-note-bad': !api.passed }">
      GET {{ api.path }} · {{ api.status == null ? '无响应' : 'HTTP ' + api.status }} · {{ api.rows ?? '—' }} 条 · {{ api.message }}
    </div>
  </div>
  <div class="table-scroll db-table-scroll">
    <p v-if="report.outstanding?.length || report.pending_file" class="db-banner warn">
      {{ [report.outstanding?.length && '未迁移的业务表（跳过或阻塞）：' + report.outstanding.join('、'),
        report.pending_file && '待核查附件：' + report.pending_file].filter(Boolean).join('；') }}
    </p>
    <details v-if="report.files?.length"><summary>新增附件 {{ report.files.length }} 个</summary>{{ report.files.join('、') }}</details>
    <table class="data-table" aria-label="逐表迁移结果">
      <thead><tr><th>表名</th><th>状态</th><th class="num">源库行数</th><th class="num">新增</th><th v-if="check">目标实查</th><th class="num">{{ v2 ? '已清空' : '替换' }}</th><th class="num">{{ v2 ? '提交批次' : '跳过' }}</th><th>说明</th></tr></thead>
      <tbody>
        <tr v-for="t in rows" :key="t.name">
          <td class="cell-mono">{{ t.name }}</td>
          <td :class="{ 'db-note-bad': t.state === 'failed' }">{{ states[t.state] || t.state }}</td>
          <td class="num">{{ t.total ?? '未知' }}</td>
          <td class="num">{{ t.inserted }}</td>
          <td v-if="check" :class="{ 'db-note-bad': !t.count?.passed }">
            {{ t.count?.actual ?? '—' }} · {{ t.count?.message || '未核对' }}
          </td>
          <td class="num">{{ t.action ? t.cleared ?? '—' : t.replaced }}</td>
          <td class="num">{{ t.action ? t.batches : t.skipped }}</td>
          <td class="cell-wrap">{{ t.created ? '已建表 · ' : '' }}{{ t.action
            ? t.action === 'clear_import' ? '清空重导' : '建表导入'
            : t.replace ? '同 ID 整条替换' : '仅新增' }} {{ t.message }}</td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
