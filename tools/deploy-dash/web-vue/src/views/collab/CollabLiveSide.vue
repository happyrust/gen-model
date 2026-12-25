<script setup lang="ts">
// 拓扑视图下右栏的「正在同步」（旧的 collabLiveSideHtml）：每个批次一张卡片，每个接收方一行五段步骤和进度；
// 「只看进行中」打开时只列正在同步的，否则列最近 12 个。
import { computed } from 'vue';
import { collabFmtBytes } from '../../domain/collabLive.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const props = defineProps<{ live: Loose }>();
const collab = useCollabStore();

const stepCls = (state: string): string => (state === 'done' ? 'ct-step ct-step-done' : (state === 'active' ? 'ct-step ct-step-active' : (state === 'bad' ? 'ct-step ct-step-bad' : 'ct-step')));

const v = computed(() => {
  void collab.paint;
  const live = props.live;
  const onlyActive = collab.s.liveOnlyActive;
  const allItems: Loose[] = live.items || [];
  const shown = onlyActive ? allItems.filter((it) => it.ongoing) : allItems.slice(0, 12);
  const cards = shown.map((it) => {
    const sesRange = it.sesno_from != null && it.sesno_to != null
      ? ('会话 ' + it.sesno_from + ' → ' + it.sesno_to)
      : (it.sesno != null ? ('会话 ' + it.sesno) : '');
    const sizeText = collabFmtBytes(it.cba_bytes);
    const diffText = it.diff ? ('+' + it.diff.inserted + ' / -' + it.diff.deleted + ' / ~' + it.diff.modified) : '';
    const recs = (it.receivers || []).map((rec: Loose) => {
      let note = '';
      let taskId = '';
      if (rec.stage === 'publish' || rec.stage === 'broadcast') {
        note = '等待接收确认';
      } else if (rec.inFlight) {
        note = rec.stage === 'verify' || rec.stage === 'swap' ? '落盘中' : (rec.percent != null ? ('下载 ' + rec.percent + '%') : '下载中');
      } else if (rec.outcome === 'settlement_pending') {
        note = '待结算 · 正在核对副本';
      } else if (rec.outcome === 'quarantined') {
        note = '已隔离 · 核对协同组与源站会话';
      } else if (rec.increment?.basis === 'time_candidate') {
        note = '待核实 · 仅时间相关';
      } else if (rec.outcome === 'dead') {
        note = '死信：' + (rec.error || '失败');
      } else if (rec.outcome === 'retrying') {
        note = '待重试';
      } else if (rec.increment && rec.increment.state && rec.increment.state !== 'unknown') {
        // 旧实现在「增量 状态」后面拼一个空格再跟按钮
        taskId = rec.increment.task_id ? String(rec.increment.task_id) : '';
        note = '增量 ' + rec.incrementText + (rec.increment.basis === 'session_range' ? ' · 会话覆盖' : '') + (taskId ? ' ' : '');
      } else {
        note = rec.outcome === 'skipped' ? '已跳过' : '已落盘';
      }
      return {
        route: it.from + ' → ' + rec.to,
        note,
        loc: rec.to, taskId,
        water: rec.water ? ('文件 ' + (rec.water.file ?? '—') + ' · 入库 ' + (rec.water.applied ?? '—') + ' · 模型 ' + (rec.water.model ?? '—')) : '',
        verdict: !rec.water ? '' : rec.water.caught_up ? '已追平' : rec.water.drift === true ? '快照待更新' : rec.water.drift == null ? '快照待核实' : '尚未追平',
        steps: (rec.steps || []).map((st: Loose) => ({ cls: stepCls(st.state), label: String(st.label) })),
        percent: rec.inFlight && rec.percent != null ? Math.max(0, Math.min(100, rec.percent)) : null
      };
    });
    return {
      label: it.dbnum != null ? ('库 ' + it.dbnum) : String(it.code),
      pill: it.state === 'published' ? { tone: 'off', text: '已发布' } : it.state === 'running'
        ? { tone: 'warn', text: '同步中' }
        : (it.state === 'failed' ? { tone: 'bad', text: '失败' } : (it.state === 'retrying' ? { tone: 'bad', text: '待重试' } : { tone: 'ok', text: '已落盘' })),
      meta: ['发布方 ' + it.from, sesRange, sizeText, diffText].filter(Boolean).join(' · '),
      recs
    };
  });
  return { onlyActive, cards, unknown: live.summary?.unavailable };
});
</script>

<template>
  <div class="ct-card-head"><h3 class="ct-card-title">正在同步</h3><button type="button" class="btn-sm" :class="{ active: v.onlyActive }" data-collab-act="live-filter" :aria-pressed="v.onlyActive ? 'true' : 'false'">只看进行中</button></div>
  <p v-if="!v.cards.length" class="empty-cell">{{ v.unknown ? '实况数据不完整' : v.onlyActive ? '当前没有正在同步的批次' : '最近没有同步记录' }}</p>
  <div v-else class="ct-sync-list">
    <div v-for="(c, i) in v.cards" :key="i" class="ct-sync-item"><div class="ct-sync-head"><b>{{ c.label }}</b><CollabPill :tone="c.pill.tone" :text="c.pill.text" /></div><div class="card-note">{{ c.meta }}</div><div v-for="(rec, j) in c.recs" :key="j" class="ct-sync-rec"><div v-if="rec.water" class="ct-receipt-water"><span>{{ rec.water }}</span><b>{{ rec.verdict }}</b></div><div class="ct-sync-rec-top"><span class="cell-mono">{{ rec.route }}</span><span class="ct-sync-note">{{ rec.note }}<button v-if="rec.taskId" type="button" class="btn-link" data-collab-act="go-task" :data-task-id="rec.taskId" :data-loc="rec.loc">增量任务 →</button></span></div><div class="ct-steps"><span v-for="(st, k) in rec.steps" :key="k" :class="st.cls">{{ st.label }}</span></div><div v-if="rec.percent != null" class="ct-prog"><div class="ct-prog-fill" :style="{ width: rec.percent + '%' }"></div></div></div></div>
  </div>
</template>
