<script setup lang="ts">
// 元数据规则页：站点级布置密码本与公称直径规则的增删改查、Excel/TXT 两步导入、版本回滚与跨站复制。
import AppIcon from '../../components/icons/AppIcon.vue';
import { useMetaRulesStore } from '../../stores/metaRulesStore';
import { useUiStore } from '../../stores/uiStore';
import ClassMappingTable from './ClassMappingTable.vue';
import DqMaterialTable from './DqMaterialTable.vue';
import NominalDiameterTable from './NominalDiameterTable.vue';
import RevisionDrawer from './RevisionDrawer.vue';
import RuleSetBar from './RuleSetBar.vue';

const ui = useUiStore();
const store = useMetaRulesStore();
</script>

<template>
  <section id="view-meta-rules" class="panel-card mr-view" :class="{ hidden: ui.curView !== 'meta-rules' }" aria-label="元数据规则">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">元数据规则</h2>
        <nav class="seg-tabs" aria-label="元数据规则分区">
          <button id="mr-tab-codebook" type="button" class="seg-btn" :class="{ active: store.activeTab === 'codebook' }" @click="store.selectTab('codebook')">密码本类目与属性</button>
          <button id="mr-tab-dn" type="button" class="seg-btn" :class="{ active: store.activeTab === 'dn' }" @click="store.selectTab('dn')">公称直径对照</button>
          <button id="mr-tab-dq" type="button" class="seg-btn" :class="{ active: store.activeTab === 'dq' }" @click="store.selectTab('dq')">电气大宗材料</button>
        </nav>
      </div>
      <div class="card-tools">
        <button id="btn-mr-import-excel" type="button" class="btn-sm" :disabled="!store.selectedSetId" @click="store.openImport('excel')">导入 Excel…</button>
        <button id="btn-mr-import-dn" type="button" class="btn-sm" :disabled="!store.selectedSetId" @click="store.openImport('dn')">导入公称直径…</button>
        <button id="btn-mr-import-dq" type="button" class="btn-sm" :disabled="!store.selectedSetId || !store.dqSupported" @click="store.openImport('dq')">导入电气材料…</button>
        <button id="btn-mr-copy-site" type="button" class="btn-sm" @click="store.openCopyFromSite()">从其他站点复制…</button>
        <button id="btn-mr-revisions" type="button" class="btn-sm" :disabled="!store.selectedSetId" @click="store.openRevisions()">版本历史</button>
        <button id="btn-mr-refresh" type="button" class="btn-sm ghost icon-only" aria-label="刷新" data-tip="重新读取当前站点的规则库与绑定状态" @click="store.loadState()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>

    <div v-if="store.offlineReason" id="mr-offline-banner" class="db-banner warn" role="status">
      <AppIcon name="alert" cls="sm" />当前站点 `rs-server` 离线或不可达：{{ store.offlineReason }}（请先启动该站点的 `rs-server` 后重试）。
    </div>
    <div v-if="store.error" id="mr-error-banner" class="db-banner bad" role="status">{{ store.error }}</div>

    <RuleSetBar />

    <ClassMappingTable v-if="store.activeTab === 'codebook'" />
    <NominalDiameterTable v-else-if="store.activeTab === 'dn'" />
    <DqMaterialTable v-else />

    <RevisionDrawer />
  </section>
</template>
