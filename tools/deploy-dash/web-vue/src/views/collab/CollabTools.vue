<script setup lang="ts">
// 协同页右上角的按钮（旧的 collabToolsHtml）：列表是「组网教程」「刷新」，向导是「返回 / 上一步」加「下一步」或「下发并激活」，
// 下发进度是「返回工程列表」，组状态没有。「刷新」灰不灰按重画那一刻记下的忙标记（legacy-changes L11）。
import { computed } from 'vue';
import { validateCollabPlan } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';

type Loose = CollabData;
interface Btn { act: string; label: string; kind: string; off?: boolean; tip?: string }
const collab = useCollabStore();

const btns = computed<Btn[]>(() => {
  void collab.paint;
  const s = collab.s;
  if (s.stage === 'list') {
    const guideOpen = s.guideOpen == null ? (!s.projects.some((p: Loose) => p && p.group && p.group.buckets && p.group.buckets.length)) : !!s.guideOpen;
    return [
      { act: 'toggle-guide', label: guideOpen ? '收起组网教程' : '组网教程…', kind: 'btn-sm', off: false, tip: '5 步快速学会异地协同组网' },
      { act: 'refresh', label: '刷新', kind: 'btn-sm', off: collab.painted.fleetBusy, tip: '' }
    ];
  }
  if (s.stage === 'progress') return [{ act: 'back-list', label: '返回工程列表', kind: 'btn-sm', off: s.busy, tip: s.busy ? '下发还没结束' : '' }];
  if (s.stage === 'status') return [];
  const isFirst = s.stage === 'members';
  const out: Btn[] = [{ act: 'back', label: isFirst ? '返回' : '上一步', kind: 'btn-sm', off: s.busy, tip: '' }];
  if (s.stage === 'precheck') {
    const ready = !!(s.precheckRows && s.precheckRows.ok && !s.busy);
    out.push({ act: 'deploy', label: '下发并激活', kind: 'primary', off: !ready, tip: ready ? '' : '预检通过后才能下发' });
  } else if (s.stage === 'assign' || s.stage === 'check') {
    const ok = validateCollabPlan(collab.planFromDraft()).ok;
    out.push({ act: 'next', label: '下一步：预检', kind: 'primary', off: !ok, tip: ok ? '' : '先解决前置校验里的错误' });
  } else {
    out.push({ act: 'next', label: '下一步：分库与地址', kind: 'primary', off: false, tip: '' });
  }
  return out;
});
</script>

<template>
  <CollabBtn v-for="b in btns" :key="b.act" :act="b.act" :label="b.label" :kind="b.kind" :off="b.off" :tip="b.tip" />
</template>
