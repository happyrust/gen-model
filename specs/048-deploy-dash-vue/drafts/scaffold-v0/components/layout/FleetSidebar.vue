<script setup lang="ts">
// 左侧多服务器与多站点树形栏组件
const w = () => (typeof window !== 'undefined' ? (window as any) : {});
function onShareSites() {
  if (typeof w().openShareSitesModal === 'function') w().openShareSitesModal();
}
function onToggleSidebar() {
  if (typeof w().toggleSidebar === 'function') w().toggleSidebar();
}
function onImportSites() {
  if (typeof w().openImportSitesModal === 'function') w().openImportSitesModal();
}
</script>

<template>
  <aside id="fleet-sidebar" class="sidebar" aria-label="站点列表">
    <div class="sidebar-head">
      <span class="sidebar-title">站点</span>
      <div class="sidebar-head-acts">
        <button class="icon-btn sm" id="btn-sidebar-share" @click="onShareSites" aria-label="分享站点配置" data-tip="生成站点分享链接"><svg class="ico" aria-hidden="true"><use href="#i-share"/></svg></button>
        <button class="icon-btn sm" id="btn-sidebar-toggle" @click="onToggleSidebar" aria-label="收起或展开站点列表" data-tip="收起或展开（Ctrl+B）"><svg class="ico" aria-hidden="true"><use href="#i-sidebar"/></svg></button>
      </div>
    </div>
    <div class="sidebar-rows" id="fleet-rows"></div>
    <div class="sidebar-foot">
      <button class="sidebar-add-btn" @click="onImportSites" aria-label="连接或导入站点" data-tip="粘贴分享链接快速导入站点，或手动填 IP 连接"><svg class="ico" aria-hidden="true"><use href="#i-link"/></svg><span class="lbl">连接 / 导入站点…</span></button>
    </div>
  </aside>
</template>
