<script setup lang="ts">
// 「概览与日志」页：四张卡、服务表、房间模型、日志。视图常驻页面，切页只切换 .hidden（方案 D6）。
import { computed, watch } from 'vue';
import { useStatusStore } from '../../stores/statusStore';
import { resourceCap } from '../../domain/resources';
import { useFleetStore } from '../../stores/fleetStore';
import { useConfigStore } from '../../stores/configStore';
import { useUiStore } from '../../stores/uiStore';
import KpiCardsGrid from './KpiCardsGrid.vue';
import LogCard from './LogCard.vue';
import RoomSummaryCard from './RoomSummaryCard.vue';
import RuleCheckSummaryCard from './RuleCheckSummaryCard.vue';
import ServicesCard from './ServicesCard.vue';

const ui = useUiStore();
const status = useStatusStore();
const cfg = useConfigStore();
const fleet = useFleetStore();
const runtime = computed(() => {
  const st = status.lastStatus;
  if (status.connView.wrapStale || st?.sample_health?.age_ms > 15000 || st?.sample_health?.consecutive_failures > 0) return null;
  return st?.backend?.resources;
});
// The first overview can precede the first visit to Settings.
watch([() => Boolean(runtime.value), () => resourceCap(fleet.agentInfo)], ([live, supported]) => {
  if (live && supported && !cfg.resourceState.advice && !cfg.isLoading() && ui.curView === 'overview') void cfg.loadConfig();
}, { immediate: true });
const mb = (bytes?: number) => bytes == null ? '—' : Math.round(bytes / 1048576) + ' MiB';
const pressure = (level?: number) => level == null ? '未采样' : ['正常', '偏高', '较高', '高', '极高'][level];
function usage(name: string) {
  const gb = status.lastStatus?.services?.find((s: {name:string}) => s.name === name)?.mem_gb;
  return Number.isFinite(gb) ? Math.round(gb * 1024) + ' MiB' : '—';
}
</script>

<template>
  <div id="view-overview" :class="{ hidden: ui.curView !== 'overview' }">
    <KpiCardsGrid />
    <ServicesCard />
    <section v-if="runtime && (cfg.resourceState.advice || resourceCap(fleet.agentInfo))" class="panel-card resource-runtime" aria-label="运行资源">
      <strong>运行资源</strong>
      <span v-if="runtime.database_budget_bytes != null || cfg.resourceState.current.database_memory_limit_mb != null">
        数据库 {{ usage('database') }}<template v-if="cfg.resourceState.current.database_memory_limit_mb != null"> · 已配置上限 {{ cfg.resourceState.current.database_memory_limit_mb ? cfg.resourceState.current.database_memory_limit_mb + ' MiB' : '不限' }}</template>
        · 压力{{ pressure(runtime.database_level) }} · 当前预算 {{ mb(runtime.database_budget_bytes) }}
      </span>
      <span>模型后端 {{ usage('backend') }} · 预算 {{ mb(runtime.budget_bytes) }} · 压力{{ pressure(runtime.level) }}
        {{ runtime.enforce == null ? '' : runtime.enforce ? '（自动降载已开）' : '（只监测）' }}</span>
      <span>模型有效并发 {{ runtime.model_active_limit ?? '—' }} / {{ runtime.model_max ?? '—' }} · 几何执行中 {{ runtime.geometry_active ?? '—' }} / {{ runtime.geometry_max ?? '—' }}</span>
    </section>
    <RoomSummaryCard />
    <RuleCheckSummaryCard />
    <LogCard />
  </div>
</template>
