<script setup lang="ts">
// 向导顶上的步骤条和这一步的填写提示（旧的 collabStepsHtml、collabStepTipHtml）。
// 4 步：① 成员与 broker → ② 分库与地址 → ③ 预检 → ④ 下发并激活；broker、check 两个阶段归到前一步。
import { computed } from 'vue';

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

// 旧的 collabStepTipHtml(stage)
const tip = computed(() => {
  const stage = props.stage;
  if (stage === 'members' || stage === 'broker') {
    return {
      step: 1, title: '第 1 步怎么选：',
      body: '在左表勾选至少 2 个后端「在跑」的同工程站点；在右栏选一台已安装中继程序的服务器作为 Broker（若跨机器通信，请复制右侧防火墙命令在 Broker 服务器上放行端口）。'
    };
  }
  if (stage === 'assign' || stage === 'check') {
    return {
      step: 2, title: '第 2 步怎么填：',
      body: '【自有库】只勾选由该站点本地用 E3D 修改保存的设计库（两台站点严禁勾同一个库；只收不发的校对站一个都不勾）。【连接中继的主机】与 Broker 同机填 127.0.0.1，异机填 Broker IP。【对外地址】填其他站点能访问到该站后端的 http://IP:后端端口。'
    };
  }
  if (stage === 'precheck') {
    return {
      step: 3, title: '第 3 步做什么：',
      body: '面板已在当前浏览器内存中自动生成共享密钥与 Broker 口令，并向各台发起了只读试写预检。确认「逐台预检」全部通过后，点右上角「下发并激活」。'
    };
  }
  if (stage === 'progress') {
    return {
      step: 3, title: '第 4 步说明：',
      body: '正在按顺序自动配置 Broker 并激活各成员中继。若某个成员因网络/防火墙超时失败，排障后直接点该行的「重试这一台」，已成功的成员不会重复执行。'
    };
  }
  return null;
});
</script>

<template>
  <template v-if="idx >= 0">
    <ol class="collab-steps"><li v-for="(st, n) in STEPS" :key="st[0]" :class="stepCls(n)"><span>{{ n + 1 }}</span>{{ st[1] }}</li></ol>
    <div v-if="tip" class="collab-banner ct-step-tip"><div><b>{{ tip.title }}</b>{{ tip.body }}</div><button type="button" class="btn-link" data-collab-act="open-guide-step" :data-step="tip.step">看完整图文教程 →</button></div>
  </template>
</template>
