<script setup lang="ts">
// 「版本与升级」弹窗（旧的 #svc-upgrade-modal）。逻辑在 upgradeStore，这里画弹窗、读写输入框。
//
// 输入框的值以页面上的为准，不用 v-model（契约 C10）：挂上去时把读写函数登记给 upgradeStore，它要用时现读、要改时立刻写。
// 升级密钥只在密码框和 upgradeStore 的内存里，不绑任何状态。
import { computed, nextTick, onMounted, ref, watch } from 'vue';
import { vCheckedAttr } from '../components/common/checkedAttr';
import ModalFrame from '../components/common/ModalFrame.vue';
import { vSelectValue } from '../components/common/selectValue';
import AppIcon from '../components/icons/AppIcon.vue';
import { hostOf } from '../domain/core.js';
import { useFleetStore } from '../stores/fleetStore';
import { useUpgradeStore, type UpgradeFormValues } from '../stores/upgradeStore';

const up = useUpgradeStore();
const fleet = useFleetStore();
const v = up.view;
const cmp = computed(() => up.cmpSelect);
const serverTip = computed(() => '现在管的是 ' + (fleet.activeBase ? hostOf(fleet.activeBase) : '当前面板 ' + fleet.pageHost));
const tone = (t: string): string => 'v' + (t ? ' ' + t : '');

const keyEl = ref<HTMLInputElement | null>(null);
const pathEl = ref<HTMLInputElement | null>(null);
const incAgentEl = ref<HTMLInputElement | null>(null);
const allowStorageEl = ref<HTMLInputElement | null>(null);
const overwriteEl = ref<HTMLInputElement | null>(null);
const ignoreEl = ref<HTMLInputElement | null>(null);
const autoStartEl = ref<HTMLInputElement | null>(null);
const forceStopEl = ref<HTMLInputElement | null>(null);
const fileSingleEl = ref<HTMLInputElement | null>(null);
const fileDirEl = ref<HTMLInputElement | null>(null);
const fileRelEl = ref<HTMLInputElement | null>(null);
const logsEl = ref<HTMLElement | null>(null);

const CHECKS: Array<[keyof UpgradeFormValues, typeof incAgentEl]> = [
  ['incAgent', incAgentEl], ['allowStorage', allowStorageEl], ['overwrite', overwriteEl], ['ignoreUnhealthy', ignoreEl],
  ['autoStart', autoStartEl], ['forceStop', forceStopEl]
];
function read(): UpgradeFormValues {
  const out: Record<string, unknown> = {
    key: keyEl.value ? keyEl.value.value : '',
    serverPath: pathEl.value ? pathEl.value.value : ''
  };
  for (const [k, r] of CHECKS) out[k] = !!(r.value && r.value.checked);
  return out as unknown as UpgradeFormValues;
}
function write(vals: Partial<UpgradeFormValues>): void {
  if ('key' in vals && keyEl.value) keyEl.value.value = String(vals.key ?? '');
  if ('serverPath' in vals && pathEl.value) pathEl.value.value = String(vals.serverPath ?? '');
  for (const [k, r] of CHECKS) if (k in vals && r.value) r.value.checked = !!vals[k];
}
onMounted(() => up.bindUpgradeForm({ read, write }));

watch(() => v.keyFocusSeq, () => { if (keyEl.value) keyEl.value.focus(); });
watch(() => v.logSeq, () => {
  void nextTick(() => {
    if (logsEl.value) logsEl.value.scrollTop = logsEl.value.scrollHeight;
  });
});

// 两个下拉框选的是入口（添加、导入）或正忙着不让换：下拉框回到原来那一项
function onTargetChange(e: Event): void {
  const sel = e.target as HTMLSelectElement;
  if (!up.onModalTargetServerChange(sel.value)) sel.value = fleet.activeBase;
}
function onPeerChange(e: Event): void {
  const sel = e.target as HTMLSelectElement;
  if (!up.onCompareServerChange(sel.value)) sel.value = cmp.value.value;
}

// 选了文件或目录：交给 upgradeStore 算好以后清掉这次的选择，再选同一个也会触发
async function picked(e: Event, take: (files: FileList | null) => Promise<void>): Promise<void> {
  const inp = e.target as HTMLInputElement;
  try {
    await take(inp.files);
  } finally {
    inp.value = '';
  }
}
</script>

<template>
  <ModalFrame id="svc-upgrade-modal" labelledby="up-modal-title" size="modal-xl" @close="up.closeUpgradeModal()">
    <div class="modal-head">
      <h2 id="up-modal-title">版本对比与推送升级</h2>
      <div class="modal-head-tools">
        <div id="up-svc-tabs" class="seg-tabs" role="group" aria-label="服务">
          <button v-for="t in v.tabs" :key="t.svc" type="button" class="seg-btn" :class="{ active: t.active }" :data-svc="t.svc" :aria-pressed="t.pressed ?? undefined" :data-tip="t.tip ?? undefined" @click="up.switchUpgradeSvc(t.svc)">{{ t.title }}<span v-if="t.dot" class="seg-dot" aria-hidden="true"></span></button>
        </div>
        <button class="icon-btn" aria-label="关闭" @click="up.closeUpgradeModal()"><AppIcon name="x" /></button>
      </div>
    </div>
    <div class="modal-body">
      <div id="up-srv-bar" class="up-srv-bar">
        <div class="up-srv-item">
          <label for="up-target-srv-select">目标服务器（待升级）</label>
          <div class="select-wrap cmp-srv-wrap" :data-tip="serverTip">
            <select id="up-target-srv-select" v-select-value="fleet.activeBase" aria-label="当前要升级的目标服务器" @change="onTargetChange">
              <option value="">当前面板 ({{ fleet.pageHost }})</option>
              <option v-for="s in fleet.serverChoices" :key="s.base" :value="s.base">{{ s.label }}</option>
              <option value="__add__">+ 指定服务器 IP…</option>
              <option value="__import__">+ 粘贴分享链接导入…</option>
            </select>
          </div>
        </div>
        <div id="up-peer-wrap" class="up-srv-item" :class="{ hidden: v.peerHidden }">
          <label for="up-peer-select">对比参考</label>
          <div class="select-wrap cmp-srv-wrap" :data-tip="cmp.peerTip">
            <select id="up-peer-select" v-select-value="cmp.value" aria-label="对比其他服务器版本" @change="onPeerChange">
              <option v-for="o in cmp.options" :key="o.value" :value="o.value">{{ o.label }}</option>
            </select>
          </div>
        </div>
      </div>
      <div id="up-site-note" class="field-msg" :class="{ hidden: !up.siteNote }" role="note">{{ up.siteNote }}</div>

      <div id="up-diff-banner" :class="v.banner.cls" role="status">
        <template v-if="v.banner.rich"><span><strong>{{ v.banner.strong }}</strong> — {{ v.banner.summary }}</span><button v-if="v.banner.switchHost" type="button" class="btn-sm primary" @click="up.switchToPeerServerUpgrade()">切到 {{ v.banner.switchHost }} 执行升级 →</button></template>
        <template v-else>{{ v.banner.text }}</template>
      </div>

      <div id="up-key-row" class="up-key-box">
        <div class="up-key-row">
          <label for="up-key-input">升级密钥</label>
          <input id="up-key-input" ref="keyEl" type="password" placeholder="64 位十六进制升级密钥（仅存当前内存，不写入 localStorage）" autocomplete="off" spellcheck="false" @input="up.onUpgradeKeyInput()">
        </div>
        <div id="up-key-status" :class="v.keyCls" role="status">{{ v.keyText }}</div>
      </div>

      <div class="cmp-grid">
        <div class="cmp-card">
          <h4><span id="up-cur-title">{{ v.curTitle }}</span><span id="up-cur-tag" class="tag-pill">{{ v.curTag }}</span></h4>
          <div class="cmp-kv">
            <span class="k">版本号</span><span id="up-cur-ver" class="v">{{ v.curVer }}</span>
            <span class="k">构建 / Commit</span><span id="up-cur-build" class="v">{{ v.curBuild }}</span>
            <span class="k">目标路径</span><span id="up-cur-path" class="v">{{ v.curPath }}</span>
            <span class="k">文件大小</span><span id="up-cur-bytes" class="v">{{ v.curBytes }}</span>
            <span class="k">时间</span><span id="up-cur-time" class="v">{{ v.curTime }}</span>
            <span class="k">SHA-256</span><span id="up-cur-sha" class="v">{{ v.curSha }}</span>
          </div>
        </div>
        <div class="cmp-card">
          <h4><span id="up-new-title">{{ v.newTitle }}</span><span id="up-new-tag" class="tag-pill">{{ v.newTag }}</span></h4>
          <div class="cmp-kv">
            <span class="k">版本号</span><span id="up-new-ver" :class="tone(v.newVer.tone)">{{ v.newVer.text }}</span>
            <span class="k">构建 / Commit</span><span id="up-new-build" :class="tone(v.newBuild.tone)">{{ v.newBuild.text }}</span>
            <span class="k">来源</span><span id="up-new-path" class="v">{{ v.newPath }}</span>
            <span class="k">文件大小</span><span id="up-new-bytes" :class="tone(v.newBytes.tone)">{{ v.newBytes.text }}</span>
            <span class="k">时间</span><span id="up-new-time" class="v">{{ v.newTime }}</span>
            <span class="k">SHA-256</span><span id="up-new-sha" :class="tone(v.newSha.tone)">{{ v.newSha.text }}</span>
          </div>
        </div>
      </div>

      <div class="up-source">
        <div id="up-source-title" class="up-source-title">{{ v.sourceTitle }}</div>
        <div class="up-row">
          <input id="up-file-single" ref="fileSingleEl" type="file" class="hidden" accept=".exe,.zip" @change="picked($event, up.onPickSingleUpgradeFile)">
          <input id="up-file-dir" ref="fileDirEl" type="file" class="hidden" webkitdirectory multiple @change="picked($event, up.onPickFrontendDir)">
          <input id="up-file-release-dir" ref="fileRelEl" type="file" class="hidden" webkitdirectory multiple @change="picked($event, up.onPickReleaseDir)">
          <button id="btn-pick-file" type="button" :class="{ hidden: v.pickHidden }" @click="fileSingleEl && fileSingleEl.click()">{{ v.pickText }}</button>
          <button id="btn-pick-fedir" type="button" :class="{ hidden: v.feHidden }" @click="fileDirEl && fileDirEl.click()">选择前端 www / dist 目录</button>
          <button id="btn-pick-reldir" type="button" :class="{ hidden: v.relHidden }" @click="fileRelEl && fileRelEl.click()">选择整包发布目录（含 release.json）</button>
          <button id="btn-clear-stage" type="button" class="ghost" :class="{ hidden: v.clearHidden }" @click="up.clearServiceStage()">清除暂存</button>
        </div>
        <div id="up-local-pick-note" class="field-msg">{{ v.pickNote }}</div>
        <div id="up-server-path-row" class="up-row" :class="{ hidden: v.pathRowHidden }">
          <input id="up-server-path" ref="pathEl" type="text" aria-label="服务器上的路径" placeholder="或填服务器上的文件或发布包目录，如 D:\releases\...\bin\aios-database.exe">
          <button type="button" @click="up.compareServerPath(false)">路径对比</button>
          <button type="button" @click="up.compareServerPath(true)">从服务器路径暂存</button>
        </div>
      </div>

      <div id="up-release-extra" class="up-source" :class="{ hidden: v.releaseExtraHidden }">
        <div class="up-source-title">整包升级选项与历史记录（/v1/upgrade/*）</div>
        <div class="up-row">
          <label class="check"><input id="up-rel-inc-agent" ref="incAgentEl" v-checked-attr="true" type="checkbox"><span>附带升级无界面代理（deploy-dash-agent）</span></label>
          <label class="check"><input id="up-rel-allow-storage" ref="allowStorageEl" type="checkbox"><span>允许库版本变更（需重建库）</span></label>
          <label class="check"><input id="up-rel-overwrite" ref="overwriteEl" type="checkbox"><span>覆盖本机改过的文件</span></label>
          <label class="check"><input id="up-rel-ignore-unhealthy" ref="ignoreEl" type="checkbox"><span>忽略升级前异常服务</span></label>
        </div>
        <div id="up-history-box" class="field-msg">
          <div v-for="(r, i) in v.historyRows" :key="i"><span class="cell-mono">{{ r.when }}</span> · <strong>{{ r.outcome }}</strong> · {{ r.ver }} · {{ r.message }}</div>
          <template v-if="!v.historyRows.length">{{ v.historyText }}</template>
        </div>
      </div>

      <div id="up-progress-wrap" :class="{ hidden: v.progressHidden }">
        <div class="up-progress-head"><span id="up-progress-text">{{ v.progressText }}</span><span id="up-progress-pct" class="num">{{ v.progressPct }}</span></div>
        <div class="up-progress-bar"><div id="up-progress-fill" class="up-progress-fill" :style="v.progressWidth ? { width: v.progressWidth } : undefined"></div></div>
      </div>

      <div id="up-logs" ref="logsEl" class="log-scroll" :class="{ hidden: v.logsHidden }" tabindex="0" aria-label="升级过程">{{ v.logs }}</div>
    </div>
    <div class="modal-foot">
      <div class="grow">
        <button id="btn-up-rollback" type="button" class="danger" :class="{ hidden: v.rbHidden }" :disabled="v.rbDisabled" :data-tip="v.rbTip ?? undefined" @click="up.rollbackServiceVersion()"><AppIcon name="undo" cls="sm" />回滚上一版…</button>
        <label class="check"><input id="up-auto-start" ref="autoStartEl" v-checked-attr="true" type="checkbox"><span>替换后启动并校验</span></label>
        <label class="check"><input id="up-force-stop" ref="forceStopEl" type="checkbox"><span>若忙则强制停止</span></label>
      </div>
      <button type="button" @click="up.closeUpgradeModal()">关闭</button>
      <button id="btn-up-stage-only" type="button" :class="{ hidden: v.stageHidden }" :disabled="v.stageDisabled" @click="up.pushSelectedToStage()">仅推送暂存</button>
      <button id="btn-up-apply" type="button" class="primary" :disabled="v.applyDisabled" @click="up.pushAndUpgradeSelected()">{{ v.applyText }}</button>
    </div>
  </ModalFrame>
</template>
