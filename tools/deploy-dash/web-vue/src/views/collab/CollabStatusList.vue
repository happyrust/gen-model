<script setup lang="ts">
// 组状态的成员列表（旧的 collabStatusListHtml）：每个成员一行，点一下展开看死信、预检和操作。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { relayWordAt } from '../../domain/collabHistory';
import { collabConnWord, collabDeadCount, collabLagText, collabServerNameOf } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabExpand from './CollabExpand.vue';
import CollabPill from './CollabPill.vue';
import { collabPreviewWord } from './statusModel';

type Loose = CollabData;
const props = defineProps<{ entries: Loose[] }>();
const collab = useCollabStore();

const rows = computed(() => {
  void collab.paint;
  const s = collab.s;
  return props.entries.map((entry: Loose) => {
    const m = entry.member;
    const st = entry.snap && entry.snap.status;
    const deadN = collabDeadCount(entry);
    return {
      key: entry.key as string,
      entry,
      where: (entry.site && entry.site.serverName) || collabServerNameOf(s.fleet, m.server) || '',
      site: m.site || '',
      loc: m.location || '',
      dbs: (m.location_dbs || []).join(' '),
      relay: relayWordAt(st),
      pub: collabConnWord(st && st.publisher).text as string,
      sub: collabConnWord(st && st.subscriber).text as string,
      lag: collabLagText(entry.snap && entry.snap.peers) as string,
      deadN,
      preview: collabPreviewWord(s.doctor, entry),
      open: s.memberOpen === entry.key
    };
  });
});
</script>

<template>
  <p v-if="!entries.length" class="empty-cell">这组还没有成员。</p>
  <template v-else>
    <div class="table-scroll">
      <table class="data-table">
        <thead><tr><th>站点 / location</th><th>自有库</th><th>中继 / 连接</th><th>对端滞后</th><th>死信</th><th>预检</th><th></th></tr></thead>
        <tbody>
          <template v-for="r in rows" :key="r.key">
            <tr class="ct-row" :data-member="r.key" data-collab-act="member-open"><td>{{ r.where }}{{ r.site ? ' · ' + r.site : '' }}<div class="ct-member-loc">{{ r.loc }}</div></td><td class="cell-mono">{{ r.dbs || '只收不发' }}</td><td><CollabPill :tone="r.relay.cls" :text="r.relay.text" /><div class="card-note">发 {{ r.pub }} · 订 {{ r.sub }}</div></td><td class="num">{{ r.lag }}</td><td class="num"><CollabPill v-if="r.deadN" tone="bad" :text="String(r.deadN)" /><template v-else>0</template></td><td><CollabPill :tone="r.preview.cls" :text="r.preview.text" /></td><td><button type="button" class="icon-btn sm" data-collab-act="member-open" :data-member="r.key" :aria-label="r.open ? '收起' : '展开'"><span class="ct-chev" :class="{ 'ct-chev-on': r.open }"><AppIcon name="down" /></span></button></td></tr>
            <tr v-if="r.open" class="ct-expand" :data-member="r.key"><td colspan="7"><CollabExpand :entry="r.entry" /></td></tr>
          </template>
        </tbody>
      </table>
    </div>
    <p class="card-note ct-foot-note">滞后是我的自有库水位减去对方已收到的水位。只收不发的成员没有出站下载。</p>
  </template>
</template>
