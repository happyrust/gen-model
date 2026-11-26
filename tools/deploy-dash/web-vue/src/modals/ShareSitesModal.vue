<script setup lang="ts">
// 分享服务器站点配置：勾几台服务器，生成客户机导入链接和通用口令。接替旧的 #site-share-modal，逻辑在 fleetStore。
//
// 三个输入的值以页面上的为准（契约 C10）：fleetStore 要用时由这里登记的 reader 现读，要改地址框时由 selfHostFill 写进来。
// 清单里的站点名、备注、地址只用模板插值显示。
import { onMounted, ref, watch } from 'vue';
import { vCheckedAttr } from '../components/common/checkedAttr';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { useFleetStore } from '../stores/fleetStore';

const fleet = useFleetStore();
const s = fleet.shareForm;
const selfEl = ref<HTMLInputElement | null>(null);
const tokEl = ref<HTMLInputElement | null>(null);
const originEl = ref<HTMLInputElement | null>(null);
const outEl = ref<HTMLInputElement | null>(null);

onMounted(() => {
  fleet.bindShareInputs(() => ({
    selfHost: selfEl.value ? selfEl.value.value : '',
    withToken: tokEl.value ? tokEl.value.checked : true,
    clientOrigin: originEl.value ? originEl.value.value : ''
  }));
});
// 地址框要立刻写好：写完接着就会被读去算链接
watch(() => s.selfHostFill.seq, () => { if (selfEl.value) selfEl.value.value = s.selfHostFill.value; }, { flush: 'sync' });
// 复制不了：链接框里换成要复制的内容以后全选，让人自己按 Ctrl+C
watch(() => s.selectOutSeq, () => {
  if (!outEl.value) return;
  outEl.value.focus();
  outEl.value.select();
}, { flush: 'post' });

function onPick(e: Event): void {
  const cb = (e.target as Element).closest<HTMLInputElement>('[data-share-key]');
  if (cb) fleet.setSharePicked(cb.dataset.shareKey || '', cb.checked);
}
function onChip(e: Event): void {
  const chip = (e.target as Element).closest<HTMLElement>('[data-lan-host]');
  if (chip) fleet.pickLanHost(chip.dataset.lanHost || '');
}
function selectOut(e: Event): void {
  (e.target as HTMLInputElement).select();
}
</script>

<template>
  <ModalFrame id="site-share-modal" labelledby="site-share-title" size="modal-lg" @close="fleet.closeShareSitesModal()">
    <div class="modal-head">
      <h2 id="site-share-title">分享服务器站点配置</h2>
      <button class="icon-btn" aria-label="关闭" @click="fleet.closeShareSitesModal()"><AppIcon name="x" /></button>
    </div>
    <div class="modal-body">
      <div class="share-sel-bar">
        <span>勾选要同步给客户机面板的服务器站点</span>
        <div>
          <button type="button" class="link-btn" @click="fleet.toggleAllShareSites(true)">全选</button> <button type="button" class="link-btn" @click="fleet.toggleAllShareSites(false)">清空</button>
        </div>
      </div>
      <div id="share-site-list" class="share-list" role="group" aria-label="可分享站点列表" @change="onPick">
        <label v-for="r in s.rows" :key="s.rowsSeq + ':' + r.key" class="share-row"><input v-checked-attr="r.checked0" type="checkbox" :data-share-key="r.key"><span class="share-row-main"><span class="share-row-title"><span>{{ r.title }}</span><span v-if="r.isSelf" class="st-pill">本机当前面板</span><span class="share-tok-tag">{{ r.mask }}</span></span><span class="share-row-sub">{{ r.base }}</span></span></label>
      </div>

      <div id="share-loopback-box" class="share-loopback-box" :class="{ hidden: !s.loopShown }">
        <label for="share-self-host">当前面板正通过本机回环地址打开，请确认客户机访问本机的局域网地址</label>
        <input id="share-self-host" ref="selfEl" type="text" placeholder="如 192.168.1.20:8600" @input="fleet.refreshShareOutput()">
        <div id="share-lan-chips" class="share-lan-chips" @click="onChip"><template v-if="s.chips"><span>检测到的本机局域网地址：</span><button v-for="hp in s.chips" :key="hp" type="button" class="chip" :data-lan-host="hp">{{ hp }}</button></template><span v-else>请填入客户机可访问本机的局域网 IP（如 <code>192.168.x.x:{{ s.port }}</code>）</span></div>
        <div id="share-listen-warn" class="field-msg warn" :class="{ hidden: !s.listenWarn }">{{ s.listenWarn }}</div>
      </div>

      <label class="check"><input id="share-with-token" ref="tokEl" v-checked-attr="true" type="checkbox" @change="fleet.refreshShareOutput()"><span>包含访问令牌（方便客户机导入后免输密码直接管理）</span></label>
      <div id="share-sec-note" :class="s.plainNote ? 'field-msg' : 'cfg-alert'"><template v-if="s.plainNote">当前未包含访问令牌：客户机导入后可看到站点地址与名称，执行操作前需单独填入令牌。</template><template v-else><AppIcon name="alert" cls="sm" /><span>链接内含服务器管理权限访问令牌，请仅通过可信渠道发给团队成员；取消勾选则仅分享地址与名称（64 位升级签名密钥永不导出）。</span></template></div>

      <div class="form-grid">
        <label for="share-client-origin">客户机面板入口</label>
        <input id="share-client-origin" ref="originEl" type="text" :value.attr="'http://127.0.0.1:8600'" placeholder="默认 http://127.0.0.1:8600" @input="fleet.refreshShareOutput()">
        <label for="share-link-out">生成结果预览</label>
        <div class="share-out-row">
          <input id="share-link-out" ref="outEl" type="text" class="share-out-input" readonly :value="s.link" aria-label="分享链接预览" @click="selectOut">
        </div>
      </div>
      <div id="share-msg" :class="s.msgCls" role="status">{{ s.msgText }}</div>
    </div>
    <div class="modal-foot">
      <button type="button" @click="fleet.closeShareSitesModal()">关闭</button>
      <button id="btn-copy-share-code" type="button" :disabled="s.off" @click="fleet.copyShareOutput('code')"><AppIcon name="copy" cls="sm" />复制通用口令</button>
      <button id="btn-copy-share-link" type="button" class="primary" :disabled="s.off" @click="fleet.copyShareOutput('link')"><AppIcon name="copy" cls="sm" />复制客户机导入链接</button>
    </div>
  </ModalFrame>
</template>
