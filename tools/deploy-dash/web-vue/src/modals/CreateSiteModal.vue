<script setup lang="ts">
import ResourcePanel from '../views/ResourcePanel.vue';
// 创建站点向导（旧的 #site-modal）。逻辑在 siteStore，这里画弹窗、读写输入框。
//
// 输入框的值以页面上的为准，不用 v-model（契约 C10）：挂上去时把读写函数登记给 siteStore，它要用时现读、要改时立刻写。
import { nextTick, onMounted, ref, watch } from 'vue';
import { vCheckedAttr } from '../components/common/checkedAttr';
import ModalFrame from '../components/common/ModalFrame.vue';
import { vSelectValue } from '../components/common/selectValue';
import AppIcon from '../components/icons/AppIcon.vue';
import { useSiteStore, type SiteFormValues } from '../stores/siteStore';

const site = useSiteStore();
const v = site.view;

const targetHostEl = ref<HTMLInputElement | null>(null);
const targetTokenEl = ref<HTMLInputElement | null>(null);
const e3dRootEl = ref<HTMLInputElement | null>(null);
const nameEl = ref<HTMLInputElement | null>(null);
const dirEl = ref<HTMLInputElement | null>(null);
const codeEl = ref<HTMLInputElement | null>(null);
const versionEl = ref<HTMLSelectElement | null>(null);
const mdbEl = ref<HTMLInputElement | null>(null);
const loopbackEl = ref<HTMLSelectElement | null>(null);
const dbHostEl = ref<HTMLInputElement | null>(null);
const dbUserEl = ref<HTMLInputElement | null>(null);
const dbPassEl = ref<HTMLInputElement | null>(null);
const portDbEl = ref<HTMLInputElement | null>(null);
const portBeEl = ref<HTMLInputElement | null>(null);
const portRsEl = ref<HTMLInputElement | null>(null);
const portFeEl = ref<HTMLInputElement | null>(null);
const roomEl = ref<HTMLInputElement | null>(null);
const doneCmdEl = ref<HTMLTextAreaElement | null>(null);
const doneBtn = ref<HTMLButtonElement | null>(null);

const TEXT: Array<[Exclude<keyof SiteFormValues, 'roomEnabled' | 'version'>, typeof targetHostEl | typeof versionEl | typeof doneCmdEl]> = [
  ['targetHost', targetHostEl], ['targetToken', targetTokenEl], ['e3dRoot', e3dRootEl], ['name', nameEl], ['dir', dirEl], ['code', codeEl],
  ['mdb', mdbEl], ['loopback', loopbackEl], ['dbHost', dbHostEl], ['dbUser', dbUserEl], ['dbPass', dbPassEl],
  ['portDb', portDbEl], ['portBe', portBeEl], ['portRs', portRsEl], ['portFe', portFeEl], ['doneCmd', doneCmdEl]
];

function read(): SiteFormValues {
  const out: Record<string, unknown> = {};
  for (const [k, r] of TEXT) out[k] = r.value ? r.value.value : '';
  out.version = versionEl.value ? versionEl.value.value : '';
  out.roomEnabled = roomEl.value ? roomEl.value.checked : true;
  return out as unknown as SiteFormValues;
}
function write(vals: Partial<Record<keyof SiteFormValues, unknown>>): void {
  for (const [k, r] of TEXT) if (k in vals && r.value) r.value.value = String(vals[k] ?? '');
  if ('roomEnabled' in vals && roomEl.value) roomEl.value.checked = !!vals.roomEnabled;
  if ('version' in vals && versionEl.value) {
    const sel = versionEl.value;
    const want = String(vals.version ?? '');
    // 还没有这一项（刚追加进选项、还没画出来）：画出来以后再选
    if ([...sel.options].some((o) => o.value === want)) sel.value = want;
    else void nextTick(() => { sel.value = want; });
  }
}
onMounted(() => site.bindSiteForm({ read, write }));

watch(() => v.doneFocusSeq, () => { void nextTick(() => doneBtn.value && doneBtn.value.focus()); });
watch(() => v.doneSelectSeq, () => {
  if (!doneCmdEl.value) return;
  doneCmdEl.value.focus();
  doneCmdEl.value.select();
});

const pickVal = (e: Event): string => (e.target as HTMLSelectElement).value;
function selectAll(e: Event): void {
  (e.target as HTMLTextAreaElement).select();
}
</script>

<template>
  <ModalFrame id="site-modal" labelledby="site-modal-title" size="modal-lg" :class="{ gated: v.gated, 'mode-new': v.modeNew, busy: v.busy }" @close="site.closeSiteModal()">
    <div class="modal-head">
      <h2 id="site-modal-title">{{ v.guided ? (v.review || v.busy ? '③ 确认并启动站点' : '② 配置工程') : v.heading }}</h2>
      <button class="icon-btn" aria-label="关闭" @click="site.closeSiteModal()"><AppIcon name="x" /></button>
    </div>
    <div class="modal-body">
      <p id="site-modal-desc" class="modal-desc" :class="{ hidden: v.descHidden }">{{ v.guided && !v.review && !v.busy ? '填写本机存放工程的上级目录，点「检测目录」。版本影响工程读取，MDB 决定可用的数据库集合，工程代号请填数字。' : v.desc }}</p>
      <div v-if="v.guided && v.review && !v.busy" class="site-review" role="status">{{ v.review }}</div>
      <div class="preset-row" :class="{ hidden: v.guided }">
        <button id="preset-local" type="button" class="btn-sm" @click="site.applySitePreset('local')">默认站点 · 本机 IP · 8009 / 8022 / 9098 / 3100</button>
        <button id="preset-net" type="button" class="btn-sm" @click="site.applySitePreset('net')">网络站点 · 0.0.0.0 · 允许外部访问</button>
      </div>
      <div class="form-grid" :inert="v.guided && (v.createBusy || v.loadingDefaults)" :class="{ hidden: !!v.review, 'guided-site': v.guided, 'show-advanced': v.advanced }">
        <label for="site-target-host">目标服务器</label>
        <div class="field-row">
          <input id="site-target-host" ref="targetHostEl" type="text" placeholder="留空就是当前面板；或填 IP，如 192.168.1.20:8600">
          <button type="button" @click="site.connectSiteTarget()">连接并读取</button>
        </div>
        <label for="site-target-token">目标令牌（可选）</label><input id="site-target-token" ref="targetTokenEl" type="password" placeholder="仅查看时若对方开了 --no-auth 可留空；写操作仍需令牌且跨域禁用 CORS" autocomplete="off">
        <div id="site-target-msg" :class="v.targetMsgCls" role="status">{{ v.targetMsgText }}</div>
        <label for="site-e3d-root">E3D 根目录</label>
        <div class="field-row">
          <input id="site-e3d-root" ref="e3dRootEl" type="text" placeholder="如 D:\AVEVA\Projects\E3D3.1 或 \\服务器\共享\E3D" @change="site.loadSiteProjects()">
          <button type="button" @click="site.probeSitePath()">检测目录</button>
        </div>
        <div id="site-probe-msg" :class="v.probeMsgCls" role="status">{{ v.probeMsgText }}</div>
        <label for="site-name">工程名称</label>
        <div class="field-row">
          <input id="site-name" ref="nameEl" type="text" placeholder="如 AvevaPlantSample" @change="site.onSiteProjectEdited()">
          <div id="site-name-pick-wrap" class="select-wrap pick-wrap" :class="{ hidden: v.namePick.hidden }"><select id="site-name-pick" v-select-value="v.namePick.value" aria-label="从 E3D 根目录里选工程" @change="site.pickSiteProject(pickVal($event))"><option v-for="[val, label] in v.namePick.items" :key="val" :value="val">{{ label }}</option></select></div>
        </div>
        <div id="site-name-msg" class="field-msg">{{ v.nameMsg }}</div>
        <label for="site-dir">工程子目录（可选）</label><input id="site-dir" ref="dirEl" type="text" placeholder="留空表示直接使用 E3D 根目录" @change="site.onSiteProjectEdited()">
        <label for="site-code">工程代号</label><input id="site-code" ref="codeEl" type="text" placeholder="如 9002">
        <label for="site-version">E3D 版本</label>
        <div class="select-wrap"><select id="site-version" ref="versionEl"><option v-for="ver in v.versionOpts" :key="ver" :value="ver">{{ ver }}</option></select></div>
        <label for="site-mdb">MDB 名称</label>
        <div class="field-row">
          <input id="site-mdb" ref="mdbEl" type="text" placeholder="如 ALL" @change="site.syncSiteMdbPick()">
          <div id="site-mdb-pick-wrap" class="select-wrap pick-wrap" :class="{ hidden: v.mdbPick.hidden }"><select id="site-mdb-pick" v-select-value="v.mdbPick.value" aria-label="从工程的系统库里选 MDB" @change="site.pickSiteMdb(pickVal($event))"><option v-for="[val, label] in v.mdbPick.items" :key="val" :value="val">{{ label }}</option></select></div>
        </div>
        <div id="site-mdb-msg" :class="v.mdbMsgCls" role="status">{{ v.mdbMsgText }}</div>
        <button v-if="v.guided" type="button" class="guided-advanced" :aria-expanded="v.advanced" @click="v.advanced = !v.advanced">{{ v.advanced ? '收起' : '展开' }}高级设置 · 网络、数据库及端口</button>
        <p v-if="v.guided" class="guided-help">默认允许本机和外网访问工程服务。外部连接需有可达地址和授权，公网请通过受控网关或 VPN。数据库保持本机连接，无需开放数据库端口。</p>
        <label for="site-loopback">访问范围</label>
        <div class="select-wrap"><select id="site-loopback" ref="loopbackEl"><option value="true">只有本机（127.0.0.1）</option><option value="false">本机和外网（全部网卡）</option></select></div>
        <label for="site-db-host">数据库 IP</label><input id="site-db-host" ref="dbHostEl" @change="site.refreshResources()" type="text" :placeholder="v.placeholders.dbHost">
        <label for="site-db-user">数据库用户名</label><input id="site-db-user" ref="dbUserEl" type="text" :placeholder="v.placeholders.dbUser">
        <label for="site-db-pass">数据库密码</label><input id="site-db-pass" ref="dbPassEl" type="password" autocomplete="new-password" :placeholder="v.placeholders.dbPass">
        <label id="site-ports-label">服务端口</label>
        <div class="port-grid" role="group" aria-labelledby="site-ports-label">
          <input id="site-port-db" ref="portDbEl" type="number" min="1" max="65535" aria-label="数据库端口" data-tip="数据库端口" placeholder="数据库 8009">
          <input id="site-port-be" ref="portBeEl" type="number" min="1" max="65535" aria-label="后端端口" data-tip="后端端口" placeholder="后端 8022">
          <input id="site-port-rs" ref="portRsEl" type="number" min="1" max="65535" aria-label="rs-server 端口" data-tip="rs-server 端口" placeholder="rs 9098">
          <input id="site-port-fe" ref="portFeEl" type="number" min="1" max="65535" aria-label="前端端口" data-tip="前端端口" placeholder="前端 3100">
        </div>
        <div v-if="v.guided" class="guided-help">从左到右依次是数据库、模型后端、rs-server（Plant UI）、前端（plant3d-web）。更改端口后请从面板重新打开网页。</div>
        <label id="site-room-wrap" class="check" :aria-disabled="v.roomOff ? 'true' : undefined" :data-tip="v.roomTip || undefined"><input id="site-room-enabled" ref="roomEl" v-checked-attr="true" type="checkbox"><span>本站点有房间（没有房间的站点不勾，后端就不建房间模型）</span></label>
      </div>
      <ResourcePanel v-if="!v.review && !v.busy && v.gateHidden" :form="site.resourceState"
        :disabled="v.createBusy || v.loadingDefaults" @refresh="site.refreshResources()" />
      <div id="site-gate" class="cfg-alert site-gate" :class="{ hidden: v.gateHidden }" role="status">
        <AppIcon name="alert" cls="sm" />
        <div class="site-gate-main">
          <strong id="site-gate-title">{{ v.gateTitle }}</strong>
          <span id="site-gate-text">{{ v.gateText }}</span>
          <div class="site-gate-acts">
            <button id="site-gate-config" type="button" class="btn-sm" :class="{ hidden: v.gateConfigHidden }" @click="site.siteGateGoConfig()">去设置</button>
            <button type="button" class="btn-sm" @click="site.siteGateGoImport()">连接 / 导入站点…</button>
          </div>
        </div>
      </div>
      <div id="site-job" class="site-job" :class="{ hidden: v.jobHidden }">
        <div class="up-progress-head"><span id="site-job-text">{{ v.jobText }}</span><span id="site-job-count" class="num">{{ v.jobCount }}</span></div>
        <div class="up-progress-bar"><div id="site-job-fill" class="up-progress-fill" :style="{ width: v.jobFill }"></div></div>
        <div id="site-job-note" class="field-msg" role="status">{{ v.jobNote }}</div>
      </div>
      <div id="site-done" class="site-done" :class="{ hidden: v.doneHidden }">
        <strong id="site-done-title">{{ v.doneTitle }}</strong>
        <span>这个站点监听全部网卡。别的机器要访问它，还得在那台服务器的防火墙里放行这三个端口：<b id="site-done-ports">{{ v.donePorts }}</b>。面板不代办这一步（要管理员权限）：在那台服务器上用管理员身份打开命令提示符，运行下面这一条。</span>
        <textarea id="site-done-cmd" ref="doneCmdEl" class="share-textarea site-done-cmd" rows="3" readonly aria-label="放行这三个端口的命令" @click="selectAll"></textarea>
        <div><button type="button" @click="site.copySiteFwCommand()">复制命令</button></div>
        <span class="field-msg">桌面版 Windows 在服务第一次启动时可能自己弹窗问要不要放行，点「允许」也行；服务器版一般不弹窗、直接拦。只在那台服务器本机上用就不用放行。</span>
      </div>
      <div id="site-msg" :class="v.msgCls" role="status">{{ v.msgText }}</div>
    </div>
    <div class="modal-foot">
      <button v-if="v.guided && v.review && !v.busy" type="button" :disabled="v.createBusy" @click="v.review = ''">上一步</button>
      <button id="btn-cancel-site-job" :class="{ hidden: v.cancelJobHidden }" :aria-disabled="v.cancelOff ? 'true' : undefined" :data-tip="v.cancelTip || undefined" @click="site.cancelSiteCreate()">取消新建</button>
      <button id="btn-close-site" :class="{ hidden: v.closeHidden }" @click="site.closeSiteModal()">{{ v.closeText }}</button>
      <button id="btn-create-site" class="primary" :class="{ hidden: v.createHidden }" :disabled="v.createBusy || v.loadingDefaults" :aria-disabled="v.createOff ? 'true' : undefined" :data-tip="v.createTip || undefined" @click="site.createAndStartSite()">{{ v.guided && !v.review ? '下一步 · 核对配置' : v.createText }}</button>
      <button id="btn-site-done" ref="doneBtn" class="primary" :class="{ hidden: v.siteDoneHidden }" @click="site.closeSiteModal()">完成</button>
    </div>
  </ModalFrame>
</template>
