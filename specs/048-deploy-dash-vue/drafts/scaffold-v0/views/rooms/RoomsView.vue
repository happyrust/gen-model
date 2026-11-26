<script setup lang="ts">
// 房间视图组件（Spec 038：房间列表、所在库筛选、房间规则热配置与提取预览）
const w = () => (typeof window !== 'undefined' ? (window as any) : {});

function onRenderRooms() {
  if (typeof w().renderRooms === 'function') w().renderRooms();
}
function onOpenRoomsLibs(ev: MouseEvent) {
  if (typeof w().openRoomsLibs === 'function') w().openRoomsLibs(ev.currentTarget);
}
function onSetOnlyEmpty(ev: Event) {
  const checked = !!(ev.target as HTMLInputElement)?.checked;
  if (typeof w().setRoomsOnlyEmpty === 'function') w().setRoomsOnlyEmpty(checked);
}
function onToggleRulePanel() {
  if (typeof w().toggleRoomsRulePanel === 'function') w().toggleRoomsRulePanel();
}
function onReloadRooms() {
  if (typeof w().loadRooms === 'function') w().loadRooms(true);
}
function onSyncRoomsConfig() {
  if (typeof w().syncRoomsConfig === 'function') w().syncRoomsConfig('rm');
}
function onApplyPreset(preset: string) {
  if (typeof w().applyRoomRulePreset === 'function') w().applyRoomRulePreset(preset, 'rm');
}
function onPreviewRules() {
  if (typeof w().previewRoomRules === 'function') w().previewRoomRules('rm');
}
function onSaveRulesOnly() {
  if (typeof w().saveRoomRulesOnly === 'function') w().saveRoomRulesOnly('rm');
}
function onSaveAndReinit() {
  if (typeof w().saveAndReinitRooms === 'function') w().saveAndReinitRooms('rm');
}
function onOpenPlantUiRoom() {
  if (typeof w().openPlantUiRoom === 'function') w().openPlantUiRoom('');
}
function onHidePreview() {
  if (typeof w().setHidden === 'function') w().setHidden('rm-room-preview', true);
}
function onSortRooms(key: string) {
  if (typeof w().sortRooms === 'function') w().sortRooms(key);
}
</script>

<template>
  <section id="view-rooms" class="panel-card hidden" aria-label="房间">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">房间</h2>
        <span class="card-note" id="rooms-summary"></span>
        <span class="tag-pill rooms-stale hidden" id="rooms-stale" data-tip="房间模型已经不是读这份清单时的那一代了">已过期</span>
      </div>
      <div class="card-tools">
        <div class="search-wrap"><svg class="ico" aria-hidden="true"><use href="#i-search"/></svg><input type="search" id="rooms-filter" placeholder="搜索房间号、名称、编号或库号" aria-label="搜索房间号、名称、编号或库号" @input="onRenderRooms"></div>
        <button class="btn-sm" id="rooms-lib-btn" aria-haspopup="menu" aria-expanded="false" aria-disabled="true" @click="onOpenRoomsLibs"><span id="rooms-lib-label">所在库</span><svg class="ico sm" aria-hidden="true"><use href="#i-down"/></svg></button>
        <label class="check" id="rooms-empty-wrap"><input type="checkbox" id="rooms-only-empty" disabled @change="onSetOnlyEmpty"><span>只看无构件的房间</span></label>
        <span class="card-note" id="rooms-match"></span>
        <button class="btn-sm" id="rooms-rule-btn" @click="onToggleRulePanel">收起规则配置</button>
        <button class="btn-sm ghost icon-only" id="rooms-refresh" @click="onReloadRooms" aria-label="重新读取房间清单" data-tip="重新读取"><svg class="ico sm" aria-hidden="true"><use href="#i-restart"/></svg></button>
      </div>
    </div>
    <div id="rooms-rule-panel" class="cfg-section-box" style="margin:0 0 12px 0">
      <div class="cfg-section-title" style="display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap">
        <span>房间规则配置（无需重新部署，改完可先预览，满意后保存并重新初始化）</span>
        <label class="check" style="font-weight:400"><input type="checkbox" id="rm-room-enabled" checked @change="onSyncRoomsConfig"><span>启用房间模型</span></label>
      </div>
      <div class="preset-row" style="margin-top:8px">
        <span class="card-note" style="align-self:center">快捷预设：</span>
        <button type="button" class="btn-sm" id="rm-preset-rm" @click="onApplyPreset('std_rm')">标准 -RM 模式（FRMW · 如 R972）</button>
        <button type="button" class="btn-sm" id="rm-preset-r-code" @click="onApplyPreset('dash_r_code')">-R- 编码模式（FRMW · 如 UJA10·30001）</button>
      </div>
      <div class="form-grid" style="margin-top:8px">
        <label for="rm-room-keywords">房间名称关键字</label><input type="text" id="rm-room-keywords" placeholder="如 -RM、-R-（多个用逗号隔开）">
        <label for="rm-room-noun">房间节点类型</label><input type="text" id="rm-room-noun" list="cfg-room-noun-list" placeholder="如 FRMW、SBFR">
        <label for="rm-room-panel-depth">面板搜索层数</label><input type="number" id="rm-room-panel-depth" min="1" max="8" placeholder="1~8，如 2">
        <label for="rm-room-extract-rule">房间号提取正则</label><input type="text" id="rm-room-extract-rule" placeholder="留空按 - 分割取最后一段；填正则如 -R-([^-]+) 或 ([A-Z0-9]+·\d+)（有捕获组取第 1 组）">
        <label for="rm-room-name-rule">房间号命名正则</label><input type="text" id="rm-room-name-rule" placeholder="如 ^[A-Z]\d{3}$ 或 ^[A-Z0-9]+·\d+$；留空表示不校验房间号">
        <div id="rm-room-note" class="field-msg"></div>
      </div>
      <div class="form-actions" style="margin-top:8px">
        <button type="button" id="rm-btn-room-preview" @click="onPreviewRules">预览房间号</button>
        <button type="button" id="rm-btn-room-save" @click="onSaveRulesOnly">保存房间规则</button>
        <button type="button" class="primary" id="rm-btn-room-save-reinit" @click="onSaveAndReinit">保存并重新初始化房间模型</button>
        <button type="button" class="ghost" @click="onReloadRooms">刷新房间数据</button>
        <button type="button" class="ghost" id="rm-btn-open-plantui" @click="onOpenPlantUiRoom">打开 plant-ui 房间树 ↗</button>
        <span id="rm-room-save-msg" class="form-msg" role="status"></span>
      </div>
      <div id="rm-room-preview" class="cfg-section-box hidden" style="margin-top:10px">
        <div class="cfg-section-title" style="display:flex;justify-content:space-between;align-items:center;gap:8px">
          <span id="rm-room-preview-summary">房间号提取预览</span>
          <button type="button" class="btn-sm ghost" @click="onHidePreview">收起</button>
        </div>
        <div class="table-scroll short" style="max-height:260px">
          <table class="cfg-drift-table">
            <thead><tr><th>节点名称</th><th>提取的房间号</th><th class="num">面板数</th><th>状态</th></tr></thead>
            <tbody id="rm-room-preview-body"></tbody>
          </table>
        </div>
      </div>
    </div>
    <div class="rooms-notes hidden" id="rooms-notes"></div>
    <p class="card-note hidden" id="rooms-count-note">构件数按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径。</p>
    <div class="table-scroll tall hidden" id="rooms-table">
      <table class="data-table">
        <thead><tr id="rooms-head">
          <th aria-sort="ascending"><button type="button" class="th-sort active" data-sort="num" data-dir="asc" @click="onSortRooms('num')">房间号</button></th>
          <th>名称</th>
          <th>编号</th>
          <th aria-sort="none"><button type="button" class="th-sort" data-sort="lib" @click="onSortRooms('lib')">所在库</button></th>
          <th class="num" aria-sort="none"><button type="button" class="th-sort" data-sort="panels" @click="onSortRooms('panels')">面板数</button></th>
          <th class="num" aria-sort="none"><button type="button" class="th-sort" data-sort="members" id="rooms-sort-members" @click="onSortRooms('members')">构件数</button><span class="th-info" tabindex="0" role="note" aria-label="构件数怎么数的" data-tip="按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径"><svg class="ico sm" aria-hidden="true"><use href="#i-info"/></svg></span><span class="rooms-th-note hidden" id="rooms-counts-off"><span>这个版本的后端</span><span>不提供构件数</span></span></th>
        </tr></thead>
        <tbody id="rooms-body"></tbody>
      </table>
    </div>
  </section>
</template>
