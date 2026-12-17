// 协同页的组件用例：工程列表和教学向导、四步向导（新建、加成员）、操作弹窗、顶栏页签的显隐。
// 前几条移植自旧单测 tests/web-unit.js 分段 22、24（「文本」「改写」类），用例名沿用旧断言的名字，查的是真正画出来的元素；
// 其余是新加的。假的是两台服务器（fetch）和「等一会儿」：本页这台（甲）上是默认站点 PLANT-A、装了中继，
// 存着的二号机上是非默认站点 PLANT-B。台账见 test-ledger.md。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import { collabMemberKey, validateCollabPlan } from '../../src/domain/collabPlan.js';
import CollabOpModal from '../../src/modals/CollabOpModal.vue';
import { useCollabStore } from '../../src/stores/collabStore';
import { useUiStore } from '../../src/stores/uiStore';
import CollabProgress from '../../src/views/collab/CollabProgress.vue';
import CollabSteps from '../../src/views/collab/CollabSteps.vue';
import CollabView from '../../src/views/collab/CollabView.vue';

vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const flush = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };

const LOCAL = location.origin;
const HOST = new URL(LOCAL).hostname;
const OTHER = 'http://10.0.0.9:8600';
const KEY_A: string = collabMemberKey({ origin: LOCAL, site: 'PLANT-A' });
const KEY_B: string = collabMemberKey({ origin: OTHER, site: 'PLANT-B' });
const FW = 'netsh advfirewall firewall add rule name=collab-mqtt dir=in action=allow protocol=TCP localport=1883';
const SITE_A = { name: 'PLANT-A', is_default: true, state: 'configured', ports: { backend: 8022 }, code: 'SCB' };
const SITE_B = { name: 'PLANT-B', is_default: false, state: 'configured', ports: { backend: 8122 }, code: 'scb' };
const GROUP = {
  schema: 1, group_id: 'scb', project_code: 'SCB', rev: 2, updated_at: '2026-11-25T08:00:00Z', updated_by: 'web-dashboard',
  broker: { server: LOCAL, host: HOST, port: 1883, username: 'collab-scb' },
  members: [
    { server: LOCAL, agent_url: LOCAL, site: 'PLANT-A', location: 'site-a', location_dbs: [7997], broker_host: '127.0.0.1', advertise_base: 'http://' + HOST + ':8022', joined_at: '2026-11-25T08:00:00Z' },
    { server: OTHER, agent_url: OTHER, site: 'PLANT-B', location: 'site-b', location_dbs: [1112], broker_host: HOST, advertise_base: 'http://10.0.0.9:8122', joined_at: '2026-11-25T08:00:00Z' }
  ]
};

interface Seen { who: string; method: string; path: string; body: string }
let seen: Seen[] = [];
let grouped = false;
let override: (s: Seen) => unknown = () => undefined;
let mounted: VueWrapper[] = [];

// 两台服务器缺省怎么答（和 tests/stores/collabStore.test.ts 一样）
function answer(s: Seen): unknown {
  const local = s.who === '本机';
  const p = s.path;
  const pre = local ? '/v1' : '/v1/sites/PLANT-B';
  if (s.method === 'GET') {
    if (p === '/v1/info') return { name: local ? '甲' : '乙', caps: local ? ['collab.v1', 'collab.management.v1', 'broker.v1'] : ['collab.v1', 'collab.management.v1', 'collab.activity.v1'] };
    if (p.startsWith('/v1/broker/status')) return { write_guard: { protocol: 1, version: 'original' }, port: 1883, accounts: [{ group_id: 'scb', username: 'collab-scb' }], installed: true, running: grouped, port_owner: null, firewall: { command: FW } };
    if (p === '/v1/sites') return { sites: [local ? SITE_A : SITE_B] };
    if (p === pre + '/collab/status') {
      return { location: local ? 'site-a' : 'site-b', configured: grouped, active: grouped, intent: grouped ? 'active' : 'never', publisher: { state: 'connected' }, subscriber: { state: 'connected' } };
    }
    if (p === pre + '/collab/config') return { backend_project_code: 'SCB', write_guard: { protocol: 1, project_code: 'SCB' }, config: grouped ? { group_id: 'scb', detect_interval_secs: 15, manifest_interval_secs: 60, backup_keep: 7, inbox_max_attempts: 5 } : null };
    if (p === pre + '/collab/group') return { group: grouped ? GROUP : null };
    if (p === pre + '/collab/peers') return { total: 1, warnings: [], items: [] };
    if (p.startsWith(pre + '/collab/inbox?')) return { items: [] };
    if (p.startsWith(pre + '/collab/activity?')) return { location: local ? 'site-a' : 'site-b', queued: 0, in_flight: null, published: [], landed: [] };
    if (p === pre + '/dbnums') return { at: '2026-11-25T08:00:00Z', dbnums: [{ dbnum: 7997, name: 'PIPE' }, { dbnum: 1112, name: 'EQUI' }] };
  }
  return {};
}

beforeEach(() => {
  seen = [];
  grouped = false;
  override = () => undefined;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const m = /^https?:\/\/[^/]+/.exec(url);
    const s: Seen = { who: m ? m[0] : '本机', method: String(o.method || 'GET').toUpperCase(), path: m ? url.slice(m[0].length) : url, body: typeof o.body === 'string' ? o.body : '' };
    seen.push(s);
    try {
      const r = await override(s);
      return json(r === undefined ? answer(s) : r);
    } catch (e) {
      const err = e as Error & { status?: number };
      return json({ message: err.message }, err.status || 500);
    }
  });
});
// 有些操作做完在后台接着刷新，换回真的 fetch 之前先让它们跑完
afterEach(async () => {
  await flush();
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

function show(comp: Component, props?: Record<string, unknown>) {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const toasts: string[] = [];
  ui.toast = ((msg: string, kind?: string) => { toasts.push((kind || '') + ':' + msg); }) as typeof ui.toast;
  const c = useCollabStore();
  const w = mount(comp, { props, attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, c, ui, toasts };
}
// 协同页加上操作弹窗（弹窗里的输入框由协同页登记的读写函数按 id 读写）
const Page = defineComponent({ render: () => [h(CollabView), h(CollabOpModal)] });
const btn = (w: VueWrapper, text: string) => w.findAll('button').find((b) => b.text() === text);
async function check(w: VueWrapper, sel: string, on = true) {
  const el = w.find(sel);
  (el.element as HTMLInputElement).checked = on;
  await el.trigger('change');
  await nextTick();
}

// =====================================================================================================================
describe('旧单测分段 22、24 里的页签和向导', () => {
  it('异地协同 页签排在「房间」后面', () => {
    // 「房间」和它之间是「项目管理」（ADR-108：项目管理紧跟房间）
    const { w } = show(TopHeader);
    const tabs = w.findAll('#view-tabs .seg-btn');
    const at = tabs.findIndex((t) => t.attributes('data-view') === 'rooms');
    const tab = tabs[at + 2];
    expect([tabs[at + 1].attributes('data-view'), tab.attributes('id'), tab.attributes('data-view'), tab.element.firstChild!.textContent, tab.classes().includes('hidden')].join())
      .toBe('project,tab-collab,collab,异地协同,true');
  });
  it('异地协同 切页认得这一页', async () => {
    const { w, ui } = show(TopHeader);
    await w.find('#tab-collab').trigger('click');
    expect([ui.curView, w.find('#tab-collab').classes().includes('active'), w.find('#tab-collab').attributes('aria-current')].join()).toBe('collab,true,page');
  });
  it('4步向导 步骤条合并为 4 步', () => {
    const { w } = show(CollabSteps, { stage: 'members' });
    const text = w.find('ol.collab-steps').text();
    expect(w.findAll('ol.collab-steps li').length === 4 && /成员与 broker/.test(text) && /分库与地址/.test(text) && /预检/.test(text) && /下发并激活/.test(text)).toBe(true);
  });
  it('组网教学向导 向导内嵌填写提示覆盖第 1 至第 4 步', () => {
    const tipOf = (stage: string) => show(CollabSteps, { stage }).w.find('.ct-step-tip').text();
    expect(/第 1 步怎么选/.test(tipOf('members')) && /第 2 步怎么填/.test(tipOf('assign')) && /第 3 步做什么/.test(tipOf('precheck')) && /第 4 步说明/.test(tipOf('progress'))).toBe(true);
  });
  it('协同 重试后先前成员仍显示完成', async () => {
    const { w, c } = show(CollabProgress);
    // 重试 B 以后的结果：A 先前激活的步骤由 collabApplyPrior 留着（旧单测里紧挨着查过「先前激活的成员步骤还在」）
    c.s.stage = 'progress';
    c.s.draft = { _plan: { members: [{ origin: LOCAL, site: 'PLANT-A', location: 'site-a' }, { origin: OTHER, site: 'PLANT-B', location: 'site-b' }] } };
    c.s.result = {
      ok: true,
      steps: [{ op: 'activate', phase: 'member', member: KEY_A, ok: true }, { op: 'activate', phase: 'member', member: KEY_B, ok: true }],
      members: { [KEY_A]: { ok: true, message: '' }, [KEY_B]: { ok: true, message: '' } },
      activated_at: { [KEY_A]: 't0', [KEY_B]: 't1' },
      brokerError: null
    };
    c.render();
    await nextTick();
    const rowA = w.find('tr[data-member="' + KEY_A + '"]').text();
    expect(rowA.indexOf('未开始') < 0 && rowA.indexOf('完成') >= 0).toBe(true);
  });
  it('协同 只有激活时刻、本轮没有步骤时显示已激活', async () => {
    const { w, c } = show(CollabProgress);
    c.s.stage = 'progress';
    c.s.draft = { _plan: { members: [{ origin: LOCAL, site: 'PLANT-A', location: 'site-a' }, { origin: OTHER, site: 'PLANT-B', location: 'site-b' }] } };
    c.s.result = {
      ok: true,
      steps: [{ op: 'activate', phase: 'member', member: KEY_B, ok: true }],
      members: { [KEY_A]: { ok: true, message: '' }, [KEY_B]: { ok: true, message: '' } },
      activated_at: { [KEY_A]: 't0', [KEY_B]: 't1' },
      brokerError: null
    };
    c.render();
    await nextTick();
    const rowAt = w.find('tr[data-member="' + KEY_A + '"]').text();
    expect(rowAt.indexOf('未开始') < 0 && rowAt.indexOf('已激活') >= 0).toBe(true);
  });
});

// =====================================================================================================================
describe('工程列表和组网教学向导', () => {
  it('还没建组：四张指标卡、自己展开的教程、可组网的工程表、broker 主机和放行命令；刷新结束后可再次刷新', async () => {
    const { w, c, ui } = show(CollabView);
    ui.curView = 'collab';
    expect(w.find('[data-collab-slot]').text()).toBe('正在读取各台服务器上的同工程站点…');
    await c.refreshFleet();
    await nextTick();
    expect(w.findAll('.ct-kpi').map((k) => k.find('.ct-kpi-label').text() + '=' + k.find('.ct-kpi-val').text())).toEqual(['协同组=0个', '可组网工程=1个', 'broker 主机=0台在跑', '工程总数=1个']);
    expect(w.find('[data-collab-guide] .ct-guide-tab-on').text()).toBe('1✓ 连接异地站点');
    const row = w.find('tr[data-collab-project="scb"]');
    expect(row.findAll('td').map((td) => td.text())).toEqual(['SCB', '2甲 / PLANT-A、二号机 / PLANT-B', '可以组网（2 个站点可用）', '组网']);
    expect(w.find('.ct-side .ct-define-row').text()).toBe('甲已装 · 未启动');
    expect(w.find('.ct-side .collab-fw textarea').element.textContent).toBe(FW);
    expect(w.find('#collab-summary').text()).toBe('按工程把各台服务器上的同工程站点编成一组，经一台中继互相收发模型库。');
    const tools = w.findAll('#collab-tools button');
    expect(tools.map((b) => b.text() + ':' + (b.attributes('aria-disabled') || ''))).toEqual(['收起组网教程:', '刷新:']);
  });
  it('刷新中禁用按钮，请求完成后立刻允许再次刷新', async () => {
    const { w, c, ui } = show(CollabView);
    ui.curView = 'collab';
    const refresh = w.find('[data-collab-act="refresh"]');
    const pending = c.refreshFleet();
    await nextTick();
    expect(refresh.attributes('aria-disabled')).toBe('true');
    await pending;
    await nextTick();
    expect(refresh.attributes('aria-disabled')).toBeUndefined();
    seen = [];
    await refresh.trigger('click');
    await flush();
    expect(seen.length).toBeGreaterThan(0);
  });
  it('教程：点「下一步」切到第 2 步，它给出一键开启向导；点「收起教程」就藏起来，工具栏改成「组网教程…」', async () => {
    const { w, c, ui } = show(CollabView);
    ui.curView = 'collab';
    await c.refreshFleet();
    await nextTick();
    await btn(w, '下一步：选成员与 Broker →')!.trigger('click');
    await nextTick();
    expect(w.find('.ct-guide-tab-on').attributes('data-step')).toBe('1');
    const go = btn(w, '为 SCB 组网')!;
    expect(go.attributes('data-collab-act') + '|' + go.attributes('data-collab-project')).toBe('guide-start-wizard|scb');
    await btn(w, '收起教程')!.trigger('click');
    await nextTick();
    expect(w.find('[data-collab-guide]').exists()).toBe(false);
    expect(w.find('#collab-tools button').text()).toBe('组网教程…');
  });
});

// =====================================================================================================================
describe('组网向导', () => {
  it('新建第 1 步：成员表、自动选上的中继；页脚始终与中继单选框一致', async () => {
    const { w, c, ui } = show(CollabView);
    ui.curView = 'collab';
    await c.refreshFleet();
    await nextTick();
    await w.find('tr[data-collab-project="scb"] [data-collab-act="open-wizard"]').trigger('click');
    await nextTick();
    expect(c.s.stage + '|' + w.find('#collab-body').attributes('data-key')).toBe('members|members|SCB|create|');
    const picks = w.findAll('[data-collab-field="pick"]');
    expect(picks.map((p) => p.attributes('data-member') + ':' + (p.attributes('checked') !== undefined) + ':' + (p.attributes('disabled') !== undefined))).toEqual([KEY_A + ':false:false', KEY_B + ':false:false']);
    const radio = w.find('[data-collab-field="broker"]');
    expect([radio.attributes('value'), radio.attributes('checked') !== undefined, radio.element.closest('label')!.classList.contains('ct-radio-row-on')].join()).toBe(LOCAL + ',true,true');
    expect(c.s.draft.brokerOrigin).toBe(LOCAL);
    expect(w.find('[data-collab-picked-badge]').text() + '|' + w.find('[data-collab-picked-foot] b').text()).toBe('已勾 0 个成员|甲');
    expect(w.find('[data-collab-field="group-id"]').attributes('value') + '|' + w.find('[data-collab-field="port"]').attributes('value')).toBe('scb|1883');
    expect(w.find('.collab-fw textarea').element.textContent).toBe(FW);
    // 修改组标识不影响中继选择。
    await w.find('[data-collab-field="group-id"]').trigger('input');
    await nextTick();
    expect(w.find('[data-collab-picked-foot] b').text()).toBe('甲');
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_A + '"]');
    expect(w.find('[data-collab-picked-badge] .st-pill').classes().join(' ') + '|' + w.find('[data-collab-picked-badge]').text() + '|' + w.find('[data-collab-picked-foot] b').text()).toBe('st-pill warn|已勾 1 个成员|甲');
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_B + '"]');
    expect(w.find('[data-collab-picked-badge] .st-pill').classes().includes('ok')).toBe(true);
    // 勾选框的 checked 属性还是画出来那一刻的，勾没勾在框里
    expect(w.find('[data-collab-field="pick"]').attributes('checked')).toBe(undefined);
    expect(w.findAll('#collab-tools button').map((b) => b.text())).toEqual(['返回', '下一步：分库与地址']);
  });
  it('组标识改了只修补「撞了」的提示，输入框里人打的字不会被重画改掉', async () => {
    const { w, c } = show(CollabView);
    await c.refreshFleet();
    c.s.projects.push({ code: 'OTH', key: 'oth', sites: [{ group: { group_id: 'taken', project_code: 'OTH' } }], group: null });
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    const gid = w.find('[data-collab-field="group-id"]');
    (gid.element as HTMLInputElement).value = 'taken ';
    await gid.trigger('input');
    await nextTick();
    expect(w.find('[data-collab-broker-msg]').classes().join(' ') + '|' + w.find('[data-collab-broker-msg]').text()).toBe('field-msg err|组标识和工程「OTH」的组撞了');
    expect((gid.element as HTMLInputElement).value + '|' + gid.attributes('value')).toBe('taken |scb');
  });
  it('第 2 步：卡片里的输入框带着草稿里的值，库号读回来画成勾选，勾上自有库前置校验就全过；拓扑预览画出中继和两个成员', async () => {
    const { w, c } = show(CollabView);
    await c.refreshFleet();
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_A + '"]');
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_B + '"]');
    await btn(w, '下一步：分库与地址')!.trigger('click');
    await flush();
    expect(c.s.stage).toBe('assign');
    expect(w.findAll('.collab-stack > .ct-card .ct-card-title').map((t) => t.text())).toEqual(['甲 · PLANT-A', '二号机 · PLANT-B']);
    expect(w.findAll('.collab-stack > .ct-card .tag-pill').map((t) => t.text())).toEqual(['broker 在这台']);
    const val = (field: string) => w.findAll('[data-collab-field="' + field + '"]').map((el) => el.attributes('value'));
    expect(val('location')).toEqual(c.s.draft.members.map((m: { location: string }) => m.location));
    expect(val('broker-host')).toEqual(['127.0.0.1', HOST]);
    expect(val('advertise')).toEqual(['http://' + HOST + ':8022', 'http://10.0.0.9:8122']);
    expect(w.findAll('[data-collab-dbs]').map((b) => b.attributes('data-stamp') + ':' + b.findAll('.ct-db-pill').map((p) => p.text()).join(','))).toEqual(['2|:7997 PIPE,1112 EQUI', '2|:7997 PIPE,1112 EQUI']);
    expect(w.find('[data-collab-assign-check] .ct-card-head').text()).toBe('前置校验1 项没过');
    expect(btn(w, '下一步：预检')!.attributes('aria-disabled')).toBe('true');
    await check(w, '[data-collab-dbs="' + KEY_A + '"] [data-collab-db="7997"]');
    await check(w, '[data-collab-dbs="' + KEY_B + '"] [data-collab-db="1112"]');
    expect(w.find('[data-collab-dbs="' + KEY_A + '"] [data-collab-db="7997"]').element.closest('label')!.classList.contains('ct-db-pill-on')).toBe(true);
    expect(w.find('[data-collab-assign-check] .ct-card-head').text()).toBe('前置校验全部通过');
    expect(w.findAll('[data-collab-member-badge]').map((b) => b.text())).toEqual(['配置就绪', '配置就绪']);
    expect(btn(w, '下一步：预检')!.attributes('aria-disabled')).toBe(undefined);
    const host = w.find('[data-collab-assign-topo]');
    expect(host.attributes('data-mode')).toBe('canvas');
    expect(host.findAll('[data-collab-topo-nodes] > [data-node-key]').map((n) => n.attributes('data-node-key')).sort()).toEqual(['PLANT-A', 'PLANT-B', 'broker'].sort());
  });
  it('直接改输入框的值、不派发事件，点「下一步：预检」时从页面上现读（契约 C10）；预检页列出中继和每个成员', async () => {
    const { w, c } = show(CollabView);
    await c.refreshFleet();
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_A + '"]');
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_B + '"]');
    await btn(w, '下一步：分库与地址')!.trigger('click');
    await flush();
    await check(w, '[data-collab-dbs="' + KEY_A + '"] [data-collab-db="7997"]');
    await check(w, '[data-collab-dbs="' + KEY_B + '"] [data-collab-db="1112"]');
    (w.find('[data-collab-field="location"][data-member="' + KEY_A + '"]').element as HTMLInputElement).value = 'site-a';
    await btn(w, '下一步：预检')!.trigger('click');
    await flush();
    expect(c.s.stage + '|' + c.s.draft.members[0].location).toBe('precheck|site-a');
    expect(w.findAll('[data-collab-slot] tbody tr').map((tr) => tr.findAll('td').map((td) => td.text()).join(' / '))).toEqual([
      '中继 / 通过 / 中继可用', '甲 / site-a / 通过 / 预检通过', '二号机 / ' + c.s.draft.members[1].location + ' / 通过 / 预检通过'
    ]);
    expect(w.findAll('[data-collab-slot] .ct-card-head .st-pill').map((p) => p.text())).toEqual(['已生成', '3 / 3 通过']);
    expect(btn(w, '下发并激活')!.attributes('aria-disabled')).toBe(undefined);
    expect(w.text().includes(c.s.draft._plan.secrets.broker_password)).toBe(false);
  });
  it('自有库只能由一个站点写入，另一站可只收不发，非法代号不画重叠的节点', async () => {
    const { w, c } = show(CollabView);
    await c.refreshFleet();
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    for (const key of [KEY_A, KEY_B]) await check(w, '[data-collab-field="pick"][data-member="' + key + '"]');
    await btn(w, '下一步：分库与地址')!.trigger('click');
    await flush();
    const target = (key: string) => '[data-collab-dbs="' + key + '"] [data-collab-db="7997"]';
    await check(w, target(KEY_A));
    await w.find('.ct-step-tip summary').trigger('click');
    expect(c.s.stage).toBe('assign');
    expect(c.s.draft.members[0].location_dbs).toEqual([7997]);
    expect(w.find('[data-collab-dbs="' + KEY_B + '"]').text()).toContain('只收不发');
    expect(btn(w, '下一步：预检')!.attributes('aria-disabled')).toBeUndefined();
    await check(w, target(KEY_B));
    expect(validateCollabPlan(c.planFromDraft()).errors).toContainEqual(expect.objectContaining({ code: 'dbnums_overlap', dbnums: [7997] }));
    expect(w.findAll('[data-collab-member-badge]').map(b => b.text())).toEqual(['需修正', '需修正']);
    expect(btn(w, '下一步：预检')!.attributes('aria-disabled')).toBe('true');
    const loc = w.findAll('[data-collab-field="location"]');
    await loc[1].setValue((loc[0].element as HTMLInputElement).value.toLowerCase());
    expect(w.find('[data-collab-assign-topo]').text()).toContain('不同的代号');
    await loc[1].setValue('broker');
    expect(w.findAll('[data-collab-assign-topo] .ct-node')).toHaveLength(2);
    expect(w.find('[data-collab-assign-topo] [data-collab-act]').exists()).toBe(false);
  });
  it('切换中继时主机摘要和命令同步，非法端口不能进入下一步', async () => {
    const { c, w } = show(CollabView);
    override = x => {
      if (x.who !== OTHER) return;
      if (x.path === '/v1/info') return { name: '乙', caps: ['collab.v1', 'collab.management.v1', 'broker.v1'] };
      if (x.path.startsWith('/v1/broker/status')) return { installed: true, firewall: { command: '另一台主机的命令' } };
    };
    await c.refreshFleet();
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    for (const key of [KEY_A, KEY_B]) await check(w, '[data-collab-field="pick"][data-member="' + key + '"]');
    await w.findAll('[data-collab-field="broker"]')[1].setValue(true);
    expect(w.find('[data-collab-picked-foot] b').text()).toBe('二号机');
    expect(w.find('.collab-fw textarea').element.textContent).toBe('另一台主机的命令');
    await w.find('[data-collab-field="port"]').setValue('21883');
    expect(w.find('.collab-fw').exists()).toBe(false);
    expect(c.firewallText()).toBe('');
    for (const bad of ['0', '65536', '1.5', '']) {
      await w.find('[data-collab-field="port"]').setValue(bad);
      await btn(w, '下一步：分库与地址')!.trigger('click');
      expect(c.s.stage).toBe('members');
      expect(w.find('[data-collab-broker-msg]').text()).toContain('65535');
    }
  });
  it('数字格式的库清单能勾选，遗漏的原有自有库默认保留并可主动取消', async () => {
    grouped = true;
    const { w, c } = show(CollabView);
    override = x => x.path.endsWith('/dbnums') ? { dbnums: [1112, 1112, 4321] } : undefined;
    await c.refreshFleet();
    await c.onAct('open-edit', { project: 'scb' });
    await flush();
    const box = w.find('[data-collab-dbs="' + KEY_A + '"]');
    expect(box.findAll('[data-collab-db]')).toHaveLength(3);
    expect(box.text()).toContain('7997 清单未返回');
    const original = box.find<HTMLInputElement>('[data-collab-db="7997"]');
    expect(original.element.checked).toBe(true);
    await box.find('[data-collab-db="4321"]').setValue(true);
    expect(c.planFromDraft().members[0].location_dbs).toContain(7997);
    await original.setValue(false);
    expect(c.planFromDraft().members[0].location_dbs).toEqual([4321]);
  });
  it('库号读取出错后，只重读失败站点并恢复勾选框', async () => {
    const { w, c } = show(CollabView);
    override = (s) => { if (s.path.endsWith('/dbnums') && s.who === OTHER) throw Object.assign(new Error('读不到设计库'), { status: 500 }); return undefined; };
    await c.refreshFleet();
    await c.onAct('open-wizard', { project: 'scb' });
    await nextTick();
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_A + '"]');
    await check(w, '[data-collab-field="pick"][data-member="' + KEY_B + '"]');
    await btn(w, '下一步：分库与地址')!.trigger('click');
    await flush();
    const boxB = w.find('[data-collab-dbs="' + KEY_B + '"]');
    expect(boxB.text()).toBe('读不到设计库 再读一次');
    const reads = seen.filter((x) => x.path.endsWith('/dbnums')).length;
    override = () => undefined;
    await boxB.find('[data-collab-act="reload-dbs"]').trigger('click');
    expect(boxB.text()).toContain('正在读取设计库');
    await flush();
    expect(seen.filter((x) => x.path.endsWith('/dbnums')).length).toBe(reads + 1);
    expect(seen.filter(x => x.path.endsWith('/dbnums')).at(-1)?.who).toBe(OTHER);
    expect(boxB.findAll('[data-collab-db]')).toHaveLength(2);
  });
  it('加成员：组里已有的站点勾着、锁着，写「已在这组里」；组标识只读，中继用组里的；没有新站点可勾时下一步拦下', async () => {
    grouped = true;
    const { w, c, ui, toasts } = show(CollabView);
    ui.curView = 'collab';
    await c.refreshFleet();
    await nextTick();
    await w.find('.ct-group-card [data-collab-act="open-add"]').trigger('click');
    await nextTick();
    expect(c.s.draft.mode).toBe('add');
    expect(w.findAll('[data-collab-field="pick"]').map((p) => (p.attributes('checked') !== undefined) + ':' + (p.attributes('disabled') !== undefined))).toEqual(['true:true', 'true:true']);
    expect(w.findAll('.data-table tbody .card-note').map((n) => n.text())).toEqual(['已在这组里', '已在这组里']);
    expect(w.find('[data-collab-field="group-id"]').attributes('readonly')).toBe('');
    expect(w.find('[data-collab-field="broker"]').attributes('checked')).toBe('');
    expect(w.find('[data-collab-picked-badge]').text()).toBe('已勾 2 个成员');
    await btn(w, '下一步：分库与地址')!.trigger('click');
    expect(toasts.pop()).toBe('warn:先勾一个还没进组的站点');
  });
});

// =====================================================================================================================
describe('操作弹窗', () => {
  async function toStatus() {
    grouped = true;
    const ctx = show(Page);
    await ctx.c.refreshFleet();
    await ctx.c.onAct('open-status', { project: 'scb' });
    await flush();
    return ctx;
  }
  const modal = () => document.getElementById('collab-op-modal')!;
  const okBtn = () => document.getElementById('collab-op-ok') as HTMLButtonElement;
  it('解散：标题和步骤写清楚，输对组标识之前「解散组」灰着；取消就收起', async () => {
    const { c } = await toStatus();
    await c.onAct('dissolve');
    await nextTick();
    expect(modal().classList.contains('hidden')).toBe(false);
    expect(document.getElementById('collab-op-title')!.textContent + '|' + document.getElementById('collab-dissolve-label')!.textContent).toBe('解散协同组 scb？|输入组标识 scb 确认');
    expect(['dissolve', 'remove', 'rotate'].map((k) => document.getElementById('collab-op-' + k)!.classList.contains('hidden')).join()).toBe('false,true,true');
    expect([...document.querySelectorAll('#collab-dissolve-steps li')].map((li) => li.textContent)).toEqual([
      '2 个成员依次：停止中继 → 删除协同配置 → 删除组定义',
      '核对 甲 的账号归属，最后删除 collab-scb。仅剩此账号时中继将停止。',
      '保留：各站的台账和压缩包，再加入时接着用'
    ]);
    expect([okBtn().textContent, okBtn().className, okBtn().disabled, okBtn().getAttribute('aria-disabled')].join()).toBe('解散组,danger-solid,true,true');
    const input = document.getElementById('collab-dissolve-input') as HTMLInputElement;
    input.value = 'scb';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    expect([okBtn().disabled, okBtn().getAttribute('aria-disabled')].join()).toBe('false,');
    document.getElementById('collab-op-cancel')!.click();
    await nextTick();
    expect(modal().classList.contains('hidden')).toBe(true);
  });
  it('移出：「移出后轮换全组密钥」默认勾上，确定按钮写「移出」、能点', async () => {
    const { c } = await toStatus();
    await c.onAct('remove', { member: KEY_B });
    await nextTick();
    expect(document.getElementById('collab-op-title')!.textContent).toBe('移出成员 site-b？');
    expect(['dissolve', 'remove', 'rotate'].map((k) => document.getElementById('collab-op-' + k)!.classList.contains('hidden')).join()).toBe('true,false,true');
    expect((document.getElementById('collab-remove-rotate') as HTMLInputElement).checked).toBe(true);
    expect([okBtn().textContent, okBtn().className, okBtn().disabled].join()).toBe('移出,danger-solid,false');
  });
});

// =====================================================================================================================
describe('顶栏「异地协同」页签', () => {
  it('有一台报 collab.v1 就显示，一台都没有就藏着', async () => {
    const { w, c } = show(TopHeader);
    expect(w.find('#tab-collab').classes().includes('hidden')).toBe(true);
    await c.refreshEntry();
    await nextTick();
    expect(w.find('#tab-collab').classes().includes('hidden')).toBe(false);
    override = (s) => (s.path === '/v1/info' ? { name: 'x', caps: ['sites.v1'] } : undefined);
    await c.refreshEntry();
    await nextTick();
    expect(w.find('#tab-collab').classes().includes('hidden')).toBe(true);
  });
});
