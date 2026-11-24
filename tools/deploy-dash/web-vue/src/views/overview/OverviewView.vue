<script setup lang="ts">
// 「概览与日志」页。M1 只放空容器：视图常驻页面，切页只切换 .hidden（方案 D6）。内容在 M2 做。
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
</script>

<template>
  <div id="view-overview" :class="{ hidden: ui.curView !== 'overview' }">
    <p class="card-note">「概览与日志」这一页在新页面里还没做（M2）。</p>
  </div>
</template>
