<script setup lang="ts">
// 侧栏：每台服务器一行（本页所在的那台排第一），当前服务器下面缩进列出它上面的站点。
// 接替旧的 renderFleetSidebar、siteKidsHtml、siteMarkHtml、applySidebarState，和 bindUi 里 #fleet-rows 上的那组点击。
import { computed, h, type FunctionalComponent } from 'vue';
import { hostOf } from '../../domain/core.js';
import { siteKey, siteRowInfo, siteTitle } from '../../domain/servers.js';
import { useFleetStore, type SiteHealth } from '../../stores/fleetStore';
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

const toneOf = (hl: string) => (hl === 'ok' || hl === 'bad' || hl === 'warn' ? hl : '');
const wordClsOf = (hl: string) => (hl === 'bad' ? 'w-bad' : hl === 'warn' ? 'w-warn' : '');

const rows = computed(() =>
  fleet.serverRows.map((item) => {
    const isSel = (fleet.activeBase || '') === item.base;
    let info: SiteHealth | undefined = fleet.fleetCache[item.base];
    // 服务器这一行说的是它的默认站点（和没选中的服务器一个口径）：正看着别的站点时用探测到的，不用眼前这份状态
    if (isSel && status.activeSiteInfo && !fleet.curSite) info = status.activeSiteInfo;
    const i: SiteHealth = info || {};
    const health = i.health || 'connecting';
    const word = i.word || '连接中';
    const addr: string = item.isCurrent ? fleet.pageHost : hostOf(item.base);
    const title = item.name || i.name || (item.isCurrent ? '当前站点' : addr);
    return { base: item.base, isCurrent: item.isCurrent, isSel, health, word, addr, title, tone: toneOf(health), wordCls: wordClsOf(health), tip: `${title}\n${addr}\n${i.full || word}` };
  })
);

// 当前服务器下面那几行：这台机器上的站点，点一下切过去。文件夹不在了的列出来但不能选
const kids = computed(() => {
  const list = fleet.sites;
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
    return { key, isCur: key === fleet.curSite, gone, health, title, tag: many && row.is_default, word: info.word || '', tone: toneOf(health), wordCls: wordClsOf(health), tip };
  });
});

function pickServer(base: string): void {
  if (base !== (fleet.activeBase || '')) fleet.switchTarget(base);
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
      <template v-for="item in rows" :key="item.base">
        <div class="site-row" :class="{ active: item.isSel }">
          <button type="button" class="site-main" :data-base="item.base" :aria-current="item.isSel ? 'true' : undefined" :data-tip="item.tip" @click="pickServer(item.base)">
            <span class="site-mark" :class="item.tone"><SiteMark :health="item.health" /></span>
            <span class="site-text"><span class="site-line"><span class="site-name">{{ item.title }}</span><span class="site-word" :class="item.wordCls">{{ item.word }}</span></span><span class="site-sub">{{ item.addr }}</span></span>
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
          </button>
        </div>
      </template>
    </div>
    <div class="sidebar-foot">
      <button class="sidebar-add-btn" aria-label="连接或导入站点" data-tip="粘贴分享链接快速导入站点，或手动填 IP 连接" @click="fleet.openImportSitesModal()"><svg class="ico" aria-hidden="true"><use href="#i-link" /></svg><span class="lbl">连接 / 导入站点…</span></button>
    </div>
  </aside>
</template>
