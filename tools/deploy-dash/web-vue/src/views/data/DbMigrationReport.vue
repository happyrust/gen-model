<script setup lang="ts">
import type { MigrationReport } from '../../stores/dbMigrationStore';

defineProps<{ report: MigrationReport }>();
const states: Record<string, string> = { pending: '待处理', running: '迁移中', succeeded: '成功', failed: '失败', cancelled: '已取消' };
</script>

<template>
  <div class="table-scroll db-table-scroll">
    <p v-if="report.outstanding?.length" class="db-banner warn">未迁移的业务表（跳过或阻塞）：{{ report.outstanding.join('、') }}</p>
    <p v-if="report.pending_file" class="db-banner warn">待核查附件：{{ report.pending_file }}</p>
    <details v-if="report.files?.length"><summary>新增附件 {{ report.files.length }} 个</summary>{{ report.files.join('、') }}</details>
    <table class="data-table" aria-label="逐表迁移结果">
      <thead><tr><th>表名</th><th>状态</th><th class="num">源库行数</th><th class="num">新增</th><template v-if="report.tables.some(t => t.action)"><th class="num">已清空</th><th class="num">提交批次</th></template>
        <template v-else><th class="num">替换</th><th class="num">跳过</th></template><th>说明</th></tr></thead>
      <tbody>
        <tr v-for="t in report.tables" :key="t.name">
          <td class="cell-mono">{{ t.name }}</td>
          <td :class="{ 'db-note-bad': t.state === 'failed' }">{{ states[t.state] || t.state }}</td>
          <td class="num">{{ t.total ?? '未知' }}</td>
          <td class="num">{{ t.inserted }}</td><template v-if="t.action"><td class="num">{{ t.cleared ?? '—' }}</td><td class="num">{{ t.batches }}</td></template>
          <template v-else><td class="num">{{ t.replaced }}</td><td class="num">{{ t.skipped }}</td></template>
          <td class="cell-wrap">{{ t.created ? '已建表 · ' : '' }}
            <template v-if="t.action">{{ t.action === 'clear_import' ? '清空重导' : '建表导入' }}</template>
            <template v-else>{{ t.replace ? '同 ID 整条替换' : '仅新增' }}</template> {{ t.message }}</td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
