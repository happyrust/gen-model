<script setup lang="ts">
// 快速同步 / 导入服务器站点：粘贴分享链接、口令或地址，解析、探测，勾选后导入。接替旧的 #site-import-modal，逻辑在 fleetStore。
//
// 输入框的值以页面上的为准（契约 C10）：每次 input 事件把它交给 fleetStore，要改时由 inputFill 写进来。
// 粘贴的内容和解析出的站点名、备注、地址都是别人给的，只用模板插值显示。
import { computed, ref, watch } from 'vue';
import { vCheckedAttr } from '../components/common/checkedAttr';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { hostOf } from '../domain/core.js';
import { maskTokenPreview } from '../domain/servers.js';
import { useFleetStore } from '../stores/fleetStore';

const fleet = useFleetStore();
const im = fleet.importForm;
const inputEl = ref<HTMLTextAreaElement | null>(null);
const switchEl = ref<HTMLInputElement | null>(null);
const picked = computed(() => fleet.importPicked.size);

watch(() => im.inputFill.seq, () => { if (inputEl.value) inputEl.value.value = im.inputFill.value; }, { flush: 'sync' });
// 地址栏带来的分享内容：输入框里那句来历整句选中。旧实现先把焦点落到「导入选中站点」再 select()，
// Chrome 会把焦点带回输入框。弹窗落焦点在下一个微任务里，这里放到它后面，并明写 focus()，结果和旧页面在 Chrome 里一样
watch(() => im.selectSeq, () => {
  setTimeout(() => {
    if (!inputEl.value) return;
    inputEl.value.focus();
    inputEl.value.select();
  }, 0);
});

function onInput(e: Event): void {
  fleet.onImportInput((e.target as HTMLTextAreaElement).value);
}
function onPick(e: Event): void {
  const cb = (e.target as Element).closest<HTMLInputElement>('[data-imp-idx]');
  if (cb) fleet.setImportPicked(Number(cb.dataset.impIdx), cb.checked);
}
function confirm(): void {
  fleet.confirmImportSites(switchEl.value ? switchEl.value.checked : true);
}
</script>

<template>
  <ModalFrame id="site-import-modal" labelledby="site-import-title" size="modal-lg" @close="fleet.closeImportSitesModal()">
    <div class="modal-head">
      <h2 id="site-import-title">快速同步 / 导入服务器站点</h2>
      <div class="modal-head-tools">
        <button type="button" class="btn-sm" @click="fleet.switchImportToManual()"><AppIcon name="plus" cls="sm" />手动填单台 IP…</button>
        <button class="icon-btn" aria-label="关闭" @click="fleet.closeImportSitesModal()"><AppIcon name="x" /></button>
      </div>
    </div>
    <div class="modal-body">
      <div class="share-top-bar">
        <span class="modal-desc">粘贴同事发来的分享链接、口令或带令牌地址，自动解析并检测连通性后一键加入左侧站点列表。</span>
      </div>
      <textarea id="site-import-input" ref="inputEl" class="share-textarea" rows="3" aria-label="分享链接或站点配置输入" placeholder="支持粘贴：&#10;1) 面板分享链接 http://127.0.0.1:8600/#import=… 或口令 aios-site://…&#10;2) 单台服务器链接 http://192.168.1.20:8600/#token=… 或每行一条 IP:端口" @input="onInput"></textarea>
      <div id="site-import-msg" :class="im.msgCls" role="status">{{ im.msgText }}</div>
      <div id="site-import-preview" class="share-list" :class="{ hidden: !im.items.length }" role="group" aria-label="待导入站点预览" @change="onPick">
        <label v-for="(it, idx) in im.items" :key="im.itemsSeq + ':' + idx" class="share-row"><input v-checked-attr="it.checked0" type="checkbox" :data-imp-idx="idx"><span class="share-row-main"><span class="share-row-title"><span>{{ it.name || hostOf(it.base) }}</span><span :class="['st-pill', it.pillCls]">{{ it.actionLabel }}</span><span class="share-tok-tag">{{ maskTokenPreview(it.token) }}</span></span><span class="share-row-sub">{{ it.base }}{{ it.note ? ' · ' + it.note : '' }}</span><span class="share-row-tags"><span :id="'imp-probe-' + idx" :class="['share-probe', it.probeTone]">{{ it.probeText || '正在检测连通…' }}</span></span></span></label>
      </div>
    </div>
    <div class="modal-foot">
      <div class="grow">
        <label class="check"><input id="site-import-switch" ref="switchEl" v-checked-attr="true" type="checkbox"><span>导入后立即切换到目标站点</span></label>
      </div>
      <button id="btn-import-reprobe" type="button" :class="{ hidden: !im.items.length }" @click="fleet.probeImportCandidates()">重测连通</button>
      <button type="button" @click="fleet.closeImportSitesModal()">取消</button>
      <button id="btn-site-import-confirm" type="button" class="primary" :disabled="!picked" @click="confirm">{{ picked ? `导入选中站点（${picked} 台）` : '导入选中站点' }}</button>
    </div>
  </ModalFrame>
</template>
