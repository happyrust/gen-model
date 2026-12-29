<script setup lang="ts">
import { computed, onUnmounted, watch } from 'vue';
import { useFleetStore } from '../../stores/fleetStore';
import { useNameDiffStore } from '../../stores/nameDiffStore';
import { useUiStore } from '../../stores/uiStore';
import { useVerificationStore } from '../../stores/verificationStore';

const props = defineProps<{ offline: boolean }>();
const v = useVerificationStore();
const ui = useUiStore();
const names = useNameDiffStore();
const fleet = useFleetStore();
const reason = computed(() => props.offline ? '后端不可用' : v.blocked || (v.needsScope ? '请先在校核设置中指定库号' : ''));
const tip = computed(() => reason.value || [v.scopeLabel, v.settings?.preflight,
  v.settings?.last_export_ms ? '最近实际导出：' + new Date(v.settings.last_export_ms).toLocaleString('zh-CN') : '',
  v.policy?.enabled ? '关闭后，已登记的任务继续执行' : '从下一个增量批次开始登记'].filter(Boolean).join(' · '));
function show() {
  names.setMode('verify');
  ui.switchView('queue');
}
async function toggle() {
  if (reason.value || v.busy) return;
  const epoch = fleet.epoch;
  await v.save(!v.policy?.enabled, true);
  if (epoch === fleet.epoch && (v.configError || v.message)) ui.toast(v.configError || v.message, v.configError ? 'bad' : 'ok');
}
let polling = false;
async function poll() {
  if (props.offline || document.hidden || v.busy || polling) return;
  polling = true;
  try { await v.refresh(true); } finally { polling = false; }
}
watch([() => props.offline, () => fleet.epoch], () => { polling = false; void poll(); }, { immediate: true });
const timer = setInterval(poll, 10000);
onUnmounted(() => clearInterval(timer));
</script>

<template>
  <button id="rvm-toggle" type="button" role="switch" class="toggle-wrap" aria-label="RVM 增量校核"
    :aria-checked="!!v.policy?.enabled" :aria-disabled="!!reason || v.busy" :disabled="!!reason || v.busy"
    :data-tip="tip" @click="toggle">
    <span class="switch" :class="{ on: v.policy?.enabled }"></span>RVM 校核
    <span class="toggle-desc">{{ offline ? '后端不可用' : v.stateLabel }}</span>
  </button>
  <button type="button" class="link-btn" :data-tip="tip" @click="show">校核设置与结果</button>
  <span v-if="!offline && !v.unavailable && v.settings?.audit?.backlog_alert" class="chip warn">积压 {{ v.settings.audit.pending }}</span>
  <span v-if="!offline && !v.unavailable && v.settings?.audit?.space_alert" class="chip bad">空间不足</span>
</template>
