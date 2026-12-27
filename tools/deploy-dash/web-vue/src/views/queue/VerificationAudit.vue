<script setup lang="ts">
import { computed } from 'vue';
import { bytes, duration, rate, type Audit } from '../../stores/verificationStore';

const props = defineProps<{ audit: Audit }>();
const emit = defineEmits<{ verify: [task: string] }>();
const rates = computed(() => {
  const a = props.audit;
  return [
    ['登记率', rate(a.registered, a.expected)],
    ['首验通过率', rate(a.passed, a.expected)],
    ['根覆盖率', rate(a.verified_roots, a.expected_roots)]
  ];
});
</script>

<template>
  <section class="panel-card" aria-label="校核覆盖与积压">
    <div class="card-head">
      <div class="card-head-left">
        <h3 class="card-title">校核覆盖与积压</h3>
        <span class="card-note">最近 {{ audit.window_limit }} 批 · 不随下方筛选变化</span>
      </div>
      <div v-if="audit.backlog_alert || audit.space_alert" class="rvm-alerts" role="alert">
        <span v-if="audit.backlog_alert" class="chip warn">积压告警 · 待处理 {{ audit.pending }}</span>
        <span v-if="audit.space_alert" class="chip bad">空间告警 · 可用 {{ bytes(audit.free_bytes) }}</span>
      </div>
    </div>
    <dl class="rvm-rates">
      <div v-for="[label, value] in rates" :key="label"><dt>{{ label }}</dt><dd>{{ value }}</dd></div>
    </dl>
    <div class="rvm-verify-meta">
      <span>应登记 {{ audit.expected }}</span><span :class="{ 'chip bad': audit.missing }">漏登 {{ audit.missing }}</span>
      <span :class="{ 'chip bad': audit.duplicates }">重复 {{ audit.duplicates }}</span><span>未知 {{ audit.unknown }}</span>
      <span>部分覆盖 {{ audit.partial }}</span><span>暂缓 {{ audit.deferred }}</span><span>跳过 {{ audit.skipped }}</span>
      <span>待处理 {{ audit.pending }}</span><span>有差异 {{ audit.different }}</span>
      <span>证据不足 {{ audit.incomplete }}</span><span>执行失败 {{ audit.failed }}</span>
    </div>
    <div class="rvm-verify-tools q-note">
      <span>最长等待 {{ duration(audit.oldest_pending_ms) }}</span>
      <span>证据占用 {{ bytes(audit.evidence_bytes) }}</span><span>磁盘可用 {{ bytes(audit.free_bytes) }}</span>
    </div>
    <details v-if="audit.issues?.length" class="qn-more">
      <summary>异常明细（{{ audit.issues.length }}）</summary>
      <div class="table-scroll">
        <table class="data-table rvm-issues">
          <thead><tr><th>库号</th><th>任务号</th><th>原因</th></tr></thead>
          <tbody><tr v-for="(issue, index) in audit.issues" :key="index">
            <td>{{ issue.dbnum }}</td>
            <td><button v-if="issue.task_id" type="button" class="link-btn" @click="emit('verify', issue.task_id)">{{ issue.task_id }}</button><span v-else>未记录</span></td>
            <td>{{ issue.reason }}</td>
          </tr></tbody>
        </table>
      </div>
    </details>
  </section>
</template>
