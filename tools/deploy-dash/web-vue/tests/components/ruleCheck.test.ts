import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useRuleCheckStore, type RuleCheckOverviewReply } from '../../src/stores/ruleCheckStore';
import { useUiStore } from '../../src/stores/uiStore';
import RuleCheckSummaryCard from '../../src/views/overview/RuleCheckSummaryCard.vue';
import RuleCheckView from '../../src/views/rule-check/RuleCheckView.vue';

const okJson = (body: unknown, status = 200) => ({
  status,
  ok: status >= 200 && status < 300,
  text: async () => JSON.stringify(body)
});

function fixtureOverview(overrides: Partial<RuleCheckOverviewReply> = {}): RuleCheckOverviewReply {
  return {
    schema: 1,
    agent_version: '0.1.10',
    at: '2026-12-02T10:00:00Z',
    backend_enabled: true,
    backend_port: 8022,
    backend_reachable: true,
    total_rules: 2,
    ready_engines: 4,
    total_engines: 4,
    engines: [
      { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'ok', rule_count: 1, http_status: 200, error: null },
      { engine: 'bran', label: 'BRAN 拓扑', endpoint: '/api/v1/rule-check/bran/rules', state: 'ok', rule_count: 1, http_status: 200, error: null },
      { engine: 'rooms', label: '房间语义', endpoint: '/api/v1/rule-check/rooms/rules', state: 'ok', rule_count: 0, http_status: 200, error: null },
      { engine: 'attrs', label: '属性与火灾分区', endpoint: '/api/v1/rule-check/attrs/rules', state: 'ok', rule_count: 0, http_status: 200, error: null }
    ],
    rules: [
      {
        engine: 'spatial',
        id: 'layout-022',
        issue: 222,
        discipline: '布置',
        title: '双金属温度计操作空间',
        requirement: '操作净距 >= 300 mm',
        unit: 'mm',
        threshold_mm: 300,
        precise_refinable: true,
        relation: { kind: 'exact', peer_id: 'layout-023', is_secondary: false, note: '等价规则' }
      },
      {
        engine: 'bran',
        id: 'inst-024',
        issue: 314,
        discipline: '仪控',
        title: '仪表引压管最小坡度',
        requirement: '坡度 >= 1%',
        unit: '%',
        threshold_mm: null,
        precise_refinable: null,
        relation: null
      }
    ],
    config: {
      state: 'loaded',
      explicit: false,
      active_path: 'work/backend/rule_check.toml',
      backend_supports_config: true,
      candidates: [
        { source: 'backend_work_dir', path: 'work/backend/rule_check.toml', exists: true, active: true },
        { source: 'backend_resource', path: 'work/backend/resource/rule_check.toml', exists: false, active: false }
      ],
      sections: ['rooms', 'scope_naming'],
      warning: null,
      rooms_configured: true,
      rooms_summary: {
        electrical_room_numbers: ['R512'],
        electrical_room_keywords: [],
        cabinet_name_suffixes: ['RD'],
        battery_name_keywords: null,
        transformer_name_suffixes: ['TR'],
        cabinet_row_gap_max_mm: 5500,
        cabinet_row_depth_tol_mm: 400,
        exit_min_spacing_mm: 6000,
        exit_2_room_len_mm: null,
        exit_3_room_len_mm: null,
        door_search_margin_mm: 500
      },
      scope_naming_configured: true,
      scope_naming_summary: {
        instrument_site_keywords: ['INSTHB'],
        instrument_tubing_zone_keywords: ['ITUB'],
        instrument_device_zone_keywords: ['INST'],
        electrical_site_keywords: ['ELECHB'],
        small_box_zone_keywords: ['YK']
      }
    },
    ...overrides
  };
}

let mounted: VueWrapper[] = [];
beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  vi.stubGlobal('fetch', async () => okJson(fixtureOverview()));
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

describe('规范规则概览卡与只读目录页', () => {
  it('概览卡片展示就绪度与 rule_check.toml 状态，点击可切到规范规则页', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const card = mount(RuleCheckSummaryCard, { global: { plugins: [pinia] } });
    mounted.push(card);

    expect(card.find('#rc-overview-badge').text()).toBe('全部就绪');
    expect(card.find('#rc-overview-line').text()).toContain('2 条内置规范规则');
    expect(card.find('#rc-overview-config').text()).toContain('work/backend/rule_check.toml');
    expect(card.findAll('#rc-overview-engines .rc-summary-item')).toHaveLength(4);

    await card.find('#rc-overview-link').trigger('click');
    expect(ui.curView).toBe('rule-check');
  });

  it('目录页展示 4 引擎状态、rule_check.toml 优先级链并响应前端过滤', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(view);
    await nextTick();

    expect(view.find('#view-rule-check').classes()).not.toContain('hidden');
    expect(view.findAll('#rc-engines-strip .rc-engine-card')).toHaveLength(4);
    expect(view.findAll('#rc-candidates-list li')).toHaveLength(2);
    expect(view.find('#rc-config-panel').text()).toContain('R512');
    expect(view.find('#rc-config-panel').text()).toContain('（已显式清空）');
    expect(view.find('#rc-config-panel').text()).toContain('（默认）');
    expect(view.find('#rc-config-panel').text()).toContain('5500 mm');
    expect(view.find('#rc-config-panel').text()).toContain('400 mm');
    expect(view.find('#rc-config-panel').text()).toContain('500 mm');
    expect(view.find('#rc-config-panel').text()).toContain('INSTHB');
    expect(view.find('.seg-tabs').attributes('role')).toBe('group');
    expect(view.find('#rc-filter-all').attributes('aria-pressed')).toBe('true');
    expect(view.findAll('#rc-rules-tbody tr')).toHaveLength(2);

    await view.find('#rc-filter-bran').trigger('click');
    expect(view.find('#rc-filter-bran').attributes('aria-pressed')).toBe('true');
    expect(view.findAll('#rc-rules-tbody tr')).toHaveLength(1);
    expect(view.find('#rc-rules-tbody').text()).toContain('inst-024');

    await view.find('#rc-filter-all').trigger('click');
    await view.find('#rc-keyword-input').setValue('#222');
    expect(view.findAll('#rc-rules-tbody tr')).toHaveLength(1);
    expect(view.find('#rc-rules-tbody').text()).toContain('等价 layout-023');
  });

  it('parse_error 与后端离线时显示告警条与空表提示', async () => {
    vi.stubGlobal('fetch', async () => okJson(fixtureOverview({
      backend_reachable: false,
      ready_engines: 0,
      total_rules: 0,
      rules: [],
      engines: [
        { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'offline', rule_count: 0, http_status: null, error: 'offline' }
      ],
      config: {
        state: 'parse_error',
        explicit: true,
        active_path: null,
        backend_supports_config: null,
        candidates: [{ source: 'RULE_CHECK_CONFIG', path: 'bad.toml', exists: true, active: false }],
        sections: [],
        warning: 'bad.toml 解析失败',
        rooms_configured: false,
        rooms_summary: null,
        scope_naming_configured: false,
        scope_naming_summary: null
      }
    })));

    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const card = mount(RuleCheckSummaryCard, { global: { plugins: [pinia] } });
    mounted.push(card);
    expect(card.find('#rc-overview-config').text()).not.toContain('未发现 rule_check.toml');
    expect(card.find('#rc-overview-config').text()).toContain('解析失败');

    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(view);
    await nextTick();

    expect(view.find('#rc-offline-banner').exists()).toBe(true);
    expect(view.find('#rc-config-warning').text()).toContain('bad.toml 解析失败');
    expect(view.find('#rc-config-active-path').text()).toContain('解析失败');
    expect(view.find('#rc-rules-tbody').text()).toContain('暂无可显示的规则目录');
  });

  it('老版本后端不支持读取 rule_check.toml 时不得误标已生效并显示提示横幅', async () => {
    vi.stubGlobal('fetch', async () => okJson(fixtureOverview({
      config: {
        state: 'loaded',
        explicit: false,
        active_path: 'work/backend/rule_check.toml',
        backend_supports_config: false,
        candidates: [{ source: 'backend_work_dir', path: 'work/backend/rule_check.toml', exists: true, active: true }],
        sections: ['rooms'],
        warning: null,
        rooms_configured: true,
        rooms_summary: null,
        scope_naming_configured: false,
        scope_naming_summary: null
      }
    })));
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const card = mount(RuleCheckSummaryCard, { global: { plugins: [pinia] } });
    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(card, view);
    await nextTick();

    expect(card.find('#rc-overview-config').text()).toContain('后端版本不支持读取');
    expect(view.find('#rc-config-legacy-banner').exists()).toBe(true);
    expect(view.find('#rc-candidates-list').text()).toContain('存在（后端不读取）');
  });

  it('概览卡片在刷新失败时保留已有数据并展示 #rc-overview-err 与简洁引擎状态', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const rc = useRuleCheckStore();
    vi.stubGlobal('fetch', async () => okJson(fixtureOverview({
      backend_reachable: false,
      ready_engines: 0,
      engines: [
        { engine: 'spatial', label: '空间净距', endpoint: '/api/v1/rule-check/rules', state: 'offline', rule_count: 0, http_status: null, error: 'very-long-connection-refused-detail' },
        { engine: 'bran', label: 'BRAN 拓扑', endpoint: '/api/v1/rule-check/bran/rules', state: 'disabled', rule_count: 0, http_status: null, error: null },
        { engine: 'rooms', label: '房间语义', endpoint: '/api/v1/rule-check/rooms/rules', state: 'unsupported', rule_count: 0, http_status: 404, error: 'HTTP 404' },
        { engine: 'attrs', label: '属性与火灾分区', endpoint: '/api/v1/rule-check/attrs/rules', state: 'ok', rule_count: 2, http_status: 200, error: null }
      ]
    })));
    await rc.loadOverview();

    vi.stubGlobal('fetch', async () => okJson({ error: 'internal', message: 'boom' }, 500));
    await rc.loadOverview(true);

    const card = mount(RuleCheckSummaryCard, { global: { plugins: [pinia] } });
    mounted.push(card);
    await nextTick();

    expect(card.find('#rc-overview-err').exists()).toBe(true);
    expect(card.find('#rc-overview-at').text()).toContain('2026-12-02T10:00:00Z');
    const summaryText = card.find('#rc-overview-engines').text();
    expect(summaryText).toContain('离线');
    expect(summaryText).toContain('已禁用');
    expect(summaryText).toContain('未开放');
    expect(summaryText).not.toContain('very-long-connection-refused-detail');
  });

  it('区分后端可达但目录不可用（null）与显式配置缺失且后端不支持的场景', async () => {
    vi.stubGlobal('fetch', async () => okJson(fixtureOverview({
      backend_reachable: true,
      config: {
        state: 'loaded',
        explicit: false,
        active_path: 'work/backend/rule_check.toml',
        backend_supports_config: null,
        candidates: [{ source: 'backend_work_dir', path: 'work/backend/rule_check.toml', exists: true, active: true }],
        sections: ['rooms'],
        warning: null,
        rooms_configured: true,
        rooms_summary: null,
        scope_naming_configured: false,
        scope_naming_summary: null
      }
    })));
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const card = mount(RuleCheckSummaryCard, { global: { plugins: [pinia] } });
    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(card, view);
    await nextTick();

    expect(card.find('#rc-overview-config').text()).toContain('后端目录接口不可用，尚未核验读取');
    expect(view.find('#rc-candidates-list').text()).toContain('存在（未核验）');

    vi.stubGlobal('fetch', async () => okJson(fixtureOverview({
      config: {
        state: 'missing_explicit',
        explicit: true,
        active_path: null,
        backend_supports_config: false,
        candidates: [{ source: 'RULE_CHECK_CONFIG', path: 'missing.toml', exists: false, active: false }],
        sections: [],
        warning: null,
        rooms_configured: false,
        rooms_summary: null,
        scope_naming_configured: false,
        scope_naming_summary: null
      }
    })));
    await rc.loadOverview(true);
    await nextTick();

    expect(card.find('#rc-overview-config').text()).toContain('显式指定的 rule_check.toml 缺失，且当前后端版本不读取该文件');
  });

  it('项目规则包治理面板支持加载、编辑覆盖、CAS 保存与历史修订回滚', async () => {
    const calls: Array<{ url: string; method: string; body?: string }> = [];
    vi.stubGlobal('fetch', async (input: unknown, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method || 'GET').toUpperCase();
      calls.push({ url, method, body: typeof init?.body === 'string' ? init.body : undefined });
      if (url.endsWith('/v1/rule-check/overview')) {
        return okJson(fixtureOverview());
      }
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'GET') {
        return okJson({
          schema: 1,
          agent_version: '0.1.10',
          at: '2026-12-04T10:00:00Z',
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
        return okJson({
          schema: 1,
          agent_version: '0.1.10',
          at: '2026-12-04T10:00:00Z',
          project: 'AMS',
          total: 2,
          limit: 50,
          offset: 0,
          items: [
            { project: 'AMS', revision: 2, checksum: 'sha256:rev2', active: true, overrides: { 'layout-022': { threshold_mm: 350 } }, actor: 'ops', comment: 'tighten', created_at: '2026-12-04T10:00:00Z' },
            { project: 'AMS', revision: 1, checksum: 'sha256:rev1', active: false, overrides: {}, actor: 'ops', comment: 'init', created_at: '2026-12-04T09:00:00Z' }
          ]
        });
      }
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'PUT') {
        return okJson({
          schema: 1,
          agent_version: '0.1.10',
          at: '2026-12-04T10:05:00Z',
          pack: {
            project: 'AMS',
            revision: 2,
            checksum: 'sha256:rev2',
            active: true,
            overrides: { 'layout-022': { threshold_mm: 350, severity: 'warning' } },
            actor: 'deploy-dash',
            comment: 'tighten clearance',
            created_at: '2026-12-04T10:05:00Z'
          }
        });
      }
      if (url.endsWith('/v1/rule-check/rule-pack/rollback') && method === 'POST') {
        return okJson({
          schema: 1,
          agent_version: '0.1.10',
          at: '2026-12-04T10:06:00Z',
          pack: {
            project: 'AMS',
            revision: 3,
            checksum: 'sha256:rev1',
            active: true,
            overrides: {},
            actor: 'deploy-dash',
            comment: '回滚至 rev.1',
            rollback_from_revision: 1,
            created_at: '2026-12-04T10:06:00Z'
          }
        });
      }
      return okJson({}, 404);
    });

    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(view);
    await nextTick();

    await view.find('#btn-rc-pack-toggle').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();

    expect(view.find('#rc-pack-rev-badge').text()).toBe('rev.1');
    await view.find('#rc-ov-threshold-layout-022').setValue('350');
    await view.find('#rc-ov-severity-layout-022').setValue('warning');
    await view.find('#rc-pack-comment-input').setValue('tighten clearance');
    await nextTick();
    expect(view.find('#rc-pack-dirty-badge').text()).toContain('1 项未保存');

    await view.find('#btn-rc-pack-save').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();

    const putCall = calls.find((c) => c.method === 'PUT' && c.url.endsWith('/v1/rule-check/rule-pack'));
    expect(putCall).toBeTruthy();
    expect(JSON.parse(putCall!.body!)).toMatchObject({
      expected_revision: 1,
      overrides: { 'layout-022': { threshold_mm: 350, severity: 'warning' } },
      comment: 'tighten clearance'
    });

    await view.find('#btn-rc-rollback-1').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();

    const rbCall = calls.find((c) => c.method === 'POST' && c.url.endsWith('/v1/rule-check/rule-pack/rollback'));
    expect(rbCall).toBeTruthy();
    expect(JSON.parse(rbCall!.body!)).toMatchObject({
      target_revision: 1
    });

    // 回滚到空覆盖 rev.3 后输入框必须清空（不能残留旧的 350）
    expect((view.find('#rc-ov-threshold-layout-022').element as HTMLInputElement).value).toBe('');
  });

  it('CAS 409 冲突后重新拉取清掉残留 rawThresholdInputs/thresholdErrors，且加载失败时不渲染治理表格列', async () => {
    let packGetCount = 0;
    vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url.endsWith('/v1/rule-check/overview')) {
        return okJson(fixtureOverview());
      }
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'GET') {
        packGetCount++;
        if (packGetCount === 1) {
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
        return okJson({
          schema: 1,
          pack: {
            project: 'AMS',
            revision: 2,
            checksum: 'sha256:rev2',
            active: true,
            overrides: { 'layout-022': { threshold_mm: 250 } },
            actor: 'ops-other',
            comment: 'concurrent',
            created_at: '2026-12-04T09:05:00Z'
          }
        });
      }
      if (url.endsWith('/v1/rule-check/rule-pack/revisions')) {
        return okJson({ schema: 1, project: 'AMS', total: 0, limit: 50, offset: 0, items: [] });
      }
      if (url.endsWith('/v1/rule-check/rule-pack') && method === 'PUT') {
        return okJson({ error: 'conflict', message: 'stale' }, 409);
      }
      return okJson({}, 404);
    });

    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    ui.curView = 'rule-check';
    const rc = useRuleCheckStore();
    await rc.loadOverview();

    const view = mount(RuleCheckView, { global: { plugins: [pinia] } });
    mounted.push(view);
    await nextTick();

    await view.find('#btn-rc-pack-toggle').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();

    // 输入非法值触发错误后再改为 400 触发 409 冲突
    await view.find('#rc-ov-threshold-layout-022').setValue('-5');
    await nextTick();
    expect(view.find('#rc-ov-threshold-err-layout-022').exists()).toBe(true);

    await view.find('#rc-ov-threshold-layout-022').setValue('400');
    await nextTick();
    await view.find('#btn-rc-pack-save').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();
    expect(view.find('#rc-pack-err').text()).toContain('CAS');

    // 重新拉取后应显示服务端最新值 250，且无残留错误
    await view.find('#btn-rc-pack-reload').trigger('click');
    await new Promise((r) => setTimeout(r, 0));
    await nextTick();
    expect((view.find('#rc-ov-threshold-layout-022').element as HTMLInputElement).value).toBe('250');
    expect(view.find('#rc-ov-threshold-err-layout-022').exists()).toBe(false);

    // 若 rulePack 缺失（例如 404），即使 editMode=true 也不渲染治理输入列
    rc.rulePack = null;
    await nextTick();
    expect(view.find('#rc-ov-threshold-layout-022').exists()).toBe(false);
  });
});
