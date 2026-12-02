<script setup lang="ts">
// 「概览与日志」页：四张卡、服务表、房间模型、日志。视图常驻页面，切页只切换 .hidden（方案 D6）。
import { useUiStore } from '../../stores/uiStore';
import KpiCardsGrid from './KpiCardsGrid.vue';
import LogCard from './LogCard.vue';
import RoomSummaryCard from './RoomSummaryCard.vue';
import RuleCheckSummaryCard from './RuleCheckSummaryCard.vue';
import ServicesCard from './ServicesCard.vue';

const ui = useUiStore();
</script>

<template>
  <div id="view-overview" :class="{ hidden: ui.curView !== 'overview' }">
    <KpiCardsGrid />
    <ServicesCard />
    <RoomSummaryCard />
    <RuleCheckSummaryCard />
    <LogCard />
  </div>
</template>
