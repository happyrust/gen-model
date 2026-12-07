<script setup lang="ts">
// 弹出层：全页只有这一个（#pop）。行菜单、问题列表、失败列表、通知列表都往这里放，内容是 uiStore.popOpen() 给的组件。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <div id="pop" class="pop" :class="{ hidden: !ui.pop.open }" :role="ui.pop.role || undefined" :style="{ left: ui.pop.left + 'px', top: ui.pop.top + 'px' }">
    <component :is="ui.popView" v-if="ui.popView" v-bind="ui.pop.props" />
  </div>
</template>
