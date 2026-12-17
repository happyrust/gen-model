// 概览页的组件用例：房间模型卡片、服务表的版本格和行菜单、服务守护、「后端任务」卡、失败清单、结论栏和增量同步开关。
// 大部分移植自旧单测 tests/web-unit.js 分段 8、9、20、21（「改写」类）：旧断言查的是拼出来的 HTML 字符串或假页面元素，
// 这里查真正画出来的元素（类名、属性、文字），用例名沿用旧断言的名字，期望值照旧。没有对应旧断言的是新加的。台账见 test-ledger.md。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AppPopover from '../../src/components/common/AppPopover.vue';
import HeroStatusRow from '../../src/components/layout/HeroStatusRow.vue';
import JobBanner from '../../src/components/layout/JobBanner.vue';
import FailListPop from '../../src/components/pops/FailListPop.vue';
import EssentialDetailPop from '../../src/components/pops/EssentialDetailPop.vue';
import BinaryHexModal from '../../src/modals/BinaryHexModal.vue';
import ServiceRowMenu from '../../src/components/pops/ServiceRowMenu.vue';
import { upgradeOffWhy } from '../../src/domain/servers.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useHexStore } from '../../src/stores/hexStore';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useLogStore } from '../../src/stores/logStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { useUpgradeStore } from '../../src/stores/upgradeStore';
import KpiCardsGrid from '../../src/views/overview/KpiCardsGrid.vue';
import RoomSummaryCard from '../../src/views/overview/RoomSummaryCard.vue';
import ServiceVersionCell from '../../src/views/overview/ServiceVersionCell.vue';
import ServicesCard from '../../src/views/overview/ServicesCard.vue';

type Data = Record<string, unknown>;
interface Stores {
  ui: ReturnType<typeof useUiStore>;
  fleet: ReturnType<typeof useFleetStore>;
  status: ReturnType<typeof useStatusStore>;
  jobs: ReturnType<typeof useJobsStore>;
  upgrade: ReturnType<typeof useUpgradeStore>;
  log: ReturnType<typeof useLogStore>;
}

const WD_INFO = { schema: 1, caps: ['jobs.v1', 'watchdog.v1'] };
const urls = { backend: 'http://10.0.0.5:8022/', rs_server: 'http://10.0.0.5:9098/' };
let sent: string[];
let mounted: VueWrapper[] = [];

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  // 组件用例不关心答复，只记发了什么；请求一律停在路上
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    sent.push(String((o && o.method) || 'GET') + ' ' + url + (o && typeof o.body === 'string' ? ' ' + o.body : ''));
    return new Promise(() => undefined);
  });
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

/** 放进一份状态，连接算正常 */
function seed(status: Stores['status'], st: Data): void {
  status.acceptSnapshot({ generated_at: new Date().toISOString(), ...st });
  status.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
}
function show(comp: Component, prepare?: (s: Stores) => void, props?: Data) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const s: Stores = { ui: useUiStore(), fleet: useFleetStore(), status: useStatusStore(), jobs: useJobsStore(), upgrade: useUpgradeStore(), log: useLogStore() };
  if (prepare) prepare(s);
  const w = mount(comp, { props, attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, ...s };
}
const cls = (w: VueWrapper, sel: string) => w.find(sel).classes().join(' ');
const hidden = (w: VueWrapper, sel: string) => w.find(sel).classes().includes('hidden');
/** 按钮能不能点，写法和旧单测一样：「关：原因」或「开：提示」 */
const offOf = (w: VueWrapper, sel: string) => (w.find(sel).attributes('aria-disabled') === 'true' ? '关：' : '开：') + (w.find(sel).attributes('data-tip') || '');

// =====================================================================================================================
// 房间卡片（旧单测分段 9 的 renderRoom 一组）
// =====================================================================================================================
describe('房间卡片：卡片上真正写出来的东西', () => {
  const ready = (rooms: number, panels: number) => ({ room_status: 'ready', room_rooms: rooms, room_panels_ready: panels, room_panels_total: panels });
  // 代理给的 JSON 里空的格子不写出：这里用 undefined 表示「没有这一格」
  const receipt = (state: string, more?: Data) => Object.assign({
    state, stage: 'done', started_at: '2026-11-18T14:58:39.647022500+08:00', finished_at: '2026-11-18T15:01:21.489487900+08:00', duration_ms: 161842,
    cleared: true, clear: '房间关系 63,632 行', generate: '215 间房、230 块面板', recompute: '29 个库：成功 29、失败 0', rooms: 215, panels: 230, libraries: 29
  }, more || {});
  const withR = (r: Data) => Object.assign(ready(215, 230), { room_reinit: r });
  const cut = receipt('interrupted', { stage: 'clear', duration_ms: undefined });
  const rule = { room_noun: 'FRMW', panel_depth: 2, key_words: ['-ZZ'], name_rule_text: '房间号须为 1 位大写字母加 3 位数字，如 R972' };
  const zero = Object.assign(ready(0, 0), { room_funnel: { candidates: 7339, keyword_hits: 0, compliant: 0 }, room_rule: rule });
  const failedView = {
    room_status: 'blocked', room_error: '读文件侧房间分组失败',
    room_reinit: receipt('failed', { stage: 'source-snapshot', generate: undefined, recompute: undefined, error: '重新生成房间模型失败：读文件侧房间分组失败' })
  };
  const up = [{ name: 'backend', state: 'ok' }];
  const runningBackend = Object.assign(ready(215, 230), {
    room_edge_recompute_in_flight: true, room_phase: 'edge-recompute', room_progress_done: 2, room_progress_total: 29,
    room_reinit: { state: 'running', stage: 'edge-recompute', started_at: '2026-11-18T15:59:28.867+08:00', cleared: true, clear: '房间关系 63,632 行', generate: '215 间房、230 块面板' }
  });
  /** 画一张房间卡片。st 为 null：还没拿到过状态 */
  const card = (st: Data | null) => show(RoomSummaryCard, (s) => { if (st) seed(s.status, st); }).w;
  const text = (w: VueWrapper, sel: string) => w.find(sel).element.textContent;

  it('renderRoom 进行中：状态词与色调', () => {
    const w = card({ services: up, backend: runningBackend });
    expect(text(w, '#room-badge') + '|' + cls(w, '#room-badge')).toBe('初始化中|st-pill busy');
  });
  it('renderRoom 进行中：标题与当前阶段', () => {
    const w = card({ services: up, backend: runningBackend });
    expect(text(w, '#room-line') + '|' + text(w, '#room-phase')).toBe('初始化中 · 重算房间关系 2 / 29|当前阶段：重算房间关系，2 / 29 个库');
  });
  it('renderRoom 进行中：回执那几行露出来', () => {
    const w = card({ services: up, backend: runningBackend });
    expect(hidden(w, '#room-receipt') + '|' + text(w, '#room-receipt')).toBe('false|重新初始化进行中（11-18 15:59 开始）\n清理：房间关系 63,632 行\n重新生成：215 间房、230 块面板');
  });
  it('renderRoom 进行中：没有提示、没有 0 间房说明', () => {
    const w = card({ services: up, backend: runningBackend });
    expect(hidden(w, '#room-hint') + '|' + hidden(w, '#room-empty')).toBe('true|true');
  });
  it('renderRoom 进行中：别处发起的一趟在做，按钮置灰', () => {
    expect(offOf(card({ services: up, backend: runningBackend }), '#btn-room-rebuild')).toBe('关：重新初始化正在进行，做完才能再点');
  });
  it('renderRoom 进行中：本面板的任务在跑', () => {
    expect(offOf(card({ services: up, backend: runningBackend, job: { kind: 'rebuild_rooms', state: 'running' } }), '#btn-room-rebuild')).toBe('关：有任务在跑');
  });
  it('renderRoom 被中断：黄色提示露出来', () => {
    const w = card({ services: up, backend: withR(cut) });
    expect(cls(w, '#room-hint') + '|' + text(w, '#room-hint')).toBe('room-err warn|房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。');
  });
  it('renderRoom 被中断：状态照健康接口、按钮可点', () => {
    const w = card({ services: up, backend: withR(cut) });
    expect(text(w, '#room-badge') + '|' + offOf(w, '#btn-room-rebuild')).toBe('已就绪|开：');
  });
  it('renderRoom 失败：红色提示、原因在回执里', () => {
    const w = card({ services: up, backend: failedView });
    expect(cls(w, '#room-hint') + '|' + text(w, '#room-error') + '|' + hidden(w, '#room-receipt')).toBe('room-err||false');
  });
  it('renderRoom 0 间房：状态词、标题、说明两行', () => {
    const w = card({ services: up, backend: zero });
    expect([text(w, '#room-badge'), cls(w, '#room-badge'), text(w, '#room-line'), hidden(w, '#room-empty'), text(w, '#room-empty')!.split('\n').length].join('|')).toBe('无房间|st-pill off|没有符合规则的房间|false|2');
  });
  it('renderRoom 0 间房：上一次的提示和回执收起来', async () => {
    // 先画一次失败的（有提示、有回执），再换成 0 间房
    const { w, status } = show(RoomSummaryCard, (s) => seed(s.status, { services: up, backend: failedView }));
    seed(status, { services: up, backend: zero });
    await nextTick();
    expect(hidden(w, '#room-hint') + '|' + hidden(w, '#room-receipt')).toBe('true|true');
  });
  it('renderRoom 读不到回执（老后端）：和以前一样', () => {
    const w = card({ services: up, backend: ready(12, 40) });
    expect([text(w, '#room-badge'), cls(w, '#room-badge'), text(w, '#room-line'), text(w, '#room-counts'), text(w, '#room-phase'), text(w, '#room-error')].join('|')).toBe('已就绪|st-pill ok|就绪 12 间房|12 间房 · 40/40 块面板||');
  });
  it('renderRoom 读不到回执（老后端）：新加的三行都收着', () => {
    const w = card({ services: up, backend: ready(12, 40) });
    expect(['#room-empty', '#room-receipt', '#room-hint'].map((s) => hidden(w, s)).join('|')).toBe('true|true|true');
  });
  it('renderRoom 后端没在跑：按钮置灰', () => {
    expect(offOf(card({ services: [], backend: ready(12, 40) }), '#btn-room-rebuild')).toBe('关：后端没在跑');
  });
  it('renderRoom 站点关了房间：原因灰字、按钮置灰并说去哪儿打开', () => {
    const w = card({ services: up, backend: { room_status: 'disabled', room_error: '本站点关了房间' } });
    expect([cls(w, '#room-badge'), cls(w, '#room-error'), text(w, '#room-error'), offOf(w, '#btn-room-rebuild')].join('|')).toBe('st-pill off|room-err off|本站点关了房间|关：房间已关闭，在「设置 → 后端 → 房间」里可以打开');
  });
  it('renderRoom 后端不支持房间：按钮置灰', () => {
    expect(offOf(card({ services: up, backend: { room_status: 'unsupported', room_error: 'project_hd/project_hh feature is absent' } }), '#btn-room-rebuild')).toBe('关：这个后端不支持房间计算');
  });
  it('renderRoom 健康接口没报房间模型', () => {
    const w = card({ services: up, backend: {} });
    expect([text(w, '#room-badge'), text(w, '#room-line'), offOf(w, '#btn-room-rebuild')].join('|')).toBe('未知|健康接口没有房间模型状态|关：后端没有报告房间模型');
  });
  it('renderRoom 健康接口没报房间模型：上一次的回执和提示收起来', async () => {
    const { w, status } = show(RoomSummaryCard, (s) => seed(s.status, { services: up, backend: withR(cut) }));
    seed(status, { services: up, backend: {} });
    await nextTick();
    expect(['#room-empty', '#room-receipt', '#room-hint'].map((s) => hidden(w, s)).join('|')).toBe('true|true|true');
  });
  it('renderRoom 还没有状态', () => {
    const w = card(null);
    expect(text(w, '#room-line') + '|' + offOf(w, '#btn-room-rebuild')).toBe('还没有房间模型状态|关：');
  });
  it('点「重新初始化房间模型…」：先问一句；点数字去房间页', async () => {
    const { w, ui } = show(RoomSummaryCard, (s) => seed(s.status, { services: up, backend: ready(12, 40) }));
    await w.find('#btn-room-rebuild').trigger('click');
    const asked = ui.confirmBox.title;
    await w.find('#room-counts').trigger('click');
    expect(asked + '|' + ui.curView + '|' + w.find('#room-counts').attributes('data-tip')).toBe('重新初始化房间模型？|rooms|看房间清单');
  });
});

// =====================================================================================================================
// 服务表的「版本」一格（旧单测分段 8 的 renderServiceVersionCell 一组）
// =====================================================================================================================
describe('版本格：常态、对比新版本、版本一致、较旧候选包、可回滚、换包待重启、未安装、离线禁用态', () => {
  interface CellOpts {
    v?: Data | null;
    local?: Data;
    peer?: Data;
    /** token：要登录（拿不到状态的一种） */
    cs?: 'ok' | 'token';
    site?: string;
  }
  function cell(s: Data, o: CellOpts = {}): VueWrapper {
    return show(ServiceVersionCell, (st) => {
      seed(st.status, { services: [s] });
      if (o.cs === 'token') st.status.needsToken = true;
      if (o.site) st.fleet.curSite = o.site;
      const name = String(s.name);
      if (o.v) st.upgrade.svcVersions = { [name]: o.v };
      if (o.local) st.upgrade.localComparisons = { [name]: o.local };
      if (o.peer) st.upgrade.peerCompare = o.peer as never;
    }, { s }).w;
  }
  const hasUpIcon = (w: VueWrapper) => w.find('use[href="#i-upgrade"]').exists();
  const badge = (w: VueWrapper) => w.find('button.ver-badge');

  it('常态（已安装且无差异）不展示升级图标，保持干净版本号', () => {
    const w = cell({ name: 'rs_server', title: 'rs-server', pid: 43332, state: 'ok', version: 'rs-server 7a07673-dirty' },
      { v: { installed: { exists: true, version: 'rs-server 7a07673-dirty', build_id: 'rs-server 7a07673-dirty', short_sha: '8764d775', bytes: 42 * 1048576 }, backup: { exists: false } } });
    expect([w.find('.ver-up-btn').exists(), hasUpIcon(w), /7a07673-dirty/.test(w.text())].join()).toBe('false,false,true');
  });
  it('可升级差异态渲染带升级图标的胶囊且不重复并排两个升级按钮', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' }, {
      v: { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: true } },
      local: { diff: { status: 'update_available', label: '可升级 → 0.1.47', summary: '检测到新版本 0.1.47' } }
    });
    const b = badge(w);
    expect([b.classes().join(' '), b.attributes('data-up'), b.find('svg.ico.sm use').attributes('href'), b.find('span').text(), w.findAll('button').length, w.find('.ver-up-btn').exists()].join(' | '))
      .toBe('ver-badge upgrade | backend | #i-upgrade | 本地包：可升级 → 0.1.47 | 1 | false');
  });
  it('版本一致态仅渲染安静「一致」胶囊，不展示升级图标', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' }, {
      v: { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: false } },
      local: { diff: { status: 'up_to_date', label: '版本一致', summary: 'SHA-256 完全一致' } }
    });
    expect([badge(w).classes().join(' '), badge(w).text(), w.find('.ver-up-btn').exists(), hasUpIcon(w)].join(' | ')).toBe('ver-badge same | 一致 | false | false');
  });
  it('候选包版本低于当前线上时不展示向上升级图标', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.48' }, {
      v: { installed: { exists: true, version: '0.1.48', sha256: 'aaaa1111', short_sha: 'aaaa1111', bytes: 200 * 1048576 }, backup: { exists: false } },
      local: { artifact: { exists: true, version: '0.1.46', sha256: 'bbbb2222', short_sha: 'bbbb2222', bytes: 198 * 1048576 } }
    });
    expect([badge(w).classes().includes('changed'), hasUpIcon(w)].join()).toBe('true,false');
  });
  it('仅有备份时展示「可回滚」胶囊，不额外展示升级图标', () => {
    const w = cell({ name: 'frontend', title: '前端', pid: 32604, state: 'ok', version: '0.2.11' },
      { v: { installed: { exists: true, version: '0.2.11', short_sha: '6e9c6994', bytes: 40 * 1048576 }, backup: { exists: true } } });
    expect([badge(w).text(), badge(w).attributes('data-tip'), w.find('.ver-up-btn').exists(), hasUpIcon(w)].join(' | ')).toBe('可回滚 | 有一份升级前的备份，可以回滚 | false | false');
  });
  it('本机运行版本与磁盘版本不一致时显示「待重启」胶囊且不挂升级图标', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.45' },
      { v: { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: false } } });
    expect([badge(w).classes().join(' '), badge(w).text(), /磁盘 0\.1\.46/.test(w.find('.ver-sub').text()), w.find('.ver-up-btn').exists(), hasUpIcon(w)].join(' | ')).toBe('ver-badge changed | 待重启 | true | false | false');
  });
  it('远程数据库 pid=0 时不误报本机「待重启」', () => {
    const w = cell({ name: 'database', title: '数据库', pid: 0, state: 'ok', version: 'surrealdb-2.1.5' },
      { v: { installed: { exists: true, version: '2.1.4', short_sha: 'b3ed7518', bytes: 44 * 1048576 }, backup: { exists: false } } });
    expect(/待重启/.test(w.text())).toBe(false);
  });
  it('未安装需要首次部署时显示 —、未安装及带 #i-upgrade 的首次部署按钮', () => {
    const w = cell({ name: 'rs_server', title: 'rs-server', pid: 0, state: 'stopped', version: '' }, { v: { installed: { exists: false, version: '' }, backup: { exists: false } } });
    const b = w.find('button.ver-up-btn');
    expect([w.find('.ver-main').text(), w.find('.ver-sub').text(), b.classes().join(' '), b.attributes('aria-label'), b.attributes('data-tip'), b.find('svg.ico.sm use').attributes('href'), b.text()].join(' | '))
      .toBe('— | 未安装 | icon-btn sm ver-up-btn | 首次部署推送（rs-server） | 首次部署推送（rs-server） | #i-upgrade | ');
  });
  it('缺令牌/离线态时未安装行的升级图标置 aria-disabled 且提示需要访问令牌', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 0, state: 'stopped', version: '' }, { v: { installed: { exists: false, version: '' }, backup: { exists: false } }, cs: 'token' });
    const b = w.find('button.ver-up-btn');
    expect([b.attributes('data-up'), b.attributes('aria-disabled'), b.attributes('data-tip')].join(' | ')).toBe('backend | true | 需要访问令牌');
  });
  // 旧单测「i-init.js 对 aria-disabled="true" 的 [data-up] 点击做拦截」查的是源码里有没有那一行，这里查点了以后的行为
  it('置灰的版本标签（aria-disabled）点了不动；没置灰的点了打开「版本与升级」弹窗，停在这个服务', async () => {
    const s = { name: 'backend', title: '后端', pid: 0, state: 'stopped', version: '' };
    const v = { installed: { exists: false, version: '' }, backup: { exists: false } };
    const off = show(ServiceVersionCell, (st) => { seed(st.status, { services: [s] }); st.status.needsToken = true; st.upgrade.svcVersions = { backend: v }; }, { s });
    await off.w.find('[data-up]').trigger('click');
    const on = show(ServiceVersionCell, (st) => { seed(st.status, { services: [s] }); st.upgrade.svcVersions = { backend: v }; }, { s });
    await on.w.find('[data-up]').trigger('click');
    expect([off.w.find('[data-up]').attributes('aria-disabled'), off.ui.isModalOpen('svc-upgrade-modal'), on.w.find('[data-up]').attributes('aria-disabled') || '没置灰', on.ui.isModalOpen('svc-upgrade-modal'), on.upgrade.upgradeModalSvc].join(' | '))
      .toBe('true | false | 没置灰 | true | backend');
  });
  it('不给版本信息和对比（看着别的站点）：只写运行版本，没有升级、回滚、对比的标签', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' }, { site: 'PLANT-B' });
    expect([w.find('.ver-main').text(), w.find('[data-up]').exists(), w.find('.ver-badge').exists(), w.find('.ver-up-btn').exists()].join(' | ')).toBe('0.1.46 | false | false | false');
  });
  it('c2-status.js 的服务行在别的站点上这样画版本格', () => {
    // 旧断言查的是源码里那一行。这里查行为：看着别的站点时，就算手上有版本、备份、对比结果，这一格也只写运行版本
    const w = cell({ name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' }, {
      site: 'PLANT-B',
      v: { installed: { exists: true, version: '0.1.45', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: true } },
      local: { diff: { status: 'update_available', label: '可升级 → 0.1.47', summary: '' } }
    });
    expect([w.find('.ver-main').text(), w.find('.ver-badge').exists(), w.find('.ver-sub').exists()].join(' | ')).toBe('0.1.46 | false | false');
  });

  // ── Spec 039 Iteration 2：对比待升级服务器版本号与双端详情直显 ──
  const peerTarget = {
    base: 'http://10.0.0.12:8600', host: '10.0.0.12:8600', role: 'target', loading: false, err: '',
    services: { backend: { installed: { exists: true, version: '0.1.44', build_id: '0.1.44+g91ab02c', sha256: '3f91a02caaaa', short_sha: '3f91a02c', bytes: 220 * 1048576 } } },
    runServices: { backend: { name: 'backend', pid: 1200, state: 'ok', version: '0.1.44' } }
  };
  const mine = { installed: { exists: true, version: '0.1.46', build_id: '0.1.46+gd2806fde20d5.1794904792.dirty', sha256: '8ae74f53bbbb', short_sha: '8ae74f53', bytes: 229 * 1048576 }, backup: { exists: false } };
  const sub = (w: VueWrapper) => w.find('.ver-sub').element.textContent;

  it('本机对比待升级服：主行显示 0.1.46 + 胶囊「待升级服 0.1.44」不重复自身版本', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' }, { v: mine, peer: peerTarget });
    expect([w.find('.ver-main').text(), badge(w).find('span').text(), w.find('.ver-cmp').exists()].join(' | ')).toBe('0.1.46 | 待升级服 0.1.44 | false');
  });
  it('本机对比待升级服：第二行单行内嵌目标服地址、版本号、构建号与短哈希', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' }, { v: mine, peer: peerTarget });
    expect(sub(w) + ' || ' + w.find('.ver-sub .cmp-seg').text()).toBe('#8ae74f53 · 待升级服 10.0.0.12:8600: 0.1.44 · g91ab02c · #3f91a02c · 220.0 MB || 待升级服 10.0.0.12:8600: 0.1.44 · g91ab02c · #3f91a02c · 220.0 MB');
  });
  const peerRef = {
    base: '', host: '127.0.0.1:8600', role: 'ref', loading: false, err: '',
    services: { backend: { installed: mine.installed } },
    runServices: { backend: { name: 'backend', pid: 64860, state: 'ok', version: '0.1.46' } }
  };
  const theirs = { installed: { exists: true, version: '0.1.44', sha256: '3f91a02caaaa', short_sha: '3f91a02c', bytes: 220 * 1048576 }, backup: { exists: false } };
  it('远端服对比本机：主行显示 0.1.44 + 胶囊「本机 → 0.1.46」', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 1200, state: 'ok', version: '0.1.44' }, { v: theirs, peer: peerRef });
    expect(w.find('.ver-main').text() + ' | ' + badge(w).find('span').text()).toBe('0.1.44 | 本机 → 0.1.46');
  });
  it('远端服对比本机：第二行内嵌本机版本号与构建摘要', () => {
    const w = cell({ name: 'backend', title: '后端', pid: 1200, state: 'ok', version: '0.1.44' }, { v: theirs, peer: peerRef });
    expect(sub(w)).toBe('#3f91a02c · 本机 127.0.0.1:8600: 0.1.46 · gd2806fd·dirty · #8ae74f53 · 229.0 MB');
  });
  it('同版本号不同哈希时胶囊显式列出目标服短哈希', () => {
    const peer = {
      base: 'http://10.0.0.12:8600', host: '10.0.0.12:8600', role: 'target', loading: false, err: '',
      services: { backend: { installed: { exists: true, version: '0.1.46', sha256: '11112222aaaa', short_sha: '11112222', bytes: 229 * 1048576 } } }, runServices: {}
    };
    const w = cell({ name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' },
      { v: { installed: { exists: true, version: '0.1.46', sha256: '8ae74f53bbbb', short_sha: '8ae74f53', bytes: 229 * 1048576 }, backup: { exists: false } }, peer });
    expect(badge(w).find('span').text()).toBe('待升级服 #11112222');
  });
  it('服务端暂存包无 label 时胶囊显示「待推 → 0.2.12」且单行合并详情', () => {
    const w = cell({ name: 'frontend', title: '前端', pid: 59856, state: 'ok', version: 'plant3d-web 0.2.11（nginx）' }, {
      v: {
        installed: { exists: true, version: '0.2.11', sha256: '6e9c6994aaaa', short_sha: '6e9c6994', bytes: 40 * 1048576 },
        staged: { exists: true, version: '0.2.12', build_id: '0.2.12 (c99102ab)', sha256: 'c99102abbbbb', short_sha: 'c99102ab', bytes: 41 * 1048576 },
        diff: { status: 'update_available', version_changed: true, summary: '检测到版本变化' },
        backup: { exists: false }
      }
    });
    expect(badge(w).find('span').text() + ' | ' + /已暂存: 0\.2\.12 · c99102ab · #c99102ab · 41\.0 MB/.test(sub(w) || '')).toBe('待推 → 0.2.12 | true');
  });
  it('对方的版本还在读、或者没读到：不画对比，只写自己的版本', () => {
    const s = { name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' };
    const loading = cell(s, { v: mine, peer: { ...peerTarget, loading: true } });
    const failed = cell(s, { v: mine, peer: { ...peerTarget, err: '连不上' } });
    expect([loading.find('.ver-badge').exists(), failed.find('.ver-badge').exists(), failed.find('.ver-main').text()].join(' | ')).toBe('false | false | 0.1.46');
  });
});

// =====================================================================================================================
// 服务行的「更多操作」菜单（旧单测分段 8 的 openSvcMenu、分段 21 的「守护菜单」）
// =====================================================================================================================
describe('服务菜单', () => {
  const backend = { name: 'backend', title: '后端', state: 'stopped', enabled: true, port: 8022, pid: 0 };
  const menu = (prepare: (s: Stores) => void, name = 'backend') => show(ServiceRowMenu, prepare, { name }).w;
  const item = (w: VueWrapper, act: string) => w.find(`button[data-pop-act="${act}"]`);
  const order = (w: VueWrapper) => w.findAll('button').map((b) => b.attributes('data-pop-act')).join();

  it('openSvcMenu 有「设置…」并指向本服务', () => {
    const w = menu((s) => seed(s.status, { urls, services: [backend] }));
    const b = item(w, 'config');
    expect([b.attributes('data-svc'), b.find('use').attributes('href'), b.text(), b.attributes('role')].join(' | ')).toBe('backend | #i-gear | 设置… | menuitem');
  });
  it('openSvcMenu「设置…」在「版本与升级…」前面', () => {
    const w = menu((s) => seed(s.status, { urls, services: [backend] }));
    expect(order(w)).toBe('log,open-web,start,config,upgrade');
  });
  it('openSvcMenu 看着默认站点：「版本与升级…」能点', () => {
    const w = menu((s) => seed(s.status, { urls, services: [backend] }));
    expect([item(w, 'upgrade').attributes('aria-disabled'), item(w, 'upgrade').attributes('data-tip'), item(w, 'upgrade').text()].join('|')).toBe('||版本与升级…');
  });
  it('openSvcMenu 看着别的站点：「版本与升级…」置灰并说明原因，「设置…」照常', () => {
    const w = menu((s) => { seed(s.status, { urls, services: [backend] }); s.fleet.curSite = 'PLANT-B'; });
    const why: string = upgradeOffWhy('PLANT-B');
    expect([item(w, 'upgrade').attributes('aria-disabled'), item(w, 'upgrade').attributes('data-tip') === why, why.length > 0, item(w, 'config').attributes('aria-disabled')].join('|')).toBe('true|true|true|');
  });
  it('停着的服务给「启动」，跑着的给「重启」和「停止…」；有网页的给「打开网页」，没起好时置灰说原因；数据库没有网页', () => {
    const running = menu((s) => seed(s.status, { urls, services: [{ ...backend, state: 'ok', pid: 7 }] }));
    const stopped = menu((s) => seed(s.status, { urls, services: [backend] }));
    const db = menu((s) => seed(s.status, { urls, services: [{ name: 'database', title: '数据库', state: 'ok', pid: 3, enabled: true }] }), 'database');
    expect([order(running), item(running, 'open-web').attributes('aria-disabled'), item(running, 'stop').classes().join(' '), item(stopped, 'open-web').attributes('data-tip'), order(db)].join(' | '))
      .toBe('log,open-web,restart,stop,config,upgrade |  | pop-item danger | 服务还没起好 | log,restart,stop,config,upgrade');
  });
  it('有任务在跑：启动、重启、停止置灰并说有任务正在运行，看日志和设置照常；后端不支持单独停止时，跑着的服务不能重启也不能停', () => {
    const busy = menu((s) => seed(s.status, { urls, services: [{ ...backend, state: 'ok', pid: 7 }], job: { id: 3, kind: 'up', state: 'running' } }));
    const real = menu((s) => { seed(s.status, { urls, services: [{ ...backend, state: 'ok', pid: 7 }] }); s.fleet.agentInfo = { schema: 1, backend: '真实 stack', caps: [] }; });
    expect([item(busy, 'restart').attributes('data-tip'), item(busy, 'stop').attributes('aria-disabled'), item(busy, 'log').attributes('aria-disabled'), item(busy, 'upgrade').attributes('aria-disabled'),
      item(real, 'restart').attributes('aria-disabled'), /不支持单独停止或重启/.test(item(real, 'stop').attributes('data-tip') || '')].join(' | ')).toBe('正在跑：一键启动 | true |  |  | true | true');
  });
  it('点菜单项：看日志换日志来源，启动下任务，设置切到设置页，版本与升级打开弹窗、停在这个服务', async () => {
    const { w, log, ui, upgrade } = show(ServiceRowMenu, (s) => seed(s.status, { urls, services: [backend] }), { name: 'backend' });
    log.setLogSource('database');
    await item(w, 'log').trigger('click');
    await item(w, 'start').trigger('click');
    await item(w, 'config').trigger('click');
    const view = ui.curView;
    await item(w, 'upgrade').trigger('click');
    expect([log.logSource, sent.filter((x) => x.startsWith('POST /v1/jobs')).join(), view, ui.isModalOpen('svc-upgrade-modal'), upgrade.upgradeModalSvc].join(' | '))
      .toBe('backend | POST /v1/jobs {"kind":"start","args":{"service":"backend"},"confirm":false,"note":"web-dashboard"} | config | true | backend');
  });

  // ── 服务守护（规范 045）：菜单里的「恢复自动重启」 ──
  const svc = (service: string, o?: Data) => Object.assign({ service, state: 'idle', reason: '', restarts_in_window: 0, paused: false, paused_reason: '', last: null }, o || {});
  const pausedRs = svc('rs_server', { state: 'paused', reason: '10 分钟里自动重启了 3 次还是不行', paused: true, paused_reason: '10 分钟里自动重启了 3 次还是不行', restarts_in_window: 3 });
  const rsDown = { name: 'rs_server', title: 'rs-server', state: 'bad', reason_code: 'not_running', enabled: true, port: 3100, pid: 0 };
  const pausedWd = () => ({ enabled: true, services: [pausedRs] });
  /** 带着令牌、代理会守护，画 rs-server 那一行的菜单 */
  function wdMenu(wd: unknown, more?: (s: Stores) => void, token = 'tok'): VueWrapper {
    if (token) localStorage.setItem('aios_agent_token', token);
    return menu((s) => {
      s.fleet.agentInfo = WD_INFO;
      seed(s.status, { services: [rsDown], watchdog: wd });
      if (more) more(s);
    }, 'rs_server');
  }

  it('守护菜单 暂停了：有「恢复自动重启」，在「设置…」前面', () => {
    const w = wdMenu(pausedWd());
    const b = item(w, 'wd-resume');
    const acts = order(w).split(',');
    expect([b.attributes('role'), b.attributes('data-svc'), b.find('use').attributes('href'), b.text(), b.attributes('aria-disabled'), acts.indexOf('wd-resume') < acts.indexOf('config')].join(' | ')).toBe('menuitem | rs_server | #i-play | 恢复自动重启 |  | true');
  });
  it('守护菜单 没暂停：没有', () => expect(item(wdMenu({ enabled: true, services: [svc('rs_server', { state: 'suspect' })] }), 'wd-resume').exists()).toBe(false));
  it('守护菜单 开关关着：没有', () => expect(item(wdMenu({ enabled: false, services: [pausedRs] }), 'wd-resume').exists()).toBe(false));
  it('守护菜单 状态里没有守护：没有', () => expect(item(wdMenu(undefined), 'wd-resume').exists()).toBe(false));
  it('守护菜单 代理不报 watchdog.v1：没有', () => {
    expect(item(wdMenu(pausedWd(), (s) => { s.fleet.agentInfo = { schema: 1, caps: ['jobs.v1'] }; }), 'wd-resume').exists()).toBe(false);
  });
  it('守护菜单 没有令牌：置灰说原因', () => {
    const b = item(wdMenu(pausedWd(), undefined, ''), 'wd-resume');
    expect(b.attributes('aria-disabled') + '|' + b.attributes('data-tip')).toBe('true|没有填访问令牌，现在只能看；要恢复先填令牌');
  });
  it('守护菜单 拿不到状态：置灰', () => {
    const b = item(wdMenu(pausedWd(), (s) => { s.status.conn = { ...s.status.conn, fails: 2 }; }), 'wd-resume');
    expect(b.attributes('aria-disabled') + '|' + b.attributes('data-tip')).toBe('true|现在拿不到状态');
  });
  it('守护菜单 有任务在跑：照样能点（恢复不是任务）', () => {
    const w = wdMenu(pausedWd(), (s) => seed(s.status, { services: [rsDown], watchdog: pausedWd(), job: { id: 3, kind: 'up', state: 'running' } }));
    expect([item(w, 'wd-resume').attributes('aria-disabled'), item(w, 'restart').attributes('aria-disabled')].join('|')).toBe('|true');
  });
  it('守护菜单 点「恢复自动重启」交给 resumeWatchdog', async () => {
    const w = wdMenu(pausedWd());
    await item(w, 'wd-resume').trigger('click');
    expect(sent.filter((x) => x.includes('/v1/watchdog')).join()).toBe('POST /v1/watchdog/resume {"service":"rs_server"}');
  });
});

// =====================================================================================================================
// 「服务」卡片：自动重启开关、每个服务状态下面守护的一句、版本对比下拉框、服务行（旧单测分段 21 的「守护一句 拼成 HTML」和几条文本断言）
// =====================================================================================================================
describe('服务卡片', () => {
  const svc = (service: string, o?: Data) => Object.assign({ service, state: 'idle', reason: '', restarts_in_window: 0, paused: false, paused_reason: '', last: null }, o || {});
  const be = (extra?: Data) => Object.assign({ name: 'backend', title: '后端', state: 'ok', pid: 7, port: 8022, enabled: true, cpu_pct: 17.3, mem_gb: 1.92, started_at: new Date(Date.now() - 3600000).toISOString() }, extra || {});
  const db = { name: 'database', title: '数据库', state: 'ok', pid: 3, port: 8009, enabled: true };
  const row = (w: VueWrapper, name: string) => w.find(`tr[data-svc="${name}"]`);

  it('守护一句 拼成 HTML：转义、带提示、按服务名找', () => {
    const { w } = show(ServicesCard, (s) => {
      s.fleet.agentInfo = WD_INFO;
      seed(s.status, { services: [be(), db], watchdog: { enabled: true, services: [svc('database'), svc('backend', { state: 'blocked', reason: '<b>' })] } });
    });
    const line = row(w, 'backend').find('.wd-line');
    expect([line.classes().join(' '), line.attributes('data-tip'), line.element.textContent, line.element.children.length, row(w, 'database').find('.wd-line').exists()].join(' | '))
      .toBe('wd-line warn | <b>。它依赖的服务是手动停的，不替你起；先把那个服务启动起来 | <b> | 0 | false');
  });
  it('守护一句 没有守护一节（老代理）、没什么好说：不出', () => {
    const old = show(ServicesCard, (s) => seed(s.status, { services: [be()] })).w;
    const quiet = show(ServicesCard, (s) => { s.fleet.agentInfo = WD_INFO; seed(s.status, { services: [be()], watchdog: { enabled: true, services: [svc('backend')] } }); }).w;
    expect([old.find('.wd-line').exists(), quiet.find('.wd-line').exists()].join('|')).toBe('false|false');
  });
  it('守护开关 紧挨「服务」标题、默认藏着、是开关', () => {
    const { w } = show(ServicesCard);
    const t = w.find('#wd-toggle');
    const prev = t.element.previousElementSibling as HTMLElement;
    expect([prev.tagName, prev.className, prev.textContent, t.element.tagName, t.attributes('type'), t.classes().join(' '), t.attributes('role'), t.attributes('aria-checked'), t.attributes('aria-disabled')].join(' | '))
      .toBe('H2 | card-title | 服务 | BUTTON | button | toggle-wrap hidden | switch | false | true');
  });
  it('守护开关 字是「自动重启」', () => {
    const { w } = show(ServicesCard);
    const kids = [...w.find('#wd-toggle').element.children] as HTMLElement[];
    // 开关藏着的时候最后那一格写什么不要紧（旧页面留着「—」），只查三样东西的次序和标记
    expect(kids.map((k) => [k.tagName, k.id, k.className].join(':')).join(' | ') + ' | ' + kids[1].textContent).toBe('SPAN:wd-switch:switch | SPAN:: | SPAN:wd-desc:toggle-desc | 自动重启');
  });
  it('守护一句 有样式：不撑宽状态列，长了省略', () => {
    const css = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'styles', 'base.css'), 'utf8');
    expect(/\.wd-line\{[^}]*width:0;min-width:100%[^}]*text-overflow:ellipsis/.test(css)).toBe(true);
  });
  it('代理会守护：开关出现，写开着还是关着；点一下发请求；没有令牌时置灰说原因', async () => {
    localStorage.setItem('aios_agent_token', 'tok');
    const on = show(ServicesCard, (s) => { s.fleet.agentInfo = WD_INFO; seed(s.status, { services: [be()], watchdog: { enabled: true, services: [] } }); }).w;
    const t = on.find('#wd-toggle');
    const shown = [t.classes().join(' '), t.attributes('aria-checked'), t.attributes('aria-disabled'), on.find('#wd-switch').classes().join(' '), on.find('#wd-desc').text()].join(':');
    await t.trigger('click');
    localStorage.clear();
    const ro = show(ServicesCard, (s) => { s.fleet.agentInfo = WD_INFO; seed(s.status, { services: [be()], watchdog: { enabled: false, services: [] } }); }).w;
    expect([shown, sent.filter((x) => x.includes('/v1/watchdog')).join(), ro.find('#wd-toggle').attributes('aria-disabled'), ro.find('#wd-toggle').attributes('data-tip'), ro.find('#wd-desc').text()].join(' | '))
      .toBe('toggle-wrap:true::switch on:开 | PUT /v1/watchdog {"enabled":false} | true | 没有填访问令牌，现在只能看；要改先填令牌 | 关');
  });
  it('还没拿到过状态：正在读时是四行占位，拿不到时写明；这套里没有服务也写明', () => {
    const loading = show(ServicesCard).w;
    const failed = show(ServicesCard, (s) => { s.status.conn = { since: Date.now(), lastOkAt: 0, fails: 2, lastErr: '连不上' }; }).w;
    const none = show(ServicesCard, (s) => seed(s.status, { services: [] })).w;
    expect([loading.findAll('#services-tbody tr').length, loading.findAll('#services-tbody .skel.skel-bar').length, failed.find('#services-tbody td.empty-cell').text(), failed.find('#services-tbody td').attributes('colspan'), none.find('#services-tbody td.empty-cell').text()].join(' | '))
      .toBe('4 | 4 | 还没有拿到过这台服务器的状态 | 8 | 这套里还没有服务');
  });
  it('服务按固定次序排：数据库、后端、rs-server、前端，不认识的排最后；正看着谁的日志，那一行标成选中；点行的空白处换日志来源', async () => {
    const { w, log } = show(ServicesCard, (s) => seed(s.status, { urls, services: [{ name: 'extra', state: 'ok', pid: 9 }, { name: 'frontend', state: 'ok', pid: 8 }, be(), db, { name: 'rs_server', title: 'rs-server', state: 'ok', pid: 5, port: 9098 }] }));
    const names = () => w.findAll('#services-tbody tr').map((r) => r.attributes('data-svc') + (r.classes().includes('selected') ? '*' : '')).join();
    const before = names();
    await row(w, 'database').find('td.col-up').trigger('click');
    expect([before, names(), log.logSource].join(' | ')).toBe('database,backend*,rs_server,frontend,extra | database*,backend,rs_server,frontend,extra | database');
  });
  it('服务行：名字下面写端口和进程号；跑着的写 CPU、内存、已运行多久；超过内存上限标红；停着的那几格是「—」', () => {
    const { w } = show(ServicesCard, (s) => seed(s.status, {
      guard: { max_backend_gb: 1.5 },
      services: [be(), { name: 'frontend', title: '前端', state: 'stopped', pid: 0, port: 3100, enabled: true }, { name: 'rs_server', title: 'rs-server', state: 'disabled', enabled: false, pid: 0 }]
    }));
    const b = row(w, 'backend'), f = row(w, 'frontend'), r = row(w, 'rs_server');
    expect([
      b.find('.svc-sub').element.textContent, b.find('.col-cpu .metric-val').text(), b.find('.col-mem .metric-val').classes().join(' '), b.find('.col-mem .metric').attributes('data-tip'), b.find('.col-up').text(),
      f.find('.svc-sub').element.textContent, f.find('.col-cpu').text() + f.find('.col-mem').text() + f.find('.col-up').text(), f.find('.col-hist .ticks.mini i.tick').exists(),
      r.find('.svc-sub').element.textContent, r.find('.col-hist').text(), r.find('.col-state .st-pill').classes().join(' ') + ':' + r.find('.col-state').text(), r.findAll('.row-acts button').length
    ].join(' | ')).toBe('端口 8022 · PID 7 | 17% | metric-val bad | 超过上限 1.5 GB | 1 小时 0 分 | 端口 3100 · PID — | ——— | true | — | — | st-pill dis:未启用 | 1');
  });
  it('服务行的状态：正常、异常带原因、已停止、启动中、排队；停上去能看到查的是什么、结果、下一步', () => {
    const { w } = show(ServicesCard, (s) => seed(s.status, {
      job: { id: 3, kind: 'up', state: 'running', progress: { done: 1, total: 4, step: '后端' } },
      services: [
        { name: 'database', title: '数据库', state: 'ok', pid: 3, enabled: true, checked: 'GET /version' },
        { name: 'backend', title: '后端', state: 'stopped', pid: 0, enabled: true },
        { name: 'rs_server', title: 'rs-server', state: 'stopped', pid: 0, enabled: true },
        { name: 'frontend', title: '前端', state: 'bad', pid: 0, enabled: true, reason_code: 'not_running', reason: '进程不在', next: '点启动' }
      ]
    }));
    const st = (n: string) => row(w, n).find('.col-state .st');
    expect([st('database').text(), st('database').attributes('data-tip'), st('backend').text(), st('backend').find('.spin').exists(), st('rs_server').text(), st('rs_server').find('.st-why').exists(),
      row(w, 'backend').find('[data-act=start]').attributes('data-tip')].join(' | ')).toBe('正常 | 查的是：GET /version | 启动中 | true | 排队 | true | 正在跑：一键启动');
  });
  it('异常的服务：状态写「异常」和原因，多一个「日志」按钮；点「重启」直接下任务（已经坏了不再问）；点名字去看它的日志', async () => {
    const { w, log } = show(ServicesCard, (s) => seed(s.status, { services: [{ name: 'frontend', title: '前端', state: 'bad', pid: 0, enabled: true, reason_code: 'not_running', reason: '进程不在', next: '点启动' }] }));
    const r = row(w, 'frontend');
    const state = [r.find('.st-pill.bad').text(), r.find('.st-why').text(), r.find('.st').attributes('data-tip')!.replace(/\n/g, '↵'), r.findAll('.row-acts button').map((b) => b.text() || b.attributes('aria-label')).join()].join(':');
    await r.find('[data-act=restart]').trigger('click');
    await r.find('button.svc-ttl').trigger('click');
    expect([state, sent.filter((x) => x.startsWith('POST /v1/jobs')).join(), log.logSource, r.find('button.svc-ttl').attributes('data-log')].join(' | '))
      .toBe('异常:进程不在:结果：进程不在↵下一步：点启动:日志,重启,前端 的更多操作 | POST /v1/jobs {"kind":"restart","args":{"service":"frontend"},"confirm":false,"note":"web-dashboard"} | frontend | frontend');
  });
  it('rs-server 那一行的名字：起好了是打开 rs-plant（带外链图标，提示写地址），没起好时提示写原因', () => {
    const up = show(ServicesCard, (s) => seed(s.status, { urls, services: [{ name: 'rs_server', title: 'rs-server', state: 'ok', pid: 5, port: 9098, enabled: true }] })).w;
    const down = show(ServicesCard, (s) => seed(s.status, { urls, services: [{ name: 'rs_server', title: 'rs-server', state: 'stopped', pid: 0, port: 9098, enabled: true }] })).w;
    const t = (w: VueWrapper) => w.find('button.svc-ttl');
    expect([t(up).attributes('data-open-svc'), t(up).attributes('data-log'), t(up).attributes('data-tip'), t(up).find('use').attributes('href'), t(down).attributes('data-tip'), t(down).find('svg').exists()].join(' | '))
      .toBe('rs_server |  | 打开 rs-plant（http://10.0.0.5:9098/） | #i-ext | rs-server 没在跑，点击看日志 | false');
  });
  it('版本对比下拉框：看着本页这台、没有别的服务器时只有「未选」和「添加」；存着一台就自动和它比；看着别的站点时停用并说原因', () => {
    const alone = show(ServicesCard).w;
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: 'http://10.0.0.12:8600', token: '', name: '', note: '' }]));
    const one = show(ServicesCard).w;
    const other = show(ServicesCard, (s) => { s.fleet.curSite = 'PLANT-B'; }).w;
    const sel = (w: VueWrapper) => w.find('#cmp-server-select').element as HTMLSelectElement;
    const opts = (w: VueWrapper) => w.findAll('#cmp-server-select option').map((o) => o.attributes('value') + '=' + o.text()).join(';');
    expect([opts(alone), sel(alone).value, sel(alone).hasAttribute('value'), opts(one), sel(one).value, one.find('.cmp-srv-wrap').attributes('data-tip'), sel(other).disabled, other.find('.cmp-srv-wrap').attributes('data-tip') === upgradeOffWhy('PLANT-B')].join(' | '))
      .toBe('__none__=对比服务器：未选;__add__=+ 添加待升级服务器… | __none__ | false | __none__=不对比其他服务器;http://10.0.0.12:8600=对比待升级服 10.0.0.12:8600;__add__=+ 添加待升级服务器… | http://10.0.0.12:8600 | 正在对比待升级服务器 10.0.0.12:8600 的四个服务版本 | true | true');
  });
  it('换了对比对象：记进浏览器并去读对方的版本（不带站点）；选「添加…」不算换，下拉框回到原来那一项、打开添加对比服务器的框；点刷新两边都重读', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: 'http://10.0.0.12:8600', token: '', name: '', note: '' }, { base: 'http://10.0.0.13:8600', token: '', name: '', note: '' }]));
    const { w, ui, fleet } = show(ServicesCard);
    const sel = w.find('#cmp-server-select');
    await sel.setValue('http://10.0.0.13:8600');
    const picked = [localStorage.getItem('aios_dash_cmp_server'), sent.join(), w.find('#pkg-cmp-summary').text()].join(' # ');
    sent.length = 0;
    await sel.setValue('__add__');
    const added = [(sel.element as HTMLSelectElement).value, ui.isModalOpen('server-modal') && fleet.serverForm.heading, localStorage.getItem('aios_dash_cmp_server'), sent.length].join(':');
    await w.find('#btn-refresh-versions').trigger('click');
    expect([picked, added, sent.join()].join(' | '))
      .toBe('http://10.0.0.13:8600 # GET http://10.0.0.13:8600/v1/services/versions,GET http://10.0.0.13:8600/v1/status?summary=1 # 正在读取对比服务器 10.0.0.13:8600 的版本号… | http://10.0.0.13:8600:添加待升级/对比服务器:http://10.0.0.13:8600:0 | GET /v1/services/versions,GET http://10.0.0.13:8600/v1/services/versions,GET http://10.0.0.13:8600/v1/status?summary=1');
  });
});

// =====================================================================================================================
// 四张卡里的「后端任务」卡、失败清单（旧单测分段 20 的「概览任务卡」「概览卡片」「失败浮层」）
// =====================================================================================================================
describe('概览的四张卡', () => {
  const fx = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'jobs-summary-progress.json'), 'utf8'));
  const be = (extra: Data) => ({ services: [Object.assign({ name: 'backend', state: 'stopped', pid: 0 }, extra)] });
  const hostless = (extra: Data) => Object.assign({ guard: {}, host: {}, drift: [] }, be(extra));
  const grid = (st: Data, more?: (s: Stores) => void) => show(KpiCardsGrid, (s) => { seed(s.status, st); if (more) more(s); });
  const f1 = (st: Data) => grid(st).w.find('#kpi-job-f1').text();

  it('概览任务卡 健康检查未响应', () => expect(f1(hostless({ state: 'bad', pid: 20, reason_code: 'health_failed' }))).toBe('后端健康检查未响应'));
  it('概览任务卡 进程不在', () => expect(f1(hostless({ state: 'stopped', pid: 0 }))).toBe('后端没在跑'));
  it('概览任务卡 连不上数据库', () => expect(f1(hostless({ state: 'bad', pid: 20, reason_code: 'db_disconnected' }))).toBe('后端连不上数据库'));

  const rowOf = (phase: string, stage: string) => ({
    services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
    jobs_summary: {
      running: 1, queued: 0, held: 0, paused: false,
      rows: [{ state: 'running', dbnum: 7997, intent: '增量', phase, since: 'not-a-time', progress: stage ? { stage } : null }],
      failures_24h: [], done_24h: { ok: 1, failed: 0 }
    }
  });
  it('概览任务卡 没时刻时写步骤中文、不露库阶段', () => {
    const t = f1(rowOf('design', 'commit'));
    expect([/写回/.test(t), /design/.test(t)].join()).toBe('true,false');
  });
  it('概览任务卡 只有库阶段时不写 design', () => expect(/design/.test(f1(rowOf('design', '')))).toBe(false));
  it('概览任务卡 模拟驱动的中文阶段照旧写', () => expect(/解析/.test(f1(rowOf('解析', '')))).toBe(true));

  const withFails = (fails: unknown[], failed: number) => ({
    services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
    jobs_summary: { running: 0, queued: 0, rows: [], failures_24h: fails, done_24h: { ok: 1, failed } }
  });
  it('概览任务卡 失败次数取明细与 done_24h 的较大值，有明细就弹浮层', () => {
    const { w } = grid(withFails([{ dbnum: 1, message: 'a', at: '2026-11-20T16:00:00+08:00' }], 3));
    const b = w.find('#kpi-job-f2 button');
    expect([b.attributes('data-act'), b.attributes('aria-haspopup'), b.classes().join(' '), b.text(), w.find('#kpi-job').classes().join(' ')].join(' | ')).toBe('fails | true | flag bad | 24 小时失败 3 | kpi-card bad');
  });
  it('概览任务卡 只有 done_24h 失败数时红按钮跳增量任务', async () => {
    const { w, ui } = grid(withFails([], 2));
    const b = w.find('#kpi-job-f2 button');
    const shown = [b.attributes('data-act'), b.text(), w.find('#kpi-job').classes().join(' ')].join(' | ');
    await b.trigger('click');
    expect(shown + ' | ' + ui.curView).toBe(' | 24 小时失败 2 | kpi-card bad | queue');
  });
  it('概览任务卡 没有失败不标红', () => {
    const { w } = grid(withFails([], 0));
    expect(w.find('#kpi-job-f2').element.childNodes.length === 0 || w.find('#kpi-job-f2').text() === '' ? w.find('#kpi-job').classes().join(' ') : '有内容').toBe('kpi-card');
  });

  const running = (progress: unknown) => ({
    services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
    jobs_summary: { running: 1, queued: 0, held: 0, rows: [{ state: 'running', dbnum: 7997, intent: '增量', progress }], failures_24h: [], done_24h: { ok: 1, failed: 0 } }
  });
  const bars = (w: VueWrapper) => w.findAll('#kpi-job-ticks .kpi-bar').map((b) => [b.element.firstChild!.textContent, (b.find('.q-bar-fill').element as HTMLElement).style.width, b.find('.q-bar-fill').classes().join(' '), b.find('b').text()].join(':')).join(' ');
  it('增量任务 没有进度格子：概览卡片照旧画曲线', () => {
    const { w } = grid(running(undefined));
    expect([w.find('#kpi-job-ticks .kpi-bars').exists(), w.find('#kpi-job-ticks svg.spark').exists(), w.find('#kpi-job-ticks').attributes('data-tip')].join(' | ')).toBe('false | true | 近 15 分钟在跑加排队的任务数');
  });
  it('增量任务 概览卡片的两根小条', () => {
    const { w } = grid(running(fx.rows[0].progress));
    expect([bars(w), w.find('#kpi-job-ticks svg.spark').exists(), w.find('#kpi-job-ticks').attributes('data-tip')].join(' | ')).toBe('解析:74%:q-bar-fill:74% 模型:61%:q-bar-fill ok:61% | false | 库 7997 的解析保存与生成模型进度');
  });
  it('增量任务 概览卡片 超过总数也不超过 100%', () => {
    expect(bars(grid(running({ units_done: 9, units_total: 8 })).w)).toBe('模型:100%:q-bar-fill ok:100%');
  });
  it('增量任务 目录依赖：概览卡片还是两根小条', () => {
    const w = grid(running({ data_done: 1, data_total: 2, dependency_done: 1, dependency_total: 2 })).w;
    expect([/依赖/.test(w.find('#kpi-job-ticks').text()), w.findAll('#kpi-job-ticks .kpi-bar').length].join()).toBe('false,1');
  });
  it('增量任务 概览卡片有「看队列 →」', async () => {
    const { w, ui } = grid(running(undefined));
    const b = w.find('#kpi-job .kpi-top-r button.link-btn');
    await b.trigger('click');
    expect(b.text() + '|' + b.attributes('type') + '|' + ui.curView).toBe('看队列 →|button|queue');
  });

  it('还没拿到过状态：正在读时四个数是闪动的占位块，拿不到时是「—」；都不带提示', () => {
    const loading = show(KpiCardsGrid).w;
    const failed = show(KpiCardsGrid, (s) => { s.status.conn = { since: Date.now(), lastOkAt: 0, fails: 2, lastErr: '连不上' }; }).w;
    const vals = (w: VueWrapper) => ['svc', 'job', 'disk', 'mem'].map((k) => w.find(`#kpi-${k}-val`).text() + (w.find(`#kpi-${k}-val`).classes().includes('skel') ? '*' : '')).join();
    expect([vals(loading), vals(failed), loading.findAll('[data-tip]').length, loading.find('#kpi-disk-label').text(), loading.find('#kpi-svc-ticks').element.children.length].join(' | ')).toBe('00.0*,00.0*,00.0*,00.0* | —,—,—,— | 0 | 磁盘 | 0');
  });
  it('服务卡：几个里几个正常；有异常的标红并点名；都正常时写整套一起运行了多久（从最晚起来的算）', () => {
    const hour = (h: number) => new Date(Date.now() - h * 3600000).toISOString();
    const ok = grid({ guard: {}, host: {}, services: [{ name: 'database', title: '数据库', state: 'ok', pid: 1, started_at: hour(5) }, { name: 'backend', title: '后端', state: 'ok', pid: 2, started_at: hour(2) }] }).w;
    const bad = grid({ guard: {}, host: {}, services: [{ name: 'database', title: '数据库', state: 'ok', pid: 1 }, { name: 'backend', title: '后端', state: 'bad', pid: 0, reason_code: 'not_running' }, { name: 'frontend', state: 'disabled', enabled: false }] }).w;
    expect([ok.find('#kpi-svc-val').text(), ok.find('#kpi-svc-unit').text(), ok.find('#kpi-svc-f1').text(), ok.find('#kpi-svc-f2').text(), ok.findAll('#kpi-svc-ticks i.tick').length,
      bad.find('#kpi-svc-val').text(), bad.find('#kpi-svc-f1 .flag.bad').text(), bad.find('#kpi-svc').classes().join(' '), bad.find('#kpi-svc-f2').text()].join(' | '))
      .toBe('2 / 2 | 正常 | 全部正常 | 已运行 2 小时 0 分 | 30 | 1 / 2 | 后端 异常 | kpi-card bad | ');
  });
  it('磁盘卡和内存卡：剩多少、红线和开工线、趋势；低于红线标红；代理没报时写明', () => {
    const st = (free: number, cf: number) => ({
      services: [{ name: 'backend', title: '后端', state: 'ok', pid: 2, mem_gb: 1.92 }], guard: { min_disk_free_gb: 2, min_commit_free_gb: 16, abort_commit_free_gb: 12, max_backend_gb: 3 },
      host: { commit_free_gb: cf, mem_total_gb: 64, disks: [{ drive: 'D:', role: 'root', free_gb: free, total_gb: 476 }, { drive: 'C:', role: 'system', free_gb: 15.3, total_gb: 237 }] }
    });
    const fine = grid(st(41.3, 18.5)).w;
    const low = grid(st(1.2, 11)).w;
    const none = grid({ services: [], guard: {}, host: {} }).w;
    expect([
      [fine.find('#kpi-disk-label').text(), fine.find('#kpi-disk-hint').text(), fine.find('#kpi-disk-val').text(), fine.find('#kpi-disk-unit').text(), fine.find('#kpi-disk-f2').text(), fine.find('#kpi-disk').classes().join(' '), fine.find('#kpi-disk-bar path.ref').classes().join(' ')].join(':'),
      [fine.find('#kpi-mem-val').text(), fine.find('#kpi-mem-unit').text(), fine.find('#kpi-mem-hint').text(), fine.find('#kpi-mem-f1').text(), fine.find('#kpi-mem-f2').text(), fine.findAll('#kpi-mem-bar path.ref').length].join(':'),
      [low.find('#kpi-disk-f1 .flag.bad').text(), low.find('#kpi-disk').classes().join(' '), low.find('#kpi-mem-f1 .flag.bad').text(), low.find('#kpi-mem').classes().join(' ')].join(':'),
      [none.find('#kpi-disk-val').text(), none.find('#kpi-disk-f1').text(), none.find('#kpi-mem-f1').text(), none.find('#kpi-disk-bar svg').exists()].join(':')
    ].join(' | ')).toBe('磁盘 D::红线 2.0 GB:41.3:GB 可用:已用 91%:kpi-card:ref bad | 18.5:GB 可提交:开工线 16.0 GB:后端 1.9 GB:全机 64.0 GB:2 | 低于红线:kpi-card bad:低于收摊线 12.0 GB:kpi-card bad | —:代理没报磁盘:代理没报内存:false');
  });
  it('后端停了以后：「后端任务」卡上空着的那一条还带着上次的提示（旧页面没清，照样留着）；另两处提示清掉', async () => {
    const { w, status } = grid({ services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {}, jobs_summary: { running: 0, queued: 0, held: 2, paused: true, rows: [], failures_24h: [], done_24h: { ok: 1, failed: 0 } } });
    const before = [w.find('#kpi-job-ticks').attributes('data-tip'), !!w.find('#kpi-job-unit').attributes('data-tip'), w.find('#kpi-job-hint').text(), !!w.find('#kpi-job-hint').attributes('data-tip')].join(':');
    seed(status, hostless({ state: 'stopped', pid: 0 }));
    await nextTick();
    expect([before, w.find('#kpi-job-ticks').attributes('data-tip'), w.find('#kpi-job-ticks').element.children.length, w.find('#kpi-job-unit').attributes('data-tip'), w.find('#kpi-job-hint').attributes('data-tip'), w.find('#kpi-job-val').text()].join(' | '))
      .toBe('近 15 分钟在跑加排队的任务数:true:已暂停出队:true | 近 15 分钟在跑加排队的任务数 | 0 |  |  | —');
  });
});

describe('近 24 小时失败的清单', () => {
  const pop = (st: Data, view = 'overview') => show(FailListPop, (s) => { seed(s.status, st); if (view !== 'overview') s.ui.switchView(view); });
  const items = (w: VueWrapper) => w.findAll('button.pop-item').map((b) => b.text()).join();

  it('失败浮层 去增量任务页并打开运维面板，不再去任务记录', async () => {
    const opened: string[] = [];
    vi.stubGlobal('open', (u: string) => { opened.push(u); return null; });
    const { w, ui } = pop({ jobs_summary: { failures_24h: [{ dbnum: 9, message: '写库失败', at: '2026-11-20T16:00:00+08:00' }] }, urls: { ops: 'http://10.0.0.5:8022/ops' } });
    const shown = [w.find('.pop-title').text(), w.find('.pop-row.bad .pop-row-sub').text(), /库 9$/.test((w.find('.pop-row-text > span').element.firstChild!.textContent || '').trim()), w.find('[data-act="open-fail-hex"]').text(), items(w), w.find('.pop-sep').exists()].join(' | ');
    await w.findAll('button.pop-item')[1].trigger('click');
    await w.findAll('button.pop-item')[0].trigger('click');
    expect([shown, opened.join(), ui.curView].join(' # ')).toBe('近 24 小时失败 1 次 | 写库失败 | true | 查看 Hex | 去增量任务页,打开后端运维面板 | true # http://10.0.0.5:8022/ops # queue');
  });
  it('失败浮层 队列停滞与模型根失败不显示查看 Hex，批次失败行仍保留查看 Hex', () => {
    const { w } = pop({
      jobs_summary: {
        failures_24h: [
          { dbnum: 30999, message: '队列停滞：前置阶段（目录库）阻塞且无任务在跑', at: '2026-12-10T12:30:00+08:00' },
          // 30511 那条：回执模板前面被代理加了「已停自动重跑：」，仍要认出来
          { dbnum: 30511, message: '已停自动重跑：2 根没生成成：24384/7（EQUI）：manifold boolean failed', at: '2026-12-11T14:32:00+08:00' },
          { dbnum: 8000, message: '解析失败', at: '2026-12-10T12:20:00+08:00' }
        ]
      }
    }, 'queue');
    const rows = w.findAll('.pop-row.bad');
    expect(rows.length).toBe(3);
    expect(rows[0].text()).toContain('根没生成成');
    expect(rows[0].find('[data-act="open-fail-hex"]').exists()).toBe(false);
    expect(rows[1].find('[data-act="open-fail-hex"]').exists()).toBe(false);
    expect(rows[2].find('[data-act="open-fail-hex"]').exists()).toBe(true);
  });
  it('失败浮层 已在增量任务页且没有运维链接：不画空跳转', () => {
    const { w } = pop({ jobs_summary: { failures_24h: [{ dbnum: 9, message: '', at: '2026-11-20T16:00:00+08:00' }] } }, 'queue');
    expect([w.find('.pop-sep').exists(), items(w)].join('|')).toBe('false|');
  });
  it('失败浮层 已在增量任务页仍给出运维面板', () => {
    const { w } = pop({ jobs_summary: { failures_24h: [] }, urls: { ops: 'http://10.0.0.5:8022/ops' } }, 'queue');
    expect([w.find('.pop-sep').exists(), items(w)].join('|')).toBe('true|打开后端运维面板');
  });
  it('失败浮层 不安全的运维链接不画', () => {
    const { w } = pop({ jobs_summary: { failures_24h: [] }, urls: { ops: 'javascript:alert(1)' } }, 'queue');
    expect([w.find('.pop-sep').exists(), items(w)].join('|')).toBe('false|');
  });
  it('按时刻新的在前；点卡片上的「24 小时失败」在按钮下面弹出这份清单', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    seed(useStatusStore(), {
      services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
      jobs_summary: { running: 0, queued: 0, rows: [], failures_24h: [{ dbnum: 8000, message: '旧的', at: '2026-11-20T15:00:00+08:00' }, { dbnum: 7997, message: '新的', at: '2026-11-20T16:00:00+08:00' }], done_24h: { ok: 1, failed: 2 } }
    });
    const card = mount(KpiCardsGrid, { attachTo: document.body, global: { plugins: [pinia] } });
    const layer = mount(AppPopover, { attachTo: document.body, global: { plugins: [pinia] } });
    mounted.push(card, layer);
    const b = card.find('#kpi-job-f2 button');
    await b.trigger('click');
    await nextTick();
    expect([b.attributes('aria-expanded'), layer.find('#pop').classes().includes('hidden'), layer.findAll('.pop-row-sub').map((x) => x.text()).join()].join(' | ')).toBe('true | false | 新的,旧的');
  });
});

// =====================================================================================================================
// 结论栏、增量同步开关、标签、外链、任务横幅（旧单测分段 20 的「队列开关」三条，其余是新加的）
// =====================================================================================================================
describe('结论栏', () => {
  const be = (extra: Data) => ({ services: [Object.assign({ name: 'backend', state: 'stopped', pid: 0 }, extra)], drift: [] });
  const hero = (st: Data | null, more?: (s: Stores) => void) => show(HeroStatusRow, (s) => { if (st) seed(s.status, st); if (more) more(s); });
  /** 和旧单测一样的写法：「off|原因」或「on|提示」 */
  const toggle = (w: VueWrapper) => (w.find('#queue-toggle').attributes('aria-disabled') === 'true' ? 'off' : 'on') + '|' + (w.find('#queue-toggle').attributes('data-tip') || '');

  it('队列开关 健康检查未响应', () => expect(toggle(hero(be({ state: 'bad', pid: 15, reason_code: 'health_failed' })).w)).toBe('off|后端健康检查未响应，现在改不了'));
  it('队列开关 进程不在才写没在跑', () => expect(toggle(hero(be({ state: 'stopped', pid: 0 })).w)).toBe('off|后端没在跑，现在改不了'));
  it('队列开关 连不上数据库优先', () => expect(toggle(hero(be({ state: 'bad', pid: 15, reason_code: 'db_disconnected' })).w)).toBe('off|后端连不上数据库，现在改不了'));
  it('队列开关：后端在跑时能点，写开着还是已暂停；点一下发暂停或恢复', async () => {
    const on = hero({ services: [{ name: 'backend', state: 'ok', pid: 1 }], backend: { queue_paused: false } }).w;
    const paused = hero({ services: [{ name: 'backend', state: 'ok', pid: 1 }], backend: { queue_paused: true } }).w;
    await on.find('#queue-toggle').trigger('click');
    await paused.find('#queue-toggle').trigger('click');
    expect([toggle(on), on.find('#queue-toggle').attributes('aria-checked'), on.find('#queue-switch').classes().join(' '), on.find('#queue-desc').text(), toggle(paused), paused.find('#queue-toggle').attributes('aria-checked'), paused.find('#queue-desc').text(), sent.filter((x) => x.includes('/v1/queue/')).join()].join(' | '))
      .toBe('on|开着：队列正常出队。点一下暂停。 | true | switch on | 开 | on|已暂停：排队的任务先不跑。点一下恢复。 | false | 已暂停 | POST /v1/queue/pause {},POST /v1/queue/resume {}');
  });

  const four = (states: string[]) => ['database', 'backend', 'rs_server', 'frontend'].map((name, i) => ({ name, title: name, enabled: true, state: states[i], pid: states[i] === 'ok' ? i + 1 : 0, reason_code: states[i] === 'bad' ? 'not_running' : undefined }));
  const off = (w: VueWrapper, id: string) => (w.find('#' + id).attributes('aria-disabled') === 'true' ? '关' : '开') + '：' + (w.find('#' + id).attributes('data-tip') || '');

  it('还没拿到过状态：写「正在读取状态」，启停和自检都灰着、不带原因；拿不到时写「拿不到状态」，灰着的按钮说现在拿不到状态', () => {
    const loading = hero(null).w;
    const failed = hero(null, (s) => { s.status.conn = { since: Date.now(), lastOkAt: 0, fails: 2, lastErr: '连不上' }; }).w;
    const acts = (w: VueWrapper) => ['btn-open-web', 'btn-up', 'btn-down', 'btn-doctor'].map((id) => off(w, id)).join();
    expect([loading.find('#hero-title').text(), loading.find('#hero-icon use').attributes('href'), acts(loading), toggle(loading), loading.find('#link-web').classes().join(' '), loading.find('#link-web').attributes('tabindex'), hidden(loading, '#link-be'),
      failed.find('#hero-title').text(), failed.find('#hero-icon').classes().join(' '), acts(failed)].join(' | '))
      .toBe('正在读取状态 | #i-dashed | 关：,关：,关：,关： | off| | ext-link off | -1 | true | 拿不到状态 | hero-icon bad | 关：现在拿不到状态,关：现在拿不到状态,关：现在拿不到状态,关：现在拿不到状态');
  });
  it('全部正常：绿色对勾、几分之几；一键启动灰着说「都在运行」，全部停止和自检能点；打开网页的提示是前端地址', () => {
    const { w } = hero({ services: four(['ok', 'ok', 'ok', 'ok']), urls: { frontend: 'http://10.0.0.5:3101/', ...urls } });
    expect([w.find('#hero-title').text(), w.find('#hero-count').text(), w.find('#hero-icon').classes().join(' '), w.find('#hero-icon use').attributes('href'), hidden(w, '#hero-problem'), hidden(w, '#hero-fix-btn'), hidden(w, '#hero-more'),
      off(w, 'btn-up'), off(w, 'btn-down'), off(w, 'btn-doctor'), off(w, 'btn-open-web'), w.find('#btn-up').classes().includes('primary')].join(' | '))
      .toBe('全部正常 | 4/4 | hero-icon ok | #i-check | true | true | true | 关：都在运行 | 开： | 开：检查配置和运行环境，看现在能不能启动 | 开：http://10.0.0.5:3101/ | false');
  });
  it('部分异常：写最要紧的那个问题，给它的修复按钮，其余的收在「另 N 项」里；点修复按钮直接动手', async () => {
    const { w } = hero({ services: four(['ok', 'ok', 'bad', 'ok']), drift: [{ key: 'a.b', want: 1, have: 2 }] });
    const shown = [w.find('#hero-title').text(), w.find('#hero-count').text(), cls(w, '#hero-problem'), w.find('#hero-problem').text(), w.find('#hero-fix-btn').text(), cls(w, '#hero-fix-btn'), w.find('#hero-more').text(), w.find('#hero-more').attributes('aria-haspopup')].join(' | ');
    await w.find('#hero-fix-btn').trigger('click');
    expect(shown + ' # ' + sent.filter((x) => x.startsWith('POST /v1/jobs')).join())
      .toBe('部分异常 | 3/4 | hero-problem bad | rs_server 异常 · 进程不在 | 重启 rs_server | primary | 另 1 项 | true # POST /v1/jobs {"kind":"restart","args":{"service":"rs_server"},"confirm":false,"note":"web-dashboard"}');
  });
  it('都停着：一键启动是主按钮、能点，全部停止灰着说「已经都停了」；点一键启动、自检各下一个任务', async () => {
    const { w } = hero({ services: four(['stopped', 'stopped', 'stopped', 'stopped']) });
    const shown = [w.find('#hero-title').text(), w.find('#hero-count').text(), w.find('#btn-up').classes().includes('primary'), off(w, 'btn-up'), off(w, 'btn-down'), off(w, 'btn-open-web')].join(' | ');
    await w.find('#btn-up').trigger('click');
    await w.find('#btn-doctor').trigger('click');
    expect(shown + ' # ' + sent.filter((x) => x.startsWith('POST /v1/jobs')).map((x) => JSON.parse(x.slice('POST /v1/jobs '.length)).kind).join())
      .toBe('已停止 | 0/4 | true | 开： | 关：已经都停了 | 关：前端没在跑 # up,doctor');
  });
  it('有任务在跑：结论转圈，启停和自检灰着并说正在跑什么；启动任务不能中途取消', () => {
    const { w } = hero({ services: four(['ok', 'stopped', 'stopped', 'stopped']), job: { id: 3, kind: 'up', state: 'running' } });
    expect([w.find('#hero-title').text(), w.find('#hero-icon .spin').exists(), cls(w, '#hero-icon'), off(w, 'btn-up'), off(w, 'btn-down'), off(w, 'btn-doctor')].join(' | '))
      .toBe('启动中 | true | hero-icon busy | 关：正在跑：一键启动 | 关：启动任务不能中途取消 | 关：正在跑：一键启动');
  });
  it('还没配置：给「开始配置…」，点了打开创建站点向导，启停灰着说先完成配置；配置不合法：给「改配置…」，点了去设置页', async () => {
    const fresh = hero({ services: [], stack: { first_run: true } });
    await fresh.w.find('#hero-fix-btn').trigger('click');
    const bad = hero({ services: four(['stopped', 'stopped', 'stopped', 'stopped']), stack: { config_valid: false } });
    await bad.w.find('#hero-fix-btn').trigger('click');
    expect([fresh.w.find('#hero-title').text(), fresh.w.find('#hero-fix-btn').text(), off(fresh.w, 'btn-up'), fresh.ui.isModalOpen('site-modal'), bad.w.find('#hero-title').text(), bad.w.find('#hero-fix-btn').text(), off(bad.w, 'btn-up'), bad.ui.curView].join(' | '))
      .toBe('未配置 | 开始配置… | 关：先完成配置 | true | 配置不合法 | 改配置… | 关：配置不合法，先改配置 | config');
  });
  it('几枚标签：配置不一致、自检没过、通知、别处占着启停的锁；点「自检 N 项」去看那次自检的结果', async () => {
    const { w, ui, jobs } = hero({ services: four(['ok', 'ok', 'ok', 'ok']), drift: [{ key: 'a.b', want: 1, have: 2 }, { key: 'c', want: 1, have: 2 }], lock: { held: true, command: 'stack up', pid: 4242 } }, (s) => {
      s.jobs.doctorFinding = { jobId: 12, n: 3 };
      s.status.recentNotices = [{ n: 1, kind: 'warning', title: 'x' }];
    });
    const chips = w.findAll('#hero-chips > *').map((c) => [c.element.tagName, c.classes().join(' '), c.attributes('data-chip') || '', c.text()].join(':')).join(' ');
    const tip = w.find('#hero-chips span.chip').attributes('data-tip')!.replace(/\n/g, '↵');
    await w.find('[data-chip=doctor]').trigger('click');
    expect([chips, tip, w.find('[data-chip=doctor]').attributes('data-job'), ui.curView, jobs.selectedJobId].join(' | '))
      .toBe('BUTTON:chip warn:drift:配置不一致 2 BUTTON:chip warn:doctor:自检 3 项 BUTTON:chip:notices:通知 1 SPAN:chip::另一个 stack up 在跑 | 另一个 stack up 在跑（进程号 4242）↵等它结束后才能启停。 | 12 | jobs | 12');
  });
  it('外链：启用了 rs-server 就指它，后端另列「后端界面」；rs-server 没起好时 plant-ui 置灰但能停上去看原因', () => {
    const rs = (state: string) => ({ name: 'rs_server', title: 'rs-server', state, enabled: true, pid: state === 'ok' ? 5 : 0 });
    const up = hero({ services: [rs('ok')], urls: { frontend: 'http://10.0.0.5:3101/', ...urls } }).w;
    const down = hero({ services: [rs('stopped')], urls }).w;
    const a = (w: VueWrapper, id: string) => { const e = w.find('#' + id); return [e.attributes('href'), e.classes().join(' '), e.attributes('aria-disabled') || '', e.attributes('tabindex') || '', e.attributes('target'), e.attributes('rel')].join(','); };
    expect([a(up, 'link-web'), a(up, 'link-api'), a(up, 'link-be'), a(down, 'link-api'), /起好后才能打开 plant-ui 网页版/.test(down.find('#link-api').attributes('data-tip') || ''), a(down, 'link-web')].join(' | '))
      .toBe('http://10.0.0.5:3101/,ext-link,,,_blank,noopener | http://10.0.0.5:9098/,ext-link,,,_blank,noopener | http://10.0.0.5:8022/,ext-link,,,_blank,noopener | #,ext-link off why,true,,_blank,noopener | true | #,ext-link off,true,-1,_blank,noopener');
  });
  it('任务横幅：没有任务时藏着；有任务时写任务名、做到第几步（带进度条）、用时、谁发起的；排着队的写「排队中」', () => {
    const none = show(JobBanner, (s) => seed(s.status, { services: [] })).w;
    const run = show(JobBanner, (s) => seed(s.status, { services: [], job: { id: 3, kind: 'up', state: 'running', by: 'web-dashboard', started_at: new Date(Date.now() - 65000).toISOString(), message: '起数据库', progress: { done: 1, total: 4, step: '后端' } } })).w;
    const queued = show(JobBanner, (s) => seed(s.status, { services: [], job: { id: 4, kind: 'restart', label: '重启rs-server', state: 'queued', by: '（自动）' } })).w;
    expect([hidden(none, '#job-banner'), hidden(run, '#job-banner'), run.find('#job-title').text(), run.find('#job-detail').text(), hidden(run, '#job-bar'), (run.find('#job-bar-fill').element as HTMLElement).style.width, run.find('#job-elapsed').text(), run.find('#job-banner').attributes('data-tip'),
      queued.find('#job-title').text(), queued.find('#job-detail').text(), hidden(queued, '#job-bar'), queued.find('#job-elapsed').text(), queued.find('#job-banner').attributes('data-tip')].join(' | '))
      .toBe('true | false | 一键启动 | 1/4 · 后端 | false | 25% | 用时 1 分 5 秒 | 发起：web-dashboard | 重启 rs-server | 排队中 | true |  | ');
  });

  it('必备数据（ADR-110）：服务表后端行在已入库、入库中、没入库、缺省时的显示与悬停提示，以及问题条跳转「项目管理」', async () => {
    const svcs = () => four(['ok', 'ok', 'ok', 'ok']);
    const stateOf = (bh: Data) => {
      const w = show(ServicesCard, (s) => seed(s.status, { services: svcs(), backend: bh })).w;
      const cell = w.find('tr[data-svc="backend"] td.col-state .st');
      return {
        html: cell.html(),
        text: cell.text(),
        tip: cell.attributes('data-tip') || '',
        dbText: w.find('tr[data-svc="database"] td.col-state .st').text()
      };
    };

    const ready = stateOf({ status: 'ok', essential_verdict: 'ready', essential_counts: { total: 17, reached: 17 } });
    expect([ready.html.includes('dot ok'), ready.text, ready.dbText].join(' | ')).toBe('true | 正常必备数据已入库（17 个库） | 正常');

    const loading = stateOf({ status: 'ok', essential_verdict: 'loading', essential_counts: { total: 17, reached: 3 } });
    expect([loading.html.includes('class="spin"'), loading.text, loading.text.includes('正常')].join(' | ')).toBe('true | 必备数据入库中 3/17 | false');

    const longWhy = 'DICT 5100：连着 3 次读不出：文件头读不出（文件被占用、截断或损坏）；另有 16 个库排着入不了库';
    const wFailed = show(ServicesCard, (s) => seed(s.status, { services: svcs(), backend: { status: 'degraded', essential_verdict: 'failed', essential_reason: longWhy, essential_counts: { total: 17, reached: 0, failed: 1, behind: 0 } } })).w;
    const failedCell = wFailed.find('tr[data-svc="backend"] td.col-state .st');
    const failed = {
      html: failedCell.html(),
      text: failedCell.text(),
      tip: failedCell.attributes('data-tip') || '',
      dbText: wFailed.find('tr[data-svc="database"] td.col-state .st').text()
    };
    expect([
      failed.html.includes('st-pill warn'),
      failed.text.includes('必备数据部分跳过'),
      failed.text.includes(longWhy.slice(0, 36) + '…'),
      failed.tip.includes(longWhy) && failed.tip.includes('重新初始化'),
      failed.text.includes('正常'),
      failed.dbText
    ].join(' | ')).toBe('true | true | true | true | false | 正常');

    // 点击「查看详情」打开 EssentialDetailPop，展示未被截断的完整错误信息与日志路径
    await wFailed.find('tr[data-svc="backend"] button[data-act="essential-detail"]').trigger('click');
    const detailPop = show(EssentialDetailPop, (s) => seed(s.status, {
      services: svcs(),
      backend: { status: 'ok', essential_verdict: 'failed', essential_reason: longWhy, essential_counts: { total: 17, reached: 16, failed: 1, behind: 0 } },
      jobs_summary: { failures_24h: [{ at: '2026-12-03T11:25:57+08:00', dbnum: 6891, message: '详细解析报错：file truncated at byte 1024' }] }
    })).w;
    expect(detailPop.find('.ess-detail-msg').text()).toBe(longWhy);
    expect(detailPop.text()).toContain('logs/batch-failures-*.jsonl');
    expect(detailPop.text()).toContain('详细解析报错：file truncated at byte 1024');

    const legacy = stateOf({ status: 'ok' });
    const offMode = stateOf({ status: 'ok', essential_verdict: 'off' });
    expect([legacy.text, offMode.text].join(' | ')).toBe('正常 | 正常');

    const { w, ui } = hero({
      services: svcs(),
      backend: {
        status: 'degraded',
        degraded_sections: [],
        mdb_closure_status: 'ok',
        essential_verdict: 'failed',
        essential_reason: 'DICT 5100：文件被占用',
        essential_counts: { total: 17, reached: 16, failed: 1, behind: 0 }
      }
    });
    const banner = [w.find('#hero-title').text(), cls(w, '#hero-problem'), w.find('#hero-problem').text(), w.find('#hero-fix-btn').text(), hidden(w, '#hero-more')].join(' | ');
    await w.find('#hero-fix-btn').trigger('click');
    expect(banner + ' # ' + ui.curView).toBe('部分异常 | hero-problem warn | 必备数据部分入库失败（已跳过） · DICT 5100：文件被占用 | 去项目管理 | true # project');
  });

  it('binary hex modal: open from EssentialDetailPop, jump header, photo mode, copy report, and 401 prompt', async () => {
    const flush = async () => {
      for (let i = 0; i < 6; i++) await Promise.resolve();
      await nextTick();
    };
    const requests: string[] = [];
    const mockDump = (page: number) => ({
      schema: 1,
      agent_version: '0.5.1',
      state: 'ok',
      reason: '',
      dbnum: 5100,
      file_name: 'ams5100_0001',
      file_path: 'd:/e3d/ams5100_0001',
      file_size: 172032,
      extent: 1,
      page,
      page_count: 84,
      page_size_words: 512,
      page_size_bytes: 2048,
      page_size_assumed: false,
      offset: page * 2048,
      offset_hex: '0x' + (page * 2048).toString(16).padStart(8, '0'),
      requested_length: 512,
      actual_length: 512,
      truncated: true,
      page_type_be: page === 47 ? 0xffffffff : 1,
      page_type_hex: page === 47 ? '0xffffffff' : '0x00000001',
      first_words_be: ['0xffffffff', '0xffffffff', '0xffffffff', '0xffffffff'],
      slice_sha256: 'abc123',
      auto_located_from: 'extent 1 page 47',
      error_reason: 'extent 1 page 47 is page type 4294967295',
      lines: [
        {
          offset: page * 2048,
          offset_hex: (page * 2048).toString(16).padStart(8, '0'),
          hex: page === 47 ? 'ff ff ff ff  ff ff ff ff  ff ff ff ff  ff ff ff ff' : '00 00 00 01  00 00 00 02  00 00 00 03  00 00 00 04',
          ascii: '................',
        },
      ],
      text: `=== E3D Binary Hex Diagnostic ===\npage=${page}`,
    });
    let nextStatus = 200;
    vi.stubGlobal('fetch', async (url: string) => {
      requests.push(url);
      if (nextStatus === 401) {
        return new Response(JSON.stringify({ error: 'unauthorized', message: '需要登录' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      const pMatch = /[?&]page=(\d+)/.exec(url);
      const page = pMatch ? Number(pMatch[1]) : 47;
      return new Response(JSON.stringify(mockDump(page)), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });

    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });

    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const status = useStatusStore();
    seed(status, {
      services: [{ name: 'backend', title: '后端', enabled: true, state: 'ok', port: 3002, pid: 1 }],
      backend: { status: 'ok', essential_verdict: 'failed', essential_reason: 'DICT 5100：入库失败 3 次' },
      jobs_summary: { failures_24h: [{ at: '2026-12-03T13:09:14+08:00', dbnum: 5100, message: 'extent 1 page 47 is page type 4294967295' }] }
    });

    const popW = mount(EssentialDetailPop, { global: { plugins: [pinia] } });
    const modalW = mount(BinaryHexModal, { global: { plugins: [pinia] } });
    mounted.push(popW, modalW);

    await popW.find('button[data-act="open-essential-hex"]').trigger('click');
    await flush();

    expect(ui.isModalOpen('binary-hex-modal')).toBe(true);
    expect(requests.some((u) => u.includes('/v1/db-hex?dbnum=5100'))).toBe(true);
    expect(modalW.find('.hex-pre').text()).toContain('00017800  ff ff ff ff');

    // Toggle photo mode
    await modalW.find('button[data-act="hex-photo-mode"]').trigger('click');
    expect(modalW.find('#hex-capture-card').classes()).toContain('is-photo');

    // Jump to Page 0 header
    await modalW.find('button[data-act="hex-jump-header"]').trigger('click');
    await flush();
    expect(requests.some((u) => u.includes('page=0'))).toBe(true);
    expect(modalW.find('.hex-pre').text()).toContain('00000000  00 00 00 01');

    // Copy full report
    await modalW.find('button[data-act="hex-copy-report"]').trigger('click');
    await flush();
    expect(writeText).toHaveBeenCalledWith('=== E3D Binary Hex Diagnostic ===\npage=0');

    // 401 shows inline login prompt
    nextStatus = 401;
    await modalW.find('button[data-act="hex-jump-auto"]').trigger('click');
    await flush();
    expect(modalW.find('button[data-act="hex-login"]').exists()).toBe(true);
  });

  it('binary hex modal: a failure id opens the saved bytes, moving away reads the current file, and an old backend is labelled as the current file', async () => {
    const flush = async () => {
      for (let i = 0; i < 6; i++) await Promise.resolve();
      await nextTick();
    };
    const ID = 'bf-20261203T130914.123-5100-1';
    const NOT_SAVED = '当前文件（现在磁盘上的内容，不是失败时保存的字节）';
    const requests: string[] = [];
    let oldBackend = false;
    vi.stubGlobal('fetch', async (url: string) => {
      requests.push(url);
      const q = new URL(url, 'http://agent.test').searchParams;
      const page = Number(q.get('page') ?? 47);
      const fid = q.get('failure_id');
      const captured = !oldBackend && !!fid && q.get('view') !== 'current';
      const off = page * 2048;
      const dump: Data = {
        schema: 1, agent_version: '0.5.1', state: 'ok', reason: '', dbnum: Number(q.get('dbnum')),
        file_name: 'ams5100_0001', file_path: 'd:/e3d/ams5100_0001', file_size: 172032,
        extent: 1, page, page_count: 84, page_size_words: 512, page_size_bytes: 2048, page_size_assumed: false,
        offset: off, offset_hex: '0x' + off.toString(16).padStart(8, '0'),
        requested_length: 512, actual_length: 16, truncated: !captured,
        page_type_be: 1, page_type_hex: '0x00000001', first_words_be: ['0x00000001'], slice_sha256: 'abc123',
        auto_located_from: 'extent 1 page 47', error_reason: 'extent 1 page 47 is page type 4294967295',
        lines: [{ offset: off, offset_hex: off.toString(16).padStart(8, '0'), hex: captured ? 'ff ff ff ff  ff ff ff ff  ff ff ff ff  ff ff ff ff' : '00 00 00 01  00 00 00 02  00 00 00 03  00 00 00 04', ascii: '................' }],
        text: '=== E3D Binary Hex Diagnostic ===\npage=' + page
      };
      if (!oldBackend) {
        dump.source = captured ? 'captured' : 'current';
        if (fid) dump.failure_id = fid;
        if (captured) dump.captured_at = '2026-12-03T13:09:14.123+08:00';
      }
      return new Response(JSON.stringify(dump), { status: 200, headers: { 'Content-Type': 'application/json' } });
    });
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });

    const pinia = createPinia();
    setActivePinia(pinia);
    seed(useStatusStore(), {
      services: [{ name: 'backend', title: '后端', enabled: true, state: 'ok', port: 3002, pid: 1 }],
      backend: { status: 'ok', essential_verdict: 'failed', essential_reason: 'DICT 5100：入库失败 3 次' },
      jobs_summary: { failures_24h: [
        { at: '2026-12-03T12:00:00+08:00', dbnum: 7, message: '写库失败' },
        { at: '2026-12-03T13:09:14+08:00', dbnum: 5100, message: 'extent 1 page 47 is page type 4294967295', id: ID }
      ] }
    });
    const failW = mount(FailListPop, { global: { plugins: [pinia] } });
    const essW = mount(EssentialDetailPop, { global: { plugins: [pinia] } });
    const modalW = mount(BinaryHexModal, { global: { plugins: [pinia] } });
    mounted.push(failW, essW, modalW);
    const last = () => new URL(requests[requests.length - 1], 'http://agent.test').searchParams;
    const asked = () => [last().get('dbnum'), last().get('failure_id'), last().get('view'), last().get('page')];
    const src = () => modalW.find('[data-hex-source]');
    const pressed = (act: string) => modalW.find('button[data-act="' + act + '"]').attributes('aria-pressed');
    const copied = () => writeText.mock.calls[writeText.mock.calls.length - 1][0];

    // 带 id 的那一行（时刻新，排在前面）：先看失败时保存的字节
    await failW.findAll('[data-act="open-fail-hex"]')[0].trigger('click');
    await flush();
    expect(asked()).toEqual(['5100', ID, null, null]);
    expect(src().text()).toMatch(/^失败时保存的字节，保存于 \d{4}-\d\d-\d\d \d\d:\d\d:\d\d，失败记录 bf-20261203T130914\.123-5100-1$/);
    expect([src().classes().includes('hex-src-fallback'), pressed('hex-view-captured'), pressed('hex-view-current')]).toEqual([false, 'true', 'false']);
    expect(modalW.find('.hex-pre').text()).toContain('ff ff ff ff');
    await modalW.find('button[data-act="hex-copy-report"]').trigger('click');
    await flush();
    expect(copied()).toBe('数据来源：' + src().text() + '\n=== E3D Binary Hex Diagnostic ===\npage=47');

    // 翻到文件头：读当前文件，仍带着那条记录
    await modalW.find('button[data-act="hex-jump-header"]').trigger('click');
    await flush();
    expect(asked()).toEqual(['5100', ID, 'current', '0']);
    expect([src().text(), src().classes().includes('hex-src-fallback'), pressed('hex-view-current')]).toEqual([NOT_SAVED + '，失败记录 ' + ID, false, 'true']);

    // 切回保存的字节：不带位置，后端按那条记录给
    await modalW.find('button[data-act="hex-view-captured"]').trigger('click');
    await flush();
    expect(asked()).toEqual(['5100', ID, null, null]);
    expect(src().text().startsWith('失败时保存的字节')).toBe(true);

    // 老后端不认 failure_id、不回 source：写明是当前文件，并标出不是要的那份
    oldBackend = true;
    await modalW.find('button[data-act="hex-view-captured"]').trigger('click');
    await flush();
    expect([src().text(), src().classes().includes('hex-src-fallback')]).toEqual([NOT_SAVED, true]);
    await modalW.find('button[data-act="hex-copy-report"]').trigger('click');
    await flush();
    expect(copied()).toBe('数据来源：' + NOT_SAVED + '\n=== E3D Binary Hex Diagnostic ===\npage=47');

    // 没有 id 的行（老代理、老后端的记录）：不带 failure_id，也没有切换按钮
    oldBackend = false;
    await failW.findAll('[data-act="open-fail-hex"]')[1].trigger('click');
    await flush();
    expect([...asked(), modalW.find('button[data-act="hex-view-captured"]').exists()]).toEqual(['7', null, null, null, false]);

    // 必备数据详情的主按钮：库号、原话和失败记录按 essential_reason 里的库号挑匹配的失败行，不被更新的其他库失败带偏
    await essW.find('button[data-act="open-essential-hex"]').trigger('click');
    await flush();
    expect([...asked(), last().get('reason')]).toEqual(['5100', ID, null, null, 'extent 1 page 47 is page type 4294967295']);
  });

  it('binary hex modal: renders diag_code, crc8, header fields, highlights, keeps view on failed switch, and resets on target change', async () => {
    const flush = async () => {
      for (let i = 0; i < 6; i++) await Promise.resolve();
      await nextTick();
    };
    const ID = 'bf-20261203T130914.123-5100-1';
    let failNext = false;
    vi.stubGlobal('fetch', async (url: string) => {
      if (failNext) {
        return new Response(JSON.stringify({ state: 'error', reason: 'mock failure' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      const q = new URL(url, 'http://agent.test').searchParams;
      const view = q.get('view') || 'captured';
      return new Response(JSON.stringify({
        schema: 1,
        agent_version: '0.5.1',
        state: 'ok',
        reason: '',
        dbnum: 5100,
        file_name: 'ams5100_0001',
        file_path: 'd:/e3d/ams5100_0001',
        file_size: 172032,
        extent: 1,
        page: view === 'current' ? 0 : 47,
        page_count: 84,
        page_size_words: 512,
        page_size_bytes: 2048,
        page_size_assumed: false,
        offset: view === 'current' ? 0 : 96256,
        offset_hex: view === 'current' ? '0x00000000' : '0x00017800',
        requested_length: 256,
        actual_length: 16,
        truncated: false,
        page_type_be: 0xffffffff,
        page_type_hex: '0xffffffff',
        page_kind: '全 FF（未写入或被覆盖）',
        first_words_be: ['0xffffffff'],
        slice_sha256: 'abc123',
        diag_code: 'HX1 db5100 e1 p47 @00017800+0010 t=ffffffff s=abc12345 k=1a',
        highlights: [{ offset: 96256, len: 16, why: '页首起连续 16 字节 0xFF' }],
        header_fields: [{ offset: 96256, rel: '+0x00', name: 'page_type', value: 0xffffffff, value_hex: '0xffffffff', note: '全 FF', source: 'e3d-io' }],
        auto_located_from: 'extent 1 page 47',
        error_reason: 'extent 1 page 47 is page type 4294967295',
        lines: [{
          offset: 96256,
          offset_hex: '00017800',
          hex: 'ff ff ff ff  ff ff ff ff  ff ff ff ff  ff ff ff ff',
          ascii: '................',
          crc8: 'b2',
        }],
        text: 'HX1 db5100',
        source: view === 'current' ? 'current' : 'captured',
        failure_id: ID,
        captured_at: '2026-12-03T13:09:14.123+08:00',
      }), { status: 200, headers: { 'Content-Type': 'application/json' } });
    });

    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const hex = useHexStore();
    seed(useStatusStore(), {
      services: [{ name: 'backend', title: '后端', enabled: true, state: 'ok', port: 3002, pid: 1 }],
      backend: { status: 'ok', essential_verdict: 'failed', essential_reason: 'DICT 5100：入库失败 3 次' },
      jobs_summary: {
        failures_24h: [
          { at: '2026-12-03T13:15:00+08:00', dbnum: 7997, message: '更新的设计库报错', id: 'bf-other-7997-2' },
          { at: '2026-12-03T13:09:14+08:00', dbnum: 5100, message: 'extent 1 page 47 is page type 4294967295', id: ID },
        ],
      },
    });
    const essW = mount(EssentialDetailPop, { global: { plugins: [pinia] } });
    const modalW = mount(BinaryHexModal, { global: { plugins: [pinia] } });
    mounted.push(essW, modalW);

    await essW.find('button[data-act="open-essential-hex"]').trigger('click');
    await flush();

    // EssentialDetailPop matched dbnum=5100 instead of newer 7997
    expect(hex.dbnum).toBe(5100);
    expect(hex.failureId).toBe(ID);
    expect(modalW.find('[data-hex-diag]').text()).toContain('HX1 db5100 e1 p47');
    expect(modalW.find('[data-hex-fields]').text()).toContain('page_type');
    expect(modalW.find('[data-hex-marks]').text()).toContain('0x00017800+16');
    expect(modalW.find('.hex-pre').text()).toContain('|  b2 !');

    // Failed jumpHeader does NOT flip view to 'current'
    failNext = true;
    await modalW.find('button[data-act="hex-jump-header"]').trigger('click');
    await flush();
    expect(hex.view).toBe('captured');
    expect(modalW.find('[data-hex-source]').classes().includes('hex-src-fallback')).toBe(false);

    // resetForTarget clears state and closes modal
    hex.resetForTarget();
    await nextTick();
    expect([ui.isModalOpen('binary-hex-modal'), hex.dbnum, hex.dump, hex.failureId]).toEqual([false, 0, null, '']);

    // TokenLoginModal must appear after BinaryHexModal in App.vue so login stacks on top
    const appSrc = fs.readFileSync(path.resolve(__dirname, '../../src/App.vue'), 'utf8');
    expect(appSrc.indexOf('<TokenLoginModal />')).toBeGreaterThan(appSrc.indexOf('<BinaryHexModal />'));
  });
});
