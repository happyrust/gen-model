<script setup lang="ts">
import type { Report } from '../../stores/dbLegacyExportStore';

defineProps<{ report: Report }>();
const commits = { not_started: '未提交', unknown: '提交结果未知', rolled_back: '已回滚', committed: '已提交' };
</script>

<template>
  <section class="job-msg" aria-label="镜像回执">
    <b>{{ report.trial ? '隔离库试导' : '全量镜像' }} · {{ commits[report.commit] }}</b>
    <p>{{ report.message }}</p>
    <p v-if="report.cleanup_pending && report.state !== 'running'">
      请到“数据管理 → 旧库镜像”填写原目标，按任务号 {{ report.job_id }} 重新授权核实，勿重做镜像。
    </p>
    <details>
      <summary>{{ report.tables.length }} 张表 · 核对 {{ report.tables.reduce((n, r) => n + r.verified, 0).toLocaleString('zh-CN') }} 行</summary>
      <div v-for="row in report.tables" :key="row.name">
        {{ row.name }} · 清理 {{ row.cleared }} · 导入 {{ row.inserted }} · 补值 {{ row.generated }} · 核对 {{ row.verified }}
      </div>
    </details>
  </section>
</template>
