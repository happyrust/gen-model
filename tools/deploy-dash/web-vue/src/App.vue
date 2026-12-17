<script setup lang="ts">
// 整页的骨架，和旧页面 b-body.html 的顺序一致：图标、顶栏、侧栏加主体、页脚、各弹窗、三个单例浮层。
// 弹窗的先后就是层叠的上下：确认框排在最后，盖在别的弹窗上面。
import { onMounted } from 'vue';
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

import { useUiStore } from './stores/uiStore';

const ui = useUiStore();
const status = useStatusStore();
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
        <section v-if="ui.curView === 'overview' && status.lastStatus?.stack?.first_run" class="panel-card guide-welcome">
          <div><strong>首次部署工程</strong><p>从选择工程目录开始，分六步在 Plant UI 中查看模型和房间总数。</p></div>
          <button class="primary" @click="ui.switchView('wizard')">开始部署 →</button>
        </section>
        <DeploymentWizard v-if="ui.curView === 'wizard'" />
        <JobBanner />
        <OverviewView />
        <QueueView />
        <DbnumsView />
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
