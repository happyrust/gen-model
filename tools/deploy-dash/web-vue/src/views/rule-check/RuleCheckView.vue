<script setup lang="ts">
// 规范规则监控页（只读）：展示 4 个规则校验引擎就绪度、rule_check.toml 外置配置发现状态，以及全量规范规则目录。
import { computed, ref, watch } from 'vue';
import AppIcon from '../../components/icons/AppIcon.vue';
import {
  configStateBadge, ENGINE_LABELS, engineStateBadge, useRuleCheckStore,
  type RuleCheckCatalogRow, type RuleCheckEngineKind, type RuleCheckSeverity
} from '../../stores/ruleCheckStore';
import { useUiStore } from '../../stores/uiStore';

const ui = useUiStore();
const rc = useRuleCheckStore();
const packComment = ref('');
const rawThresholdInputs = ref<Record<string, string>>({});
const thresholdErrors = ref<Record<string, string>>({});
const NON_SCALAR_SPATIAL_RULES = new Set(['hyd-004-2', 'hvac-007', 'elec-b35']);
const MAX_THRESHOLD_MM = 1_000_000;

const hasThresholdErrors = computed(() => Object.keys(thresholdErrors.value).length > 0);
const showGovernancePanel = computed(
  () => rc.supported && Boolean(rc.overview?.backend_enabled && rc.overview?.backend_reachable)
);
const showGovernanceColumn = computed(() => rc.editMode && Boolean(rc.rulePack));

function clearThresholdInputState(): void {
  rawThresholdInputs.value = {};
  thresholdErrors.value = {};
}

watch(() => rc.rulePack, () => {
  clearThresholdInputState();
});

function supportsThresholdOverride(r: RuleCheckCatalogRow): boolean {
  return r.engine === 'spatial' && !NON_SCALAR_SPATIAL_RULES.has(r.id);
}

async function toggleGovernanceEditor(): Promise<void> {
  if (!rc.editMode) {
    rc.editMode = true;
    if (!rc.rulePack) {
      await rc.loadRulePack();
    }
  } else {
    rc.editMode = false;
  }
}

async function onSaveRulePack(): Promise<void> {
  if (hasThresholdErrors.value) return;
  const ok = await rc.saveRulePack(packComment.value);
  if (ok) {
    packComment.value = '';
    clearThresholdInputState();
  }
}

async function onReloadRulePack(): Promise<void> {
  clearThresholdInputState();
  await rc.loadRulePack();
}

function onResetDraft(): void {
  rc.resetDraft();
  clearThresholdInputState();
}

function isRuleEnabled(ruleId: string): boolean {
  return rc.draftOverrides[ruleId]?.enabled !== false;
}

function overrideThresholdValue(ruleId: string): string {
  if (ruleId in rawThresholdInputs.value) {
    return rawThresholdInputs.value[ruleId];
  }
  const th = rc.draftOverrides[ruleId]?.threshold_mm;
  return th == null ? '' : String(th);
}

function overrideSeverityValue(ruleId: string): string {
  return rc.draftOverrides[ruleId]?.severity ?? '';
}

function onThresholdInput(ruleId: string, raw: string): void {
  const nextRaw = { ...rawThresholdInputs.value, [ruleId]: raw };
  const nextErr = { ...thresholdErrors.value };
  const trimmed = raw.trim();
  if (!trimmed) {
    delete nextRaw[ruleId];
    delete nextErr[ruleId];
    rawThresholdInputs.value = nextRaw;
    thresholdErrors.value = nextErr;
    rc.setDraftOverride(ruleId, { threshold_mm: undefined });
    return;
  }
  const num = Number(trimmed);
  if (!Number.isFinite(num) || num < 0 || num > MAX_THRESHOLD_MM) {
    nextErr[ruleId] = `阈值需在 0..${MAX_THRESHOLD_MM} mm`;
    rawThresholdInputs.value = nextRaw;
    thresholdErrors.value = nextErr;
    return;
  }
  delete nextErr[ruleId];
  rawThresholdInputs.value = nextRaw;
  thresholdErrors.value = nextErr;
  rc.setDraftOverride(ruleId, { threshold_mm: num });
}

function onSeverityChange(ruleId: string, raw: string): void {
  rc.setDraftOverride(ruleId, {
    severity: (raw || undefined) as RuleCheckSeverity | undefined
  });
}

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

    <section v-if="showGovernancePanel" id="rc-governance-panel" class="rc-config" aria-label="项目规则包治理">
      <div class="rc-config-head">
        <div>
          <span class="rc-config-title">项目规则包治理（CAS 版本控制）</span>
          <span v-if="rc.rulePack" id="rc-pack-rev-badge" class="st-pill ok">rev.{{ rc.rulePack.revision }}</span>
          <span v-if="rc.dirtyCount > 0" id="rc-pack-dirty-badge" class="st-pill warn">{{ rc.dirtyCount }} 项未保存</span>
        </div>
        <div class="card-tools">
          <button id="btn-rc-pack-toggle" type="button" class="btn-sm ghost" :disabled="rc.packLoading" @click="toggleGovernanceEditor()">
            {{ rc.editMode ? '收起规则治理' : '管理规则包' }}
          </button>
          <button v-if="rc.editMode" id="btn-rc-pack-reload" type="button" class="btn-sm ghost" :disabled="rc.packLoading" @click="onReloadRulePack()">重新拉取</button>
        </div>
      </div>
      <div v-if="rc.packErr" id="rc-pack-err" class="db-banner bad" role="status">{{ rc.packErr }}</div>
      <div v-if="rc.packMsg" id="rc-pack-msg" class="db-banner ok" role="status">{{ rc.packMsg }}</div>
      <div v-if="rc.editMode && rc.rulePack" class="rc-config-grid">
        <div class="rc-config-box">
          <h4>当前生效版本</h4>
          <p class="card-note cell-mono">checksum: {{ rc.rulePack.checksum }}</p>
          <div class="rc-filters">
            <input id="rc-pack-comment-input" type="text" :value="packComment" placeholder="变更说明（可选）" aria-label="规则包变更说明" @input="packComment = valueOf($event)">
            <button id="btn-rc-pack-save" type="button" class="btn-sm primary" :disabled="rc.packSaving || rc.dirtyCount === 0 || hasThresholdErrors || !rc.rulePack" @click="onSaveRulePack()">保存新版本</button>
            <button id="btn-rc-pack-reset" type="button" class="btn-sm ghost" :disabled="rc.packSaving || (rc.dirtyCount === 0 && !hasThresholdErrors)" @click="onResetDraft()">撤销更改</button>
          </div>
        </div>
        <div class="rc-config-box">
          <h4>修订历史与回滚</h4>
          <ul v-if="rc.rulePackRevisions.length" id="rc-pack-revisions-list" class="rc-cand-list">
            <li v-for="rev in rc.rulePackRevisions" :key="rev.revision" class="rc-cand-item">
              <span class="st-pill" :class="rev.active ? 'ok' : 'off'">rev.{{ rev.revision }}</span>
              <span class="cell-mono">{{ rev.actor }}</span>
              <span>{{ rev.comment || '无备注' }}</span>
              <button v-if="!rev.active" :id="`btn-rc-rollback-${rev.revision}`" type="button" class="btn-sm ghost" :disabled="rc.packSaving || !rc.rulePack" @click="rc.rollbackRulePack(rev.revision, `回滚至 rev.${rev.revision}`)">回滚到此版本</button>
            </li>
          </ul>
          <div v-else class="cell-muted">暂无历史修订（当前为内置默认 rev.0）</div>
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
            <th v-if="showGovernanceColumn">项目治理覆盖</th>
          </tr>
        </thead>
        <tbody id="rc-rules-tbody">
          <tr v-if="rc.loading && !rc.overview"><td :colspan="showGovernanceColumn ? 9 : 8" class="empty-cell">正在读取规则目录…</td></tr>
          <tr v-else-if="rc.filteredRules.length === 0"><td :colspan="showGovernanceColumn ? 9 : 8" class="empty-cell">{{ rc.rules.length ? '没有符合当前筛选条件的规则' : '暂无可显示的规则目录' }}</td></tr>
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
            <td v-if="showGovernanceColumn">
              <div class="rc-tags">
                <label class="rc-toggle">
                  <input :id="`rc-ov-enabled-${r.id}`" type="checkbox" :checked="isRuleEnabled(r.id)" @change="rc.setDraftOverride(r.id, { enabled: checkedOf($event) })">
                  启用
                </label>
                <input
                  v-if="supportsThresholdOverride(r)"
                  :id="`rc-ov-threshold-${r.id}`"
                  type="number"
                  min="0"
                  :max="MAX_THRESHOLD_MM"
                  step="1"
                  :value="overrideThresholdValue(r.id)"
                  :aria-invalid="Boolean(thresholdErrors[r.id])"
                  placeholder="阈值mm"
                  aria-label="阈值覆盖"
                  style="width: 78px"
                  @input="onThresholdInput(r.id, valueOf($event))"
                >
                <span v-if="thresholdErrors[r.id]" :id="`rc-ov-threshold-err-${r.id}`" class="st-pill bad">{{ thresholdErrors[r.id] }}</span>
                <select :id="`rc-ov-severity-${r.id}`" aria-label="严重度覆盖" :value="overrideSeverityValue(r.id)" @change="onSeverityChange(r.id, valueOf($event))">
                  <option value="">默认级别</option>
                  <option value="error">error</option>
                  <option value="warning">warning</option>
                  <option value="reminder">reminder</option>
                  <option value="semi_auto">semi_auto</option>
                </select>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
</template>
