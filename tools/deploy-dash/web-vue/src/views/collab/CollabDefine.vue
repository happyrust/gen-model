<script setup lang="ts">
// 右栏「组定义」（旧的 collabDefineHtml）：rev 和各台是否一致、broker、密钥（只说有没有）、最近修改，以及三个操作。
import { computed } from 'vue';
import { collabHost, collabServerNameOf, collabUsername } from '../../domain/collabPlan.js';
import { fmtDateTime } from '../../domain/core.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabBtn from './CollabBtn.vue';
import CollabPill from './CollabPill.vue';

const props = defineProps<{ open: CollabData; disabled: boolean }>();
const collab = useCollabStore();

const v = computed(() => {
  void collab.paint;
  const open = props.open;
  const latest = open.bucket.latest || {};
  const bad = !!(open.project.inconsistent || open.bucket.inconsistent);
  const rev = latest.rev != null ? latest.rev : open.bucket.maxRev;
  const b = latest.broker || {};
  const port = b.port || 1883;
  const host = b.host || collabHost(b.server) || '';
  const who = collabServerNameOf(collab.s.fleet, b.server);
  const user = b.username || collabUsername(latest.group_id);
  return {
    rev: String(rev),
    bad, incomplete: !!collab.groupIssue(open.project) || collab.statusEntries(open).some(e => !e.site?.group || e.site.parseError),
    broker: [who, host && (host + ':' + port), user].filter(Boolean).join(' · '),
    secret: collab.hasSecrets() ? '已设置，只写不回显' : '本页没有上次的密钥。轮换会重新生成，只写不回显',
    when: latest.updated_at ? (fmtDateTime(latest.updated_at) + (latest.updated_by ? (' · ' + latest.updated_by) : '')) : '—'
  };
});
</script>

<template>
  <div class="ct-card-head"><h3 class="ct-card-title">组定义</h3><span class="card-note">rev {{ v.rev }}</span><CollabPill :tone="v.bad || v.incomplete ? 'warn' : 'ok'" :text="v.bad ? '不一致' : v.incomplete ? '未核实' : '一致'" /></div>
  <div class="ct-define-row"><span>broker</span><span>{{ v.broker }}</span></div>
  <div class="ct-define-row"><span>密钥</span><span>{{ v.secret }}</span></div>
  <div class="ct-define-row"><span>最近修改</span><span>{{ v.when }}</span></div>
  <div class="ct-define-acts">
    <CollabBtn act="edit" kind="btn-sm" label="改分库 / 地址…" :off="disabled" />
    <CollabBtn act="rotate" kind="btn-sm" label="轮换密钥…" :off="disabled" />
    <CollabBtn act="dissolve" kind="danger btn-sm" label="解散组…" :off="disabled" />
  </div>
</template>
