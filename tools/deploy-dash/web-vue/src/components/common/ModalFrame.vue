<script setup lang="ts">
// 弹窗的外框：遮罩加居中的框。弹窗常驻页面，开关只切换 .hidden（方案 D6）；
// 焦点圈定、关闭后焦点归还、Esc 由 uiStore 统一管（契约 C9），这里只登记「按 Esc 时怎么关」。
import { onBeforeUnmount, onMounted } from 'vue';
import { useUiStore } from '../../stores/uiStore';

const props = withDefaults(defineProps<{
  id: string;
  labelledby: string;
  describedby?: string;
  role?: 'dialog' | 'alertdialog';
  /** 框的尺寸类：modal-lg、modal-xl、ct-modal */
  size?: string;
}>(), { describedby: undefined, role: 'dialog', size: '' });
const emit = defineEmits<{ close: [] }>();

const ui = useUiStore();
onMounted(() => ui.registerModal(props.id, () => emit('close')));
onBeforeUnmount(() => ui.unregisterModal(props.id));
</script>

<template>
  <div :id="id" class="modal-backdrop" :class="{ hidden: !ui.isModalOpen(id) }" :role="role" aria-modal="true" :aria-labelledby="labelledby" :aria-describedby="describedby">
    <div class="modal" :class="size"><slot /></div>
  </div>
</template>
