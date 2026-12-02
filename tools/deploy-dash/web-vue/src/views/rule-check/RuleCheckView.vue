<script setup lang="ts">
// 规范规则监控页（只读）：展示 4 个规则校验引擎就绪度、rule_check.toml 外置配置发现状态，以及全量规范规则目录。
import { computed } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import {
  configStateBadge, ENGINE_LABELS, engineStateBadge, useRuleCheckStore,
  type RuleCheckCatalogRow, type RuleCheckEngineKind
} from '../../stores/ruleCheckStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const rc = useRuleCheckStore();

const cfgBadge = computed(() => (rc.config ? configStateBadge(rc.config.state, rc.config.backend_supports_config) : { tone: 'off', label: '未检测' }));
const cfgPathText = computed(() => {
  const cfg = rc.config;
  if (!cfg) return '使用内置默认配置';
  if (cfg.state === 'loaded') {
    if (cfg.backend_supports_config === false) return `检测到文件（后端不读取）：${cfg.active_path || ''}`;
    return cfg.active_path || '使用内置默认配置';
  }
  if (cfg.state === 'parse_error') return '配置解析失败（已退回默认参数）';
  if (cfg.state === 'missing_explicit') return '显式配置路径缺失（已退回默认参数）';
  return '使用内置默认配置';
});
const candBadge = (c: { active: boolean; exists: boolean }): { tone: string; label: string } => {
  if (c.active) {
    if (rc.config?.backend_supports_config === false) return { tone: 'warn', label: '存在（后端不读取）' };
    if (rc.config?.backend_supports_config === true) return { tone: 'ok', label: '生效' };
    return { tone: 'off', label: '存在（未核验）' };
  }
  return c.exists ? { tone: 'off', label: '存在' } : { tone: 'off', label: '缺失' };
};
const valueOf = (e: Event): string => (e.target as HTMLInputElement).value;
const checkedOf = (e: Event): boolean => (e.target as HTMLInputElement).checked;
const engineLabel = (k: RuleCheckEngineKind): string => ENGINE_LABELS[k] || k;

function formatThreshold(r: RuleCheckCatalogRow): string {
  if (r.threshold_mm == null) return r.unit || '—';
  return r.unit ? `${r.threshold_mm} ${r.unit}` : String(r.threshold_mm);
}

function joinList(items?: string[] | null): string {
  if (items == null) return '（默认）';
  return items.length ? items.join('、') : '（已显式清空）';
}

function formatMm(v?: number | null): string {
  return v == null ? '（默认）' : `${v} mm`;
}
</script>

<template>
  <section id="view-rule-check" class="panel-card rc-view" :class="{ hidden: ui.curView !== 'rule-check' }" aria-label="规范规则">
    <div class="card-head">
      <div class="card-head-left">
        <h2 class="card-title">规范校验规则</h2>
        <span id="rc-view-badge" class="st-pill" :class="rc.readiness.tone">{{ rc.readiness.badge }}</span>
        <span id="rc-view-headline" class="card-note">{{ rc.readiness.headline }}</span>
        <span v-if="rc.overview?.at" id="rc-view-at" class="card-note cell-mono">{{ rc.overview.at }}</span>
        <span v-if="rc.loading && rc.overview" id="rc-view-refreshing" class="card-note">刷新中…</span>
      </div>
      <div class="card-tools">
        <button id="btn-rc-refresh" type="button" class="btn-sm ghost icon-only" :disabled="rc.loading" aria-label="刷新" data-tip="重新拉取后端规则目录与 rule_check.toml" @click="rc.refresh()"><AppIcon name="restart" cls="sm" /></button>
      </div>
    </div>

    <div v-if="rc.err" id="rc-err-banner" class="db-banner bad" role="status">{{ rc.err }}</div>
    <div v-else-if="!rc.supported" id="rc-unsupported-banner" class="db-banner warn" role="status">
      <AppIcon name="alert" cls="sm" />当前代理版本暂不支持规范校验目录接口，请升级 <code>deploy-agent</code> 后刷新查看。
    </div>
    <div v-else-if="rc.overview && !rc.overview.backend_enabled" id="rc-disabled-banner" class="db-banner warn" role="status">
      <AppIcon name="alert" cls="sm" />当前站点后端服务未配置或已禁用，规则目录不可用；<code>rule_check.toml</code> 本地配置检测结果如下。
    </div>
    <div v-else-if="rc.overview && !rc.overview.backend_reachable" id="rc-offline-banner" class="db-banner warn" role="status">
      <AppIcon name="alert" cls="sm" />当前站点后端未运行或不可达，规则目录暂不可用；<code>rule_check.toml</code> 本地配置检测结果如下。
    </div>

    <div v-if="rc.engines.length" id="rc-engines-strip" class="rc-engines">
      <article v-for="eng in rc.engines" :key="eng.engine" class="rc-engine-card" :data-engine="eng.engine">
        <div class="rc-engine-top">
          <span class="rc-engine-name">{{ eng.label }}</span>
          <span class="st-pill" :class="engineStateBadge(eng.state).tone">{{ engineStateBadge(eng.state).label }}</span>
        </div>
        <div class="rc-engine-num">{{ eng.state === 'ok' ? `${eng.rule_count} 条` : '—' }}</div>
        <div class="rc-engine-sub" :data-tip="eng.error || eng.endpoint">{{ eng.error || eng.endpoint }}</div>
      </article>
    </div>

    <section v-if="rc.config" id="rc-config-panel" class="rc-config" aria-label="外置规则配置 rule_check.toml">
      <div class="rc-config-head">
        <div>
          <span class="rc-config-title">外置规则配置（rule_check.toml）</span>
          <span class="st-pill" :class="cfgBadge.tone">{{ cfgBadge.label }}</span>
        </div>
        <span id="rc-config-active-path" class="cell-mono card-note">{{ cfgPathText }}</span>
      </div>
      <div v-if="rc.config.backend_supports_config === false && rc.config.state !== 'default_only'" id="rc-config-legacy-banner" class="db-banner warn">当前运行的后端版本不支持读取 rule_check.toml，以下检测到的外置配置不会生效，后端仍按内置默认参数运行。</div>
      <div v-if="rc.config.warning" id="rc-config-warning" class="db-banner warn">{{ rc.config.warning }}</div>
      <div class="rc-config-grid">
        <div class="rc-config-box">
          <h4>配置查找优先级链</h4>
          <ul id="rc-candidates-list" class="rc-cand-list">
            <li v-for="c in rc.config.candidates" :key="`${c.source}:${c.path}`" class="rc-cand-item">
              <span class="st-pill" :class="candBadge(c).tone">{{ candBadge(c).label }}</span>
              <span>[{{ c.source }}]</span>
              <span>{{ c.path }}</span>
            </li>
          </ul>
        </div>
        <div class="rc-config-box">
          <h4>[rooms] 房间语义配置</h4>
          <dl v-if="rc.config.rooms_summary" class="rc-kv">
            <dt>指定电气房间号</dt><dd>{{ joinList(rc.config.rooms_summary.electrical_room_numbers) }}</dd>
            <dt>电气房间关键字</dt><dd>{{ joinList(rc.config.rooms_summary.electrical_room_keywords) }}</dd>
            <dt>机柜后缀</dt><dd>{{ joinList(rc.config.rooms_summary.cabinet_name_suffixes) }}</dd>
            <dt>蓄电池关键字</dt><dd>{{ joinList(rc.config.rooms_summary.battery_name_keywords) }}</dd>
            <dt>变压器后缀</dt><dd>{{ joinList(rc.config.rooms_summary.transformer_name_suffixes) }}</dd>
            <dt>柜排最大间距</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.cabinet_row_gap_max_mm) }}</dd>
            <dt>柜排进深容差</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.cabinet_row_depth_tol_mm) }}</dd>
            <dt>双出口最小间距</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.exit_min_spacing_mm) }}</dd>
            <dt>双出口房间长度阈值</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.exit_2_room_len_mm) }}</dd>
            <dt>三出口房间长度阈值</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.exit_3_room_len_mm) }}</dd>
            <dt>门洞外扩余量</dt><dd class="cell-mono">{{ formatMm(rc.config.rooms_summary.door_search_margin_mm) }}</dd>
          </dl>
          <div v-else class="cell-muted">{{ rc.config.rooms_configured ? '解析失败' : '未单独覆盖，沿用内置默认参数' }}</div>
        </div>
        <div class="rc-config-box">
          <h4>[scope_naming] 专业区域命名</h4>
          <dl v-if="rc.config.scope_naming_summary" class="rc-kv">
            <dt>仪控 SITE 关键字</dt><dd>{{ joinList(rc.config.scope_naming_summary.instrument_site_keywords) }}</dd>
            <dt>仪表管线 ZONE</dt><dd>{{ joinList(rc.config.scope_naming_summary.instrument_tubing_zone_keywords) }}</dd>
            <dt>仪控设备 ZONE</dt><dd>{{ joinList(rc.config.scope_naming_summary.instrument_device_zone_keywords) }}</dd>
            <dt>电气 SITE 关键字</dt><dd>{{ joinList(rc.config.scope_naming_summary.electrical_site_keywords) }}</dd>
            <dt>小三箱 ZONE</dt><dd>{{ joinList(rc.config.scope_naming_summary.small_box_zone_keywords) }}</dd>
          </dl>
          <div v-else class="cell-muted">{{ rc.config.scope_naming_configured ? '解析失败' : '未单独覆盖，沿用内置默认参数' }}</div>
        </div>
      </div>
    </section>

    <div class="rc-filters">
      <div class="seg-tabs" role="group" aria-label="按引擎筛选">
        <button id="rc-filter-all" type="button" class="seg-btn" :class="{ active: rc.selectedEngine === 'all' }" :aria-pressed="rc.selectedEngine === 'all'" @click="rc.selectedEngine = 'all'">全部 ({{ rc.rules.length }})</button>
        <button v-for="eng in rc.engines" :key="eng.engine" :id="`rc-filter-${eng.engine}`" type="button" class="seg-btn" :class="{ active: rc.selectedEngine === eng.engine }" :aria-pressed="rc.selectedEngine === eng.engine" @click="rc.selectedEngine = eng.engine">{{ eng.label }} ({{ eng.rule_count }})</button>
      </div>
      <select id="rc-discipline-select" aria-label="按专业筛选" :value="rc.selectedDiscipline" @change="rc.selectedDiscipline = valueOf($event)">
        <option value="all">全部专业</option>
        <option v-for="d in rc.disciplines" :key="d" :value="d">{{ d }}</option>
      </select>
      <div class="search-wrap rc-search"><AppIcon name="search" /><input id="rc-keyword-input" type="search" :value="rc.keyword" placeholder="搜索规则 ID / #issue / 标题 / 规范要求" aria-label="搜索规则" @input="rc.keyword = valueOf($event)"></div>
      <label class="rc-toggle"><input id="rc-precise-only" type="checkbox" :checked="rc.onlyPrecise" @change="rc.onlyPrecise = checkedOf($event)">仅看精确复核规则</label>
      <span id="rc-count-text" class="card-note">显示 {{ rc.filteredRules.length }} / {{ rc.rules.length }} 条</span>
    </div>

    <div class="table-scroll tall rc-table-wrap">
      <table class="data-table">
        <thead>
          <tr>
            <th>引擎</th>
            <th>规则 ID</th>
            <th>#Issue</th>
            <th>专业</th>
            <th>标题</th>
            <th>规范要求</th>
            <th>阈值 / 单位</th>
            <th>特性</th>
          </tr>
        </thead>
        <tbody id="rc-rules-tbody">
          <tr v-if="rc.loading && !rc.overview"><td colspan="8" class="empty-cell">正在读取规则目录…</td></tr>
          <tr v-else-if="rc.filteredRules.length === 0"><td colspan="8" class="empty-cell">{{ rc.rules.length ? '没有符合当前筛选条件的规则' : '暂无可显示的规则目录' }}</td></tr>
          <tr v-for="r in rc.filteredRules" :key="`${r.engine}:${r.id}`">
            <td><span class="st-pill off">{{ engineLabel(r.engine) }}</span></td>
            <td class="cell-mono">{{ r.id }}</td>
            <td class="cell-mono">#{{ r.issue }}</td>
            <td>{{ r.discipline || '—' }}</td>
            <td>{{ r.title }}</td>
            <td>{{ r.requirement }}</td>
            <td class="cell-mono">{{ formatThreshold(r) }}</td>
            <td>
              <div class="rc-tags">
                <span v-if="r.precise_refinable" class="st-pill ok">精确复核</span>
                <span v-if="r.relation" class="st-pill warn" :data-tip="r.relation.note || undefined">{{ r.relation.kind === 'exact' ? `等价 ${r.relation.peer_id}` : `关联 ${r.relation.peer_id}` }}</span>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
