<script setup lang="ts">
// 概览页的「规范校验就绪度」卡片（只读）：后端 4 引擎目录汇总、rule_check.toml 状态，与前往规范规则页入口。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import { configStateBadge, engineStateBadge, useRuleCheckStore } from '../../stores/ruleCheckStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const rc = useRuleCheckStore();

const cfgBadge = computed(() => (rc.config ? configStateBadge(rc.config.state, rc.config.backend_supports_config) : { tone: 'off', label: '未检测' }));
const cfgLine = computed(() => {
  const cfg = rc.config;
  if (!cfg) return '';
  if (cfg.backend_supports_config === false && cfg.state !== 'default_only' && cfg.state !== 'unknown') {
    if (cfg.state === 'parse_error') return ' rule_check.toml 解析失败，且当前后端版本不读取该文件';
    if (cfg.state === 'missing_explicit') return ' 显式指定的 rule_check.toml 缺失，且当前后端版本不读取该文件';
    return cfg.active_path ? ` 检测到 ${cfg.active_path}，但当前后端版本不读取该文件` : ' 检测到 rule_check.toml，但当前后端版本不读取该文件';
  }
  switch (cfg.state) {
    case 'loaded':
      if (cfg.backend_supports_config === true) return ` 生效路径：${cfg.active_path || ''}`;
      return rc.overview?.backend_reachable
        ? ` 本地配置：${cfg.active_path || ''}（后端目录接口不可用，尚未核验读取）`
        : ` 本地配置：${cfg.active_path || ''}（后端未运行，尚未核验读取）`;
    case 'parse_error':
      return ' rule_check.toml 解析失败，请查看详情告警';
    case 'missing_explicit':
      return ' 显式指定的 rule_check.toml 不存在，沿用默认参数';
    default:
      return ' 未发现 rule_check.toml，按默认内置参数运行';
  }
});
</script>

<template>
  <section id="rule-check-card" class="panel-card" aria-label="规范校验就绪度">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">规范校验规则</h2>
        <button id="rc-overview-link" type="button" class="link-btn" data-tip="打开只读规范规则目录与配置详情" @click="ui.switchView('rule-check')">查看规则目录</button>
      </div>
      <div class="card-tools">
        <button id="btn-rc-overview-refresh" type="button" class="btn-sm ghost icon-only" :disabled="rc.loading" aria-label="刷新规范校验状态" data-tip="刷新规范校验目录与 rule_check.toml 状态" @click="rc.refresh()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>
    <div class="room-body">
      <span id="rc-overview-badge" class="st-pill" :class="rc.readiness.tone">{{ rc.readiness.badge }}</span>
      <div class="room-meta">
        <div id="rc-overview-line" class="room-line">{{ rc.readiness.headline }}</div>
        <div v-if="rc.overview && rc.supported" id="rc-overview-config" class="room-sub">
          <span class="st-pill" :class="cfgBadge.tone">{{ cfgBadge.label }}</span>{{ cfgLine }}<span v-if="rc.overview.at" id="rc-overview-at" class="cell-mono"> · {{ rc.overview.at }}</span><span v-if="rc.loading" id="rc-overview-refreshing"> · 刷新中…</span>
        </div>
        <div v-if="rc.err && rc.overview" id="rc-overview-err" class="room-err">{{ rc.err }}</div>
        <div v-if="rc.config?.warning" id="rc-overview-warn" class="room-err">{{ rc.config.warning }}</div>
      </div>
    </div>
    <div v-if="rc.engines.length" id="rc-overview-engines" class="rc-summary-grid">
      <div v-for="e in rc.engines" :key="e.engine" class="rc-summary-item" :data-tip="e.error || e.endpoint">
        <div class="cell-muted">{{ e.label }}</div>
        <div class="rc-summary-val">{{ e.state === 'ok' ? `${e.rule_count} 条` : engineStateBadge(e.state).label }}</div>
      </div>
    </div>
  </section>
</template>
