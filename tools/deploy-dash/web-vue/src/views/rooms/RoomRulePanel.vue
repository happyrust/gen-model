<script setup lang="ts">
// 房间规则面板：房间页上一套（rm-，整块 #rooms-rule-panel），设置页「后端」组里一套（cfg-，#cfg-rooms 里面的内容）。
// 两套的元素 id、文字和按钮不完全一样，照旧页面分别写；读到的配置、预览和保存都在 roomsStore。
// 开关和五栏的值不进状态（契约 C10）：读到配置或点预设时写进输入框，预览和保存那一刻从输入框读。
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useRoomsStore, type RoomRuleForm, type RoomRulePrefix } from '../../stores/roomsStore';

const props = defineProps<{ prefix: RoomRulePrefix }>();
const rooms = useRoomsStore();
const p = computed(() => rooms.panels[props.prefix]);
const off = computed(() => !p.value.on);

const enEl = ref<HTMLInputElement | null>(null);
const kwEl = ref<HTMLInputElement | null>(null);
const nounEl = ref<HTMLInputElement | null>(null);
const depthEl = ref<HTMLInputElement | null>(null);
const extractEl = ref<HTMLInputElement | null>(null);
const ruleEl = ref<HTMLInputElement | null>(null);

function read(): RoomRuleForm {
  return {
    on: enEl.value ? enEl.value.checked : true,
    kw: kwEl.value ? kwEl.value.value : '',
    noun: nounEl.value ? nounEl.value.value : '',
    depth: depthEl.value ? depthEl.value.value : '',
    extract: extractEl.value ? extractEl.value.value : '',
    rule: ruleEl.value ? ruleEl.value.value : ''
  };
}
function apply(): void {
  const f = p.value.fill;
  if (!f.seq) return;
  if (enEl.value) enEl.value.checked = f.on;
  if (kwEl.value) kwEl.value.value = f.kw;
  if (nounEl.value) nounEl.value.value = f.noun;
  if (depthEl.value) depthEl.value.value = f.depth;
  if (extractEl.value) extractEl.value.value = f.extract;
  if (ruleEl.value) ruleEl.value.value = f.rule;
}
function onToggle(e: Event): void {
  rooms.setOn(props.prefix, (e.target as HTMLInputElement).checked);
}

watch(() => p.value.fill.seq, apply, { flush: 'post' });
onMounted(() => {
  // 旧页面的静态标记里开关带着 checked 属性；模板里写 checked 只会设 .checked，不留属性
  if (enEl.value) enEl.value.setAttribute('checked', '');
  rooms.registerPanel(props.prefix, read);
  apply();
});
onBeforeUnmount(() => rooms.unregisterPanel(props.prefix));
</script>

<template>
  <div v-if="prefix === 'rm'" id="rooms-rule-panel" class="cfg-section-box" :class="{ hidden: rooms.rulePanelHidden }" :style.attr="'margin:0 0 12px 0'">
    <div class="cfg-section-title" :style.attr="'display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap'">
      <span>房间规则配置（无需重新部署，改完可先预览，满意后保存并重新初始化）</span>
      <label class="check" :style.attr="'font-weight:400'"><input id="rm-room-enabled" ref="enEl" type="checkbox" @change="onToggle"><span>启用房间模型</span></label>
    </div>
    <div class="preset-row" :style.attr="'margin-top:8px'">
      <span class="card-note" :style.attr="'align-self:center'">快捷预设：</span>
      <button id="rm-preset-rm" type="button" class="btn-sm" @click="rooms.applyPreset('std_rm', 'rm')">标准 -RM 模式（FRMW · 如 R972）</button>
      <button id="rm-preset-r-code" type="button" class="btn-sm" @click="rooms.applyPreset('dash_r_code', 'rm')">-R- 编码模式（FRMW · 如 UJA10·30001）</button>
    </div>
    <div class="form-grid" :style.attr="'margin-top:8px'">
      <label for="rm-room-keywords">房间名称关键字</label><input id="rm-room-keywords" ref="kwEl" type="text" placeholder="如 -RM、-R-（多个用逗号隔开）" :disabled="off">
      <label for="rm-room-noun">房间节点类型</label><input id="rm-room-noun" ref="nounEl" type="text" list="cfg-room-noun-list" placeholder="如 FRMW、SBFR" :disabled="off">
      <label for="rm-room-panel-depth">面板搜索层数</label><input id="rm-room-panel-depth" ref="depthEl" type="number" min="1" max="8" placeholder="1~8，如 2" :disabled="off">
      <label for="rm-room-extract-rule">房间号提取正则</label><input id="rm-room-extract-rule" ref="extractEl" type="text" placeholder="留空按 - 分割取最后一段；填正则如 -R-([^-]+) 或 ([A-Z0-9]+·\d+)（有捕获组取第 1 组）" :disabled="off">
      <label for="rm-room-name-rule">房间号命名正则</label><input id="rm-room-name-rule" ref="ruleEl" type="text" placeholder="如 ^[A-Z]\d{3}$ 或 ^[A-Z0-9]+·\d+$；留空表示不校验房间号" :disabled="off">
      <div id="rm-room-note" class="field-msg">{{ p.note }}</div>
    </div>
    <div class="form-actions" :style.attr="'margin-top:8px'">
      <button id="rm-btn-room-preview" type="button" :disabled="off || p.previewing" @click="rooms.previewRules('rm')">预览房间号</button>
      <button id="rm-btn-room-save" type="button" :disabled="p.saving" @click="rooms.saveRulesOnly('rm')">保存房间规则</button>
      <button id="rm-btn-room-save-reinit" type="button" class="primary" :disabled="off || p.saving" @click="rooms.saveAndReinit('rm')">保存并重新初始化房间模型</button>
      <button type="button" class="ghost" @click="rooms.loadRooms(true)">刷新房间数据</button>
      <button id="rm-btn-open-plantui" type="button" class="ghost" @click="rooms.openPlantUiRoom('')">打开 plant-ui 房间树 ↗</button>
      <span id="rm-room-save-msg" :class="p.msgCls" role="status">{{ p.msgText }}</span>
    </div>
    <div id="rm-room-preview" class="cfg-section-box" :class="{ hidden: !p.preview.shown }" :style.attr="'margin-top:10px'">
      <div class="cfg-section-title" :style.attr="'display:flex;justify-content:space-between;align-items:center;gap:8px'">
        <span id="rm-room-preview-summary">{{ p.preview.summary }}</span>
        <button type="button" class="btn-sm ghost" @click="rooms.hidePreview('rm')">收起</button>
      </div>
      <div class="table-scroll short" :style.attr="'max-height:260px'">
        <table class="cfg-drift-table">
          <thead><tr><th>节点名称</th><th>提取的房间号</th><th class="num">面板数</th><th>状态</th></tr></thead>
          <tbody id="rm-room-preview-body">
            <template v-if="p.preview.rows">
              <tr v-for="(r, i) in p.preview.rows" :key="i">
                <td class="cell-mono">{{ r.name }}</td>
                <td class="cell-mono"><template v-if="!r.ok">{{ r.num }}</template><button v-else-if="r.refno" type="button" class="link-btn cell-mono" data-tip="在 plant-ui 房间树中打开" @click="rooms.openPlantUiRoom(r.refno)"><strong>{{ r.num }}</strong> ↗</button><strong v-else>{{ r.num }}</strong></td>
                <td class="num">{{ r.panels }}</td>
                <td><span class="st-pill" :class="r.ok ? 'ok' : 'bad'">{{ r.ok ? '匹配' : r.reason }}</span></td>
              </tr>
              <tr v-if="!p.preview.rows.length"><td colspan="4" class="empty-cell">当前规则没有匹配到任何房间节点，请检查节点类型、关键字或正则表达式</td></tr>
            </template>
          </tbody>
        </table>
      </div>
    </div>
  </div>

  <template v-else>
    <div class="cfg-sub-title">房间</div>
    <div class="preset-row" :style.attr="'margin:6px 0 8px'">
      <span class="card-note" :style.attr="'align-self:center'">快捷预设：</span>
      <button id="cfg-preset-rm" type="button" class="btn-sm" @click="rooms.applyPreset('std_rm', 'cfg')">标准 -RM 模式（FRMW · 如 R972）</button>
      <button id="cfg-preset-r-code" type="button" class="btn-sm" @click="rooms.applyPreset('dash_r_code', 'cfg')">-R- 编码模式（FRMW · 如 UJA10·30001）</button>
    </div>
    <div class="form-grid">
      <label for="cfg-room-enabled">房间开关</label>
      <label class="check"><input id="cfg-room-enabled" ref="enEl" type="checkbox" @change="onToggle"><span>本站点有房间（没有房间的站点关掉）</span></label>
      <label for="cfg-room-keywords">房间名称关键字</label><input id="cfg-room-keywords" ref="kwEl" type="text" placeholder="名称里带这些字的节点算房间，多个用逗号隔开，如 -RM" :disabled="off">
      <label for="cfg-room-noun">房间节点类型</label>
      <input id="cfg-room-noun" ref="nounEl" type="text" list="cfg-room-noun-list" placeholder="如 FRMW、SBFR（留空按后端默认）" :disabled="off">
      <datalist id="cfg-room-noun-list">
        <option value="FRMW"></option>
        <option value="SBFR"></option>
      </datalist>
      <label for="cfg-room-panel-depth">面板搜索层数</label>
      <input id="cfg-room-panel-depth" ref="depthEl" type="number" min="1" max="8" placeholder="面板在房间节点下最多搜几层，如 2（留空按后端默认）" :disabled="off">
      <label for="cfg-room-extract-rule">房间号提取正则</label>
      <input id="cfg-room-extract-rule" ref="extractEl" type="text" placeholder="留空按 - 分割取最后一段；填正则如 -R-([^-]+) 或 ([A-Z0-9]+·\d+)（有捕获组取第 1 组）" :disabled="off">
      <label for="cfg-room-name-rule">房间号命名正则</label>
      <input id="cfg-room-name-rule" ref="ruleEl" type="text" placeholder="如 ^[A-Z]\d{3}$ 或 ^[A-Z0-9]+·\d+$；留空表示不校验房间号" :disabled="off">
      <div id="cfg-room-note" class="field-msg">{{ p.note }}</div>
    </div>
    <div class="form-actions" :style.attr="'margin-top:8px'">
      <button id="btn-room-preview" type="button" :disabled="off || p.previewing" @click="rooms.previewRules('cfg')">预览房间号</button>
      <button id="btn-room-save" type="button" :disabled="p.saving" @click="rooms.saveRulesOnly('cfg')">保存房间规则</button>
      <button id="btn-room-save-reinit" type="button" class="primary" :disabled="off || p.saving" @click="rooms.saveAndReinit('cfg')">保存并重新初始化房间模型</button>
      <span id="cfg-room-save-msg" :class="p.msgCls" role="status">{{ p.msgText }}</span>
    </div>
    <div id="cfg-room-preview" class="cfg-section-box" :class="{ hidden: !p.preview.shown }" :style.attr="'margin-top:10px'">
      <div class="cfg-section-title" :style.attr="'display:flex;justify-content:space-between;align-items:center;gap:8px'">
        <span id="cfg-room-preview-summary">{{ p.preview.summary }}</span>
        <button type="button" class="btn-sm ghost" @click="rooms.hidePreview('cfg')">收起</button>
      </div>
      <div class="table-scroll short" :style.attr="'max-height:260px'">
        <table class="cfg-drift-table">
          <thead><tr><th>节点名称</th><th>提取的房间号</th><th class="num">面板数</th><th>状态</th></tr></thead>
          <tbody id="cfg-room-preview-body">
            <template v-if="p.preview.rows">
              <tr v-for="(r, i) in p.preview.rows" :key="i">
                <td class="cell-mono">{{ r.name }}</td>
                <td class="cell-mono"><template v-if="!r.ok">{{ r.num }}</template><button v-else-if="r.refno" type="button" class="link-btn cell-mono" data-tip="在 plant-ui 房间树中打开" @click="rooms.openPlantUiRoom(r.refno)"><strong>{{ r.num }}</strong> ↗</button><strong v-else>{{ r.num }}</strong></td>
                <td class="num">{{ r.panels }}</td>
                <td><span class="st-pill" :class="r.ok ? 'ok' : 'bad'">{{ r.ok ? '匹配' : r.reason }}</span></td>
              </tr>
              <tr v-if="!p.preview.rows.length"><td colspan="4" class="empty-cell">当前规则没有匹配到任何房间节点，请检查节点类型、关键字或正则表达式</td></tr>
            </template>
          </tbody>
        </table>
      </div>
    </div>
  </template>
</template>
