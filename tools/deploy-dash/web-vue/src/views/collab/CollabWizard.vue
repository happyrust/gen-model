<script setup lang="ts">
// 组网向导（旧的 collabShellHtml、collabSlotHtml 里向导的那几种）：按阶段换内容。
// 外层按外壳键给这个组件换 key：选成员、分库与地址这几页只在换外壳时重建；预检和下发进度放在插槽里，每次重画都重算。
import { useCollabStore } from '../../stores/collabStore';
import CollabAssign from './CollabAssign.vue';
import CollabBrokerCard from './CollabBrokerCard.vue';
import CollabCheckBox from './CollabCheckBox.vue';
import CollabMembers from './CollabMembers.vue';
import CollabPrecheck from './CollabPrecheck.vue';
import CollabProgress from './CollabProgress.vue';
import CollabSteps from './CollabSteps.vue';

const collab = useCollabStore();
// 外壳键里带着阶段，阶段一变这个组件就重建，这里取一次就够
const stage = collab.s.stage;
</script>

<template>
  <CollabMembers v-if="stage === 'members'" />
  <div v-else-if="stage === 'broker'" class="ct-page">
    <CollabSteps :stage="stage" />
    <CollabBrokerCard />
  </div>
  <CollabAssign v-else-if="stage === 'assign'" />
  <div v-else-if="stage === 'check'" class="ct-page">
    <CollabSteps :stage="stage" />
    <section class="ct-card"><CollabCheckBox frozen /></section>
  </div>
  <div v-else-if="stage === 'precheck'" data-collab-slot><CollabPrecheck /></div>
  <div v-else-if="stage === 'progress'" data-collab-slot><CollabProgress /></div>
</template>
