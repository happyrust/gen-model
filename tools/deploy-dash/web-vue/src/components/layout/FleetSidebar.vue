<script setup lang="ts">
// 侧栏：服务器行，加上跨服务器按工程归并出来的项目组。当前服务器下面仍然缩进列出它的站点。
// 接替旧的 renderFleetSidebar、siteKidsHtml、siteMarkHtml、applySidebarState，和 bindUi 里 #fleet-rows 上的那组点击。
import { computed, h, type FunctionalComponent } from 'vue';
import { hostOf } from '../../domain/core.js';
import { buildFleetTree, collabKeyOf } from '../../domain/fleetTree.js';
import { siteKey, siteRowInfo, siteTitle } from '../../domain/servers.js';
import { useFleetStore, type SiteCollabState, type SiteHealth } from '../../stores/fleetStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';
import AppIcon from '../icons/AppIcon.vue';

const ui = useUiStore();
const fleet = useFleetStore();
const status = useStatusStore();

// 状态标记：正常是一个绿点，忙是转圈，其余是图标
const MARK_ICON: Record<string, string> = { bad: 'x', warn: 'alert', stopped: 'square' };
const SiteMark: FunctionalComponent<{ health: string }> = (p) =>
  p.health === 'ok' ? h('span', { class: 'dot ok' })
    : p.health === 'busy' ? h('span', { class: 'spin' })
      : h(AppIcon, { name: MARK_ICON[p.health] || 'dashed', cls: 'sm' });
SiteMark.props = ['health'];

// 组网图标：三个节点连着。只在侧栏用，不放进全局图标表，免得和旧分片的生成规则打架
const NetIcon: FunctionalComponent = () =>
  h('svg', { class: 'ico', viewBox: '0 0 24 24', 'aria-hidden': 'true' }, [
    h('circle', { cx: '12', cy: '5', r: '2.5' }),
    h('circle', { cx: '5', cy: '19', r: '2.5' }),
    h('circle', { cx: '19', cy: '19', r: '2.5' }),
    h('path', { d: 'M12 7.5v4M10.2 12.8 6.5 16.8M13.8 12.8l3.7 4' })
  ]);

const toneOf = (hl: string) => (hl === 'ok' || hl === 'bad' || hl === 'warn' ? hl : '');
const wordClsOf = (hl: string) => (hl === 'bad' ? 'w-bad' : hl === 'warn' ? 'w-warn' : '');
const netOf = (c: SiteCollabState | undefined) => c && c.configured
  ? { tone: c.active ? 'ok' : 'warn', tip: '已组网' + (c.group_id ? ' ' + c.group_id : '') + ' · ' + (c.active ? '实时同步中' : '已配置，未启动') }
  : { tone: 'off', tip: '未组网' };

// 跨服务器的工程归并：只有两台及以上服务器上都有同一个工程时才收成项目组
const tree = computed(() => buildFleetTree({
  servers: fleet.serverRows,
  currentBase: fleet.activeBase || '',
  currentSites: fleet.sites,
  curSite: fleet.curSite,
  sitesByBase: fleet.sitesByBase,
  siteCollab: fleet.siteCollab,
  fleetCache: fleet.fleetCache,
  activeSiteInfo: status.activeSiteInfo,
  pageHost: fleet.pageHost
}));
const groupedBases = computed(() => new Set(tree.value.groups.flatMap((g: { sites: { base: string }[] }) => g.sites.map((s: { base: string }) => s.base))));
// 有工程进了项目组、但这台还有别的站点：这些站点单独成行，服务器行让位给项目组
const flatNodes = computed(() => tree.value.ungrouped.filter((n) => groupedBases.value.has(n.base)));

const rows = computed(() =>
  fleet.serverRows.filter((item) => !groupedBases.value.has(item.base)).map((item) => {
    const isSel = (fleet.activeBase || '') === item.base;
    let info: SiteHealth | undefined = fleet.fleetCache[item.base];
    // 服务器这一行说的是它的默认站点（和没选中的服务器一个口径）：正看着别的站点时用探测到的，不用眼前这份状态
    if (isSel && status.activeSiteInfo && !fleet.curSite) info = status.activeSiteInfo;
    const i: SiteHealth = info || {};
    const health = i.health || 'connecting';
    const word = i.word || '连接中';
    const addr: string = item.isCurrent ? fleet.pageHost : hostOf(item.base);
    const title = item.name || i.name || (item.isCurrent ? '当前站点' : addr);
    const net = netOf(fleet.siteCollab[collabKeyOf(item.base, '')]);
    return { base: item.base, isCurrent: item.isCurrent, isSel, health, word, addr, title, tone: toneOf(health), wordCls: wordClsOf(health), tip: `${title}\n${addr}\n${i.full || word}`, netTone: net.tone, netTip: net.tip };
  })
);

// 当前服务器下面那几行：这台机器上的站点，点一下切过去。文件夹不在了的列出来但不能选。
// 已经收进项目组的站点不在这一层重复列出。
const kids = computed(() => {
  const grouped = tree.value.groups.flatMap((g: { sites: { base: string; siteKey: string }[] }) =>
    g.sites.filter((s: { base: string }) => s.base === (fleet.activeBase || '')).map((s: { siteKey: string }) => s.siteKey));
  const list = fleet.sites.filter((row) => grouped.indexOf(siteKey(row)) < 0);
  const many = list.length > 1;
  const ctx = { curSite: fleet.curSite, activeSiteInfo: status.activeSiteInfo, fleetCache: fleet.fleetCache, activeBase: fleet.activeBase };
  return list.map((row) => {
    const key: string = siteKey(row);
    const gone = row.state === 'missing';
    const info: SiteHealth = siteRowInfo(row, ctx);
    const health = info.health || 'idle';
    const title: string = siteTitle(row);
    const p = row.ports;
    const tip = [
      '站点 ' + title + (many && row.is_default ? '（默认站点，装在安装目录里）' : ''),
      p ? `端口：数据库 ${p.database} · 后端 ${p.backend} · rs-server ${p.rs_server} · 前端 ${p.frontend}` : '',
      row.version ? '程序版本 ' + row.version : '',
      info.full || info.word || '',
      gone ? '把它的文件夹放回原处，再重启代理' : ''
    ].filter(Boolean).join('\n');
    const net = netOf(fleet.siteCollab[collabKeyOf(fleet.activeBase || '', key)]);
    return { key, isCur: key === fleet.curSite, gone, health, title, tag: many && row.is_default, word: info.word || '', tone: toneOf(health), wordCls: wordClsOf(health), tip, netTone: net.tone, netTip: net.tip };
  });
});

function pickServer(base: string): void {
  if (base !== (fleet.activeBase || '')) fleet.switchTarget(base);
}

/** 点一个站点：同一台服务器上换站点，另一台就换服务器并落到那个站点 */
function pickSite(base: string, key: string, gone: boolean): void {
  if (gone) return;
  if (base === (fleet.activeBase || '')) fleet.switchSite(key);
  else fleet.switchTarget(base, undefined, key);
}
</script>

<template>
  <aside id="fleet-sidebar" class="sidebar" :class="{ collapsed: ui.sidebarCollapsed }" aria-label="站点列表">
    <div class="sidebar-head">
      <span class="sidebar-title">站点</span>
      <div class="sidebar-head-acts">
        <button id="btn-sidebar-share" class="icon-btn sm" aria-label="分享站点配置" data-tip="生成站点分享链接" @click="fleet.openShareSitesModal()"><svg class="ico" aria-hidden="true"><use href="#i-share" /></svg></button>
        <button id="btn-sidebar-toggle" class="icon-btn sm" aria-label="收起或展开站点列表" :aria-expanded="ui.sidebarCollapsed ? 'false' : 'true'" :data-tip="(ui.sidebarCollapsed ? '展开站点列表' : '收起站点列表') + '（Ctrl+B）'" @click="ui.toggleSidebar()"><svg class="ico" aria-hidden="true"><use href="#i-sidebar" /></svg></button>
      </div>
    </div>
    <div id="fleet-rows" class="sidebar-rows">
      <div v-for="g in tree.groups" :key="'project:' + g.key" class="project-group" :data-project="g.key">
        <div class="project-head" :data-tip="g.netTip">
          <span class="project-mark" :class="g.netTone" role="img" :aria-label="g.netTip"><NetIcon /></span>
          <span class="project-name">{{ g.title }}</span>
          <span v-if="g.code" class="project-code">{{ g.code }}</span>
          <span class="project-count">{{ g.sites.length }}</span>
        </div>
        <div class="site-kids" role="group" :aria-label="g.title + ' 的站点'">
          <div v-for="k in g.sites" :key="k.base + ':' + k.siteKey" class="site-kid-row">
            <button type="button" class="site-kid" :class="{ active: k.isActive, gone: k.gone }" :data-base="k.base" :data-site="k.siteKey" :aria-current="k.isActive ? 'true' : undefined" :aria-disabled="k.gone ? 'true' : undefined" :data-tip="k.tip" @click="pickSite(k.base, k.siteKey, k.gone)">
              <span class="site-mark" :class="toneOf(k.health)"><SiteMark :health="k.health" /></span>
              <span class="site-kid-name">{{ k.serverLabel }}</span>
              <span v-if="k.tag" class="site-kid-tag">{{ k.tag }}</span>
              <span class="site-word" :class="wordClsOf(k.health)">{{ k.word }}</span>
              <span class="site-net" :class="k.netTone" role="img" :aria-label="k.netTip" :data-tip="k.netTip"><NetIcon /></span>
            </button>
            <button v-if="k.isCurrentServer" type="button" class="site-share only" data-share="" aria-label="分享当前站点" data-tip="分享此站点链接" @click="fleet.openShareSitesModal('')"><AppIcon name="share" cls="sm" /></button>
            <template v-else>
              <button type="button" class="site-share" :data-share="k.base" :aria-label="'分享 ' + k.addr" data-tip="分享此站点链接" @click="fleet.openShareSitesModal(k.base)"><AppIcon name="share" cls="sm" /></button>
              <button type="button" class="site-edit" :data-edit="k.base" :aria-label="'编辑 ' + k.addr" data-tip="编辑服务器" @click="fleet.openEditServerModal(k.base)"><AppIcon name="edit" cls="sm" /></button>
              <button type="button" class="site-del" :data-del="k.base" :aria-label="'从列表移除 ' + k.addr" data-tip="从列表移除" @click="fleet.removeSavedServer(k.base)"><AppIcon name="x" cls="sm" /></button>
            </template>
          </div>
        </div>
      </div>

      <div v-for="n in flatNodes" :key="'site:' + n.base + ':' + n.siteKey" class="site-row" :class="{ active: n.isActive }">
        <button type="button" class="site-main" :data-base="n.base" :data-site="n.siteKey" :aria-current="n.isActive ? 'true' : undefined" :aria-disabled="n.gone ? 'true' : undefined" :data-tip="n.tip" @click="pickSite(n.base, n.siteKey, n.gone)">
          <span class="site-mark" :class="toneOf(n.health)"><SiteMark :health="n.health" /></span>
          <span class="site-text">
            <span class="site-line">
              <span class="site-name">{{ n.title }}</span>
              <span v-if="n.defaultTag" class="site-kid-tag">默认</span>
              <span class="site-word" :class="wordClsOf(n.health)">{{ n.word }}</span>
              <span class="site-net" :class="n.netTone" role="img" :aria-label="n.netTip" :data-tip="n.netTip"><NetIcon /></span>
            </span>
            <span class="site-sub">{{ n.serverLabel === n.addr ? n.addr : n.serverLabel + ' · ' + n.addr }}</span>
          </span>
        </button>
        <button v-if="n.isCurrentServer" type="button" class="site-share only" data-share="" aria-label="分享当前站点" data-tip="分享此站点链接" @click="fleet.openShareSitesModal('')"><AppIcon name="share" cls="sm" /></button>
        <template v-else>
          <button type="button" class="site-share" :data-share="n.base" :aria-label="'分享 ' + n.addr" data-tip="分享此站点链接" @click="fleet.openShareSitesModal(n.base)"><AppIcon name="share" cls="sm" /></button>
          <button type="button" class="site-edit" :data-edit="n.base" :aria-label="'编辑 ' + n.addr" data-tip="编辑服务器" @click="fleet.openEditServerModal(n.base)"><AppIcon name="edit" cls="sm" /></button>
          <button type="button" class="site-del" :data-del="n.base" :aria-label="'从列表移除 ' + n.addr" data-tip="从列表移除" @click="fleet.removeSavedServer(n.base)"><AppIcon name="x" cls="sm" /></button>
        </template>
      </div>

      <template v-for="item in rows" :key="item.base">
        <div class="site-row" :class="{ active: item.isSel }">
          <button type="button" class="site-main" :data-base="item.base" :aria-current="item.isSel ? 'true' : undefined" :data-tip="item.tip" @click="pickServer(item.base)">
            <span class="site-mark" :class="item.tone"><SiteMark :health="item.health" /></span>
            <span class="site-text"><span class="site-line"><span class="site-name">{{ item.title }}</span><span class="site-word" :class="item.wordCls">{{ item.word }}</span><span class="site-net" :class="item.netTone" role="img" :aria-label="item.netTip" :data-tip="item.netTip"><NetIcon /></span></span><span class="site-sub">{{ item.addr }}</span></span>
          </button>
          <button v-if="item.isCurrent" type="button" class="site-share only" data-share="" aria-label="分享当前站点" data-tip="分享此站点链接" @click="fleet.openShareSitesModal('')"><AppIcon name="share" cls="sm" /></button>
          <template v-else>
            <button type="button" class="site-share" :data-share="item.base" :aria-label="'分享 ' + item.addr" data-tip="分享此站点链接" @click="fleet.openShareSitesModal(item.base)"><AppIcon name="share" cls="sm" /></button>
            <button type="button" class="site-edit" :data-edit="item.base" :aria-label="'编辑 ' + item.addr" data-tip="编辑服务器" @click="fleet.openEditServerModal(item.base)"><AppIcon name="edit" cls="sm" /></button>
            <button type="button" class="site-del" :data-del="item.base" :aria-label="'从列表移除 ' + item.addr" data-tip="从列表移除" @click="fleet.removeSavedServer(item.base)"><AppIcon name="x" cls="sm" /></button>
          </template>
        </div>
        <div v-if="item.isSel && kids.length" class="site-kids" role="group" aria-label="这台服务器上的站点">
          <button v-for="k in kids" :key="k.key" type="button" class="site-kid" :class="{ active: k.isCur, gone: k.gone }" :data-site="k.key" :aria-current="k.isCur ? 'true' : undefined" :aria-disabled="k.gone ? 'true' : undefined" :data-tip="k.tip" @click="fleet.switchSite(k.key)">
            <span class="site-mark" :class="k.tone"><SiteMark :health="k.health" /></span>
            <span class="site-kid-name">{{ k.title }}</span>
            <span v-if="k.tag" class="site-kid-tag">默认</span>
            <span class="site-word" :class="k.wordCls">{{ k.word }}</span>
            <span class="site-net" :class="k.netTone" role="img" :aria-label="k.netTip" :data-tip="k.netTip"><NetIcon /></span>
          </button>
        </div>
      </template>
    </div>
    <div class="sidebar-foot">
      <button class="sidebar-add-btn" aria-label="连接或导入站点" data-tip="粘贴分享链接快速导入站点，或手动填 IP 连接" @click="fleet.openImportSitesModal()"><svg class="ico" aria-hidden="true"><use href="#i-link" /></svg><span class="lbl">连接 / 导入站点…</span></button>
    </div>
  </aside>
</template>
