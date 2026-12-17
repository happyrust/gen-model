<script setup lang="ts">
// 组状态和拓扑共用同一份成员快照。每次实况更新只替换活动数据。
import { computed, ref } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { collabAllQuiet, collabHost, collabInboxTotals, collabLagTotals, collabLinkUp } from '../../domain/collabPlan.js';
import { topoEdgeState, topoEdges, topoLayout } from '../../domain/collabTopo.js';
import { fmtClock } from '../../domain/core.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabDefine from './CollabDefine.vue';
import CollabBtn from './CollabBtn.vue';
import CollabHistory from './CollabHistory.vue';
import CollabOpResult from './CollabOpResult.vue';
import CollabKpi from './CollabKpi.vue';
import CollabLiveBar from './CollabLiveBar.vue';
import CollabLiveSide from './CollabLiveSide.vue';
import CollabPill from './CollabPill.vue';
import CollabRecent from './CollabRecent.vue';
import CollabStatusList from './CollabStatusList.vue';
import CollabTopoCanvas from './CollabTopoCanvas.vue';
import CollabTopoDetail from './CollabTopoDetail.vue';
import { collabBrokerFace, collabTopoFaces } from './statusModel';

type Loose = CollabData;
const collab = useCollabStore();
const s = collab.s;
const canvasWidth = ref(836);

const v = computed(() => {
  void collab.paint;
  const topo = s.viewMode === 'topo';
  const open = collab.openBucket();
  if (!open) return { open: null, topo, entries: [] as Loose[] };
  const entries: Loose[] = collab.statusEntries(open);
  const latest = open.bucket.latest || {};
  const n = entries.length;
  const up = entries.filter(e => collabLinkUp(e.snap)).length;
  const known = entries.filter(e => e.snap.status?.configured != null).length;
  const peers = entries.filter(e => Array.isArray(e.snap.peers?.items));
  const boxes = entries.filter(e => e.snap.status?.inbox?.dead != null);
  const issue = collab.groupIssue(open.project);
  const waiting = !s.snap;
  const conn = waiting ? { tone: 'off', text: '读取中' }
    : known < n || !n ? { tone: 'warn', text: known ? '部分状态未知' : '状态未知' }
    : up === n ? { tone: 'ok', text: '全部连通' }
    : up ? { tone: 'warn', text: '部分连通' } : { tone: 'bad', text: '未连通' };
  const top = {
    gid: latest.group_id || open.bucket.group_id,
    code: latest.project_code,
    n, conn, issue,
    stamp: s.snap?.at ? '更新于 ' + fmtClock(s.snap.at) + ' · 每 10 秒' : '正在读取成员状态…',
    dis: s.busy || !!issue,
    refreshing: s.statusInFlight || s.busy,
    uncertain: !n || known !== n,
    quiet: collabAllQuiet(entries)
  };
  const banner = open.bucket.inconsistent && !issue ? String(open.bucket.maxRev) : '';
  const coverage = (count: number) => waiting ? '读取中…' : count ? '已读取 ' + count + ' / ' + n + ' 个成员' : '未读到成员数据';
  const lag = collabLagTotals(entries);
  const box = collabInboxTotals(boxes);
  const b = latest.broker || {};
  const st = s.snap?.broker;
  const host = b.host || collabHost(b.server);
  const port = b.port || st?.port || 1883;
  const external = !!st && !st.running && up > 0;
  const kpis = [
    { tone: conn.tone, label: '连通', value: known ? up + ' / ' + n : '—', unit: known ? '个成员' : '',
      foot: known && known === n ? '发布和订阅均已连接的成员' : coverage(known) },
    { tone: lag.behind || lag.issue ? 'warn' : '', label: '对端滞后', value: lag.behind ?? '—', unit: lag.behind != null ? '个库' : '',
      foot: !waiting && lag.issue ? [lag.issue, peers.length < n ? coverage(peers.length) : ''].filter(Boolean).join(' · ') : n && peers.length === n ? (lag.maxLag == null ? '最大滞后未知' : '最大滞后 ' + lag.maxLag + ' 个会话') : coverage(peers.length) },
    { tone: box.dead ? 'bad' : box.pending ? 'warn' : '', label: '收件箱', value: boxes.length ? box.dead || box.pending : '—',
      unit: !boxes.length ? '' : box.dead ? '条死信' : '待处理',
      foot: n && boxes.length === n ? (box.dead ? '待处理 ' + box.pending : '死信 0') + ' · 已完成 ' + box.done : coverage(boxes.length) },
    { tone: external || st?.running == null ? '' : st.running ? 'ok' : 'bad', label: 'broker',
      value: external ? '独立连接' : st?.running == null ? '—' : st.running ? '在跑' : '已停止', unit: '',
      foot: external ? '托管进程未运行，成员仍有连接' : waiting ? '读取中…' : st?.running == null ? '状态未知' : (st.version || (host ? host + ':' + port : '')) }
  ];
  // 拓扑（旧的 collabPaintTopo 前半段）：只在拓扑视图下算，布局和连线记进 s.topoCache（详情条和「重试死信」要用）
  let topoModel: Loose = null;
  if (topo) {
    const group = open.bucket.latest || { members: [] };
    const layout = topoLayout(group, { width: canvasWidth.value });
    if (layout.overflow) {
      s.topoCache = { layout: layout, edges: [] };
      topoModel = { overflow: true, reason: layout.reason };
    } else {
      const edges: Loose[] = topoEdgeState(topoEdges(group, layout), (s.snap && s.snap.rows) || []);
      const edgeLive = (s.liveState && s.liveState.edgeLive) || {};
      for (let i = 0; i < edges.length; i++) {
        const elv = edgeLive[edges[i].key];
        if (!elv) continue;
        edges[i].liveState = elv.liveState || '';
        edges[i].flying = !!elv.flying;
        edges[i].flowing = !!elv.flowing;
        edges[i].liveChip = elv.chip || '';
        edges[i].concurrentCount = elv.concurrentCount || 1;
      }
      s.topoCache = { layout: layout, edges: edges };
      const hidden = typeof document !== 'undefined' && !!document.hidden;
      topoModel = {
        overflow: false,
        mount: {
          layout: layout,
          edges: edges,
          selected: s.topoSel,
          faces: collabTopoFaces({ collabLiveState: s.liveState, collabFleet: s.fleet }, entries),
          broker: collabBrokerFace({ collabSnap: s.snap, collabFleet: s.fleet }, open, entries),
          reducedMotion: collab.reducedMotion() || hidden || s.livePaused
        }
      };
    }
  }
  return { open, topo, entries, top, banner, kpis, topoModel, live: topo ? s.liveState : null };
});
</script>

<template>
  <div class="ct-page">
    <div data-collab-status-top>
      <div class="ct-top">
        <div class="ct-top-left">
          <CollabBtn act="back-list" kind="btn-sm" label="返回" :off="s.busy" />
          <template v-if="v.top">
            <h2 class="ct-gid">{{ v.top.gid }}</h2>
            <span class="tag-pill">工程 {{ v.top.code }}</span>
            <span class="tag-pill">{{ v.top.n }} 个成员</span>
            <CollabPill :tone="v.top.conn.tone" :text="v.top.conn.text" />
            <span class="card-note">{{ v.top.stamp }}</span>
          </template>
          <span v-else>未找到该协同组，请返回工程列表刷新。</span>
        </div>
        <div v-if="v.top" class="ct-top-actions">
          <CollabBtn act="refresh-status" kind="btn-sm" :label="s.statusInFlight ? '刷新中…' : '刷新'" :off="v.top.refreshing" />
          <CollabBtn act="push" kind="btn-sm" label="推送" :off="v.top.dis" tip="让全组成员推送自有库" />
          <CollabBtn act="pull" kind="btn-sm" label="拉齐" :off="v.top.dis" tip="让全组成员拉取对端更新" />
          <CollabBtn :act="v.top.quiet ? 'start' : 'stop'" kind="btn-sm" :label="v.top.uncertain ? '全组启停' : v.top.quiet ? '启动全组' : '停止全组'" :off="v.top.dis || v.top.uncertain" :tip="v.top.uncertain ? '读到所有成员的状态后可启停' : ''" />
          <button type="button" class="btn-sm" data-collab-act="add" :aria-disabled="v.top.dis || undefined"><AppIcon name="plus" />加成员…</button>
        </div>
      </div>
    </div>
    <div v-if="v.top?.issue || v.banner" data-collab-status-banner class="collab-banner collab-banner-warn" role="status">
      <template v-if="v.top?.issue">{{ v.top.issue }}</template>
      <template v-else>组定义不一致，最新版本为 rev {{ v.banner }}。<CollabBtn act="cover" kind="btn-sm" label="覆盖旧版本…" :off="s.busy" /></template>
    </div>
    <CollabOpResult v-if="v.open" />
    <div data-collab-status-kpis><div v-if="v.open && v.kpis" class="ct-kpis"><CollabKpi v-for="k in v.kpis" :key="k.label" v-bind="k" /></div></div>
    <div v-if="v.top" class="ct-main">
      <section class="ct-card ct-members">
        <div data-collab-member-head><div class="ct-card-head"><h3 class="ct-card-title">成员</h3><div class="seg-tabs" role="group" aria-label="成员视图"><button type="button" class="seg-btn" :class="{ active: !v.topo }" data-collab-act="view-list" :aria-pressed="v.topo ? 'false' : 'true'">列表</button><button type="button" class="seg-btn" :class="{ active: v.topo }" data-collab-act="view-topo" :aria-pressed="v.topo ? 'true' : 'false'">拓扑</button></div></div></div>
        <div data-collab-list :class="{ hidden: v.topo }"><CollabStatusList v-if="!v.topo" :entries="v.entries" /></div>
        <div data-collab-topo class="ct-topo" :class="{ hidden: !v.topo }">
          <CollabTopoCanvas :model="v.topoModel" @resize="canvasWidth = $event" />
          <div data-collab-topo-detail class="ct-detail"><CollabTopoDetail v-if="v.topo" :open="v.open" :entries="v.entries" /></div>
          <div class="ct-legend"><span class="ct-swatch">MQTT 连线</span><span class="ct-swatch ct-swatch-bc">广播</span><span class="ct-swatch ct-swatch-dl">CBA 下载</span><span class="ct-swatch ct-swatch-done">刚落盘</span><span class="ct-swatch ct-swatch-bad">死信 / 失败</span></div>
          <div data-collab-topo-live><CollabLiveBar v-if="v.live" :live="v.live" /></div>
        </div>
      </section>
      <div class="ct-side">
        <section class="ct-card" data-collab-recent><CollabLiveSide v-if="v.live" :live="v.live" /><CollabRecent v-else :entries="v.entries" /></section>
        <section class="ct-card" data-collab-define><CollabDefine :open="v.open" :disabled="v.top.dis" /></section>
      </div>
    </div>
    <CollabHistory v-if="v.open" />
  </div>
</template>
