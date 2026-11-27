<script setup lang="ts">
// 异地协同视图容器组件（Spec 046 & Spec 047：入口总览、5 步教学向导、4 步组网向导、拓扑与同步实况）
import { useCollabStore } from '../../stores/collabStore';

const collabStore = useCollabStore();
</script>

<template>
  <section
    id="view-collab"
    class="panel-card hidden"
    aria-label="异地协同"
    :data-vue-stage="collabStore.stage"
    :data-vue-view-mode="collabStore.viewMode"
  >
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">异地协同</h2>
        <span class="card-note" id="collab-summary"></span>
      </div>
      <div class="card-tools" id="collab-tools"></div>
    </div>
    <div id="collab-body"></div>
  </section>
</template>
