<script setup lang="ts">
// 确认框：代替原生 confirm。内容和结果在 uiStore 的 askConfirm() / settleConfirm()。
import { useUiStore } from '../../stores/uiStore';
import ModalFrame from './ModalFrame.vue';

const ui = useUiStore();
</script>

<template>
  <ModalFrame id="confirm-modal" role="alertdialog" labelledby="confirm-title" describedby="confirm-body" @close="ui.settleConfirm(false)">
    <div class="modal-head"><h2 id="confirm-title">{{ ui.confirmBox.title }}</h2></div>
    <div class="modal-body"><p id="confirm-body" class="modal-desc pre" :class="{ hidden: !ui.confirmBox.body }">{{ ui.confirmBox.body }}</p></div>
    <div class="modal-foot">
      <button id="confirm-cancel" @click="ui.settleConfirm(false)">{{ ui.confirmBox.cancelLabel }}</button>
      <button id="confirm-ok" :class="ui.confirmBox.danger ? 'danger-solid' : 'primary'" @click="ui.settleConfirm(true)">{{ ui.confirmBox.okLabel }}</button>
    </div>
  </ModalFrame>
</template>
