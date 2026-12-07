import fs from 'node:fs';
import path from 'node:path';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { bindRuleCheckWatchers } from '../../src/stores/boot';
import { useFleetStore } from '../../src/stores/fleetStore';
import { backendRuleCheckRefreshKey, useRuleCheckStore, type RuleCheckOverviewReply } from '../../src/stores/ruleCheckStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const okJson = (body: unknown, status = 200) => ({
  status,
  ok: status >= 200 && status < 300,
  text: async () => JSON.stringify(body)
});

function sampleOverview(overrides: Partial<RuleCheckOverviewReply> = {}): RuleCheckOverviewReply {
  return {
    schema: 1,
    agent_version: '0.1.10',
    at: '2026-12-02T10:00:00Z',
    backend_enabled: true,
    backend_port: 8022,
    backend_reachable: true,
    total_rules: 3,
    ready_engines: 4,
    total_engines: 4,
    engines: [
      { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'ok', rule_count: 1, http_status: 200, error: null },
      { engine: 'bran', label: 'BRAN 拓扑', endpoint: '/api/v1/rule-check/bran/rules', state: 'ok', rule_count: 1, http_status: 200, error: null },
      { engine: 'rooms', label: '房间语义', endpoint: '/api/v1/rule-check/rooms/rules', state: 'ok', rule_count: 1, http_status: 200, error: null },
      { engine: 'attrs', label: '属性与火灾分区', endpoint: '/api/v1/rule-check/attrs/rules', state: 'ok', rule_count: 0, http_status: 200, error: null }
    ],
    rules: [
      {
        engine: 'spatial',
        id: 'layout-001',
        issue: 201,
        discipline: '布置',
        title: '安全通道净高',
        requirement: '净高应 >= 2200 mm',
        unit: 'mm',
        threshold_mm: 2200,
        precise_refinable: true,
        relation: null
      },
      {
        engine: 'bran',
        id: 'hyd-007',
        issue: 320,
        discipline: '水工艺',
        title: '阀门前后直管段',
        requirement: '上游满足 3D 直管段',
        unit: 'mm',
        threshold_mm: null,
        precise_refinable: null,
        relation: null
      },
      {
        engine: 'rooms',
        id: 'elec-b22',
        issue: 402,
        discipline: '电气',
        title: '配电室操作通道',
        requirement: '柜前净宽 >= 1500 mm',
        unit: 'mm',
        threshold_mm: 1500,
        precise_refinable: false,
        relation: null
      }
    ],
    config: {
      state: 'loaded',
      explicit: false,
      active_path: 'work/backend/rule_check.toml',
      backend_supports_config: true,
      candidates: [{ source: 'backend_work_dir', path: 'work/backend/rule_check.toml', exists: true, active: true }],
      sections: ['rooms'],
      warning: null,
      rooms_configured: true,
      rooms_summary: {
        electrical_room_numbers: ['R512'],
        electrical_room_keywords: ['配电室'],
        cabinet_name_suffixes: ['RD'],
        battery_name_keywords: ['BT'],
        transformer_name_suffixes: ['TR'],
        cabinet_row_gap_max_mm: 200,
        cabinet_row_depth_tol_mm: 400,
        exit_min_spacing_mm: 6000,
        exit_2_room_len_mm: 7000,
        exit_3_room_len_mm: 60000,
        door_search_margin_mm: 500
      },
      scope_naming_configured: false,
      scope_naming_summary: null
    },
    ...overrides
  };
}

let sent: string[];
beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
});
afterEach(() => vi.unstubAllGlobals());

describe('useRuleCheckStore', () => {
  it('按当前站点请求 /v1/rule-check/overview 与 /v1/sites/<site>/rule-check/overview', async () => {
    vi.stubGlobal('fetch', async (url: string) => {
      sent.push(decodeURIComponent(url));
      return okJson(sampleOverview());
    });
    const pinia = createPinia();
    setActivePinia(pinia);
    const fleet = useFleetStore();
    const rc = useRuleCheckStore();

    await rc.loadOverview();
    expect(sent[0]).toBe('/v1/rule-check/overview');
    expect(rc.readiness.tone).toBe('ok');
    expect(rc.rules).toHaveLength(3);

    fleet.curSite = 'alpha';
    await rc.loadOverview();
    expect(sent[1]).toBe('/v1/sites/alpha/rule-check/overview');
  });

  it('支持按引擎、专业、关键字与精确复核过滤规则', async () => {
    vi.stubGlobal('fetch', async () => okJson(sampleOverview()));
    setActivePinia(createPinia());
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    expect(rc.disciplines).toEqual(['布置', '水工艺', '电气']);
    rc.selectedEngine = 'bran';
    expect(rc.filteredRules.map((r) => r.id)).toEqual(['hyd-007']);

    rc.selectedEngine = 'all';
    rc.onlyPrecise = true;
    expect(rc.filteredRules.map((r) => r.id)).toEqual(['layout-001']);

    rc.onlyPrecise = false;
    rc.keyword = '#402';
    expect(rc.filteredRules.map((r) => r.id)).toEqual(['elec-b22']);

    rc.keyword = '';
    rc.selectedDiscipline = '水工艺';
    expect(rc.filteredRules.map((r) => r.id)).toEqual(['hyd-007']);
  });

  it('目标切换后丢弃在飞的旧答复，不覆盖新站点状态', async () => {
    let resolveInflight!: (v: unknown) => void;
    vi.stubGlobal('fetch', () => new Promise((r) => { resolveInflight = r; }));
    setActivePinia(createPinia());
    const fleet = useFleetStore();
    const rc = useRuleCheckStore();
    fleet.onTargetSwitch({ resetForTarget: rc.resetForTarget });

    const p = rc.loadOverview();
    fleet.curSite = 'beta';
    fleet.switchTarget('');
    resolveInflight(okJson(sampleOverview()));
    await p;

    expect(rc.overview).toBeNull();
    expect(rc.loading).toBe(false);
  });

  it('后端离线和请求失败时呈现正确的只读状态', async () => {
    setActivePinia(createPinia());
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();

    vi.stubGlobal('fetch', async () => okJson(sampleOverview({
      backend_reachable: false,
      ready_engines: 0,
      total_rules: 0,
      rules: [],
      engines: [
        { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'offline', rule_count: 0, http_status: null, error: 'connection refused' }
      ]
    })));
    await rc.loadOverview();
    expect(rc.readiness.tone).toBe('bad');
    expect(rc.readiness.badge).toBe('后端离线');

    vi.stubGlobal('fetch', async () => okJson({ error: 'not_found', message: 'missing' }, 404));
    await rc.loadOverview(true);
    expect(rc.err).toContain('deploy-agent');

    // 4 个引擎全部 unsupported/error 时不得误报「部分就绪」
    vi.stubGlobal('fetch', async () => okJson(sampleOverview({
      backend_reachable: true,
      ready_engines: 0,
      total_engines: 4,
      total_rules: 0,
      rules: [],
      engines: [
        { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'unsupported', rule_count: 0, http_status: 404, error: 'HTTP 404' },
        { engine: 'bran', label: 'BRAN 拓扑', endpoint: '/api/v1/rule-check/bran/rules', state: 'unsupported', rule_count: 0, http_status: 404, error: 'HTTP 404' },
        { engine: 'rooms', label: '房间语义', endpoint: '/api/v1/rule-check/rooms/rules', state: 'unsupported', rule_count: 0, http_status: 404, error: 'HTTP 404' },
        { engine: 'attrs', label: '属性与火灾分区', endpoint: '/api/v1/rule-check/attrs/rules', state: 'unsupported', rule_count: 0, http_status: 404, error: 'HTTP 404' }
      ]
    })));
    await rc.loadOverview(true);
    expect(rc.readiness.tone).toBe('bad');
    expect(rc.readiness.badge).toBe('目录不可用');
  });

  it('代理 caps 缺少 rule_check 时不发请求并显示代理较旧，且校对 schema=1、TTL 缓存与 Option 空数组语义', async () => {
    setActivePinia(createPinia());
    const fleet = useFleetStore();
    const rc = useRuleCheckStore();
    fleet.agentInfo = { schema: 1, caps: ['rooms', 'db'] };

    await rc.loadOverview();
    expect(sent).toHaveLength(0);
    expect(rc.supported).toBe(false);
    expect(rc.readiness.tone).toBe('warn');
    expect(rc.readiness.badge).toBe('代理较旧');

    let fetches = 0;
    fleet.agentInfo = { schema: 1, caps: ['rooms', 'rule_check'] };
    vi.stubGlobal('fetch', async () => {
      fetches++;
      return fetches === 1
        ? okJson({ schema: 2, engines: [], rules: [], config: {} })
        : okJson(sampleOverview({
          config: {
            state: 'loaded',
            explicit: false,
            active_path: 'work/backend/rule_check.toml',
            candidates: [],
            sections: ['rooms'],
            warning: null,
            rooms_configured: true,
            rooms_summary: {
              electrical_room_numbers: [],
              electrical_room_keywords: null,
              cabinet_name_suffixes: ['RD'],
              battery_name_keywords: null,
              transformer_name_suffixes: null,
              cabinet_row_gap_max_mm: 5500,
              exit_min_spacing_mm: null,
              exit_2_room_len_mm: null,
              exit_3_room_len_mm: null
            },
            scope_naming_configured: false,
            scope_naming_summary: null
          }
        }));
    });

    await rc.loadOverview();
    expect(fetches).toBe(1);
    expect(rc.overview).toBeNull();
    expect(rc.err).toContain('schema=1');

    await rc.loadOverview();
    expect(fetches).toBe(2);
    expect(rc.err).toBe('');
    expect(rc.config?.rooms_summary?.electrical_room_numbers).toEqual([]);
    expect(rc.config?.rooms_summary?.electrical_room_keywords).toBeNull();

    // TTL 30s 内再次 enter()/loadOverview() 命中缓存不发请求，refresh() / force=true 强制刷新
    await rc.loadOverview();
    expect(fetches).toBe(2);
    await rc.loadOverview(true);
    expect(fetches).toBe(3);
  });

  it('backendRuleCheckRefreshKey 按 status.json 的 services[].name 与 stack.first_run 生成状态键并驱动自动刷新', async () => {
    const rawStatus = JSON.parse(
      fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'status.json'), 'utf8')
    ) as {
      stack: { first_run: boolean };
      services: Array<{ name: string; enabled: boolean; state: string }>;
    };
    expect(backendRuleCheckRefreshKey(rawStatus)).toBe('false:true:ok');

    const cloneWith = (firstRun: boolean, backendPatch: Partial<{ name: string; enabled: boolean; state: string }> | null) => ({
      stack: { first_run: firstRun },
      services: rawStatus.services
        .filter((s) => s.name !== 'backend' || backendPatch !== null)
        .map((s) => (s.name === 'backend' && backendPatch ? { ...s, ...backendPatch } : s))
    });
    expect(backendRuleCheckRefreshKey(cloneWith(false, { state: 'stopped' }))).toBe('false:true:stopped');
    expect(backendRuleCheckRefreshKey(cloneWith(true, { state: 'ok' }))).toBe('true:true:ok');
    expect(backendRuleCheckRefreshKey(cloneWith(false, { enabled: false, state: 'stopped' }))).toBe('false:false:stopped');
    expect(backendRuleCheckRefreshKey(cloneWith(false, null))).toBe('');

    const pinia = createPinia();
    setActivePinia(pinia);
    let fetches = 0;
    vi.stubGlobal('fetch', async () => {
      fetches++;
      return okJson(sampleOverview());
    });
    const fleet = useFleetStore();
    const ui = useUiStore();
    const status = useStatusStore();
    ui.curView = 'overview';
    fleet.agentInfo = { schema: 1, caps: ['rooms', 'rule_check'] };

    const stopWatchers = bindRuleCheckWatchers();
    try {
      status.lastStatus = cloneWith(false, { state: 'stopped' });
      await nextTick();
      await vi.waitFor(() => expect(fetches).toBe(1));

      // 相同状态轮询不重复刷新
      status.lastStatus = cloneWith(false, { state: 'stopped' });
      await nextTick();
      expect(fetches).toBe(1);

      // stopped -> ok 状态变化触发 refresh()
      status.lastStatus = cloneWith(false, { state: 'ok' });
      await nextTick();
      await vi.waitFor(() => expect(fetches).toBe(2));

      // first_run: true -> false 状态变化触发 refresh()
      status.lastStatus = cloneWith(true, { state: 'stopped' });
      await nextTick();
      await vi.waitFor(() => expect(fetches).toBe(3));
      status.lastStatus = cloneWith(false, { state: 'stopped' });
      await nextTick();
      await vi.waitFor(() => expect(fetches).toBe(4));
    } finally {
      stopWatchers();
    }
  });

  it('loadRulePack 等待 revisions 期间交错触发 saveRulePack 不会卡死 packLoading 或 packSaving', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const fleet = useFleetStore();
    fleet.agentInfo = { schema: 1, caps: ['rooms', 'rule_check'] };
    const rc = useRuleCheckStore();

    let resolveRevisions!: () => void;
    const revGate = new Promise<void>((resolve) => { resolveRevisions = resolve; });
    let revCalls = 0;

    vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'GET') {
        return okJson({
          schema: 1,
          pack: {
            project: 'AMS',
            revision: 1,
            checksum: 'sha256:rev1',
            active: true,
            overrides: {},
            actor: 'ops',
            comment: 'init',
            created_at: '2026-12-04T09:00:00Z'
          }
        });
      }
      if (url.endsWith('/v1/rule-check/rule-pack/revisions')) {
        revCalls++;
        if (revCalls === 1) {
          await revGate;
        }
        return okJson({
          schema: 1,
          project: 'AMS',
          total: 1,
          limit: 50,
          offset: 0,
          items: []
        });
      }
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'PUT') {
        return okJson({
          schema: 1,
          pack: {
            project: 'AMS',
            revision: 2,
            checksum: 'sha256:rev2',
            active: true,
            overrides: { 'layout-022': { threshold_mm: 250 } },
            actor: 'ops',
            comment: 'save',
            created_at: '2026-12-04T10:00:00Z'
          }
        });
      }
      return okJson({}, 404);
    });

    const loadP = rc.loadRulePack();
    await vi.waitFor(() => expect(rc.rulePack?.revision).toBe(1));
    expect(rc.packLoading).toBe(true);

    rc.setDraftOverride('layout-022', { threshold_mm: 250 });
    const saved = await rc.saveRulePack('save');
    expect(saved).toBe(true);
    expect(rc.packSaving).toBe(false);
    expect(rc.rulePack?.revision).toBe(2);

    resolveRevisions();
    await loadP;
    expect(rc.packLoading).toBe(false);
    expect(rc.packSaving).toBe(false);
  });
});
