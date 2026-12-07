<script setup lang="ts">
// 旧的 ticksHtml(tickCells(pick))：近 15 分钟的状态格子，30 格、每格 30 秒，取这一格里最差的状态。只画格子，外面那层 .ticks 由用的地方写。
// 格子按「离现在多久」分，所以跟着每秒的时刻重算。
import { computed } from 'vue';
import { tickCells } from '../../domain/status.js';
import { useStatusStore, type HistPoint } from '../../stores/statusStore';
import { useUiStore } from '../../stores/uiStore';

const props = defineProps<{
  /** 从一个采样点里取要画的状态（ok / off / busy / warn / bad），没有就给空串 */
  pick: (p: HistPoint) => string;
}>();

const ui = useUiStore();
const status = useStatusStore();
const cells = computed<string[]>(() => tickCells(status.hist, props.pick, ui.now));
</script>

<template>
  <i v-for="(c, i) in cells" :key="i" class="tick" :class="c"></i>
</template>
