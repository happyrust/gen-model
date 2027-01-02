<script setup lang="ts">
// 增量任务页的「正在跑」卡片里面的内容（旧的 qRunHtml / qBarHtml）：库号与标签、进度条（解析保存、目录依赖、生成模型，
// 没有的那条不画）、步骤条、开始与已用时间、节点带出的系统库进度。格子缺席就不画那一块，不猜、不估剩余时间。
// 外面那层 #q-run 由 QueueView 写。
import { computed } from 'vue';
import { fmtClock, parseTs } from '../../domain/core.js';
import { isDataPhase, qBars, qClock, qIntentWord, qNum, qRange, qStageWord, qSteps, qTypeWord } from '../../domain/queue.js';

// 代理答复里的一项：字段按接口约定取，这一层不逐个定类型
type Data = any;

const props = defineProps<{
  /** 在跑的那一行；没有在跑的给 null */
  run: Data | null;
  paused: boolean;
  /** 服务器的「现在」（毫秒） */
  now: number;
}>();

interface Bar {
  label: string;
  cls: string;
  x: Data;
}

const v = computed(() => {
  const r = props.run;
  if (!r) return null;
  const p = r.progress || null, range: string = qRange(r);
  const chips: Array<{ cls: string; text: string }> = [];
  if (r.db_type) chips.push({ cls: '', text: qTypeWord(r.db_type) });
  if (r.intent) chips.push({ cls: 'accent', text: qIntentWord(r.intent) + (range !== '—' ? ' ' + range : '') });
  if (r.origin_refno) chips.push({ cls: 'accent', text: `节点 ${r.origin_refno} 带出` });
  if (props.paused && r.pause_release) chips.push({ cls: 'warn', text: '暂停中放行' });
  const b = qBars(p);
  const bars: Bar[] = [{ label: '解析保存', cls: '', x: b.data }, { label: '目录依赖', cls: '', x: b.dep }, { label: '生成模型', cls: 'ok', x: b.units }].filter((it) => it.x);
  const steps: Array<{ state: string; label: string }> | null = p ? qSteps(r.intent, p.stage, p) : null;
  const t0: number = parseTs((p && p.started_at) || r.since);
  const left: string[] = [];
  if (p && p.stage) left.push('步骤：' + qStageWord(p.stage));
  else if (r.phase && !isDataPhase(r.phase)) left.push(r.phase);
  if (!isNaN(t0)) left.push(`开始 ${fmtClock(t0)}`, `已用 ${qClock(props.now - t0)}`);
  if ((b.data && b.data.pct === null && b.data.fill > 0) || (b.units && b.units.pct === null)) left.push('总数出来前只显示已完成的数和已用时间，不估剩余');
  const pq = r.prerequisites;
  const right = pq && pq.total > 0 ? `节点带出：系统库 ${pq.done} / ${pq.total} 已完成${pq.failed > 0 ? `，失败 ${pq.failed}` : ''} → 库 ${r.dbnum} 在跑` : '';
  return { dbnum: r.dbnum, taskId: r.task_id || '', chips, bars, steps, left: left.join(' · '), right };
});
</script>

<template>
  <template v-if="!v">
    <div class="q-run-head"><span class="q-dot"></span><span class="q-run-title">现在没有在跑的库</span></div>
    <div class="q-note">排到的库会出现在这里</div>
  </template>
  <template v-else>
    <div class="q-run-head" :data-queue-task="v.taskId" tabindex="-1"><span class="q-dot accent"></span><span class="q-run-title">正在跑　库 {{ v.dbnum }}</span><span v-for="(c, i) in v.chips" :key="i" class="chip" :class="c.cls">{{ c.text }}</span><span v-if="v.taskId" class="q-run-id">{{ v.taskId }}</span></div>
    <div v-for="b in v.bars" :key="b.label" class="q-bar-row"><span class="q-bar-label">{{ b.label }}</span><span class="q-bar"><span class="q-bar-fill" :class="[b.cls, { vague: b.x.vague }]" :style="{ width: b.x.fill + '%' }"></span></span><span class="q-bar-text">{{ b.x.text }}<span v-if="b.x.failed" class="chip bad">失败 {{ qNum(b.x.failed) }}</span></span><span class="q-bar-pct">{{ b.x.pct === null ? '—' : b.x.pct + '%' }}</span><span v-if="b.x.note" class="q-bar-note">{{ b.x.note }}</span></div>
    <div v-if="v.steps" class="q-steps"><span v-for="(s, i) in v.steps" :key="i" class="q-step" :class="s.state"><span class="q-step-dot"></span>{{ s.label }}</span></div>
    <div class="q-run-foot"><span>{{ v.left }}</span><span>{{ v.right }}</span></div>
  </template>
</template>
