<script setup lang="ts">
// 设计库视图组件（搜索、排序、2000 库护栏、房间门禁与批量生成/初始化）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onRenderDbnums() {
  if (typeof w().renderDbnums === 'function') w().renderDbnums();
}
function onLoadDbnums() {
  if (typeof w().loadDbnums === 'function') w().loadDbnums();
}
function onTriggerInitAll() {
  if (typeof w().triggerInitAllDbnums === 'function') w().triggerInitAllDbnums();
}
function onTriggerDbnums() {
  if (typeof w().triggerDbnums === 'function') w().triggerDbnums();
}
function onSyncDbnumSel() {
  if (typeof w().syncDbnumSel === 'function') w().syncDbnumSel();
}
function onConfirmRebuildRooms() {
  if (typeof w().confirmRebuildRooms === 'function') w().confirmRebuildRooms();
}
function onToggleAllDbnums(ev: Event) {
  const checked = !!(ev.target as HTMLInputElement)?.checked;
  if (typeof w().toggleAllDbnums === 'function') w().toggleAllDbnums(checked);
}
function onSortDbnums(key: string) {
  if (typeof w().sortDbnums === 'function') w().sortDbnums(key);
}
</script>

<template>
  <section id="view-dbnums" class="panel-card hidden" aria-label="设计库">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">设计库</h2>
        <div class="search-wrap"><svg class="ico" aria-hidden="true"><use href="#i-search"/></svg><input type="search" id="dbnum-filter" placeholder="搜索库号或名称" aria-label="搜索库号或名称" @input="onRenderDbnums"></div>
        <button class="btn-sm ghost icon-only" @click="onLoadDbnums" aria-label="刷新列表" data-tip="刷新列表"><svg class="ico sm" aria-hidden="true"><use href="#i-restart"/></svg></button>
      </div>
      <div class="card-tools">
        <span class="card-note" id="dbnum-sel-count"></span>
        <button class="btn-sm" id="btn-dbnums-init-all" @click="onTriggerInitAll" aria-disabled="true" data-tip="无需勾选，将全部未初始化的设计库排入初始化队列">一键初始化全部…</button>
        <button class="primary" id="btn-dbnums-run" @click="onTriggerDbnums" aria-disabled="true" data-tip="先勾选至少一个库">生成所选库的模型…</button>
      </div>
    </div>
    <div class="room-gate hidden" id="dbnum-room-gate">
      <div id="dbnum-room-gate-text"></div>
      <label class="room-allow hidden" id="room-allow-wrap"><input type="checkbox" id="room-allow-degraded" @change="onSyncDbnumSel">已知悉房间模型缺口，允许继续生成模型</label>
      <button class="btn-sm" id="btn-dbnum-rebuild" @click="onConfirmRebuildRooms">重新初始化房间模型…</button>
    </div>
    <p class="card-note" id="dbnum-room-note">生成模型时会自动计算房间关系。</p>
    <div class="table-scroll tall">
      <table class="data-table">
        <thead id="dbnums-head"><tr>
          <th class="col-check"><input type="checkbox" id="dbnum-all" aria-label="全选当前列表" @change="onToggleAllDbnums"></th>
          <th aria-sort="ascending"><button type="button" class="th-sort active" data-sort="dbnum" data-dir="asc" @click="onSortDbnums('dbnum')">库号</button></th>
          <th aria-sort="none"><button type="button" class="th-sort" data-sort="type" @click="onSortDbnums('type')">类型</button></th>
          <th aria-sort="none"><button type="button" class="th-sort" data-sort="name" @click="onSortDbnums('name')">名称</button></th>
          <th class="num" aria-sort="none"><button type="button" class="th-sort" data-sort="size" @click="onSortDbnums('size')">文件大小</button></th>
          <th aria-sort="none"><button type="button" class="th-sort" data-sort="model" @click="onSortDbnums('model')">模型</button></th>
        </tr></thead>
        <tbody id="dbnums-body"><tr><td colspan="6" class="empty-cell">正在读取…</td></tr></tbody>
      </table>
    </div>
  </section>
</template>
