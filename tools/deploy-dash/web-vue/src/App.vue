<script setup lang="ts">
// 整页的骨架，和旧页面 b-body.html 的顺序一致：图标、顶栏、侧栏加主体、页脚、各弹窗、三个单例浮层。
// 弹窗的先后就是层叠的上下：确认框排在最后，盖在别的弹窗上面。
import { onMounted, watch } from 'vue';
import AppPopover from './components/common/AppPopover.vue';
import AppToast from './components/common/AppToast.vue';
import AppTooltip from './components/common/AppTooltip.vue';
import ConfirmModal from './components/common/ConfirmModal.vue';
import SvgSprite from './components/icons/SvgSprite.vue';
import FleetSidebar from './components/layout/FleetSidebar.vue';
import FooterBar from './components/layout/FooterBar.vue';
import HeroStatusRow from './components/layout/HeroStatusRow.vue';
import JobBanner from './components/layout/JobBanner.vue';
import TopHeader from './components/layout/TopHeader.vue';
import CollabOpModal from './modals/CollabOpModal.vue';
import ChangelogModal from './modals/ChangelogModal.vue';
import CreateSiteModal from './modals/CreateSiteModal.vue';
import DbWriteModal from './modals/DbWriteModal.vue';
import ImportSitesModal from './modals/ImportSitesModal.vue';
import ServerConnectModal from './modals/ServerConnectModal.vue';
import ShareSitesModal from './modals/ShareSitesModal.vue';
import StorageVersionModal from './modals/StorageVersionModal.vue';
import TokenLoginModal from './modals/TokenLoginModal.vue';
import UpgradeModal from './modals/UpgradeModal.vue';
import BinaryHexModal from './modals/BinaryHexModal.vue';
import { bootApp } from './stores/boot';
import { useStatusStore } from './stores/statusStore';
import CollabView from './views/collab/CollabView.vue';
import ConfigView from './views/config/ConfigView.vue';
import DataView from './views/data/DataView.vue';
import DbnumsView from './views/dbnums/DbnumsView.vue';
import JobsView from './views/jobs/JobsView.vue';
import CopyFromSiteModal from './views/meta-rules/CopyFromSiteModal.vue';
import ImportExcelModal from './views/meta-rules/ImportExcelModal.vue';
import MetaRulesView from './views/meta-rules/MetaRulesView.vue';
import DeploymentWizard from './views/wizard/DeploymentWizard.vue';
import OverviewView from './views/overview/OverviewView.vue';
import ProjectView from './views/project/ProjectView.vue';
import QueueView from './views/queue/QueueView.vue';
import RoomsView from './views/rooms/RoomsView.vue';
import RuleCheckView from './views/rule-check/RuleCheckView.vue';

import { useDeploymentStore } from './stores/deploymentStore';
import PanelGuide from './views/wizard/PanelGuide.vue';
import { useUiStore } from './stores/uiStore';
import HistoryArchiveView from './views/HistoryArchiveView.vue';

const ui = useUiStore();
const status = useStatusStore();
const guide = useDeploymentStore();
// 只在用户已打开向导时切换。普通监控、后台轮询和跨站点切换不抢走当前页面。
watch(() => ui.curView === 'wizard' && guide.ready && !guide.draft.newSite &&
  !ui.isModalOpen('site-modal') && !status.ctx?.busy && !guide.loading, ready => {
  if (ready) guide.showPanel(4);
}, { flush: 'post' });
onMounted(bootApp);
</script>

<template>
  <SvgSprite />
  <TopHeader />
  <div class="app-shell">
    <FleetSidebar />
    <main id="main-col" class="main-col">
      <div id="wrap" class="wrap" :class="{ 'is-stale': status.connView.wrapStale, 'is-error': status.connView.wrapError }">
        <HeroStatusRow v-if="ui.curView !== 'wizard'" />
        <section v-if="ui.curView === 'overview' && status.lastStatus?.stack?.first_run && !guide.active" class="panel-card guide-welcome">
          <div><strong>本机快速部署</strong><p>在网页上配置工程并启动本机服务。初始化完成后，回到监控部署面板学习看房间、选库和打开模型。</p></div>
          <button class="primary" @click="guide.enter()">开始本机部署 →</button>
        </section>
        <DeploymentWizard v-if="ui.curView === 'wizard'" />
        <PanelGuide v-if="ui.panelGuide" />
        <JobBanner />
        <OverviewView />
        <QueueView />
        <DbnumsView />
        <HistoryArchiveView v-if="ui.curView === 'history-archive'" />
        <RoomsView />
        <ProjectView />
        <CollabView />
        <DataView />
        <MetaRulesView />
        <RuleCheckView />
        <ConfigView />
        <JobsView />
      </div>
    </main>
  </div>
  <FooterBar />
  <CreateSiteModal />
  <UpgradeModal />
  <ServerConnectModal />
  <ShareSitesModal />
  <ImportSitesModal />
  <CollabOpModal />
  <DbWriteModal />
  <ImportExcelModal />
  <CopyFromSiteModal />
  <ChangelogModal />
  <BinaryHexModal />
  <StorageVersionModal />
  <TokenLoginModal />
  <ConfirmModal />
  <AppTooltip />
  <AppPopover />
  <AppToast />
</template>
