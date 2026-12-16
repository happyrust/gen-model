<script setup lang="ts">
// 向导顶上的步骤条和这一步的填写提示（旧的 collabStepsHtml、collabStepTipHtml）。
// 4 步：① 成员与 broker → ② 分库与地址 → ③ 预检 → ④ 下发并激活；broker、check 两个阶段归到前一步。
import { computed } from 'vue';
import { collabGuideModel } from '../../domain/collabLive.js';

const props = defineProps<{ stage: string }>();

const STEPS: [string, string][] = [
  ['members', '成员与 broker'],
  ['assign', '分库与地址'],
  ['precheck', '预检'],
  ['progress', '下发并激活']
];

const idx = computed(() => {
  let cur = props.stage;
  if (cur === 'broker') cur = 'members';
  if (cur === 'check') cur = 'assign';
  return STEPS.findIndex((s) => s[0] === cur);
});
const stepCls = (n: number): string => (n === idx.value ? 'collab-step collab-step-on' : (n < idx.value ? 'collab-step collab-step-done' : 'collab-step'));

const tips = [
  ['第 1 步怎么选', '选择同一工程的至少 2 个站点和一台中继主机。'],
  ['第 2 步怎么填', '每个库只能由一个站点写入。校对站可不选库，只接收副本。'],
  ['第 3 步做什么', '预检通过后，确认各站配置，再点击“下发并激活”。'],
  ['第 4 步说明', '单台失败时，排障后可只重试该站点。']
];
const guide = computed(() => collabGuideModel([], [], Math.min(3, idx.value + 1)).current);
</script>

<template>
  <template v-if="idx >= 0">
    <ol class="collab-steps"><li v-for="(st, n) in STEPS" :key="st[0]" :class="stepCls(n)" :aria-current="n === idx ? 'step' : undefined"><span>{{ n + 1 }}</span>{{ st[1] }}</li></ol>
    <details class="collab-banner ct-step-tip"><summary><b>{{ tips[idx][0] }}</b>{{ tips[idx][1] }}</summary><ul class="ct-guide-points"><li v-for="p in guide.points" :key="p">{{ p }}</li></ul></details>
  </template>
</template>
