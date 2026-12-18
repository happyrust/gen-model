<script setup lang="ts">
// 右栏「最近同步」（旧的 collabRecentHtml、collabRecentRow）：各成员收件箱最近 15 条合在一起按时间倒排，死信能单条重试。
import { computed } from 'vue';
import { collabClock, collabInboxWord, collabRecentItems } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabPill from './CollabPill.vue';

type Loose = CollabData;
const props = defineProps<{ entries: Loose[] }>();
const collab = useCollabStore();

const r = computed(() => {
  void collab.paint;
  const entries = props.entries;
  const items: Loose[] = collabRecentItems(entries);
  let empty = '';
  if (!collab.s.snap) empty = '正在读取…';
  else if (!items.length) {
    let missing = entries.length > 0;
    for (let i = 0; i < entries.length; i++) if (entries[i].snap && entries[i].snap.inbox) missing = false;
    empty = missing ? '没读到收件箱' : '最近没有同步记录';
  }
  const rows = items.map((row: Loose) => {
    const it = row.item;
    const db = it.dbnum != null ? ('库 ' + it.dbnum) : (it.file_name || '');
    const ses = it.declared_sesno != null ? ('会话 ' + it.declared_sesno) : '';
    return {
      dead: it.state === 'dead',
      clock: collabClock(it.updated_at || it.created_at || it.msg_timestamp) as string,
      route: [db, ses].filter(Boolean).join(' '),
      fromTo: (it.location || it.from || '—') + ' → ' + (row.entry.member.location || '—'),
      word: collabInboxWord(it),
      retry: !!(['dead', 'settlement_pending'].includes(it.state) && it.id),
      memberKey: row.entry.key as string,
      toName: (row.entry.member.location || '') as string,
      id: String(it.id || '')
    };
  });
  return { empty, rows, retryDisabled: collab.s.busy || !!collab.groupIssue(collab.openBucket().project) };
});
</script>

<template>
  <div class="ct-card-head"><h3 class="ct-card-title">最近同步</h3></div>
  <p v-if="r.empty" class="empty-cell">{{ r.empty }}</p>
  <div v-else class="ct-recent-list"><div v-for="(row, i) in r.rows" :key="i" class="ct-recent-row" :class="{ 'ct-recent-row-dead': row.dead }"><div class="ct-recent-meta">{{ row.clock }}</div><div class="ct-recent-route">{{ row.route }}<div class="card-note">{{ row.fromTo }}</div></div><div class="ct-recent-meta ct-recent-actions"><CollabPill :tone="row.word.cls" :text="row.word.text" /><button v-if="row.retry" type="button" class="btn-sm" data-collab-act="retry-inbox" :aria-disabled="r.retryDisabled || undefined" :data-member="row.memberKey" :data-inbox-id="row.id" :aria-label="'重试 ' + row.route + ' 至 ' + row.toName">重试</button><button type="button" class="btn-sm" data-collab-act="history" :data-member="row.memberKey" :aria-label="'查看 ' + row.toName + ' 的同步记录'">记录</button></div></div></div>
  <p v-if="r.rows.length" class="card-note ct-foot-note">按时间显示全组最近 15 条收件记录</p>
</template>
