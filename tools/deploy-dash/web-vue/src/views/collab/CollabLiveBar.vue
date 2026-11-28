<script setup lang="ts">
// 拓扑底部的实况条和近 10 分钟时间轴（旧的 collabLiveBarHtml）；老代理没报 collab.activity.v1 时下面加一句降级说明。
import { computed } from 'vue';
import { useCollabStore, type CollabData } from '../../stores/collabStore';

type Loose = CollabData;
const props = defineProps<{ live: Loose }>();
const collab = useCollabStore();

const v = computed(() => {
  void collab.paint;
  const live = props.live;
  const sum = live.summary || { ongoing: 0, queued: 0, landedLastMin: 0, degraded: false, note: '' };
  const dots = (live.timeline || []).map((slot: Loose) => (slot.state === 'bad' ? 'ct-tl-bad' : (slot.state === 'running' ? 'ct-tl-run' : (slot.state === 'ok' ? 'ct-tl-ok' : ''))));
  return { paused: collab.s.livePaused, sum, dots, degraded: sum.degraded && sum.note ? String(sum.note) : '' };
});
</script>

<template>
  <div class="ct-live-bar">
    <div class="ct-live-top">
      <div class="ct-live-metrics"><span class="ct-live-badge">{{ v.paused ? '已暂停' : '实况 · 每 2 秒' }}</span><span>进行中 <b>{{ v.sum.ongoing }}</b></span><span>排队 <b>{{ v.sum.queued }}</b></span><span>近 1 分钟落盘 <b>{{ v.sum.landedLastMin }}</b></span></div>
      <div class="ct-live-Right"><span class="card-note">近 10 分钟</span><div class="ct-tl"><span v-for="(d, i) in v.dots" :key="i" class="ct-tl-dot" :class="d"></span></div><button type="button" class="btn-sm" :class="{ active: v.paused }" data-collab-act="live-pause" :aria-pressed="v.paused ? 'true' : 'false'">{{ v.paused ? '继续实况' : '暂停实况' }}</button></div>
    </div>
    <div v-if="v.degraded" class="ct-live-degraded">{{ v.degraded }}</div>
  </div>
</template>
