<script setup lang="ts">
// 提示框：全页只有这一个（#tip）。哪个元素带 data-tip，鼠标停上去或键盘焦点落上去就显示它的文字，不用原生 title。
// 什么时候出、出在哪里由 uiStore 管。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <div id="tip" class="tip" :class="{ hidden: !ui.tip.visible }" role="tooltip" :style="{ left: ui.tip.left + 'px', top: ui.tip.top + 'px' }">{{ ui.tip.text }}</div>
</template>
