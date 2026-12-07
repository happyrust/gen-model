<script setup lang="ts">
// 组状态（旧的 collabStatusShellHtml、collabPaintStatus）：顶栏、组定义不一致的横幅、四张指标卡、成员（列表或拓扑）、
// 右栏最近同步 / 正在同步、组定义。外壳随这一页建一次，各块跟着 paint 重画；列表视图只画列表，
// 拓扑视图只画拓扑、详情条和实况条，藏起来的那一块不更新，和旧实现一样。
import { computed, ref } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { collabAllQuiet, collabHost, collabInboxTotals, collabLagTotals, collabLinkUp, collabUsername } from '../../domain/collabPlan.js';
import { topoEdgeState, topoEdges, topoLayout } from '../../domain/collabTopo.js';
import { fmtClock } from '../../domain/core.js';
import { useCollabStore, type CollabData } from '../../stores/collabStore';
import CollabDefine from './CollabDefine.vue';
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
const canvas = ref<InstanceType<typeof CollabTopoCanvas> | null>(null);

const v = computed(() => {
  void collab.paint;
  const topo = s.viewMode === 'topo';
  const open = collab.openBucket();
  if (!open) return { open: null, topo, entries: [] as Loose[] };
  const entries: Loose[] = collab.statusEntries(open);
  const latest = open.bucket.latest || {};
  const n = entries.length;
  let up = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) up += 1;

  // 顶栏（旧的 collabStatusTopHtml）
  let connCls = 'off';
  let connText = '读取中';
  if (s.snap && n && up === n) { connCls = 'ok'; connText = '全部连通'; }
  else if (s.snap && up > 0) { connCls = 'warn'; connText = '部分连通'; }
  else if (s.snap) { connCls = 'bad'; connText = '未连通'; }
  const top = {
    gid: latest.group_id || open.bucket.group_id || '',
    code: latest.project_code || '',
    n,
    conn: { tone: connCls, text: connText },
    stamp: s.snap && s.snap.at ? ('更新于 ' + fmtClock(s.snap.at) + ' · 每 10 秒') : '还没刷新',
    dis: s.busy,
    quiet: collabAllQuiet(entries)
  };

  // 组定义不一致的横幅
  const banner = (open.project.inconsistent || open.bucket.inconsistent) ? String(open.bucket.maxRev) : '';

  // 指标（旧的 collabKpisHtml）
  const lag = collabLagTotals(entries);
  const box = collabInboxTotals(entries);
  const b = latest.broker || {};
  const st = s.snap && s.snap.broker;
  const port = b.port || (st && st.port) || 1883;
  const host = b.host || collabHost(b.server) || '';
  const user = b.username || collabUsername(latest.group_id);
  const max = lag.maxLag == null ? '—' : String(lag.maxLag);
  const connTone = s.snap && n && up === n ? 'ok' : (s.snap && up === 0 ? 'bad' : (up ? 'warn' : ''));
  const kpis = [
    { tone: connTone, label: '连通', value: up + ' / ' + n, unit: '个成员', foot: up === n && n ? '发布与订阅都已连上' : '发布与订阅' },
    { tone: lag.behind > 0 ? 'warn' : '', label: '对端滞后', value: String(lag.behind), unit: '个库', foot: '最大滞后 ' + max + ' 个会话' },
    { tone: box.dead > 0 ? 'bad' : '', label: '收件箱', value: box.dead > 0 ? String(box.dead) : String(box.pending), unit: box.dead > 0 ? '条死信' : '待处理', foot: '待处理 ' + box.pending + ' · 死信 ' + box.dead + ' · 已完成 ' + box.done },
    { tone: st ? (st.running ? 'ok' : 'bad') : '', label: 'broker', value: st ? (st.running ? '在跑' : '没在跑') : '—', unit: '', foot: [host && (host + ':' + port), user, st && st.version].filter(Boolean).join(' · ') || '—' }
  ];

  // 拓扑（旧的 collabPaintTopo 前半段）：只在拓扑视图下算，布局和连线记进 s.topoCache（详情条和「重试死信」要用）
  let topoModel: Loose = null;
  if (topo) {
    const group = open.bucket.latest || { members: [] };
    const hostEl = canvas.value ? (canvas.value.$el as HTMLElement) : null;
    const width = hostEl && hostEl.clientWidth >= 320 ? hostEl.clientWidth : 836;
    const layout = topoLayout(group, { width: width });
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
          reducedMotion: collab.reducedMotion() || hidden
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
      <p v-if="!v.open" class="empty-cell">这一组已经不在了。</p>
      <div v-else-if="v.top" class="ct-top">
        <div class="ct-top-left"><button type="button" class="btn-sm" data-collab-act="back-list">返回</button><span class="ct-gid">{{ v.top.gid }}</span><span class="tag-pill">工程 {{ v.top.code }}</span><span class="tag-pill">{{ v.top.n }} 个成员</span><CollabPill :tone="v.top.conn.tone" :text="v.top.conn.text" /><span class="card-note">{{ v.top.stamp }}</span></div>
        <div class="ct-top-actions">
          <button type="button" class="btn-sm" data-collab-act="push" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="upload" />推送</button>
          <button type="button" class="btn-sm" data-collab-act="pull" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="down" />拉齐</button>
          <button v-if="v.top.quiet" type="button" class="btn-sm" data-collab-act="start" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="play" />启动全组</button>
          <button v-else type="button" class="btn-sm" data-collab-act="stop" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="square" />停止全组</button>
          <button type="button" class="btn-sm" data-collab-act="add" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="plus" />加成员…</button>
          <button type="button" class="btn-sm" data-collab-act="edit" :aria-disabled="v.top.dis ? 'true' : undefined">改分库 / 地址…</button>
          <button type="button" class="btn-sm" data-collab-act="rotate" :aria-disabled="v.top.dis ? 'true' : undefined"><AppIcon name="key" />轮换密钥…</button>
          <button type="button" class="danger btn-sm" data-collab-act="dissolve" :aria-disabled="v.top.dis ? 'true' : undefined">解散组…</button>
        </div>
      </div>
    </div>
    <div data-collab-status-banner><div v-if="v.open && v.banner" class="collab-banner collab-banner-warn">这几台的组定义不一致（最新是 rev {{ v.banner }}）。<button type="button" class="btn-sm" data-collab-act="cover">以最新的覆盖</button></div></div>
    <CollabOpResult v-if="v.open" />
    <div data-collab-status-kpis><div v-if="v.open && v.kpis" class="ct-kpis"><CollabKpi v-for="k in v.kpis" :key="k.label" :tone="k.tone" :label="k.label" :value="k.value" :unit="k.unit" :foot="k.foot" /></div></div>
    <div class="ct-main">
      <section class="ct-card ct-members">
        <div data-collab-member-head><div v-if="v.open" class="ct-card-head"><h3 class="ct-card-title">成员</h3><div class="seg-tabs" role="group" aria-label="成员视图"><button type="button" class="seg-btn" :class="{ active: !v.topo }" data-collab-act="view-list" :aria-pressed="v.topo ? 'false' : 'true'">列表</button><button type="button" class="seg-btn" :class="{ active: v.topo }" data-collab-act="view-topo" :aria-pressed="v.topo ? 'true' : 'false'">拓扑</button></div></div></div>
        <div data-collab-list :class="{ hidden: v.topo }"><CollabStatusList v-if="v.open && !v.topo" :entries="v.entries" /></div>
        <div data-collab-topo class="ct-topo" :class="{ hidden: !v.topo }">
          <CollabTopoCanvas ref="canvas" :model="v.open && v.topo ? v.topoModel : null" />
          <div data-collab-topo-detail class="ct-detail"><CollabTopoDetail v-if="v.open && v.topo" :open="v.open" :entries="v.entries" /></div>
          <div class="ct-legend"><span class="ct-swatch">MQTT 连线</span><span class="ct-swatch ct-swatch-bc">广播</span><span class="ct-swatch ct-swatch-dl">CBA 下载</span><span class="ct-swatch ct-swatch-done">刚落盘</span><span class="ct-swatch ct-swatch-bad">死信 / 失败</span></div>
          <div data-collab-topo-live><CollabLiveBar v-if="v.open && v.live" :live="v.live" /></div>
        </div>
        <CollabHistory v-if="v.open" />
      </section>
      <div class="ct-side">
        <section class="ct-card" data-collab-recent><template v-if="v.open"><CollabLiveSide v-if="v.live" :entries="v.entries" :live="v.live" /><CollabRecent v-else :entries="v.entries" /></template></section>
        <section class="ct-card" data-collab-define><CollabDefine v-if="v.open" :open="v.open" /></section>
      </div>
    </div>
  </div>
</template>
