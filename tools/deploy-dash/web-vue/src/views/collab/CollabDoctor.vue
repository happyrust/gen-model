<script setup lang="ts">
// 一台成员的预检结果（旧的 collabDoctorHtml）：全过时一条绿色摘要，有问题时只列失败和提醒的那几项。
import { computed } from 'vue';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();

const d = computed(() => {
  void collab.paint;
  const doc = collab.s.doctor;
  if (!doc) return null;
  const checks: Loose[] = doc.checks || [];
  const bad = checks.filter((c) => c.status !== 'ok');
  let okText = '全部 ' + checks.length + ' 项预检通过';
  if (doc.latency_ms != null && doc.latency_ms !== '') okText += '，耗时 ' + doc.latency_ms + ' ms';
  return {
    loading: !!doc.loading,
    error: doc.error ? String(doc.error) : '',
    none: !checks.length,
    okText,
    bad: bad.map((c) => ({ tone: c.status === 'fail' ? 'bad' : 'warn', status: c.status === 'fail' ? '失败' : c.status === 'warn' ? '提醒' : '未知', text: (c.message || c.id || c.name || '未报告结果') + (c.fix ? ' ' + c.fix : '') }))
  };
});
</script>

<template>
  <template v-if="d">
    <span v-if="d.loading" class="card-note">正在预检…</span>
    <span v-else-if="d.error" class="field-msg err">{{ d.error }}</span>
    <span v-else-if="d.none" class="card-note">没有预检项</span>
    <div v-else-if="!d.bad.length" class="collab-banner"><CollabPill tone="ok" :text="d.okText" /></div>
    <ul v-else class="collab-check"><li v-for="(c, i) in d.bad" :key="i"><CollabPill :tone="c.tone" :text="c.status" /> {{ c.text }}</li></ul>
  </template>
</template>
