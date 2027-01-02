// 设置页画出来的样子（规范 048 M3）。用例名和旧单测 tests/web-unit.js 一样的是移植过来的：
//   分段 8：分组和设置项都在、服务菜单「设置…」跳到对应的组（滚、高亮、聚焦、导航跟着亮）、分组按钮条吸顶和偏移、滚动时亮哪组、
//           房间页和设置页都有两个预设按钮；
//   分段 18：工程名称的说明和只读样式、工程名锁。
// 旧用例查的是页面文件里的字和假的页面元素；这里挂上真的 ConfigView，量不到的尺寸（元素的位置、顶栏的高度）由用例给。
// 读存和对照别的站点那些在 stores/configStore.test.ts。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, watch } from 'vue';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { SVC_ORDER } from '../../src/domain/status.js';
import { CFG_GROUPS, useConfigStore } from '../../src/stores/configStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore } from '../../src/stores/roomsStore';
import { useUiStore } from '../../src/stores/uiStore';
import ConfigView from '../../src/views/config/ConfigView.vue';
import RoomsView from '../../src/views/rooms/RoomsView.vue';

const css = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'styles', 'base.css'), 'utf8');
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let answer: (url: string) => unknown = () => json({});

function show() {
  localStorage.clear();
  history.replaceState(null, '', '/');
  vi.stubGlobal('fetch', async (url: string) => answer(url));
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const cfg = useConfigStore();
  ui.onGotoConfigGroup(cfg.gotoConfigGroup);
  const w: VueWrapper = mount(ConfigView, { global: { plugins: [pinia] }, attachTo: document.body });
  return { w, ui, cfg, pinia };
}
const el = (w: VueWrapper, sel: string) => w.find(sel).element as HTMLElement;

// =====================================================================================================================
// 分组和设置项
// =====================================================================================================================
describe('设置页的分组和设置项', () => {
  let w: VueWrapper;
  beforeAll(() => { w = show().w; });
  afterAll(() => { w.unmount(); vi.unstubAllGlobals(); });

  it('CFG_GROUPS 定义存在', () => {
    expect(CFG_GROUPS.join()).toBe('general,database,backend,rs_server,frontend');
  });
  for (const name of SVC_ORDER as string[]) {
    it(`设置页有 ${name} 的分组`, () => {
      expect(CFG_GROUPS.includes(name) && w.find(`#cfg-grp-${name}`).exists()).toBe(true);
    });
  }
  for (const g of CFG_GROUPS) {
    it(`分组导航能跳到 ${g}`, () => {
      expect(w.find(`[data-cfg-goto="${g}"]`).exists() && w.find(`#cfg-grp-${g}`).exists()).toBe(true);
    });
  }
  it('rs-server 设置显示布置平台地址、材料库字段和密码提示', () => {
    expect(w.get('label[for="cfg-rs-plat-url"]').text()).toBe('布置平台地址');
    expect(w.get('label[for="cfg-rs-puhua-user"]').text()).toBe('布置平台材料库用户名');
    expect(w.get('#cfg-rs-puhua-pass').attributes('placeholder')).toBe('输入布置平台材料库密码');
  });
  // 原有的设置项一个不少，只是挪进了分组；新增的 rs-server 布置平台与 MySQL 项也在组里
  for (const id of [
    'cfg-e3d-root', 'cfg-name', 'cfg-dir', 'cfg-code', 'cfg-version', 'cfg-mdb',
    'cfg-db-host', 'cfg-port-db', 'cfg-db-user', 'cfg-db-pass', 'cfg-port-be',
    'cfg-port-rs', 'cfg-rs-plat-url', 'cfg-rs-plat-ukey', 'cfg-rs-puhua-ip', 'cfg-rs-puhua-port', 'cfg-rs-puhua-user', 'cfg-rs-puhua-pass',
    'cfg-rs-mysql-ip', 'cfg-rs-mysql-port', 'cfg-rs-mysql-user', 'cfg-rs-mysql-pass',
    'cfg-port-fe', 'cfg-loopback', 'cfg-guard-box', 'cfg-drift-box'
  ]) {
    it(`设置项 ${id} 只出现一次`, () => {
      expect(document.querySelectorAll('#' + id).length).toBe(1);
    });
  }
  it('分组按钮包在按钮条里', () => {
    const bar = el(w, '#cfg-nav-bar');
    const nav = bar.firstElementChild as HTMLElement;
    expect([bar.className, nav.tagName, nav.id, nav.className].join('|')).toBe('cfg-nav-bar|NAV|cfg-nav|pill-group cfg-nav');
  });
  it('按钮条吸顶、带底色、让开 --cfg-top', () => {
    expect(/\.cfg-nav-bar\{[^}]*position:sticky;[^}]*top:var\(--cfg-top,0px\)[^}]*background:var\(--page\)/.test(css)).toBe(true);
  });
  it('跳转落点让开 --cfg-top 和按钮条', () => {
    expect(/\.cfg-group\{[^}]*scroll-margin-top:calc\(var\(--cfg-top,0px\) \+ var\(--cfg-bar,\d+px\) \+ \d+px\)/.test(css)).toBe(true);
  });
  it('设置页底下垫了空白（宽屏、窄屏各一条）', () => {
    expect((css.match(/#view-config\{margin-bottom:max\(0px,calc\(100vh - \d+px\)\)\}/g) || []).length).toBe(2);
  });
  it('设置页 工程名称的说明紧跟在输入框后面，没有字的时候不占位置', () => {
    const next = el(w, '#cfg-name').nextElementSibling as HTMLElement;
    expect([next.id === 'cfg-name-msg' && next.className === 'field-msg' && next.textContent === '', css.includes('.field-msg:empty{display:none}')].join()).toBe('true,true');
  });
  it('设置页 只读的工程名称有自己的样子', () => {
    expect(css.includes('#cfg-name[readonly]{')).toBe(true);
  });
});

// =====================================================================================================================
// 服务菜单「设置…」：切到设置页、滚到对应组、高亮、聚焦、导航跟着亮
// =====================================================================================================================
describe('跳到设置页的某一组', () => {
  let ctx: ReturnType<typeof show>;
  const scrolled = new Map<string, ScrollIntoViewOptions | boolean | undefined>();
  const focused = new Map<string, FocusOptions | undefined>();
  const views: string[] = [];
  beforeAll(() => {
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => { fn(0); return 0; });
    vi.spyOn(HTMLElement.prototype, 'scrollIntoView').mockImplementation(function (this: HTMLElement, o?: ScrollIntoViewOptions | boolean) { scrolled.set(this.id, o); });
    vi.spyOn(HTMLElement.prototype, 'focus').mockImplementation(function (this: HTMLElement, o?: FocusOptions) { focused.set(this.id, o); });
    ctx = show();
    ctx.ui.curView = 'overview';
    // 切页只记「切到了哪一页」：看着的页换一次记一笔
    watch(() => ctx.ui.curView, (v) => { views.push(v); }, { flush: 'sync' });
    ctx.ui.openServiceConfig('rs_server');
  });
  afterAll(() => { ctx.w.unmount(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });
  const activeNav = () => ctx.w.findAll('#cfg-nav .pill-btn.active').map((b) => b.attributes('data-cfg-goto')).join(',');

  it('openServiceConfig 切到设置页', () => {
    expect(views.join(',')).toBe('config');
  });
  it('openServiceConfig 滚到 rs-server 分组', () => {
    const o = scrolled.get('cfg-grp-rs_server') as ScrollIntoViewOptions | undefined;
    expect(!!(o && o.block === 'start')).toBe(true);
  });
  it('openServiceConfig 高亮 rs-server 分组', async () => {
    await nextTick();
    expect(ctx.w.find('#cfg-grp-rs_server').classes().includes('flash')).toBe(true);
  });
  it('openServiceConfig 聚焦组里第一个输入框且不再滚动', () => {
    const o = focused.get('cfg-port-rs');
    expect(!!(o && o.preventScroll)).toBe(true);
  });
  it('openServiceConfig 导航亮在 rs-server', async () => {
    await nextTick();
    expect(activeNav()).toBe('rs_server');
  });
  it('已在设置页时不再切页', () => {
    ctx.ui.openServiceConfig('backend');
    expect(views.length).toBe(1);
  });
  it('已在设置页时直接跳到后端分组', () => {
    expect(scrolled.has('cfg-grp-backend')).toBe(true);
  });
  it('不认识的分组落到通用', () => {
    ctx.cfg.gotoConfigGroup('nope');
    expect(scrolled.has('cfg-grp-general')).toBe(true);
  });
});

// =====================================================================================================================
// 分组按钮条的偏移（--cfg-top、--cfg-bar）和滚动时亮哪组
// =====================================================================================================================
describe('分组按钮条的偏移和滚动时亮哪组', () => {
  let ctx: ReturnType<typeof show>;
  let topbar: HTMLElement;
  let navH = 0;
  const tops: Record<string, number> = {};
  beforeAll(() => {
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => { fn(0); return 0; });
    topbar = document.createElement('header');
    topbar.className = 'topbar';
    topbar.getBoundingClientRect = () => ({ height: 89 }) as DOMRect;
    document.body.appendChild(topbar);
    ctx = show();
    (el(ctx.w, '#cfg-nav-bar')).getBoundingClientRect = () => ({ height: navH, bottom: 92 }) as DOMRect;
    for (const g of CFG_GROUPS) el(ctx.w, '#cfg-grp-' + g).getBoundingClientRect = () => ({ top: tops[g] }) as DOMRect;
  });
  afterAll(() => { ctx.w.unmount(); topbar.remove(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });
  const vars = () => el(ctx.w, '#view-config').style;
  const resize = () => window.dispatchEvent(new Event('resize'));
  const scroll = async () => { window.dispatchEvent(new Event('scroll')); await nextTick(); };
  const place = (list: number[]) => CFG_GROUPS.forEach((g, i) => { tops[g] = list[i]; });
  const activeNav = () => ctx.w.findAll('#cfg-nav .pill-btn.active').map((b) => b.attributes('data-cfg-goto')).join(',');

  it('syncCfgOffsets 顶栏不吸顶（宽屏）--cfg-top 写 0', () => {
    resize();
    expect(vars().getPropertyValue('--cfg-top')).toBe('0px');
  });
  it('syncCfgOffsets 设置页没显示、量不到按钮条时不写 --cfg-bar', () => {
    expect(vars().getPropertyValue('--cfg-bar')).toBe('');
  });
  it('syncCfgOffsets 顶栏吸顶（窄屏）--cfg-top 写它的高度', () => {
    topbar.style.position = 'sticky';
    navH = 70;
    resize();
    expect(vars().getPropertyValue('--cfg-top')).toBe('89px');
  });
  it('syncCfgOffsets 按钮折成两行时 --cfg-bar 写按钮条的实际高度', () => {
    expect(vars().getPropertyValue('--cfg-bar')).toBe('70px');
  });

  // 滚动时哪个按钮亮：顶边到了「按钮条下沿 + 12px」的最后一组（这里按钮条下沿在 92，线在 104）
  it('spyConfigGroups 刚跳到数据库（落点在线内）亮数据库', async () => {
    ctx.ui.curView = 'config';
    place([-400, 100, 351, 947, 1072]);
    await scroll();
    expect(activeNav()).toBe('database');
  });
  it('spyConfigGroups 数据库还差 1px 没到线，亮通用', async () => {
    place([-395, 105, 356, 952, 1077]);
    await scroll();
    expect(activeNav()).toBe('general');
  });
  it('spyConfigGroups 谁都没到线时亮第一组', async () => {
    place([255, 463, 714, 1310, 1435]);
    await scroll();
    expect(activeNav()).toBe('general');
  });
  it('spyConfigGroups 后端还占着按钮条下面时亮后端', async () => {
    place([-894, -686, -435, 161, 286]);
    await scroll();
    expect(activeNav()).toBe('backend');
  });
  it('spyConfigGroups 滚到底亮最后一组', async () => {
    place([-1067, -859, -608, -12, 88]);
    await scroll();
    expect(activeNav()).toBe('frontend');
  });
  it('spyConfigGroups 跳转刚发生的那一会儿不改按钮', async () => {
    vi.spyOn(HTMLElement.prototype, 'scrollIntoView').mockImplementation(() => {});
    ctx.cfg.gotoConfigGroup('frontend');
    place([255, 463, 714, 1310, 1435]);
    await scroll();
    expect(activeNav()).toBe('frontend');
  });
  it('spyConfigGroups 不在设置页时不动', async () => {
    const later = Date.now() + 5000;
    vi.spyOn(Date, 'now').mockReturnValue(later);
    ctx.ui.curView = 'overview';
    await scroll();
    expect(activeNav()).toBe('frontend');
  });
});

describe('从别的页切到设置页', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('切过来那一下这一页还藏着（量出来都是 0）：等显示出来再按当前位置亮按钮，亮的是通用', async () => {
    answer = () => json({});
    const { w, ui, cfg } = show();
    ui.curView = 'overview';
    ui.onEnterView('config', () => { void cfg.loadConfig(); });
    await nextTick();
    const view = el(w, '#view-config');
    const tops = [255, 463, 714, 1310, 1435];
    el(w, '#cfg-nav-bar').getBoundingClientRect = () => ({ height: 52, bottom: 92 }) as DOMRect;
    CFG_GROUPS.forEach((g, i) => { el(w, '#cfg-grp-' + g).getBoundingClientRect = () => ({ top: view.classList.contains('hidden') ? 0 : tops[i] }) as DOMRect; });
    ui.switchView('config');
    await nextTick();
    await nextTick();
    expect(w.findAll('#cfg-nav .pill-btn.active').map((b) => b.attributes('data-cfg-goto')).join(',')).toBe('general');
    w.unmount();
  });
});

// =====================================================================================================================
// 房间规则的两个预设按钮：房间页和设置页都有
// =====================================================================================================================
describe('房间规则的预设按钮', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('b-body.html 房间页与设置页均提供两种预设模式按钮', async () => {
    const { w, pinia } = show();
    const rw = mount(RoomsView, { global: { plugins: [pinia] }, attachTo: document.body });
    const rooms = useRoomsStore();
    rooms.takeConfigRooms({ enabled: true, key_words: ['-RM'] });
    await nextTick();
    const ids = ['rm-preset-rm', 'rm-preset-r-code', 'cfg-preset-rm', 'cfg-preset-r-code'].map((id) => document.querySelectorAll('#' + id).length).join(',');
    await w.find('#cfg-preset-r-code').trigger('click');
    await rw.find('#rm-preset-rm').trigger('click');
    await nextTick();
    const cfgKw = (el(w, '#cfg-room-keywords') as HTMLInputElement).value;
    const rmKw = (rw.find('#rm-room-keywords').element as HTMLInputElement).value;
    expect([ids, cfgKw, rmKw].join(' / ')).toBe('1,1,1,1 / -R- / -RM');
    rw.unmount();
    w.unmount();
  });
});

// =====================================================================================================================
// 分段 18：工程名锁没锁听面板服务的：锁着只读并说明；没锁、或者老版本不报这一项，和以前一样能改
// =====================================================================================================================
describe('工程名锁', () => {
  let ctx: ReturnType<typeof show>;
  const NOTE = '站点的名字就是工程名，建好以后不能改。要用别的工程，请新建一个站点。';
  const cfgRes = (extra: Record<string, unknown>) => ({
    project: { e3d_root: 'D:/AVEVA', name: 'PLANT-B', dir: '', code: '2002', e3d_version: 'e3d31', mdb: 'ALL' },
    services: [{ name: 'database', port: 8109 }, { name: 'backend', port: 8122 }, { name: 'rs_server', port: 9198 }, { name: 'frontend', port: 3200 }],
    database: { host: '127.0.0.1', user: 'root', password_set: true },
    listen: { loopback_only: false },
    ...extra
  });
  beforeEach(() => { answer = () => json({}); });
  beforeAll(() => { ctx = show(); });
  afterAll(() => { ctx.w.unmount(); vi.unstubAllGlobals(); });
  const load = async (extra: Record<string, unknown>) => {
    answer = () => json(cfgRes(extra));
    await ctx.cfg.loadConfig();
    await nextTick();
  };
  const lock = () => (el(ctx.w, '#cfg-name') as HTMLInputElement).readOnly + '|' + ctx.w.find('#cfg-name-msg').text();

  it('工程名锁 锁着：输入框只读，下面说明原因；名字照样填在里面', async () => {
    await load({ project_name_locked: true });
    expect(lock() + '|' + (el(ctx.w, '#cfg-name') as HTMLInputElement).value).toBe('true|' + NOTE + '|PLANT-B');
  });
  it('工程名锁 没锁：能改，没有说明', async () => {
    await load({ project_name_locked: false });
    expect(lock()).toBe('false|');
  });
  it('工程名锁 老版本的面板服务不报这一项：按没锁（从锁着的站点换过来也解开）', async () => {
    await load({ project_name_locked: true });
    await load({});
    expect(lock()).toBe('false|');
  });
  it('工程名锁 不是 true 的值不当锁', async () => {
    await load({ project_name_locked: 'true' });
    expect(lock()).toBe('false|');
  });
  it('工程名锁 锁着的名字保存时原样带回去', async () => {
    await load({ project_name_locked: true });
    expect(ctx.cfg.readConfigForm().name).toBe('PLANT-B');
  });
  it('读到的设置写进各栏：端口、访问范围、密码栏清空并说明已设置；版本不在下拉框里就补一项', async () => {
    await load({ project: { e3d_root: 'D:/AVEVA', name: 'PLANT-B', code: '2002', e3d_version: 'e3d33', mdb: '' }, listen: { loopback_only: true } });
    const v = (id: string) => (el(ctx.w, '#' + id) as HTMLInputElement).value;
    expect([v('cfg-port-db'), v('cfg-port-be'), v('cfg-port-rs'), v('cfg-port-fe'), v('cfg-loopback'), v('cfg-db-pass'), el(ctx.w, '#cfg-db-pass').getAttribute('placeholder'), v('cfg-version'), v('cfg-mdb'),
      ctx.w.findAll('#cfg-version option').map((o) => o.attributes('value')).join(' ')].join('|'))
      .toBe('8109|8122|9198|3200|true||已设置（留空保留原密码）|e3d33|ALL|e3d31 e3d210 e3d33');
  });

  it('热更新按钮与各组应用按钮按能力呈现，且不污染 #cfg-state-* 状态文本', async () => {
    const fleet = useFleetStore();
    fleet.agentInfo = { schema: 1, caps: [] };
    await nextTick();
    expect(ctx.w.find('#btn-save-apply').exists()).toBe(false);

    fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    await nextTick();
    expect(ctx.w.find('#btn-save-apply').exists()).toBe(true);
    for (const g of CFG_GROUPS) {
      expect(ctx.w.find(`#btn-cfg-apply-${g}`).exists()).toBe(true);
    }
    expect(ctx.w.find('#cfg-state-rs_server').text()).not.toContain('应用本组');
  });
});

it('后端分组单独开关历史归档，旧代理不显示操作', async () => {
  const { w, cfg } = show();
  try {
    const fleet = useFleetStore();
    fleet.agentInfo = { schema: 1, caps: ['config.apply.v1'] };
    answer = () => json({});
    await cfg.loadConfig();
    expect(w.text()).not.toContain('启用历史归档');
    answer = () => json({ history_archive_enabled: false });
    await cfg.loadConfig();
    expect(w.get('#cfg-grp-backend').text()).toContain('启用历史归档');
    answer = () => json({ history_archive_enabled: true });
    await cfg.loadConfig();
    expect(w.get('#cfg-grp-backend').text()).toContain('停用历史归档');
  } finally {
    answer = () => json({});
    w.unmount();
    vi.unstubAllGlobals();
  }
});
