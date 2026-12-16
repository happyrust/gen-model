<script setup lang="ts">
import type { MigrationReport } from '../../stores/dbMigrationStore';

defineProps<{ report: MigrationReport }>();
const states: Record<string, string> = { pending: '待处理', running: '迁移中', succeeded: '成功', failed: '失败', cancelled: '已取消' };
</script>

<template>
  <div class="table-scroll db-table-scroll">
    <table class="data-table" aria-label="逐表迁移结果">
      <thead><tr><th>表名</th><th>状态</th><th class="num">源库行数</th><th class="num">新增</th><th class="num">替换</th><th class="num">跳过</th><th>说明</th></tr></thead>
      <tbody>
        <tr v-for="t in report.tables" :key="t.name">
          <td class="cell-mono">{{ t.name }}</td>
          <td :class="{ 'db-note-bad': t.state === 'failed' }">{{ states[t.state] || t.state }}</td>
          <td class="num">{{ t.total ?? '未知' }}</td>
          <td class="num">{{ t.inserted }}</td><td class="num">{{ t.replaced }}</td><td class="num">{{ t.skipped }}</td>
          <td class="cell-wrap">{{ t.created ? '已建表 · ' : '' }}{{ t.replace ? '同 ID 整条替换' : '仅新增' }} {{ t.message }}</td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
