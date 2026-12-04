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
export type RuleCheckSeverity = 'error' | 'warning' | 'reminder' | 'semi_auto';

export interface RuleCheckOverride {
  enabled?: boolean;
  threshold_mm?: number;
  severity?: RuleCheckSeverity;
  note?: string;
}

export interface RuleCheckPackRecord {
  project: string;
  revision: number;
  checksum: string;
  active: boolean;
  overrides: Record<string, RuleCheckOverride>;
  actor: string;
  comment: string;
  rollback_from_revision?: number | null;
  created_at: string;
}

export interface RuleCheckPackReply {
  schema: number;
  agent_version: string;
  at: string;
  pack: RuleCheckPackRecord;
}

export interface RuleCheckPackRevisionsReply {
  schema: number;
  agent_version: string;
  at: string;
  project: string;
  total: number;
  limit: number;
  offset: number;
  items: RuleCheckPackRecord[];
}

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
  electrical_room_numbers: string[] | null;
  electrical_room_keywords: string[] | null;
  cabinet_name_suffixes: string[] | null;
  battery_name_keywords: string[] | null;
  transformer_name_suffixes: string[] | null;
  cabinet_row_gap_max_mm?: number | null;
  cabinet_row_depth_tol_mm?: number | null;
  exit_min_spacing_mm?: number | null;
  exit_2_room_len_mm?: number | null;
  exit_3_room_len_mm?: number | null;
  door_search_margin_mm?: number | null;
}

export interface RuleCheckScopeNamingSummary {
  instrument_site_keywords: string[] | null;
  instrument_tubing_zone_keywords: string[] | null;
  instrument_device_zone_keywords: string[] | null;
  electrical_site_keywords: string[] | null;
  small_box_zone_keywords: string[] | null;
}

export interface RuleCheckConfigSummary {
  state: RuleCheckConfigState;
  explicit: boolean;
  active_path?: string | null;
  backend_supports_config?: boolean | null;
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

export const RULE_CHECK_AGENT_OLD = '当前代理版本不支持规范校验目录接口，请升级 deploy-agent';
export const CACHE_TTL_MS = 30_000;

export function isValidOverviewReply(v: unknown): v is RuleCheckOverviewReply {
  if (!v || typeof v !== 'object') return false;
  const o = v as Record<string, unknown>;
  return (
    o.schema === 1 &&
    Array.isArray(o.engines) &&
    Array.isArray(o.rules) &&
    Boolean(o.config && typeof o.config === 'object')
  );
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

export function configStateBadge(
  state: RuleCheckConfigState,
  backendSupportsConfig?: boolean | null
): { tone: string; label: string } {
  if (backendSupportsConfig === false && state !== 'default_only') {
    return { tone: 'warn', label: '后端版本不支持读取' };
  }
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

  // 项目级版本化规则包治理态（#513 M2-3）
  const rulePack = shallowRef<RuleCheckPackRecord | null>(null);
  const rulePackRevisions = shallowRef<RuleCheckPackRecord[]>([]);
  const draftOverrides = ref<Record<string, RuleCheckOverride>>({});
  const editMode = ref(false);
  const packLoading = ref(false);
  const packSaving = ref(false);
  const packErr = ref('');
  const packMsg = ref('');

  let reads = 0;
  let packStateGen = 0;
  let packLoadGen = 0;
  let packSaveGen = 0;
  let lastLoadedAt = 0;
  let lastLoadedKey = '';

  function overridesEqual(a?: RuleCheckOverride | null, b?: RuleCheckOverride | null): boolean {
    const normEn = (v?: boolean) => (v === false ? false : undefined);
    const normNote = (v?: string) => (v && v.trim() ? v.trim() : undefined);
    return (
      normEn(a?.enabled) === normEn(b?.enabled) &&
      (a?.threshold_mm ?? undefined) === (b?.threshold_mm ?? undefined) &&
      (a?.severity ?? undefined) === (b?.severity ?? undefined) &&
      normNote(a?.note) === normNote(b?.note)
    );
  }

  const dirtyCount = computed<number>(() => {
    const base = rulePack.value?.overrides ?? {};
    const draft = draftOverrides.value;
    const keys = new Set([...Object.keys(base), ...Object.keys(draft)]);
    let changed = 0;
    for (const k of keys) {
      if (!overridesEqual(base[k], draft[k])) {
        changed++;
      }
    }
    return changed;
  });

  const supported = computed<boolean>(() => {
    const info = fleet.agentInfo;
    return !(info && Array.isArray(info.caps) && !info.caps.includes('rule_check'));
  });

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
    if (!supported.value) {
      return { tone: 'warn', badge: '代理较旧', headline: RULE_CHECK_AGENT_OLD };
    }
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
      return { tone: 'dis', badge: '未配置或已禁用', headline: '后端服务未配置或已禁用，规则目录不可用' };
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
    if (ov.ready_engines === 0 && ov.total_engines > 0) {
      return {
        tone: 'bad',
        badge: '目录不可用',
        headline: '后端已运行，但 4 个规则目录接口均未开放或异常'
      };
    }
    return {
      tone: 'warn',
      badge: '部分就绪',
      headline: `已就绪 ${ov.ready_engines} / ${ov.total_engines} 引擎，共 ${ov.total_rules} 条规则`
    };
  });

  async function loadOverview(force = false): Promise<void> {
    if (!supported.value) {
      reads++;
      overview.value = null;
      err.value = '';
      loading.value = false;
      lastLoadedAt = 0;
      lastLoadedKey = '';
      return;
    }
    const targetKey = `${fleet.activeBase}\0${fleet.curSite}`;
    if (!force && !err.value && overview.value && lastLoadedKey === targetKey && Date.now() - lastLoadedAt < CACHE_TTL_MS) {
      return;
    }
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
        ? RULE_CHECK_AGENT_OLD
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
      return;
    }
    if (!isValidOverviewReply(res)) {
      err.value = '代理返回的规范校验数据结构无效（需要 schema=1）';
      return;
    }
    overview.value = res;
    err.value = '';
    lastLoadedAt = Date.now();
    lastLoadedKey = targetKey;
    if (selectedDiscipline.value !== 'all' && !disciplines.value.includes(selectedDiscipline.value)) {
      selectedDiscipline.value = 'all';
    }
  }

  function enter(): void {
    void guarded(() => loadOverview(false), keepAsIs);
  }

  function refresh(): void {
    void guarded(() => loadOverview(true), keepAsIs);
  }

  function resetFilters(): void {
    selectedEngine.value = 'all';
    selectedDiscipline.value = 'all';
    keyword.value = '';
    onlyPrecise.value = false;
  }

  function resetForTarget(): void {
    reads++;
    packStateGen++;
    packLoadGen++;
    packSaveGen++;
    lastLoadedAt = 0;
    lastLoadedKey = '';
    overview.value = null;
    loading.value = false;
    err.value = '';
    rulePack.value = null;
    rulePackRevisions.value = [];
    draftOverrides.value = {};
    editMode.value = false;
    packLoading.value = false;
    packSaving.value = false;
    packErr.value = '';
    packMsg.value = '';
    resetFilters();
  }

  function cloneOverrides(src?: Record<string, RuleCheckOverride> | null): Record<string, RuleCheckOverride> {
    const out: Record<string, RuleCheckOverride> = {};
    if (!src) return out;
    for (const [k, v] of Object.entries(src)) {
      if (v && typeof v === 'object') {
        out[k] = { ...v };
      }
    }
    return out;
  }

  function setDraftOverride(ruleId: string, patch: Partial<RuleCheckOverride>): void {
    const next = { ...(draftOverrides.value[ruleId] ?? {}), ...patch };
    if (next.enabled === true) delete next.enabled;
    if (next.threshold_mm === undefined || Number.isNaN(next.threshold_mm)) delete next.threshold_mm;
    if (!next.severity) delete next.severity;
    if (!next.note || !next.note.trim()) delete next.note;
    const updated = { ...draftOverrides.value };
    if (Object.keys(next).length === 0) {
      delete updated[ruleId];
    } else {
      updated[ruleId] = next;
    }
    draftOverrides.value = updated;
    packMsg.value = '';
  }

  function resetDraft(): void {
    draftOverrides.value = cloneOverrides(rulePack.value?.overrides);
    packErr.value = '';
    packMsg.value = '';
  }

  async function loadRevisionsOnly(stateGen: number): Promise<void> {
    try {
      const revRes = (await api('/v1/rule-check/rule-pack/revisions')) as RuleCheckPackRevisionsReply | null;
      if (stateGen !== packStateGen) return;
      if (revRes && revRes.schema === 1 && Array.isArray(revRes.items)) {
        rulePackRevisions.value = revRes.items;
      }
    } catch {
      // 修订历史拉取失败不阻断当前包展示
    }
  }

  async function loadRulePack(): Promise<void> {
    if (!supported.value) return;
    const stateGen = ++packStateGen;
    const loadGen = ++packLoadGen;
    packLoading.value = true;
    packErr.value = '';
    try {
      const packRes = (await api('/v1/rule-check/rule-pack')) as RuleCheckPackReply | null;
      if (stateGen !== packStateGen) return;
      if (!packRes || packRes.schema !== 1 || !packRes.pack) {
        packErr.value = '当前代理或后端版本暂不支持项目规则包治理接口';
        return;
      }
      rulePack.value = packRes.pack;
      draftOverrides.value = cloneOverrides(packRes.pack.overrides);
      await loadRevisionsOnly(stateGen);
    } catch (e) {
      if (isStale(e) || stateGen !== packStateGen) return;
      const fail = (e || {}) as ApiError;
      if (fail.status === 401) return;
      packErr.value = fail.status === 404
        ? '当前代理或后端版本暂不支持项目规则包治理接口'
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
    } finally {
      if (loadGen === packLoadGen) {
        packLoading.value = false;
      }
    }
  }

  async function saveRulePack(comment = ''): Promise<boolean> {
    if (packSaving.value) return false;
    if (!rulePack.value) {
      packErr.value = '尚未加载当前规则包版本，请先重新拉取';
      return false;
    }
    const stateGen = ++packStateGen;
    const saveGen = ++packSaveGen;
    const expected_revision = rulePack.value.revision;
    packSaving.value = true;
    packErr.value = '';
    packMsg.value = '';
    try {
      const res = (await api('/v1/rule-check/rule-pack', {
        method: 'PUT',
        body: JSON.stringify({
          expected_revision,
          overrides: draftOverrides.value,
          comment: comment.trim()
        })
      })) as RuleCheckPackReply | null;
      if (stateGen !== packStateGen) return false;
      if (!res || res.schema !== 1 || !res.pack) {
        packErr.value = '保存规则包返回格式无效';
        return false;
      }
      rulePack.value = res.pack;
      draftOverrides.value = cloneOverrides(res.pack.overrides);
      packMsg.value = `已保存规则包 rev.${res.pack.revision}`;
      void loadRevisionsOnly(stateGen);
      return true;
    } catch (e) {
      if (isStale(e) || stateGen !== packStateGen) return false;
      const fail = (e || {}) as ApiError;
      if (fail.status === 401) return false;
      packErr.value = fail.status === 409
        ? '规则包已被他人更新（CAS 版本冲突），请重新加载后重试'
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
      return false;
    } finally {
      if (saveGen === packSaveGen) {
        packSaving.value = false;
      }
    }
  }

  async function rollbackRulePack(targetRevision: number, comment = ''): Promise<boolean> {
    if (packSaving.value) return false;
    if (!rulePack.value) {
      packErr.value = '尚未加载当前规则包版本，请先重新拉取';
      return false;
    }
    const stateGen = ++packStateGen;
    const saveGen = ++packSaveGen;
    const expected_revision = rulePack.value.revision;
    packSaving.value = true;
    packErr.value = '';
    packMsg.value = '';
    try {
      const res = (await api('/v1/rule-check/rule-pack/rollback', {
        method: 'POST',
        body: JSON.stringify({
          expected_revision,
          target_revision: targetRevision,
          comment: comment.trim()
        })
      })) as RuleCheckPackReply | null;
      if (stateGen !== packStateGen) return false;
      if (!res || res.schema !== 1 || !res.pack) {
        packErr.value = '回滚规则包返回格式无效';
        return false;
      }
      rulePack.value = res.pack;
      draftOverrides.value = cloneOverrides(res.pack.overrides);
      packMsg.value = `已回滚至 rev.${targetRevision}（生成新修订 rev.${res.pack.revision}）`;
      void loadRevisionsOnly(stateGen);
      return true;
    } catch (e) {
      if (isStale(e) || stateGen !== packStateGen) return false;
      const fail = (e || {}) as ApiError;
      if (fail.status === 401) return false;
      packErr.value = fail.status === 409
        ? '规则包已被他人更新（CAS 版本冲突），请重新加载后重试'
        : errWhy(fail, fleet.activeBase, fleet.pageHost);
      return false;
    } finally {
      if (saveGen === packSaveGen) {
        packSaving.value = false;
      }
    }
  }

  return {
    overview,
    loading,
    err,
    supported,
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
    rulePack,
    rulePackRevisions,
    draftOverrides,
    editMode,
    dirtyCount,
    packLoading,
    packSaving,
    packErr,
    packMsg,
    loadOverview,
    loadRulePack,
    setDraftOverride,
    resetDraft,
    saveRulePack,
    rollbackRulePack,
    enter,
    refresh,
    resetFilters,
    resetForTarget
  };
});

/** 生成用于触发规范校验概览自动刷新的后端快照状态键，仅关心 `first_run` 与后端服务启停状态。 */
export function backendRuleCheckRefreshKey(snap: unknown): string {
  if (!snap || typeof snap !== 'object') return '';
  const s = snap as { stack?: { first_run?: boolean } | null; services?: unknown };
  if (!Array.isArray(s.services)) return '';
  const be = (s.services as Array<{ name?: string; state?: string; enabled?: boolean }>).find(
    (row) => Boolean(row) && row.name === 'backend'
  );
  return be ? `${Boolean(s.stack?.first_run)}:${be.enabled !== false}:${be.state ?? ''}` : '';
}
