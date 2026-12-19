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
      relay: entry.site ? relayWordAt(st) : { cls: 'warn', text: '未找到站点' },
      pub: collabConnWord(st && st.publisher).text as string,
      sub: collabConnWord(st && st.subscriber).text as string,
      lag: collabLagText(entry.snap && entry.snap.peers, entry.expected) as string,
      deadN: st?.inbox?.dead != null || deadN ? deadN : null,
      preview: collabPreviewWord(s.doctor, entry),
      open: s.memberOpen === entry.key
    };
  });
});
</script>

<template>
  <p v-if="!entries.length" class="empty-cell">这组还没有成员。</p>
  <template v-else>
    <div class="table-scroll ct-member-table">
      <table class="data-table">
        <thead><tr><th>站点 / location</th><th>自有库</th><th>中继 / 连接</th><th class="num">对端滞后</th><th class="num">死信</th><th>预检</th><th aria-label="成员详情"></th></tr></thead>
        <tbody>
          <template v-for="(r, i) in rows" :key="r.key">
            <tr class="ct-row" :class="{ 'ct-selected': r.open }" :data-member="r.key" data-collab-act="member-open">
              <td><b>{{ r.where }}{{ r.site && r.site !== r.where ? ' · ' + r.site : '' }}</b><div class="ct-member-loc">{{ r.loc }}</div></td>
              <td data-label="自有库" class="cell-mono">{{ r.dbs || '只收不发' }}</td>
              <td data-label="中继"><CollabPill :tone="r.relay.cls" :text="r.relay.text" /><div class="card-note">发 {{ r.pub }} · 订 {{ r.sub }}</div></td>
              <td data-label="对端滞后" class="num">{{ r.lag }}</td>
              <td data-label="死信" class="num"><CollabPill v-if="r.deadN" tone="bad" :text="String(r.deadN)" /><template v-else>{{ r.deadN ?? '—' }}</template></td>
              <td data-label="预检"><CollabPill :tone="r.preview.cls" :text="r.preview.text" /></td>
              <td>
                <button type="button" class="icon-btn sm" data-collab-act="member-open" :data-member="r.key"
                  :aria-label="(r.open ? '收起' : '展开') + (r.loc || r.site) + ' 的详情'" :aria-expanded="r.open" :aria-controls="r.open ? 'ct-member-' + i : undefined">
                  <span class="ct-chev" :class="{ 'ct-chev-on': r.open }"><AppIcon name="down" /></span>
                </button>
              </td>
            </tr>
            <tr v-if="r.open" :id="'ct-member-' + i" class="ct-expand" :data-member="r.key">
              <td colspan="7"><CollabExpand v-if="r.entry.site" :entry="r.entry" /><p v-else class="card-note">请先重新连接该站点，返回工程列表刷新。</p></td>
            </tr>
          </template>
        </tbody>
      </table>
    </div>
    <p class="card-note ct-foot-note">对端滞后显示滞后库数 / 最大会话差。展开成员可预检或查看同步记录。</p>
  </template>
</template>
