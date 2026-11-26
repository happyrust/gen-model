<script setup lang="ts">
// 连到另一台服务器、添加待升级/对比服务器、编辑服务器：同一个框，标题和按钮字按用途换。接替旧的 #server-modal，逻辑在 fleetStore。
//
// 四个输入框的值以页面上的为准，不用 v-model（契约 C10）：打开时由 fleetStore 的 fill 写进来，测试和提交时从这里读出去。
import { ref, watch } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { useFleetStore, type ServerFormValues } from '../stores/fleetStore';

const fleet = useFleetStore();
const f = fleet.serverForm;
const hostEl = ref<HTMLInputElement | null>(null);
const nameEl = ref<HTMLInputElement | null>(null);
const userEl = ref<HTMLInputElement | null>(null);
const passEl = ref<HTMLInputElement | null>(null);

// 每次打开：照用途填好地址、备注名、账号，密码清空。要赶在焦点落进地址框之前做完，所以同步执行
watch(() => f.fill.seq, () => {
  if (hostEl.value) hostEl.value.value = f.fill.host;
  if (nameEl.value) nameEl.value.value = f.fill.name;
  if (userEl.value) userEl.value.value = f.fill.username;
  if (passEl.value) passEl.value.value = '';
}, { flush: 'sync' });
watch(() => f.focusSeq, () => { if (hostEl.value) hostEl.value.focus(); }, { flush: 'sync' });

const values = (): ServerFormValues => ({
  host: hostEl.value ? hostEl.value.value : '',
  name: nameEl.value ? nameEl.value.value : '',
  username: userEl.value ? userEl.value.value : '',
  password: passEl.value ? passEl.value.value : ''
});
function test(): void {
  void fleet.testServerForm(values());
}
function submit(): void {
  void fleet.submitServerForm(values());
}
</script>

<template>
  <ModalFrame id="server-modal" labelledby="server-modal-title" @close="fleet.closeServerModal()">
    <div class="modal-head">
      <h2 id="server-modal-title">{{ f.heading }}</h2>
      <div class="modal-head-tools">
        <button id="btn-server-to-import" type="button" class="btn-sm" :class="{ hidden: !f.toImport }" @click="fleet.switchManualToImport()"><AppIcon name="link" cls="sm" />粘贴分享链接导入…</button>
        <button class="icon-btn" aria-label="关闭" @click="fleet.closeServerModal()"><AppIcon name="x" /></button>
      </div>
    </div>
    <div class="modal-body">
      <div class="form-grid">
        <label for="server-host">地址</label><input id="server-host" ref="hostEl" type="text" placeholder="如 192.168.1.20 或 192.168.1.20:8600" @keydown.enter="submit">
        <label for="server-name">备注名称（可选）</label><input id="server-name" ref="nameEl" type="text" placeholder="如 二号车间生产服（留空自动取远端站点名）" maxlength="64" @keydown.enter="submit">
        <label for="server-username">登录账号</label><input id="server-username" ref="userEl" type="text" :value.attr="'admin'" placeholder="默认 admin" autocomplete="username" @keydown.enter="submit">
        <label for="server-password">登录密码</label><input id="server-password" ref="passEl" type="password" placeholder="默认 admin（编辑时留空保持原登录状态）" autocomplete="current-password" @keydown.enter="submit">
        <div id="server-err" class="field-msg err" role="alert">{{ f.err }}</div>
        <div id="server-test-msg" :class="f.testCls" role="status">{{ f.testText }}</div>
      </div>
      <p class="form-note">只填主机或 IP 且不写端口时默认用 8600（完整 http:// / https:// 或显式 :80/:443 保留原端口）。默认管理员账号密码为 <code>admin</code> / <code>admin</code>。</p>
    </div>
    <div class="modal-foot">
      <div class="grow">
        <button id="btn-server-test" type="button" :disabled="f.testBusy" @click="test">测试连接</button>
      </div>
      <button type="button" @click="fleet.closeServerModal()">取消</button>
      <button id="btn-server-submit" type="button" class="primary" :disabled="f.submitBusy" @click="submit">{{ f.submitLabel }}</button>
    </div>
  </ModalFrame>
</template>
