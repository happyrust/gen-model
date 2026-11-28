<script setup lang="ts">
// 消息栈：全页只有这一个（#toasts），代替原生 alert。消息由 uiStore.toast() 加进来，最多留 4 条。
import { useUiStore, type ToastItem } from '../../stores/uiStore';
import AppIcon from '../icons/AppIcon.vue';

const ui = useUiStore();
const iconOf = (kind: string) => (kind === 'bad' || kind === 'warn' ? 'alert' : kind === 'ok' ? 'check' : 'info');
function act(t: ToastItem): void {
  ui.removeToast(t.id);
  if (t.onAction) t.onAction();
}
</script>

<template>
  <div id="toasts" class="toasts" aria-live="polite">
    <div v-for="t in ui.toasts" :key="t.id" class="toast" :class="t.kind" :role="t.kind === 'bad' ? 'alert' : 'status'">
      <AppIcon :name="iconOf(t.kind)" /><span class="toast-text">{{ t.text }}</span>
      <button v-if="t.actionLabel" class="btn-sm" @click="act(t)">{{ t.actionLabel }}</button>
      <button class="icon-btn sm" aria-label="关闭这条消息" @click="ui.removeToast(t.id)"><AppIcon name="x" cls="sm" /></button>
    </div>
  </div>
</template>
