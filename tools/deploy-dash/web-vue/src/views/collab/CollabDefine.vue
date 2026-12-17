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
  const entries = collab.statusEntries(open);
  const saved = entries.filter(({ member: m, site }) => {
    const c = site?.config;
    const list = (v: number[]) => [...(v || [])].sort((x, y) => x - y).join(',');
    return c && c.group_id === latest.group_id && c.project_code === latest.project_code && c.location === m.location &&
      list(c.location_dbs) === list(m.location_dbs) && c.broker?.host === m.broker_host && c.broker?.port === b.port &&
      c.broker?.username === b.username && c.advertise_base === m.advertise_base;
  });
  const applied = saved.filter(({ site, snap }) => {
    const st = snap.status;
    return st?.active && !st.pending_activation && st.running_generation && st.running_generation === st.config_generation &&
      st.config_generation === site.config.generation;
  });
  const legacy = saved.filter(({ site, snap }) => snap.status?.active && !snap.status?.pending_activation &&
    !site.config.generation && !snap.status?.running_generation && !snap.status?.config_generation);
  return {
    saved: saved.length + ' / ' + entries.length + ' 符合组定义',
    applied: applied.length + ' / ' + entries.length + ' 代次一致' + (legacy.length ? '，' + legacy.length + ' 站无代次记录' : ''),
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
  <div class="ct-define-row"><span>已保存配置</span><span>{{ v.saved }}</span></div>
  <div class="ct-define-row"><span>运行配置</span><span>{{ v.applied }}</span></div>
  <div class="ct-define-row"><span>中继</span><span>{{ v.broker }}</span></div>
  <div class="ct-define-row" data-collab-secret-note><span>密钥</span><span>{{ v.secret }}</span></div>
  <div class="ct-define-row"><span>最近修改</span><span>{{ v.when }}</span></div>
  <div class="ct-define-acts">
    <CollabBtn act="edit" kind="btn-sm" label="改分库 / 地址…" :off="disabled" />
    <CollabBtn act="rotate" kind="btn-sm" label="轮换密钥…" :off="disabled" />
    <CollabBtn act="dissolve" kind="danger btn-sm" label="解散组…" :off="disabled" />
  </div>
</template>
