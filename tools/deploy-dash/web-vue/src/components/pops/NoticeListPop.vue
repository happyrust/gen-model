<script setup lang="ts">
// 旧的 openNoticeList()：点「通知 N」标签弹出的最近通知，新的在前，最多列 20 条。清单是打开那一刻的。
import { fmtShortTime } from '../../domain/status.js';
import AppIcon from '../icons/AppIcon.vue';

interface Notice {
  n?: number;
  kind?: string;
  at?: string;
  title?: string;
  message?: string;
}
const props = defineProps<{ notices: Notice[] }>();

const rows = props.notices.slice().reverse().slice(0, 20).map((n) => ({
  sev: n.kind === 'error' ? 'bad' : n.kind === 'warning' ? 'warn' : '',
  icon: n.kind === 'error' ? 'x' : n.kind === 'warning' ? 'alert' : n.kind === 'success' ? 'check' : 'info',
  head: `${fmtShortTime(n.at)}　${n.title || ''}`,
  message: n.message || ''
}));
</script>

<template>
  <div class="pop-title">最近通知（{{ notices.length }}）</div>
  <div v-for="(r, i) in rows" :key="i" class="pop-row" :class="r.sev"><AppIcon :name="r.icon" cls="sm" /><span class="pop-row-text">{{ r.head }}<span v-if="r.message" class="pop-row-sub">{{ r.message }}</span></span></div>
  <div v-if="!rows.length" class="pop-row"><span class="pop-row-text">暂无通知</span></div>
</template>
