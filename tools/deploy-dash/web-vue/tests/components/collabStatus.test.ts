// 组状态的组件用例：顶栏、指标、成员列表和展开、单台预检、拓扑（原地更新、减少动态效果、详情条）、实况条、
// 正在同步、组定义。前三条移植自旧单测 tests/web-unit.js 分段 22、24，用例名沿用旧断言的名字；其余是新加的。
// 假的是两台服务器（fetch）和「等一会儿」，两个站点已经在同一个组里。台账见 test-ledger.md。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { collabMemberKey } from '../../src/domain/collabPlan.js';
import CollabOpModal from '../../src/modals/CollabOpModal.vue';
import { useCollabStore } from '../../src/stores/collabStore';
import { useUiStore } from '../../src/stores/uiStore';
import CollabDoctor from '../../src/views/collab/CollabDoctor.vue';
import CollabView from '../../src/views/collab/CollabView.vue';

vi.mock('../../src/domain/core.js', async (orig) => ({ ...(await orig<Record<string, unknown>>()), sleep: async () => {} }));

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const flush = async () => { for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };

const LOCAL = location.origin;
const HOST = new URL(LOCAL).hostname;
const OTHER = 'http://10.0.0.9:8600';
const KEY_B: string = collabMemberKey({ origin: OTHER, site: 'PLANT-B' });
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

interface Seen { who: string; method: string; path: string }
let seen: Seen[] = [];
let mounted: VueWrapper[] = [];
/** 预检请求要等它放行才答（看「正在预检」用） */
let doctorGate: Promise<void> | null = null;

// 两台服务器怎么答：组已建好、都连通，中继在跑
function answer(s: Seen): unknown {
  const local = s.who === '本机';
  const p = s.path;
  const pre = local ? '/v1' : '/v1/sites/PLANT-B';
  if (s.method !== 'GET') return {};
  if (p === '/v1/info') return { name: local ? '甲' : '乙', caps: local ? ['collab.v1', 'collab.management.v1', 'broker.v1'] : ['collab.v1', 'collab.management.v1', 'collab.activity.v1'] };
  if (p.startsWith('/v1/broker/status')) return { write_guard: { protocol: 1, version: 'original' }, port: 1883, accounts: [{ group_id: 'scb', username: 'collab-scb' }], installed: true, running: true, port_owner: null, version: 'mosquitto 2.0' };
  if (p === '/v1/sites') return { sites: [local ? SITE_A : SITE_B] };
  if (p === pre + '/collab/status') {
    return { location: local ? 'site-a' : 'site-b', configured: true, active: true, intent: 'active', inbox: { dead: 0, done: 3, pending: 0 }, publisher: { state: 'connected' }, subscriber: { state: 'connected' } };
  }
  if (p === pre + '/collab/config') return { backend_project_code: 'SCB', write_guard: { protocol: 1, project_code: 'SCB' }, config: { group_id: 'scb', project_code: 'SCB', ...GROUP.members[local ? 0 : 1], broker: { ...GROUP.broker, host: GROUP.members[local ? 0 : 1].broker_host } } };
  if (p === pre + '/collab/group') return { group: GROUP };
  if (p === pre + '/collab/peers') return { total: 1, warnings: [], items: [{ location: local ? 'site-b' : 'site-a', outcome: 'ok', stale: false, lag: [], behind_count: 0 }] };
  if (p.startsWith(pre + '/collab/inbox?')) return { items: [] };
  if (p.startsWith(pre + '/collab/activity?')) return { location: local ? 'site-a' : 'site-b', queued: 0, in_flight: null, published: [], landed: [] };
  if (p === pre + '/collab/doctor') return { checks: [{ id: 'broker', status: 'ok', message: '正常' }], latency_ms: 12 };
  return {};
}

beforeEach(() => {
  seen = [];
  doctorGate = null;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const m = /^https?:\/\/[^/]+/.exec(url);
    const s: Seen = { who: m ? m[0] : '本机', method: String(o.method || 'GET').toUpperCase(), path: m ? url.slice(m[0].length) : url };
    seen.push(s);
    if (doctorGate && s.path.endsWith('/collab/doctor')) await doctorGate;
    return json(answer(s));
  });
});
afterEach(async () => {
  await flush();
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

function show(comp: Component) {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  ui.toast = (() => ({ remove: () => undefined })) as typeof ui.toast;
  const c = useCollabStore();
  const w = mount(comp, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, c, ui };
}
// 打开组状态：先读列表，再点「查看」。withOpModal 时把操作弹窗一起挂上（和 App.vue 一样是协同页的兄弟）
async function toStatus(withOpModal = false) {
  const ctx = show(withOpModal ? defineComponent({ setup: () => () => [h(CollabView), h(CollabOpModal)] }) : CollabView);
  ctx.ui.curView = 'collab';
  await ctx.c.refreshFleet();
  await nextTick();
  await ctx.w.find('.ct-group-card [data-collab-act="open-status"]').trigger('click');
  await flush();
  return ctx;
}
const btn = (w: VueWrapper, text: string) => w.findAll('button').find((b) => b.text() === text);

// =====================================================================================================================
describe('旧单测分段 22、24 里的组状态', () => {
  it('协同 预检全部通过时展开行有绿色摘要', async () => {
    const { w, c } = show(CollabDoctor);
    const okChecks = [];
    for (let i = 0; i < 19; i++) okChecks.push({ id: 'c' + i, status: 'ok', message: '正常' });
    c.s.doctor = { key: 'k', loading: false, checks: okChecks, error: '', latency_ms: 37 };
    c.render();
    await nextTick();
    const docOk = w.html();
    expect(docOk.indexOf('全部 19 项预检通过') >= 0 && docOk.indexOf('37') >= 0 && docOk.indexOf('collab-check') < 0).toBe(true);
  });
  it('协同 预检有失败项时仍只列失败', async () => {
    const { w, c } = show(CollabDoctor);
    c.s.doctor = { key: 'k', loading: false, checks: [{ id: 'x', status: 'fail', message: '连不上 broker' }, { id: 'y', status: 'ok', message: '正常' }], error: '' };
    c.render();
    await nextTick();
    const docBad = w.html();
    expect(docBad.indexOf('连不上 broker') >= 0 && docBad.indexOf('正常') < 0).toBe(true);
  });
  it('减少动态效果 CSS 禁用流动与闪烁动画', () => {
    // 旧页面在 a2-extra.css，新页面这一段逐字节同步在 styles/collab.css
    const css = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'styles', 'collab.css'), 'utf8');
    expect(/@media\s*\(prefers-reduced-motion:\s*reduce\)[\s\S]*animation:\s*none/.test(css) && /\.ct-reduced-motion[\s\S]*animation:\s*none/.test(css)).toBe(true);
  });
});

// =====================================================================================================================
describe('组状态的列表', () => {
  it('顶栏、四张指标、每个成员一行、右栏最近同步和组定义', async () => {
    const { w, c } = await toStatus();
    expect(c.s.stage).toBe('status');
    expect(w.find('#view-collab').classes().includes('ct-status-on')).toBe(true);
    const top = w.find('[data-collab-status-top] .ct-top-left');
    expect([top.find('.ct-gid').text(), ...top.findAll('.tag-pill').map((t) => t.text()), top.find('.st-pill').text()].join('|')).toBe('scb|工程 SCB|2 个成员|全部连通');
    expect(top.find('.card-note').text()).toMatch(/^更新于 \d\d:\d\d:\d\d · 每 10 秒$/);
    expect(w.findAll('.ct-top-actions button').map((b) => b.text())).toEqual(['刷新', '推送', '拉齐', '停止全组', '加成员…']);
    expect(w.findAll('.ct-define-acts button').map(b => b.text())).toEqual(['改分库 / 地址…', '轮换密钥…', '解散组…']);
    expect(w.findAll('[data-collab-status-kpis] .ct-kpi').map((k) => k.find('.ct-kpi-label').text() + '=' + k.find('.ct-kpi-val').text())).toEqual(['连通=2 / 2个成员', '对端滞后=0个库', '收件箱=0待处理', 'broker=在跑']);
    const rows = w.findAll('[data-collab-list] tr.ct-row');
    expect(rows.map((r) => r.findAll('td').slice(0, 6).map((td) => td.text()).join(' / '))).toEqual([
      '甲 · PLANT-Asite-a / 7997 / 在跑发 已连接 · 订 已连接 / 0 / 0 / 0 / 未预检',
      '二号机 · PLANT-Bsite-b / 1112 / 在跑发 已连接 · 订 已连接 / 0 / 0 / 0 / 未预检'
    ]);
    expect(w.find('[data-collab-recent] .empty-cell').text()).toBe('最近没有同步记录');
    expect(w.findAll('[data-collab-define] .ct-define-row').map((r) => r.text())).toEqual([
      '已保存配置2 / 2 符合组定义', '运行配置0 / 2 代次一致，2 站无代次记录', '中继甲 · ' + HOST + ':1883 · collab-scb', '密钥本页没有上次的密钥。轮换会重新生成，只写不回显', expect.stringMatching(/^最近修改.* · web-dashboard$/)
    ]);
    expect(w.find('[data-collab-define] .ct-card-head').text()).toBe('组定义rev 2一致');
  });
  it('进入新阶段时定位面板，刷新成员状态不打断正在操作的按钮', async () => {
    const { w, c } = await toStatus();
    expect(document.activeElement).toBe(w.element);
    const control = w.find<HTMLButtonElement>('.ct-row button').element;
    control.focus();
    await c.refreshStatus();
    await nextTick();
    expect(document.activeElement).toBe(control);
  });
  it('没有读到组定义和解析失败时不显示一致，已有成员仍可只读查看', async () => {
    const { w, c } = await toStatus();
    const sites = c.s.projects[0].sites;
    sites[1].parseError = true;
    c.render();
    await nextTick();
    expect(w.find('[data-collab-define] .ct-card-head').text()).toContain('未核实');
    sites[1].parseError = false;
    sites[1].group = null;
    c.render();
    await nextTick();
    expect(w.find('[data-collab-define] .ct-card-head').text()).toContain('未核实');
    expect(w.findAll('.ct-row')).toHaveLength(2);
  });
  it('读不到成员时不把缺失的数据算成正常，禁用全组启停，保留手动刷新', async () => {
    const { w, c } = await toStatus();
    c.s.snap.rows.forEach((r: {status: unknown; peers: unknown; inbox: unknown}) => {
      r.status = r.peers = r.inbox = null;
    });
    c.s.snap.broker = null;
    c.render();
    await nextTick();
    expect(w.findAll('.ct-kpi-val').map(v => v.text())).toEqual(['—', '—', '—', '待确认']);
    expect(w.find('tr.ct-row').findAll('td').slice(3, 6).map(v => v.text())).toEqual(['—', '—', '未预检']);
    expect(btn(w, '全组启停')!.attributes('aria-disabled')).toBe('true');
    const refresh = btn(w, '刷新')!;
    seen = [];
    await refresh.trigger('click');
    await refresh.trigger('click');
    await flush();
    expect(seen.filter(x => x.path.endsWith('/collab/status'))).toHaveLength(2);
    expect(refresh.attributes('aria-disabled')).toBeUndefined();
    expect(w.find('.ct-top .st-pill').text()).toBe('全部连通');
  });
  it('成员发布断开时列表和拓扑给出同一警告，其他成员的状态不变', async () => {
    const { w, c } = await toStatus();
    c.s.snap.rows[1].status.publisher.state = 'disconnected';
    c.s.snap.rows[1].peers = null;
    c.render();
    await nextTick();
    expect(w.find('.ct-top .st-pill').text()).toBe('部分连通');
    expect(w.findAll('tr.ct-row')[1].find('td .st-pill.warn').text()).toBe('连接断开');
    expect(w.findAll('.ct-kpi-foot')[1].text()).toContain('1 / 2');
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    expect(w.find('[data-node-key="site-a"]').attributes('data-state')).toBe('ok');
    expect(w.find('[data-node-key="site-b"]').attributes('data-state')).toBe('warn');
    expect(w.find('[data-node-key="site-b"] .ct-meta').text()).toBe('连接断开');
    expect(w.find('[data-edge-key="mqtt:site-b"]').classes()).toContain('ct-edge-bad');
  });
  it('展开按钮可收起，拓扑节点只有一个入口，连线支持回车和空格', async () => {
    const { w, c } = await toStatus();
    const open = w.find('tr.ct-row button');
    expect(open.attributes('aria-expanded')).toBe('false');
    await open.trigger('click');
    expect(open.attributes('aria-expanded')).toBe('true');
    expect(open.attributes('aria-controls')).toBe(w.find('tr.ct-expand').attributes('id'));
    await open.trigger('click');
    expect(w.find('tr.ct-expand').exists()).toBe(false);
    c.openBucket().bucket.latest.members[1].location_dbs = [];
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    expect(w.findAll('[data-collab-topo-nodes] [data-node-key]')).toHaveLength(3);
    const button = w.find('[data-node-key="site-b"] button');
    await button.trigger('click');
    expect(button.attributes('aria-pressed')).toBe('true');
    expect(w.find('.ct-detail').text()).toContain('只收不发');
    expect(w.find('.ct-detail [data-collab-act="push-loc"]').exists()).toBe(false);
    expect(w.find('[data-edge-key="dl:site-b->site-a"]').exists()).toBe(false);
    const edge = w.find('[data-edge-key="mqtt:site-a"]');
    expect(edge.attributes('role')).toBe('button');
    expect(edge.attributes('tabindex')).toBe('0');
    await edge.trigger('keydown', { key: 'Enter' });
    expect(c.s.topoSel).toBe('edge:mqtt:site-a');
    expect(edge.attributes('aria-pressed')).toBe('true');
    await edge.trigger('keydown', { key: ' ' });
    expect(c.s.topoSel).toBe('');
  });
  it('点成员行展开；「重新预检」先写「正在预检」，读回来全过就写绿色摘要，行上的预检改成「N 项通过」', async () => {
    const { w, c } = await toStatus();
    await w.find('tr.ct-row[data-member="' + KEY_B + '"]').trigger('click');
    await nextTick();
    const expand = () => w.find('tr.ct-expand[data-member="' + KEY_B + '"]');
    expect(expand().find('.card-note').text()).toBe('点「重新预检」看这一台的检查项。');
    expect(expand().findAll('.ct-detail-acts button').map((b) => b.text() + ':' + (b.attributes('aria-disabled') || ''))).toEqual(['重试死信:true', '重新预检:', '查看同步记录:', '移出这个成员…:']);
    let open: () => void = () => undefined;
    doctorGate = new Promise<void>((r) => { open = r; });
    await expand().find('[data-collab-act="doctor"]').trigger('click');
    await nextTick();
    expect(c.s.doctor.loading + '|' + expand().text().includes('正在预检…')).toBe('true|true');
    open();
    await flush();
    expect(expand().find('.collab-banner').text()).toBe('全部 1 项预检通过，耗时 12 ms');
    expect(w.find('tr.ct-row[data-member="' + KEY_B + '"] td:nth-child(6)').text()).toBe('1 项通过');
    await w.find('tr.ct-row[data-member="' + KEY_B + '"]').trigger('click');
    await nextTick();
    expect(expand().exists()).toBe(false);
  });
});

// =====================================================================================================================
describe('组状态的拓扑实况', () => {
  it('切到拓扑：画出中继、两个成员和连线，列表藏起来，右栏换成「正在同步」，底下是实况条', async () => {
    const { w, c } = await toStatus();
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    expect(c.s.viewMode).toBe('topo');
    expect(w.find('[data-collab-list]').classes().includes('hidden') + '|' + w.find('[data-collab-topo]').classes().includes('hidden')).toBe('true|false');
    const host = w.find('[data-collab-topo-host]');
    expect(host.attributes('data-mode')).toBe('canvas');
    expect(host.findAll('[data-collab-topo-nodes] > [data-node-key]').map((n) => n.attributes('data-node-key'))).toEqual(['broker', 'site-a', 'site-b']);
    expect(host.findAll('g[data-edge-key]').map((g) => g.attributes('data-edge-key')).sort()).toEqual(['dl:site-a->site-b', 'dl:site-b->site-a', 'mqtt:site-a', 'mqtt:site-b']);
    expect(host.find('[data-node-key="broker"] [data-slot="a"]').text()).toBe('在跑 · mosquitto 2.0 · 2 个连接');
    expect(w.find('[data-collab-recent] .ct-card-title').text()).toBe('正在同步');
    expect(w.find('[data-collab-topo-live] .ct-live-badge').text()).toBe('实况 · 每 2 秒');
    await btn(w, '暂停实况')!.trigger('click');
    await nextTick();
    expect(w.find('[data-collab-topo-live] .ct-live-badge').text() + '|' + c.s.livePaused).toBe('已暂停|true');
  });
  it('每 2 秒的实况刷新以后，卡片和连线还是原来那几个元素（原地更新）', async () => {
    const { w, c } = await toStatus();
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    const host = w.find('[data-collab-topo-host]').element as HTMLElement;
    const node = host.querySelector('[data-node-key="site-a"]');
    const edge = host.querySelector('g[data-edge-key="mqtt:site-a"]');
    seen = [];
    c.liveTick();
    await flush();
    expect(seen.some((x) => x.path.includes('/collab/'))).toBe(true);
    expect(host.querySelector('[data-node-key="site-a"]') === node && host.querySelector('g[data-edge-key="mqtt:site-a"]') === edge).toBe(true);
  });
  it('拓扑实况轮询期间输入框不丢焦点：开着「解散组…」在框里打字，接连几次 2 秒的实况刷新以后，焦点和框里的字都还在（SC-7）', async () => {
    const { w, c, ui } = await toStatus(true);
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    await w.find('[data-collab-act="dissolve"]').trigger('click');
    await flush();
    const input = document.getElementById('collab-dissolve-input') as HTMLInputElement;
    input.focus();
    input.value = 'sc';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    seen = [];
    for (let i = 0; i < 3; i++) {
      c.liveTick();
      await flush();
    }
    expect([seen.some((x) => x.path.includes('/collab/')), document.activeElement === input, input.value, c.s.opKind, ui.isModalOpen('collab-op-modal')].join(' | '))
      .toBe('true | true | sc | dissolve | true');
  });
  it('系统要求减少动态效果时，正在下载的连线不流动、飞点不显示；不要求时照常动', async () => {
    let reduce = true;
    vi.stubGlobal('matchMedia', (q: string) => ({ matches: reduce && q.includes('reduce'), media: q, addEventListener: () => undefined, removeEventListener: () => undefined }));
    const { w, c } = await toStatus();
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    c.s.liveState.edgeLive['dl:site-a->site-b'] = { key: 'dl:site-a->site-b', liveState: 'downloading', flying: false, flowing: true, percent: 65, chip: '7997 下载中', concurrentCount: 1, items: ['7997'] };
    c.s.liveState.edgeLive['mqtt:site-a'] = { key: 'mqtt:site-a', liveState: 'broadcast', flying: true, flowing: false, chip: '广播 7997', concurrentCount: 1, items: ['7997'] };
    c.render();
    await flush();
    const host = w.find('[data-collab-topo-host]');
    const dl = () => host.find('g[data-edge-key="dl:site-a->site-b"]');
    const dot = () => host.find('g[data-edge-key="mqtt:site-a"] circle');
    expect(host.classes().includes('ct-reduced-motion')).toBe(true);
    expect(dl().classes().includes('ct-live-downloading') && !dl().classes().includes('ct-edge-flow')).toBe(true);
    expect(dot().classes().includes('hidden') + '|' + dl().find('text').text()).toBe('true|7997 下载中');
    reduce = false;
    c.render();
    await flush();
    expect(host.classes().includes('ct-reduced-motion')).toBe(false);
    expect(dl().classes().includes('ct-edge-flow') + '|' + dot().classes().includes('hidden')).toBe('true|false');
  });
  it('点一条连线：详情条写它是谁到谁、什么连线，给出能做的操作；再点一次收起', async () => {
    const { w, c } = await toStatus();
    await btn(w, '拓扑')!.trigger('click');
    await flush();
    await w.find('g[data-edge-key="dl:site-a->site-b"]').trigger('click');
    await flush();
    expect(c.s.topoSel).toBe('edge:dl:site-a->site-b');
    const detail = w.find('[data-collab-topo-detail]');
    expect(detail.find('.ct-detail-text b').text()).toBe('site-a → site-b');
    expect(detail.find('.ct-detail-text').text()).toBe('site-a → site-b CBA 下载 · 库 7997 · 下载地址 http://' + HOST + ':8022');
    expect(detail.findAll('button').map((b) => b.text() + ':' + (b.attributes('aria-disabled') || ''))).toEqual(['让 site-a 推送:', '重试死信:true']);
    expect(w.find('g[data-edge-key="dl:site-a->site-b"]').classes().includes('ct-edge-on')).toBe(true);
    await w.find('[data-node-key="broker"]').trigger('click');
    await flush();
    expect(detail.find('.ct-detail-text').text()).toMatch(/^broker 在跑 · mosquitto 2\.0 · 2 个连接 · 甲 · .*:1883 · 账号 collab-scb$/);
    expect(detail.find('.ct-detail-acts').exists()).toBe(false);
    await w.find('[data-node-key="broker"]').trigger('click');
    await flush();
    expect(detail.text()).toBe('');
  });
});
