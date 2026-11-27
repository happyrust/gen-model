<script setup lang="ts">
// 旧的 sparkSvg()：近 15 分钟的小曲线，可以带几条参考线（红线、开工线）。不足两个点时只画参考线。
// 横轴的右端是「现在」，所以跟着每秒的时刻重算；路径没变时页面不会动。
import { computed } from 'vue';
import { sparkGeom } from '../../domain/status.js';
import { useUiStore } from '../../stores/uiStore';

const props = defineProps<{
  /** 采样点：t 是时刻，v 是值（没有值的点不画） */
  points: Array<{ t: number; v?: number }>;
  /** 纵轴至少到多少：值都很小的时候曲线不至于撑满 */
  floor?: number;
  refs?: Array<{ v: number; cls: string }>;
}>();

const ui = useUiStore();
const g = computed(() => sparkGeom(props.points, { floor: props.floor, refs: props.refs }, ui.now));
</script>

<template>
  <svg class="spark" :viewBox="`0 0 ${g.w} ${g.h}`" preserveAspectRatio="none" aria-hidden="true"><path v-for="(r, i) in g.refs" :key="i" class="ref" :class="r.cls" :d="r.d" /><path v-if="g.line" class="line" :d="g.line" /></svg>
</template>
