<script setup lang="ts">
// 账号登录：服务器返回 401 或点钥匙按钮时出现。接替旧的 openTokenModal / saveToken。
//
// 两个输入框的值以页面上的为准，不用 v-model 绑到状态上：走查场景会直接改输入框的 value、不派发 input 事件，
// 绑了状态的话下一次重画会把输入框改回去（契约 C10，见 dom-contract.md）。
import { ref, watch } from 'vue';
import ModalFrame from '../components/common/ModalFrame.vue';
import AppIcon from '../components/icons/AppIcon.vue';
import { signIn } from '../stores/boot';
import { useFleetStore } from '../stores/fleetStore';
import { useUiStore } from '../stores/uiStore';

const ui = useUiStore();
const fleet = useFleetStore();
const userEl = ref<HTMLInputElement | null>(null);
const passEl = ref<HTMLInputElement | null>(null);

// 每次打开：账号填上次用的，密码清空。要赶在焦点落进密码框之前做完，所以同步执行
watch(() => ui.tokenOpenSeq, () => {
  if (userEl.value) userEl.value.value = fleet.loginNameHint();
  if (passEl.value) passEl.value.value = '';
}, { flush: 'sync' });

async function submit(): Promise<void> {
  const username = (userEl.value ? userEl.value.value.trim() : '') || 'admin';
  const password = passEl.value ? passEl.value.value : '';
  if (!password) {
    ui.tokenErr = '请输入密码（默认 admin）';
    if (passEl.value) passEl.value.focus();
    return;
  }
  ui.tokenErr = '正在登录…';
  try {
    await signIn(username, password);
  } catch (e) {
    // 登录不了（密码不对、连不上、超时）：框留着，原因写在框里
    ui.tokenErr = e instanceof Error && e.message ? e.message : '登录失败';
  }
}
</script>

<template>
  <ModalFrame id="token-modal" labelledby="token-modal-title" @close="ui.closeTokenModal()">
    <div class="modal-head">
      <h2 id="token-modal-title">账号登录</h2>
      <button class="icon-btn" aria-label="关闭" @click="ui.closeTokenModal()"><AppIcon name="x" /></button>
    </div>
    <div class="modal-body">
      <p class="modal-desc">请使用管理员账号密码登录部署代理（默认账号 <code>admin</code>，默认密码 <code>admin</code>）。</p>
      <div class="form-grid">
        <label for="login-username">账号</label>
        <input id="login-username" ref="userEl" type="text" value="admin" placeholder="输入账号（默认 admin）" aria-label="账号" autocomplete="username" @keydown.enter="passEl && passEl.focus()">
        <label for="login-password">密码</label>
        <input id="login-password" ref="passEl" type="password" placeholder="输入密码（默认 admin）" aria-label="密码" autocomplete="current-password" @keydown.enter="submit">
      </div>
      <div id="token-err" class="field-msg err" role="alert">{{ ui.tokenErr }}</div>
    </div>
    <div class="modal-foot">
      <button @click="ui.closeTokenModal()">取消</button>
      <button class="primary" @click="submit">登录</button>
    </div>
  </ModalFrame>
</template>
