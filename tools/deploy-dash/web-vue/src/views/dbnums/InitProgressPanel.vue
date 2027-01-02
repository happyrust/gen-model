<script setup lang="ts">
// 「设计库」页顶部内嵌的一键初始化进度与错误账本面板（与「增量任务」页联动）。
import { computed, onUnmounted, ref, watch } from 'vue';
import { fmtSpan, parseTs, srvNow } from '../../domain/core.js';
import { canOpenFailureHex } from '../../domain/status.js';
import {
  initOutcomeMeta,
  needsSiteLogin,
  initStageLabel,
  initStateLabel,
  initStateTone,
  isInitIssueState,
  useDbnumsStore,
  type InitEntryFilter
} from '../../stores/dbnumsStore';
import { useHexStore } from '../../stores/hexStore';
import { useJobsStore } from '../../stores/jobsStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import QueueRunningCard from '../queue/QueueRunningCard.vue';

const db = useDbnumsStore();
const ui = useUiStore();
const jobs = useJobsStore();
const hex = useHexStore();
const status = useStatusStore();

const rep = computed(() => db.initReport);
const job = computed(() => db.initJob);
const outcome = computed(() => initOutcomeMeta(job.value));
const doneCount = computed(() => {
  const r = rep.value;
  if (!r) return 0;
  return r.succeeded + r.already_initialized + r.partial + r.failed + r.blocked + r.skipped_by_user + r.cancelled;
});
const pct = computed(() => {
  const r = rep.value;
  if (!r || !r.total) return 0;
  return Math.min(100, Math.round((doneCount.value / r.total) * 100));
});
const issueTotal = computed(() => db.initIssueDbnums.length);
const activeTotal = computed(() => {
  const r = rep.value;
  return r ? r.running + r.queued + r.pending : 0;
});
const okTotal = computed(() => {
  const r = rep.value;
  return r ? r.succeeded + r.already_initialized : 0;
});
const queuePaused = computed(() => !!(status.lastStatus && status.lastStatus.backend && status.lastStatus.backend.queue_paused));
const clockTick = ref(0);
let clockTimer: ReturnType<typeof setInterval> | null = null;
function stopClockTimer(): void {
  if (clockTimer !== null) {
    clearInterval(clockTimer);
    clockTimer = null;
  }
}
watch(() => db.initActive, (active) => {
  stopClockTimer();
  if (active) {
    clockTick.value += 1;
    clockTimer = setInterval(() => { clockTick.value += 1; }, 1000);
  }
}, { immediate: true });
onUnmounted(stopClockTimer);

const queueNow = computed(() => {
  void status.lastStatus;
  void db.initJob;
  void clockTick.value;
  return srvNow(status.clockOffset);
});

const FILTERS: { key: InitEntryFilter; label: string }[] = [
  { key: 'all', label: '全部' },
  { key: 'issues', label: '仅异常' },
  { key: 'active', label: '进行中' },
  { key: 'done', label: '已完成' }
];

function filterCount(key: InitEntryFilter): number {
  const r = rep.value;
  if (!r) return 0;
  switch (key) {
    case 'issues': return issueTotal.value;
    case 'active': return activeTotal.value;
    case 'done': return okTotal.value;
    default: return r.total;
  }
}

function fmtRowTime(ms: number | null | undefined, startedAt?: string | null, finishedAt?: string | null): string {
  if (ms != null) return fmtSpan(ms) as string;
  const t0 = parseTs(startedAt);
  const t1 = parseTs(finishedAt);
  if (!isNaN(t0) && !isNaN(t1)) return fmtSpan(Math.max(0, t1 - t0)) as string;
  return '—';
}

function openRowHex(row: { dbnum: number; error?: string | null; failure_id?: string | null }): void {
  hex.openHex({
    dbnum: row.dbnum,
    errorReason: row.error || '',
    failureId: row.failure_id || ''
  });
}
</script>

<template>
  <section
    v-if="db.initPanelVisible && rep && job"
    id="init-prog-panel"
    :class="{
      'is-partial': outcome.tone === 'warn',
      'is-failed': outcome.tone === 'bad'
    }"
    aria-label="一键初始化进度与错误账本"
  >
    <div class="ip-head">
      <div class="ip-title-group">
        <span class="ip-title">一键初始化进度（任务 #{{ job.id }}）</span>
        <span class="chip" :class="outcome.tone">{{ outcome.text }}</span>
        <span v-if="db.initElapsedText" class="card-note">用时 {{ db.initElapsedText }}</span>
        <span v-if="rep.queue_temporarily_resumed" class="card-note">· 队列暂停状态将在全部结束后自动恢复</span>
      </div>
      <div class="ip-actions">
        <button id="init-prog-queue" type="button" class="btn-sm" @click="ui.switchView('queue')">查看底层队列</button>
        <button id="init-prog-logs" type="button" class="btn-sm" @click="jobs.showJob(job.id)">完整日志</button>
        <button id="init-prog-export-json" type="button" class="btn-sm" @click="db.exportInitReport('json')">导出 JSON</button>
        <button id="init-prog-export-txt" type="button" class="btn-sm" @click="db.exportInitReport('text')">导出文本</button>
        <button
          v-if="db.initActive && rep.current_dbnum != null"
          id="init-prog-skip"
          type="button"
          class="btn-sm"
          :disabled="db.initBusyAction"
          @click="db.skipStalledInit(rep.current_dbnum ?? undefined)"
        >
          跳过库 {{ rep.current_dbnum }}
        </button>
        <button
          v-if="db.initActive"
          id="init-prog-cancel"
          type="button"
          class="btn-sm"
          :disabled="db.initBusyAction"
          @click="db.cancelActiveInit()"
        >
          取消剩余任务
        </button>
        <button
          v-if="!db.initActive && issueTotal > 0"
          id="init-prog-retry" v-show="!ui.panelGuide && ui.curView !== 'wizard'"
          type="button"
          class="btn-sm primary"
          @click="db.retryFailedInit()"
        >
          仅重试异常库 ({{ issueTotal }})
        </button>
        <button id="init-prog-toggle" type="button" class="btn-sm ghost" @click="db.initCollapsed = !db.initCollapsed">
          {{ db.initCollapsed ? '展开' : '收起' }}
        </button>
        <button v-if="!db.initActive" id="init-prog-close" type="button" class="btn-sm ghost" @click="db.dismissInitPanel()">关闭</button>
      </div>
    </div>

    <div class="ip-bar-wrap">
      <div class="ip-bar" role="progressbar" :aria-valuenow="pct" aria-valuemin="0" aria-valuemax="100">
        <div
          class="ip-bar-fill"
          :class="outcome.tone === 'ok' ? 'ok' : outcome.tone === 'warn' ? 'warn' : outcome.tone === 'bad' ? 'bad' : ''"
          :style="{ width: pct + '%' }"
        />
      </div>
      <span class="ip-pct">{{ doneCount }} / {{ rep.total }}（{{ pct }}%）</span>
    </div>

    <div class="ip-stats">
      <span class="chip">任务成功 {{ okTotal }} · 同步以模型水位为准</span>
      <span v-if="rep.running > 0" class="chip accent">执行中 {{ rep.running }}</span>
      <span v-if="rep.queued + rep.pending > 0" class="chip">待执行 {{ rep.queued + rep.pending }}</span>
      <span v-if="rep.failed > 0" class="chip bad">失败跳过 {{ rep.failed }}</span>
      <span v-if="rep.blocked > 0" class="chip warn">被挡跳过 {{ rep.blocked }}</span>
      <span v-if="rep.partial > 0" class="chip warn">部分完成 {{ rep.partial }}</span>
      <span v-if="rep.skipped_by_user > 0" class="chip warn">人工跳过 {{ rep.skipped_by_user }}</span>
      <span v-if="rep.cancelled > 0" class="chip">已取消 {{ rep.cancelled }}</span>
    </div>

    <template v-if="!db.initCollapsed">
      <div v-if="rep.global_abort_reason" class="ip-abort">
        全局中止：{{ rep.global_abort_reason }}
      </div>

      <div v-if="db.initActive && rep.stalled_secs != null" class="ip-stall">
        <span>告警：库 {{ rep.current_dbnum ?? '—' }} 已连续 {{ rep.stalled_secs }} 秒无进度推进（未设自动强杀，可继续等待或手动跳过）。</span>
        <button
          type="button"
          class="btn-sm"
          :disabled="db.initBusyAction"
          @click="db.skipStalledInit(rep.current_dbnum ?? undefined)"
        >
          立即跳过此库
        </button>
      </div>

      <div v-if="db.initActive && rep.current_dbnum != null" class="ip-running-box">
        <QueueRunningCard
          v-if="db.initRunningQueueRow"
          :run="db.initRunningQueueRow"
          :paused="queuePaused"
          :now="queueNow"
        />
        <div v-else class="q-run-head">
          <span class="q-dot accent" />
          <span class="q-run-title">正在处理　库 {{ rep.current_dbnum }}</span>
          <span v-if="rep.current_stage" class="chip accent">{{ rep.current_stage }}</span>
        </div>
      </div>

      <div class="ip-toolbar">
        <div class="seg-tabs" role="group" aria-label="筛选初始化设计库">
          <button
            v-for="f in FILTERS"
            :key="f.key"
            type="button"
            class="seg-btn"
            :class="{ active: db.initFilter === f.key }"
            @click="db.initFilter = f.key"
          >
            {{ f.label }} ({{ filterCount(f.key) }})
          </button>
        </div>
        <span v-if="job.message && !needsSiteLogin(job.message)" class="card-note">{{ job.message }}</span>
      </div>

      <div class="ip-table-wrap">
        <table class="data-table">
          <thead>
            <tr>
              <th>库号</th>
              <th>名称</th>
              <th>状态</th>
              <th>阶段</th>
              <th class="num">用时</th>
              <th>错误说明与排查标识</th>
              <th>操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-if="!db.initEntriesFiltered.length">
              <td colspan="7" class="empty-cell">当前筛选条件下没有记录</td>
            </tr>
            <tr v-for="e in db.initEntriesFiltered" :key="e.dbnum">
              <td class="cell-mono">{{ e.dbnum }}</td>
              <td>{{ e.name || '—' }}</td>
              <td><span class="chip" :class="initStateTone(e.state)">{{ initStateLabel(e.state) }}</span></td>
              <td>{{ initStageLabel(e.stage) }}</td>
              <td class="num">{{ fmtRowTime(e.elapsed_ms, e.started_at, e.finished_at) }}</td>
              <td class="ip-err-cell">
                <div v-if="e.error">{{ e.error }}</div>
                <div v-else-if="e.pieces != null" class="cell-muted">{{ e.pieces }} 构件</div>
                <div v-if="e.state === 'already_initialized' || e.state === 'succeeded'">模型同步{{ e.model_verdict === 'in_sync' ? '已确认' : '待核对' }}</div>
                <div v-if="e.task_id || e.failure_id" class="ip-meta">
                  <span v-if="e.task_id">task: {{ e.task_id }}</span>
                  <span v-if="e.failure_id"> · fail: {{ e.failure_id }}</span>
                </div>
              </td>
              <td>
                <button
                  v-if="isInitIssueState(e.state) && canOpenFailureHex(e.dbnum, e.error)"
                  type="button"
                  class="link-btn"
                  @click="openRowHex(e)"
                >
                  查看 Hex
                </button>
                <span v-else class="cell-muted">—</span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
  </section>
</template>
