<script setup lang="ts">
// 「设置」页。M1 只放空容器：视图常驻页面，切页只切换 .hidden（方案 D6）。内容在 M3 做。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <section id="view-config" class="panel-card" :class="{ hidden: ui.curView !== 'config' }" aria-label="设置">
    <p class="card-note">「设置」这一页在新页面里还没做（M3）。</p>
  </section>
</template>
