<script setup lang="ts">
// 「异地协同」页。M1 只放空容器：视图常驻页面，切页只切换 .hidden（方案 D6）。内容在 M5 做。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <section id="view-collab" class="panel-card" :class="{ hidden: ui.curView !== 'collab' }" aria-label="异地协同">
    <p class="card-note">「异地协同」这一页在新页面里还没做（M5）。</p>
  </section>
</template>
