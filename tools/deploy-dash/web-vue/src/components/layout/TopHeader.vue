<script setup lang="ts">
// 顶栏：站点名和工程、九个页签、服务器下拉框、站点下拉框、创建站点、深浅色、账号登录。
// 接替旧的 renderTop、renderServerSelect（顶栏那一个下拉框）、renderSiteSelect、syncThemeButton 和页签的切换。
import { computed } from 'vue';
import { vSelectValue } from '../common/selectValue';
import { hostOf } from '../../domain/core.js';
import { curSiteName, siteKey, siteTitle } from '../../domain/servers.js';
import { siteNameOf } from '../../domain/status.js';
import { useCollabStore } from '../../stores/collabStore';
import { useFleetStore } from '../../stores/fleetStore';
import { useDeploymentStore } from '../../stores/deploymentStore';
import { useSiteStore } from '../../stores/siteStore';
import { useStatusStore } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const collab = useCollabStore();
const fleet = useFleetStore();
const status = useStatusStore();
const site = useSiteStore();
const guide = useDeploymentStore();

// ── 站点名和工程 ──
const siteName = computed<string>(() => {
  const st = status.lastStatus;
  return st ? (fleet.curSite || siteNameOf(st)) : '';
});
const hostText = computed<string>(() => siteName.value || (fleet.activeBase ? hostOf(fleet.activeBase) : fleet.pageHost));
const hostTip = computed(() => (status.lastStatus ? `站点 ${siteName.value || '—'}\n${fleet.activeBase || fleet.origin}` : undefined));
const project = computed(() => {
  const p = status.lastStatus && status.lastStatus.project;
  return p && p.name ? p : null;
});
const projectTip = computed(() => {
  const p = project.value;
  if (!p) return undefined;
  return [`工程 ${p.name}`, p.code ? `代号 ${p.code}` : '', p.mdb ? `MDB ${p.mdb}` : '', p.e3d_version ? `E3D ${p.e3d_version}` : '', p.e3d_root || ''].filter(Boolean).join('\n');
});

// ── 「增量任务」页签上的角标：排队加挂起的批数，没有就不出 ──
const qBadge = computed<number>(() => {
  const c = status.ctx;
  const js = c && !c.down && status.lastStatus ? status.lastStatus.jobs_summary : null;
  return js ? (js.queued || 0) + (js.held || 0) : 0;
});

// ── 服务器下拉框 ──
const serverTip = computed(() => '现在管的是 ' + (fleet.activeBase ? hostOf(fleet.activeBase) : '当前面板 ' + fleet.pageHost));
function onServerChange(e: Event): void {
  const sel = e.target as HTMLSelectElement;
  const val = sel.value;
  if (val === '__add__' || val === '__import__') {
    // 这两项是入口不是服务器：下拉框回到当前服务器，再打开对应的弹窗
    sel.value = fleet.activeBase;
    if (val === '__add__') fleet.promptAddServer();
    else fleet.openImportSitesModal();
    return;
  }
  fleet.switchTarget(val);
}

// ── 站点下拉框：这台服务器有两个以上站点时才出现（窄屏上侧栏不显示，靠它切换，也随时看得见是哪个站点） ──
const siteSelectOn = computed(() => fleet.sites.length > 1);
const siteOptions = computed(() =>
  (siteSelectOn.value ? fleet.sites : []).map((row) => {
    const gone = row.state === 'missing';
    return { value: siteKey(row) as string, gone, label: siteTitle(row) + (row.is_default ? '（默认）' : '') + (gone ? '（目录丢失）' : '') };
  })
);
const siteTip = computed(() => (siteSelectOn.value ? '现在看的是站点 ' + (curSiteName(fleet.curSite, fleet.siteRows) || '（未配置）') : undefined));
function onSiteChange(e: Event): void {
  fleet.switchSite((e.target as HTMLSelectElement).value);
}
</script>

<template>
  <header class="topbar">
    <div class="brand">
      <span class="brand-mark" aria-hidden="true"><svg class="ico"><use href="#i-layers" /></svg></span>
      <span class="brand-title">监控部署面板</span>
      <span id="top-host" class="brand-sub" :data-tip="hostTip">{{ hostText }}</span>
      <span id="top-proj" class="tag-pill" :class="{ hidden: !project }" :data-tip="projectTip">{{ project ? project.name : '' }}</span>
    </div>
    <nav id="view-tabs" class="seg-tabs" aria-label="页面">
      <button class="seg-btn" :class="{ active: ui.curView === 'overview' }" data-view="overview" :aria-current="ui.curView === 'overview' ? 'page' : undefined" @click="ui.switchView('overview')">概览与日志</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'queue' }" data-view="queue" :aria-current="ui.curView === 'queue' ? 'page' : undefined" @click="ui.switchView('queue')">增量任务<span id="q-tab-badge" class="tab-badge" :class="{ hidden: !qBadge }">{{ qBadge ? String(qBadge) : '' }}</span></button>
      <button class="seg-btn" :class="{ active: ui.curView === 'dbnums' }" data-view="dbnums" :aria-current="ui.curView === 'dbnums' ? 'page' : undefined" @click="ui.switchView('dbnums')">设计库</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'rooms' }" data-view="rooms" :aria-current="ui.curView === 'rooms' ? 'page' : undefined" @click="ui.switchView('rooms')">房间</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'project' }" data-view="project" :aria-current="ui.curView === 'project' ? 'page' : undefined" @click="ui.switchView('project')">项目管理</button>
      <button id="tab-collab" class="seg-btn" :class="{ hidden: !collab.tabVisible, active: ui.curView === 'collab' }" data-view="collab" :aria-current="ui.curView === 'collab' ? 'page' : undefined" @click="ui.switchView('collab')">异地协同</button>
      <button id="tab-data" class="seg-btn" :class="{ active: ui.curView === 'data' }" data-view="data" :aria-current="ui.curView === 'data' ? 'page' : undefined" @click="ui.switchView('data')">数据管理</button>
      <button id="tab-meta-rules" class="seg-btn" :class="{ active: ui.curView === 'meta-rules' }" data-view="meta-rules" :aria-current="ui.curView === 'meta-rules' ? 'page' : undefined" @click="ui.switchView('meta-rules')">元数据规则</button>
      <button id="tab-rule-check" class="seg-btn" :class="{ active: ui.curView === 'rule-check' }" data-view="rule-check" :aria-current="ui.curView === 'rule-check' ? 'page' : undefined" @click="ui.switchView('rule-check')">规范规则</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'config' }" data-view="config" :aria-current="ui.curView === 'config' ? 'page' : undefined" @click="ui.switchView('config')">设置</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'jobs' }" data-view="jobs" :aria-current="ui.curView === 'jobs' ? 'page' : undefined" @click="ui.switchView('jobs')">任务记录</button>
      <button class="seg-btn" :class="{ active: ui.curView === 'history-archive' }" data-view="history-archive" :aria-current="ui.curView === 'history-archive' ? 'page' : undefined" @click="ui.switchView('history-archive')">历史归档</button>
    </nav>
    <div class="top-right">
      <div class="select-wrap" :data-tip="serverTip">
        <select id="target-server-select" v-select-value="fleet.activeBase" aria-label="当前管理的服务器" @change="onServerChange">
          <option value="">当前面板 ({{ fleet.pageHost }})</option>
          <option v-for="s in fleet.serverChoices" :key="s.base" :value="s.base">{{ s.label }}</option>
          <option value="__add__">+ 指定服务器 IP…</option>
          <option value="__import__">+ 粘贴分享链接导入…</option>
        </select>
      </div>
      <div id="site-select-wrap" class="select-wrap site-select-wrap" :class="{ hidden: !siteSelectOn }" :data-tip="siteTip">
        <select id="target-site-select" v-select-value="fleet.curSite" aria-label="当前管理的站点" @change="onSiteChange">
          <option v-for="o in siteOptions" :key="o.value" :value="o.value" :disabled="o.gone">{{ o.label }}</option>
        </select>
      </div>
      <button type="button" class="guide-entry" :class="{ primary: status.lastStatus?.stack?.first_run }" @click="ui.panelGuide ? guide.finish() : guide.enter()">{{ ui.panelGuide ? '关闭向导' : fleet.activeBase ? '本机部署' : guide.ready ? '使用向导' : '快速部署' }}</button>
      <button aria-label="创建站点" data-tip="创建站点：给还没配置过的服务器做首次配置，或者在已经有站点的服务器上再建一个" @click="site.openSiteModal()"><svg class="ico" aria-hidden="true"><use href="#i-plus" /></svg><span class="top-add-label">创建站点</span></button>
      <button id="btn-changelog" type="button" aria-label="帮助与更新日志" data-tip="查看帮助、全栈各组件版本与更新日志汇总" @click="ui.showModal('changelog-modal', '#changelog-search')"><svg class="ico" aria-hidden="true"><use href="#i-file" /></svg><span class="top-add-label">帮助 / 更新日志</span></button>
      <button id="btn-theme" class="icon-btn" aria-label="切换深浅色" :data-tip="ui.dark ? '切到浅色' : '切到深色'" @click="ui.toggleTheme()"><svg class="ico" aria-hidden="true"><use id="theme-ico" :href="ui.dark ? '#i-sun' : '#i-moon'" /></svg></button>
      <button class="icon-btn" aria-label="账号登录" data-tip="账号登录" @click="ui.openTokenModal()"><svg class="ico" aria-hidden="true"><use href="#i-key" /></svg></button>
    </div>
  </header>
</template>
