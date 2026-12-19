<script setup lang="ts">
// 拓扑下方的详情条（旧的 collabTopoDetailHtml、collabEdgeDetailHtml、collabNodeDetailHtml）：点了哪条连线或哪个节点就写它的情况和能做的操作。
// 连线从 s.topoCache 里找（组状态页重画时先算好）。
import { computed } from 'vue';
import { collabFmtBytes } from '../../domain/collabLive.js';
import { relayWordAt } from '../../domain/collabHistory';
import { collabConnWord, collabDeadCount, collabDeadItems, collabLagText, collabUsername } from '../../domain/collabPlan.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabDoctor from './CollabDoctor.vue';
import { collabBrokerFace } from './statusModel';

type Loose = CollabData;
interface Act { act: string; label: string; kind: string; member?: string; loc?: string; off?: boolean }
const props = defineProps<{ open: Loose; entries: Loose[] }>();
const collab = useCollabStore();

// 旧的 collabEdgeDetailHtml(edge, entries)
function edgeDetail(edge: Loose, entries: Loose[]): { title: string; text: string; acts: Act[] | null } {
  const s = collab.s;
  let sender: Loose = null;
  for (let i = 0; i < entries.length; i++) {
    if (entries[i].member.location === edge.from) sender = entries[i];
  }
  const title = edge.from + ' → ' + edge.to;
  const dbs = edge.dbs && edge.dbs.length ? ('库 ' + edge.dbs.join(' ')) : '';
  const addr = edge.kind === 'mqtt' ? edge.label : sender && sender.member.advertise_base ? ('下载地址 ' + sender.member.advertise_base) : '';
  const lagBit = edge.lagCount && !(edge.reason && edge.reason.indexOf('滞后') >= 0) ? ('滞后 ' + edge.lagCount + ' 个库') : '';
  let liveBit = '';
  if (edge.kind === 'download' && s.liveState && Array.isArray(s.liveState.items)) {
    const subBits: string[] = [];
    for (let i = 0; i < s.liveState.items.length; i++) {
      const it = s.liveState.items[i];
      if (it.from !== edge.from) continue;
      for (let r = 0; r < it.receivers.length; r++) {
        const rec = it.receivers[r];
        if (rec.to !== edge.to) continue;
        if (!rec.inFlight && !it.active && rec.outcome !== 'dead' && rec.outcome !== 'retrying') continue;
        const sizeStr = collabFmtBytes(it.cba_bytes);
        const diffStr = it.diff ? ('变更 +' + it.diff.inserted + '/-' + it.diff.deleted + '/~' + it.diff.modified) : '';
        const stStr = rec.stage === 'publish' || rec.stage === 'broadcast' ? '等待接收确认'
          : rec.inFlight ? (rec.stage === 'download' ? '下载中' : '落盘中') + (rec.percent != null ? ' ' + rec.percent + '%' : '')
          : rec.outcome === 'dead' ? '死信' : rec.outcome === 'retrying' ? '待重试' : rec.outcome === 'skipped' ? '已跳过' : '已落盘';
        subBits.push([it.code, stStr, sizeStr, diffStr].filter(Boolean).join(' '));
      }
    }
    if (subBits.length) liveBit = '实况：' + subBits.join('；');
  }
  const text = [edge.kind === 'mqtt' ? 'MQTT 连线' : 'CBA 下载', dbs, liveBit, edge.reason || '', lagBit, addr].filter(Boolean).join(' · ');
  const acts: Act[] = [];
  if (edge.kind === 'download') {
    acts.push({ act: 'push-loc', label: '让 ' + edge.from + ' 推送', kind: 'btn-sm', loc: edge.from });
    acts.push({ act: 'retry-selected', label: '重试死信', kind: 'primary btn-sm', off: !edge.deadCount });
  } else if (sender?.site) {
    acts.push({ act: 'doctor', label: '重新预检', kind: 'btn-sm', member: sender.key });
  }
  return { title, text, acts };
}

// 旧的 collabNodeDetailHtml(entry)
function nodeDetail(entry: Loose): { title: string; text: string; acts: Act[] | null } {
  const m = entry.member;
  const st = entry.snap && entry.snap.status;
  const relay = relayWordAt(st);
  const pub = collabConnWord(st && st.publisher);
  const sub = collabConnWord(st && st.subscriber);
  const dead = collabDeadItems(entry.snap);
  const deadN = collabDeadCount(entry);
  const dbs = (m.location_dbs || []).join(' ') || '只收不发';
  const last = props.entries.length <= 1;
  const text = [last ? '仅剩一名成员，退出请在组定义中选择「解散组」' : '', dbs, relay.text, '发布 ' + pub.text, '订阅 ' + sub.text, '滞后 ' + collabLagText(entry.snap && entry.snap.peers, entry.expected), deadN ? ('死信 ' + deadN) : '', m.advertise_base ? ('下载地址 ' + m.advertise_base) : ''].filter(Boolean).join(' · ');
  if (!entry.site) return { title: m.location, text: '未找到站点，请检查服务器连接，返回工程列表刷新。', acts: null };
  const acts: Act[] = [
    { act: 'push-loc', label: '让 ' + m.location + ' 推送', kind: 'btn-sm', loc: m.location },
    { act: 'retry-member-dead', label: '重试死信', kind: 'primary btn-sm', member: entry.key, off: !dead.length },
    { act: 'doctor', label: '重新预检', kind: 'btn-sm', member: entry.key },
    { act: 'history', label: '查看同步记录', kind: 'btn-sm', member: entry.key },
    { act: 'remove', label: '移出这个成员…', kind: 'danger btn-sm', member: entry.key, off: last || props.open.bucket.inconsistent }
  ];
  if (!m.location_dbs?.length) acts.shift();
  return { title: m.location || '', text, acts };
}

// 旧的 collabTopoDetailHtml(open, entries)：note 是只有一句话的情况，broker 只有文字没有操作
const d = computed<{ note: string } | { title: string; text: string; acts: Act[] | null } | null>(() => {
  void collab.paint;
  const s = collab.s;
  const sel = s.topoSel;
  if (!sel) return null;
  if (sel.indexOf('edge:') === 0) {
    const key = sel.slice(5);
    const edges = (s.topoCache && s.topoCache.edges) || [];
    let edge: Loose = null;
    for (let i = 0; i < edges.length; i++) if (edges[i].key === key) edge = edges[i];
    if (!edge) return { note: '这条连线已经不在当前布局里。' };
    return edgeDetail(edge, props.entries);
  }
  if (sel.indexOf('node:') === 0) {
    const key = sel.slice(5);
    if (key === 'broker') {
      const face = collabBrokerFace({ collabSnap: s.snap, collabFleet: s.fleet }, props.open, props.entries);
      const user = ((props.open.bucket.latest || {}).broker || {}).username || collabUsername(props.open.bucket.group_id);
      return { title: 'broker', text: [face.a, face.b, '账号 ' + user].filter(Boolean).join(' · '), acts: null };
    }
    let entry: Loose = null;
    for (let i = 0; i < props.entries.length; i++) if (props.entries[i].member.location === (key === 'member:broker' ? 'broker' : key)) entry = props.entries[i];
    if (!entry) return { note: '这个节点已经不在组里。' };
    return nodeDetail(entry);
  }
  return null;
});
const doctorHere = computed(() => {
  void collab.paint;
  const doc = collab.s.doctor;
  return doc && d.value && 'acts' in d.value && d.value.acts?.some(a => a.act === 'doctor' && a.member === doc.key);
});
</script>

<template>
  <template v-if="d">
    <div v-if="'note' in d" class="ct-detail-text">{{ d.note }}</div>
    <template v-else>
      <div class="ct-detail-text"><b>{{ d.title }}</b> {{ d.text }}</div>
      <div v-if="d.acts" class="ct-detail-acts"><button v-for="a in d.acts" :key="a.act" type="button" :class="a.kind" :data-collab-act="a.act" :data-loc="a.loc" :data-member="a.member" :aria-disabled="a.off || collab.s.busy || (!!collab.groupIssue(open.project) && !['doctor', 'history'].includes(a.act)) || undefined">{{ a.label }}</button></div>
      <CollabDoctor v-if="doctorHere" />
    </template>
  </template>
</template>
