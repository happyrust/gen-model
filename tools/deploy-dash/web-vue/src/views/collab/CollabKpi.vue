<script setup lang="ts">
// 旧的 collabKpi(tone, label, value, unit, foot)：工程列表和组状态顶上的指标卡，tone 是 ok / warn / bad 或空
import { computed } from 'vue';

const props = defineProps<{ tone?: string; label: string; value: string | number; unit?: string; foot: string }>();
const toneCls = computed(() => (props.tone === 'bad' || props.tone === 'warn' || props.tone === 'ok' ? 'ct-kpi-' + props.tone : ''));
</script>

<template>
  <section class="ct-kpi" :class="toneCls"><div class="ct-kpi-label">{{ label }}</div><div class="ct-kpi-val">{{ String(value) }}<span v-if="unit" class="ct-kpi-unit">{{ unit }}</span></div><div class="ct-kpi-foot">{{ foot }}</div></section>
</template>
