<script setup lang="ts">
// 成员行展开以后（旧的 collabExpandHtml）：有死信时列出来并给出「让 X 推送」（最多 3 个来源），再是这一台的预检和三个操作。
import { computed } from 'vue';
import { collabDeadCount, collabDeadItems } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabDoctor from './CollabDoctor.vue';

type Loose = CollabData;
const props = defineProps<{ entry: Loose }>();
const collab = useCollabStore();

const x = computed(() => {
  void collab.paint;
  const entry = props.entry;
  const dead = collabDeadItems(entry.snap);
  const deadN = collabDeadCount(entry);
  let deadText = '';
  const froms: string[] = [];
  if (deadN) {
    const errs: string[] = [];
    for (let i = 0; i < dead.length; i++) {
      const it = dead[i];
      const src = it.location || it.from || '';
      if (src && froms.indexOf(src) < 0) froms.push(src);
      const db = it.dbnum != null ? ('库 ' + it.dbnum) : (it.file_name || '一条');
      errs.push(db + '：' + (it.last_error || '死信') + (it.declared_sesno != null ? ('，会话 ' + it.declared_sesno) : ''));
    }
    const more = deadN > dead.length ? (' 还有 ' + (deadN - dead.length) + ' 条没出现在最近 15 条里。') : '';
    deadText = '收件箱有 ' + deadN + ' 条死信。' + errs.join('；') + more;
  }
  return {
    key: entry.key as string,
    isolated: Number(entry.snap?.status?.inbox?.quarantined ?? 0),
    settling: Number(entry.snap?.status?.inbox?.settlement_pending ?? 0),
    deadN,
    deadText,
    froms: froms.slice(0, 3),
    doctorHere: !!(collab.s.doctor && collab.s.doctor.key === entry.key),
    last: collab.openBucket().bucket.latest.members.length <= 1,
    dis: collab.openBucket().bucket.inconsistent || collab.s.busy || !!collab.groupIssue(collab.openBucket().project),
    retryOff: !dead.some((item: Loose) => item.id),
    busy: collab.s.busy
  };
});
</script>

<template>
  <div v-if="x.isolated || x.settling" class="ct-receipt" role="status">
    <p v-if="x.isolated"><b>已隔离 {{ x.isolated }} 条</b>　请核对协同组、来源和会话。隔离记录不会自动覆盖副本。</p>
    <p v-if="x.settling"><b>待结算 {{ x.settling }} 条</b>　系统将核对文件与台账。可在同步记录中查看原因并重新核对。</p>
  </div>
  <div v-if="x.deadN" class="ct-dead"><div class="ct-dead-text">{{ x.deadText }}</div><button v-for="f in x.froms" :key="f" type="button" class="btn-sm" data-collab-act="push-loc" :aria-disabled="x.dis || undefined" :data-loc="f">让 {{ f }} 推送</button></div>
  <CollabDoctor v-if="x.doctorHere" />
  <p v-else class="card-note">点「重新预检」看这一台的检查项。</p>
  <div class="ct-detail-acts"><button type="button" class="primary btn-sm" data-collab-act="retry-member-dead" :data-member="x.key" :aria-disabled="x.retryOff || x.dis || undefined">重试死信</button><button type="button" class="btn-sm" data-collab-act="doctor" :data-member="x.key" :aria-disabled="x.busy || undefined">重新预检</button><button type="button" class="btn-sm" data-collab-act="history" :data-member="x.key">查看同步记录</button><button type="button" class="danger btn-sm" data-collab-act="remove" :aria-disabled="x.dis || x.last || undefined" :disabled="x.last" :data-member="x.key">移出这个成员…</button></div>
  <p v-if="x.last" class="card-note">仅剩一名成员。如需退出，请在组定义中选择「解散组」并输入组标识。</p>
</template>
