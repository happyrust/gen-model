<script setup lang="ts">
// 「房间」页。M1 只放空容器：视图常驻页面，切页只切换 .hidden（方案 D6）。内容在 M3 做。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <section id="view-rooms" class="panel-card" :class="{ hidden: ui.curView !== 'rooms' }" aria-label="房间">
    <p class="card-note">「房间」这一页在新页面里还没做（M3）。</p>
  </section>
</template>
