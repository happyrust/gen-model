<script setup lang="ts">
// 增量任务页右栏「最近完成」里面的内容（旧的 qRecentHtml / qRecentSummaryHtml）：新的在前，每批一行；
// 有真实耗时时顶上多一条耗时对比（平均、最慢的一批、按完成顺序排的小柱子）。外面那层 #q-recent 由 QueueView 写。
import { computed } from 'vue';
import { qIntentWord, qRange, qTookLabel } from '../../domain/queue.js';
import { fmtShortTime } from '../../domain/status.js';
import AppIcon from '../../components/icons/AppIcon.vue';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const emit = defineEmits<{ verify: [task: string] }>();
const props = defineProps<{
  /** 最近做完的几批（jobs_summary.recent） */
  list: Data[] | null | undefined;
  /** 代理报了近 24 小时的件数。没报且列表空时，说没读到而不是说没有 */
  counted: boolean;
}>();

const hasMs = (d: Data): boolean => typeof d.ms === 'number' && isFinite(d.ms) && d.ms >= 0;
const whatOf = (d: Data): string => {
  const range: string = qRange(d);
  return [qIntentWord(d.intent), range === '—' ? '' : range].filter(Boolean).join(' ');
};

const v = computed(() => {
  const list = props.list || [];
  if (!list.length) return null;

  // 耗时对比：有耗时数字的才算
  let summary: { stat: string; ticks: Array<{ cls: string; h: number; tip: string }> } | null = null;
  const timed = list.filter(hasMs);
  if (timed.length) {
    const maxMs = Math.max(...timed.map((d) => d.ms), 1);
    const avgMs = Math.round(timed.reduce((s: number, d) => s + d.ms, 0) / timed.length);
    const slowest = timed.reduce((a, b) => (b.ms > a.ms ? b : a), timed[0]);
    summary = {
      stat: `平均 ${qTookLabel(avgMs)}` + (timed.length > 1 ? ` · 最慢 库 ${slowest.dbnum}（${qTookLabel(slowest.ms)}）` : ''),
      ticks: list.slice(0, 12).map((d) => ({
        cls: d.ok ? 'ok' : 'bad',
        h: hasMs(d) ? Math.max(18, Math.min(100, Math.round(d.ms * 100 / maxMs))) : 25,
        tip: [`库 ${d.dbnum}`, whatOf(d), d.ok ? (qTookLabel(d.ms) || '完成') : '失败'].filter(Boolean).join(' · ')
      }))
    };
  }

  // 每批一行；行尾的细条按耗时占最慢那批的比例画
  const timedPos = list.filter((d) => typeof d.ms === 'number' && isFinite(d.ms) && d.ms > 0);
  const maxPos = timedPos.length ? Math.max(...timedPos.map((d) => d.ms), 1) : 0;
  const rows = list.map((d) => ({
    task: d.task_id,
    ok: !!d.ok,
    dbnum: d.dbnum,
    what: whatOf(d),
    meta: [d.ok ? qTookLabel(d.ms) : '失败', fmtShortTime(d.at)].filter(Boolean).join('　'),
    note: d.note || '',
    bar: maxPos > 0 && typeof d.ms === 'number' && d.ms > 0 ? Math.max(4, Math.min(100, Math.round(d.ms * 100 / maxPos))) : 0
  }));
  return { summary, rows };
});
</script>

<template>
  <div v-if="!v" class="q-empty">{{ counted ? '近 24 小时没有做完的任务' : '还没读到后端的任务列表' }}</div>
  <template v-else>
    <div v-if="v.summary" class="q-recent-summary"><span class="q-recent-stat">{{ v.summary.stat }}</span><span class="q-recent-bars" aria-label="最近批次耗时对比"><span v-for="(t, i) in v.summary.ticks" :key="i" class="q-recent-tick" :class="t.cls" :style="{ height: t.h + '%' }" tabindex="0" :data-tip="t.tip"></span></span></div>
    <div v-for="(r, i) in v.rows" :key="i" class="q-recent-row" :data-queue-task="r.task" :data-tip="r.task" tabindex="-1" :class="r.ok ? 'ok' : 'bad'"><AppIcon :name="r.ok ? 'check' : 'x'" cls="sm" /><span class="q-recent-main"><b>{{ r.dbnum }}</b>{{ r.what ? '　' + r.what : '' }}</span><span class="q-recent-meta">{{ r.meta }} <button v-if="r.task" type="button" class="link-btn" :aria-label="'查看任务 ' + r.task + ' 的 RVM 校核'" @click="emit('verify', r.task)">RVM 校核</button></span><span v-if="r.note" class="q-recent-note">{{ r.note }}</span><span v-if="r.bar > 0" class="q-recent-bar"><span class="q-recent-bar-fill" :style="{ width: r.bar + '%' }"></span></span></div>
  </template>
</template>
