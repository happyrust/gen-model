<script setup lang="ts">
// 某一成员的同步记录（中继事件）和收件箱：从成员行、拓扑节点、最近同步打开。按事件类 / 库号 / 对端筛，「更早的」往前翻，
// 开着时 collabStore 每次实况心跳追新的。老后端（没有 collab.events.v1 或接口回 404）说清楚、直接看收件箱。
// 点击照旧由 CollabView 委托：按钮带 data-collab-act，筛选下拉带 data-collab-field。
import { computed, ref, watch } from 'vue';
import { HISTORY_GROUPS, INBOX_STATES, historyRows } from '../../domain/collabHistory';
import { collabClock } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const collab = useCollabStore();

const heading = ref<HTMLElement | null>(null);
let opener: HTMLElement | null = null;
// 从右栏或拓扑进入，尤其在窄屏上要能直接看到记录。追新、切筛选不移动焦点。
watch(() => { void collab.paint; return collab.s.history; }, h => {
  if (h) {
    if (document.activeElement instanceof HTMLElement) opener = document.activeElement;
    heading.value?.focus();
  } else if (opener?.isConnected) opener.focus();
}, { flush: 'post' });

const STATE_WORD: Record<string, { cls: string; text: string }> = {
  settlement_pending: { cls: 'warn', text: '待结算' },
  quarantined: { cls: 'bad', text: '已隔离' },
  dead: { cls: 'bad', text: '死信' },
  pending: { cls: 'warn', text: '待处理' },
  running: { cls: 'warn', text: '传输中' },
  done: { cls: 'ok', text: '已完成' }
};

const x = computed(() => {
  void collab.paint;
  const h: Loose = collab.s.history;
  if (!h) return null;
  const inbox = (h.inbox || []).map((it: Loose) => ({
    id: String(it.id || ''),
    clock: (collabClock(it.updated_at || it.created_at || it.msg_timestamp) as string) || '—',
    db: it.dbnum != null ? '库 ' + it.dbnum : (it.file_name || ''),
    ses: it.declared_sesno != null ? '会话 ' + it.declared_sesno : '',
    from: it.location || it.from || '—',
    word: STATE_WORD[it.state] || { cls: 'off', text: String(it.state || '—') },
    err: it.last_error || '',
    why: it.state === 'quarantined' ? (it.last_status === 'source_regressed' ? '来源会话回退，需核对' : '成员身份已变化或无法确认') : '',
    when: it.state === 'pending' && it.attempts > 0 && it.next_retry_at ? new Date(it.next_retry_at).toLocaleString('zh-CN') : '',
    settling: it.state === 'settlement_pending',
    retry: ['dead', 'settlement_pending'].includes(it.state) && !!it.id
  }));
  return {
    name: h.name as string,
    tab: h.tab as string,
    old: !!h.old,
    group: h.group as string,
    dbnum: h.dbnum as string,
    peer: h.peer as string,
    dbs: h.dbs as string[],
    peers: h.peers as string[],
    rows: historyRows(h.events),
    loading: !!h.loading,
    more: !h.done && h.events.length > 0,
    error: h.error as string,
    inboxState: h.inboxState as string,
    inbox,
    retryDisabled: collab.s.busy || !!collab.groupIssue(collab.openBucket().project),
    inboxLoading: !!h.inboxLoading,
    inboxErr: h.inboxErr as string
  };
});
</script>

<template>
  <section v-if="x" class="ct-card ct-history" data-collab-history @keydown.esc.stop="collab.onAct('history-close')">
    <div class="ct-card-head">
      <h3 ref="heading" tabindex="-1" class="ct-card-title">{{ x.name }} 的同步记录</h3>
      <div class="ct-detail-acts">
        <div class="seg-tabs" role="group" aria-label="记录类别">
          <button type="button" class="seg-btn" :class="{ active: x.tab === 'events' }" data-collab-act="history-tab" data-step="events" :aria-pressed="x.tab === 'events' ? 'true' : 'false'" :aria-disabled="x.old ? 'true' : undefined">事件</button>
          <button type="button" class="seg-btn" :class="{ active: x.tab === 'inbox' }" data-collab-act="history-tab" data-step="inbox" :aria-pressed="x.tab === 'inbox' ? 'true' : 'false'">收件箱</button>
        </div>
        <button type="button" class="btn-sm" data-collab-act="history-logs">看后端日志</button>
        <button type="button" class="btn-sm" data-collab-act="history-close">关闭</button>
      </div>
    </div>
    <div v-if="x.old" class="collab-banner collab-banner-warn">该成员的后端版本较旧，没有同步记录；可在概览页查看后端日志</div>

    <template v-if="x.tab === 'events'">
      <div class="ct-history-filters">
        <div class="seg-tabs" role="group" aria-label="事件类">
          <button v-for="g in HISTORY_GROUPS" :key="g.key" type="button" class="seg-btn" :class="{ active: x.group === g.key }" data-collab-act="history-group" :data-step="g.key" :aria-pressed="x.group === g.key ? 'true' : 'false'">{{ g.label }}</button>
        </div>
        <select data-collab-field="history-dbnum" aria-label="库号" :value="x.dbnum"><option value="">全部库</option><option v-for="d in x.dbs" :key="d" :value="d">库 {{ d }}</option></select>
        <select data-collab-field="history-peer" aria-label="对端" :value="x.peer"><option value="">全部对端</option><option v-for="p in x.peers" :key="p" :value="p">{{ p }}</option></select>
        <span v-if="x.loading" class="card-note">读取中…</span>
      </div>
      <p v-if="x.error" role="status" class="empty-cell">{{ x.error }}</p>
      <p v-else-if="!x.rows.length" role="status" class="empty-cell">{{ x.loading ? '正在读取…' : '没有符合的记录' }}</p>
      <div v-else class="table-scroll" tabindex="0" role="region" :aria-label="x.name + '的同步事件'">
        <table class="data-table">
          <thead><tr><th>时间</th><th>事件</th><th>对端</th><th>库</th><th>会话</th><th>第几次</th><th>说明</th></tr></thead>
          <tbody>
            <tr v-for="r in x.rows" :key="r.id"><td class="cell-mono">{{ r.clock }}</td><td><CollabPill :tone="r.word.cls" :text="r.word.text" /></td><td data-label="对端">{{ r.peer }}</td><td>{{ r.db }}</td><td>{{ r.ses }}</td><td>{{ r.attempt }}</td><td>{{ r.message }}<details v-if="r.detail"><summary>详情</summary><pre class="ct-history-detail">{{ r.detail }}</pre></details></td></tr>
          </tbody>
        </table>
      </div>
      <div v-if="x.more && !x.error" class="ct-detail-acts"><button type="button" class="btn-sm" data-collab-act="history-more" :aria-disabled="x.loading ? 'true' : undefined">更早的</button></div>
    </template>

    <template v-else>
      <div class="ct-history-filters">
        <div class="seg-tabs" role="group" aria-label="收件箱状态">
          <button v-for="st in INBOX_STATES" :key="st.key" type="button" class="seg-btn" :class="{ active: x.inboxState === st.key }" data-collab-act="history-state" :data-step="st.key" :aria-pressed="x.inboxState === st.key ? 'true' : 'false'">{{ st.label }}</button>
        </div>
        <span class="card-note">一次最多 200 条</span>
      </div>
      <p v-if="x.inboxErr" role="status" class="empty-cell">{{ x.inboxErr }}</p>
      <p v-else-if="!x.inbox.length" role="status" class="empty-cell">{{ x.inboxLoading ? '正在读取…' : '收件箱里没有这类记录' }}</p>
      <div v-else class="table-scroll" tabindex="0" role="region" :aria-label="x.name + '的收件箱'">
        <table class="data-table">
          <thead><tr><th>时间</th><th>库</th><th>会话</th><th>来自</th><th>状态</th><th>原因</th><th></th></tr></thead>
          <tbody>
            <tr v-for="it in x.inbox" :key="it.id"><td class="cell-mono">{{ it.clock }}</td><td>{{ it.db }}</td><td>{{ it.ses }}</td><td data-label="来自">{{ it.from }}</td><td><CollabPill :tone="it.word.cls" :text="it.word.text" /></td><td>{{ it.why || it.err }}<div class="card-note" v-if="it.when">下次重试 {{ it.when }}</div></td><td><button v-if="it.retry" type="button" class="btn-sm" data-collab-act="history-retry" :data-inbox-id="it.id" :aria-disabled="x.retryDisabled || undefined">{{ it.settling ? '重新核对' : '重试' }}</button></td></tr>
          </tbody>
        </table>
      </div>
    </template>
  </section>
</template>
