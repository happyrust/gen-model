// 「规范规则」页与概览卡片的只读状态（GET /v1/rule-check/overview）。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { errWhy } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useUiStore } from './uiStore';

export type RuleCheckEngineKind = 'spatial' | 'bran' | 'rooms' | 'attrs' | 'unknown';
export type RuleCheckEngineState = 'ok' | 'unsupported' | 'offline' | 'disabled' | 'error' | 'unknown';
export type RuleCheckConfigState = 'loaded' | 'default_only' | 'missing_explicit' | 'parse_error' | 'unknown';

export interface RuleCheckRelation {
  kind: string;
  peer_id: string;
  is_secondary: boolean;
  note: string;
}

export interface RuleCheckCatalogRow {
  engine: RuleCheckEngineKind;
  id: string;
  issue: number;
  discipline: string;
  title: string;
  requirement: string;
  unit: string;
  threshold_mm?: number | null;
  precise_refinable?: boolean | null;
  relation?: RuleCheckRelation | null;
}

export interface RuleCheckEngineStatus {
  engine: RuleCheckEngineKind;
  label: string;
  endpoint: string;
  state: RuleCheckEngineState;
  rule_count: number;
  http_status?: number | null;
  error?: string | null;
}

export interface RuleCheckCandidatePath {
  source: string;
  path: string;
  exists: boolean;
  active: boolean;
}

export interface RuleCheckRoomsConfigSummary {
  electrical_room_numbers: string[];
  electrical_room_keywords: string[];
  cabinet_name_suffixes: string[];
  battery_name_keywords: string[];
  transformer_name_suffixes: string[];
  cabinet_row_gap_max_mm?: number | null;
  exit_min_spacing_mm?: number | null;
  exit_2_room_len_mm?: number | null;
  exit_3_room_len_mm?: number | null;
}

export interface RuleCheckScopeNamingSummary {
  instrument_site_keywords: string[];
  instrument_tubing_zone_keywords: string[];
  instrument_device_zone_keywords: string[];
  electrical_site_keywords: string[];
  small_box_zone_keywords: string[];
}

export interface RuleCheckConfigSummary {
  state: RuleCheckConfigState;
  explicit: boolean;
  active_path?: string | null;
  candidates: RuleCheckCandidatePath[];
  sections: string[];
  warning?: string | null;
  rooms_configured: boolean;
  rooms_summary?: RuleCheckRoomsConfigSummary | null;
  scope_naming_configured: boolean;
  scope_naming_summary?: RuleCheckScopeNamingSummary | null;
}

export interface RuleCheckOverviewReply {
  schema: number;
  agent_version: string;
  at: string;
  backend_enabled: boolean;
  backend_port?: number | null;
  backend_reachable: boolean;
  total_rules: number;
  ready_engines: number;
  total_engines: number;
  engines: RuleCheckEngineStatus[];
  rules: RuleCheckCatalogRow[];
  config: RuleCheckConfigSummary;
}

export const ENGINE_LABELS: Record<RuleCheckEngineKind, string> = {
  spatial: '空间净距',
  bran: 'BRAN 拓扑',
  rooms: '房间语义',
  attrs: '属性与火灾分区',
  unknown: '未知引擎'
};

export function engineStateBadge(state: RuleCheckEngineState): { tone: string; label: string } {
  switch (state) {
    case 'ok': return { tone: 'ok', label: '就绪' };
    case 'unsupported': return { tone: 'warn', label: '未开放' };
    case 'offline': return { tone: 'bad', label: '离线' };
    case 'disabled': return { tone: 'dis', label: '已禁用' };
    case 'error': return { tone: 'bad', label: '异常' };
    default: return { tone: 'off', label: '未知' };
  }
}

export function configStateBadge(state: RuleCheckConfigState): { tone: string; label: string } {
  switch (state) {
    case 'loaded': return { tone: 'ok', label: '已加载配置' };
    case 'default_only': return { tone: 'off', label: '默认内置配置' };
    case 'missing_explicit': return { tone: 'bad', label: '显式配置缺失' };
    case 'parse_error': return { tone: 'bad', label: '解析失败' };
    default: return { tone: 'off', label: '未知' };
  }
}

export const useRuleCheckStore = defineStore('ruleCheck', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  const overview = shallowRef<RuleCheckOverviewReply | null>(null);
  const loading = ref(false);
  const err = ref('');
  const selectedEngine = ref<'all' | RuleCheckEngineKind>('all');
  const selectedDiscipline = ref('all');
  const keyword = ref('');
  const onlyPrecise = ref(false);
  let reads = 0;

  const engines = computed(() => overview.value?.engines ?? []);
  const rules = computed(() => overview.value?.rules ?? []);
  const config = computed(() => overview.value?.config ?? null);

  const disciplines = computed<string[]>(() => {
    const set = new Set<string>();
    for (const r of rules.value) {
      if (r.discipline) set.add(r.discipline);
    }
    return [...set];
  });

  const filteredRules = computed<RuleCheckCatalogRow[]>(() => {
    const q = keyword.value.trim().toLowerCase();
    const issueQuery = q.startsWith('#') ? q.slice(1) : q;
    return rules.value.filter((r) => {
      if (selectedEngine.value !== 'all' && r.engine !== selectedEngine.value) return false;
      if (selectedDiscipline.value !== 'all' && r.discipline !== selectedDiscipline.value) return false;
      if (onlyPrecise.value && r.precise_refinable !== true) return false;
      if (!q) return true;
      return (
        r.id.toLowerCase().includes(q) ||
        String(r.issue).includes(issueQuery) ||
        r.title.toLowerCase().includes(q) ||
        r.requirement.toLowerCase().includes(q) ||
        r.discipline.toLowerCase().includes(q)
      );
    });
  });

  const readiness = computed<{ tone: string; badge: string; headline: string }>(() => {
    if (err.value && !overview.value) {
      return { tone: 'bad', badge: '读取失败', headline: err.value };
    }
    const ov = overview.value;
    if (!ov) {
      return loading.value
        ? { tone: 'busy', badge: '读取中', headline: '正在读取后端规范目录与 rule_check.toml…' }
        : { tone: 'off', badge: '未读取', headline: '尚未获取规范校验状态' };
    }
    if (!ov.backend_enabled) {
      return { tone: 'dis', badge: '已禁用', headline: '后端服务未启用，规则目录不可用' };
    }
    if (!ov.backend_reachable) {
      const portText = ov.backend_port ? `:${ov.backend_port}` : '';
      return { tone: 'bad', badge: '后端离线', headline: `后端${portText}未运行或不可达` };
    }
    if (ov.ready_engines === ov.total_engines && ov.total_engines > 0) {
      return {
        tone: 'ok',
        badge: '全部就绪',
        headline: `已加载 ${ov.total_rules} 条内置规范规则（${ov.ready_engines} / ${ov.total_engines} 引擎）`
      };
    }
    return {
      tone: 'warn',
      badge: '部分就绪',
      headline: `已就绪 ${ov.ready_engines} / ${ov.total_engines} 引擎，共 ${ov.total_rules} 条规则`
    };
  });

  async function loadOverview(): Promise<void> {
    const mine = ++reads;
    loading.value = true;
    let res: ApiData = null;
    let fail: ApiError | null = null;
    try {
      res = await api('/v1/rule-check/overview');
    } catch (e) {
      if (isStale(e)) return;
      fail = (e || {}) as ApiError;
    }
    if (mine !== reads) return;
    loading.value = false;
    if (fail && fail.status === 401) return;
    if (fail) {
      err.value = fail.status === 404
        ? '当前代理版本暂未开放 /v1/rule-check/overview 接口'
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
      return;
    }
    overview.value = res as RuleCheckOverviewReply;
    err.value = '';
    if (selectedDiscipline.value !== 'all' && !disciplines.value.includes(selectedDiscipline.value)) {
      selectedDiscipline.value = 'all';
    }
  }

  function enter(): void {
    void guarded(() => loadOverview(), keepAsIs);
  }

  function resetFilters(): void {
    selectedEngine.value = 'all';
    selectedDiscipline.value = 'all';
    keyword.value = '';
    onlyPrecise.value = false;
  }

  function resetForTarget(): void {
    reads++;
    overview.value = null;
    loading.value = false;
    err.value = '';
    resetFilters();
  }

  function afterSwitch(): void {
    if (ui.curView === 'rule-check' || ui.curView === 'overview') {
      void guarded(() => loadOverview(), keepAsIs);
    }
  }

  return {
    overview,
    loading,
    err,
    engines,
    rules,
    config,
    disciplines,
    filteredRules,
    selectedEngine,
    selectedDiscipline,
    keyword,
    onlyPrecise,
    readiness,
    loadOverview,
    enter,
    resetFilters,
    resetForTarget,
    afterSwitch
  };
});
