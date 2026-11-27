<script setup lang="ts">
import { useDashboardStore, type DashboardViewName } from '../../stores/dashboardStore';

const store = useDashboardStore();
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onSwitchView(name: DashboardViewName) {
  store.selectView(name);
}
function onServerChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement)?.value || '';
  if (typeof w().onServerSelectChange === 'function') w().onServerSelectChange(val);
}
function onSiteChange(ev: Event) {
  const val = (ev.target as HTMLSelectElement)?.value || '';
  if (typeof w().onSiteSelectChange === 'function') w().onSiteSelectChange(val);
}
function onOpenSiteModal() {
  if (typeof w().openSiteModal === 'function') w().openSiteModal();
}
function onToggleTheme() {
  if (typeof w().toggleTheme === 'function') w().toggleTheme();
  store.syncFromRuntime();
}
function onOpenTokenModal() {
  if (typeof w().openTokenModal === 'function') w().openTokenModal();
}
</script>

<template>
  <header class="topbar">
    <div class="brand">
      <span class="brand-mark" aria-hidden="true"><svg class="ico"><use href="#i-layers"/></svg></span>
      <span class="brand-title">AIOS 部署面板</span>
      <span class="brand-sub" id="top-host">连接中…</span>
      <span class="tag-pill hidden" id="top-proj"></span>
    </div>
    <nav class="seg-tabs" id="view-tabs" aria-label="页面">
      <button class="seg-btn active" data-view="overview" aria-current="page" @click="onSwitchView('overview')">概览与日志</button>
      <button class="seg-btn" data-view="queue" @click="onSwitchView('queue')">增量任务<span class="tab-badge hidden" id="q-tab-badge"></span></button>
      <button class="seg-btn" data-view="dbnums" @click="onSwitchView('dbnums')">设计库</button>
      <button class="seg-btn" data-view="rooms" @click="onSwitchView('rooms')">房间</button>
      <button class="seg-btn hidden" id="tab-collab" data-view="collab" @click="onSwitchView('collab')">异地协同</button>
      <button class="seg-btn" data-view="config" @click="onSwitchView('config')">设置</button>
      <button class="seg-btn" data-view="jobs" @click="onSwitchView('jobs')">任务记录</button>
    </nav>
    <div class="top-right">
      <div class="select-wrap"><select id="target-server-select" @change="onServerChange" aria-label="当前管理的服务器"></select></div>
      <div class="select-wrap site-select-wrap hidden" id="site-select-wrap"><select id="target-site-select" @change="onSiteChange" aria-label="当前管理的站点"></select></div>
      <button @click="onOpenSiteModal" aria-label="创建站点" data-tip="创建站点：给还没配置过的服务器做首次配置，或者在已经有站点的服务器上再建一个"><svg class="ico" aria-hidden="true"><use href="#i-plus"/></svg><span class="top-add-label">创建站点</span></button>
      <button class="icon-btn" id="btn-theme" @click="onToggleTheme" aria-label="切换深浅色" data-tip="切到深色"><svg class="ico" aria-hidden="true"><use id="theme-ico" href="#i-moon"/></svg></button>
      <button class="icon-btn" @click="onOpenTokenModal" aria-label="账号登录" data-tip="账号登录"><svg class="ico" aria-hidden="true"><use href="#i-key"/></svg></button>
    </div>
  </header>
</template>
