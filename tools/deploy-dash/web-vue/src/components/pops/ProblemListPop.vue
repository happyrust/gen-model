<script setup lang="ts">
// 旧的 openProblemList()：点结论栏的「另 N 项」弹出的问题清单。能直接动手的问题后面带一个按钮。
// 清单是打开那一刻的（打开以后不跟着变）；点按钮时按序号去取「此刻」的问题来执行，和旧实现一样。
import { useStatusStore, type Problem } from '../../stores/statusStore';
import AppIcon from '../icons/AppIcon.vue';

defineProps<{ problems: Problem[] }>();

const status = useStatusStore();
function run(i: number): void {
  const p = status.ctx ? status.ctx.problems[i] : undefined;
  status.runAct(p ? p.act : undefined);
}
</script>

<template>
  <div class="pop-title">现在有 {{ problems.length }} 个问题</div>
  <div v-for="(p, i) in problems" :key="i" class="pop-row" :class="p.sev"><AppIcon :name="p.sev === 'bad' ? 'x' : 'alert'" cls="sm" /><span class="pop-row-text">{{ p.text }}<span v-if="p.sub" class="pop-row-sub">{{ p.sub }}</span></span><button v-if="p.act" type="button" class="btn-sm" data-pop-close data-pop-act="problem" :data-idx="i" @click="run(i)">{{ p.act.label }}<AppIcon v-if="p.act.href" name="ext" cls="sm" /></button></div>
</template>
