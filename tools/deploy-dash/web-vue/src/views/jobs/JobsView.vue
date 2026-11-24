<script setup lang="ts">
// 「任务记录」页。M1 只放空容器：视图常驻页面，切页只切换 .hidden（方案 D6）。内容在 M2 做。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <section id="view-jobs" class="panel-card" :class="{ hidden: ui.curView !== 'jobs' }" aria-label="任务记录">
    <p class="card-note">「任务记录」这一页在新页面里还没做（M2）。</p>
  </section>
</template>
