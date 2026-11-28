<script setup lang="ts">
// 页脚：运行目录、各组件版本（旧的 renderFooter）。还没拿到状态时只写「运行目录 —」。
import { computed } from 'vue';
import { useFleetStore } from '../../stores/fleetStore';
import { useStatusStore } from '../../stores/statusStore';

const fleet = useFleetStore();
const status = useStatusStore();

const left = computed(() => {
  const st = status.lastStatus;
  return '运行目录 ' + ((st && st.stack && st.stack.root) || '—');
});
const right = computed(() => {
  const st = status.lastStatus;
  if (!st) return '';
  const parts: string[] = [];
  if (st.stack && st.stack.version) parts.push('stack ' + st.stack.version);
  if (st.agent_version) parts.push('代理 ' + st.agent_version);
  if (fleet.agentInfo && fleet.agentInfo.backend) parts.push(fleet.agentInfo.backend);
  if (st.backend_exe_note) parts.push(st.backend_exe_note);
  return parts.join(' · ');
});
</script>

<template>
  <footer class="footer-bar">
    <span id="foot-left">{{ left }}</span>
    <span id="foot-right">{{ right }}</span>
  </footer>
</template>
