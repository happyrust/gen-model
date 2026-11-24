<script setup lang="ts">
// 进行中的任务横幅（旧的 renderJobBanner）：面板有任务在跑或排着时出现，写任务名、做到哪了、已用多久；任务报了步数就加一根进度条。
// 各页都看得到。没有任务时藏起来。
import { computed } from 'vue';
import { fmtSpan, parseTs, srvNow } from '../../domain/core.js';
import { cjkSpace, jobLabel, jobWho } from '../../domain/status.js';
import { useStatusStore } from '../../stores/statusStore';

const status = useStatusStore();

const view = computed(() => {
  // 上下文跟着每秒的时刻重算，所以「用时」每秒都在走
  const job = status.ctx ? status.ctx.job : null;
  if (!job) return null;
  const p = job.progress, hasBar = !!(p && p.total > 0);
  let detail: string = job.state === 'queued' ? '排队中' : cjkSpace(job.message || '');
  if (hasBar) detail = `${p.done}/${p.total}${p.step ? ' · ' + p.step : ''}`;
  const t0: number = parseTs(job.started_at);
  const who: string = jobWho(job);
  return {
    title: jobLabel(job) as string,
    detail,
    hasBar,
    width: hasBar ? Math.round(Math.min(1, p.done / p.total) * 100) + '%' : '',
    elapsed: isNaN(t0) ? '' : '用时 ' + fmtSpan(srvNow(status.clockOffset) - t0),
    tip: who ? `发起：${who}` : ''
  };
});
</script>

<template>
  <div id="job-banner" class="banner" :class="{ hidden: !view }" role="status" :data-tip="(view && view.tip) || undefined">
    <span class="spin" aria-hidden="true"></span>
    <strong id="job-title">{{ view ? view.title : '' }}</strong>
    <span id="job-detail" class="banner-detail">{{ view ? view.detail : '' }}</span>
    <span id="job-bar" class="banner-bar" :class="{ hidden: !(view && view.hasBar) }"><span id="job-bar-fill" :style="view && view.hasBar ? { width: view.width } : undefined"></span></span>
    <span id="job-elapsed" class="banner-time">{{ view ? view.elapsed : '' }}</span>
  </div>
</template>
