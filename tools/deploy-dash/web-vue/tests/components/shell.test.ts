// 侧栏、顶栏、页脚的组件用例。
// 「侧栏站点行 …」「站点下拉框 …」移植自旧单测 tests/web-unit.js 分段 17：旧断言查的是拼出来的 HTML 字符串，
// 这里查画出来的元素（类名、属性、文字），用例名沿用旧断言的名字。其余是新加的。台账见 test-ledger.md。
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import FleetSidebar from '../../src/components/layout/FleetSidebar.vue';
import FooterBar from '../../src/components/layout/FooterBar.vue';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import { useFleetStore, type SiteRow } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const OTHER = 'http://10.0.0.9:8600';
const A: SiteRow = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 3100, rs_server: 3200, frontend: 3101 }, version: '1.4.0', services: { enabled: 4, ok: 4 } };
const B: SiteRow = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8019, backend: 3110, rs_server: 3210, frontend: 3111 }, version: '1.4.0', services: { enabled: 4, ok: 2 } };
const GONE: SiteRow = { name: '旧站', is_default: false, state: 'missing', dir: '旧站', ports: null, version: '', services: null };
const BLANK: SiteRow = { name: '', is_default: true, state: 'unconfigured', dir: '', ports: null, version: '', services: null };

let sent: string[];
beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  document.documentElement.classList.remove('dark');
  sent = [];
  // 组件用例不关心答复，只记发了什么；请求一律停在路上
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => { sent.push(String((o && o.method) || 'GET') + ' ' + url); return new Promise(() => {}); });
});
afterEach(() => vi.unstubAllGlobals());

function show(comp: Component, prepare?: (s: { fleet: ReturnType<typeof useFleetStore>; status: ReturnType<typeof useStatusStore>; ui: ReturnType<typeof useUiStore> }) => void) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  fleet.onTargetSwitch(status.targetHooks);
  if (prepare) prepare({ fleet, status, ui });
  const w = mount(comp, { global: { plugins: [pinia] } });
  return { w, ui, fleet, status };
}
const withSites = (rows: SiteRow[] | null, curSite = '') => (s: { fleet: ReturnType<typeof useFleetStore> }) => {
  s.fleet.siteRows = rows;
  s.fleet.curSite = curSite;
};

describe('侧栏：当前服务器下面的站点清单', () => {
  const kids = (rows: SiteRow[] | null, curSite = '') => show(FleetSidebar, withSites(rows, curSite)).w.findAll('.site-kid');

  it('侧栏站点行 代理没有多站点能力：不画', () => {
    const { w } = show(FleetSidebar, withSites(null));
    expect([w.findAll('.site-kid').length, w.find('.site-kids').exists()].join('|')).toBe('0|false');
  });
  it('侧栏站点行 只有一个还没配置的默认站点：不画', () => {
    const { w } = show(FleetSidebar, withSites([BLANK]));
    expect([w.findAll('.site-kid').length, w.find('.site-kids').exists()].join('|')).toBe('0|false');
  });
  it('侧栏站点行 只有一个站点：一条，是当前站点，不标「默认」', () => {
    const k = kids([A]);
    expect([k.length, k[0].classes().join(' '), k[0].attributes('aria-current'), k[0].find('.site-kid-name').text(), k[0].find('.site-kid-tag').exists()].join('|')).toBe('1|site-kid active|true|PLANT-A|false');
  });
  it('侧栏站点行 三个站点：三条，默认站点排第一并标「默认」', () => {
    const k = kids([A, B, GONE], 'PLANT-B');
    expect([k.length, k[0].attributes('data-site'), k[0].find('.site-kid-tag').text(), k[1].find('.site-kid-tag').exists()].join('|')).toBe('3||默认|false');
  });
  it('侧栏站点行 当前站点高亮，别的不高亮', () => {
    const k = kids([A, B, GONE], 'PLANT-B');
    expect([k[0].attributes('aria-current'), k[1].classes().join(' '), k[1].attributes('data-site'), k[1].attributes('aria-current'), k[2].attributes('aria-current')].join('|')).toBe('|site-kid active|PLANT-B|true|');
  });
  it('侧栏站点行 文件夹不在了的：置灰、点不了，提示里说怎么办', () => {
    const k = kids([A, B, GONE], 'PLANT-B');
    expect([k[2].classes().join(' '), k[2].attributes('data-site'), k[2].attributes('aria-disabled'), k[2].find('.site-word').text(), k[2].attributes('data-tip')!.includes('放回原处')].join('|')).toBe('site-kid gone|旧站|true|目录丢失|true');
  });
  it('侧栏站点行 提示里有四个端口', () => {
    const k = kids([A, B, GONE], 'PLANT-B');
    expect(k[1].attributes('data-tip')!.includes('数据库 8019 · 后端 3110 · rs-server 3210 · 前端 3111')).toBe(true);
  });
  it('侧栏站点行 提示里有这个站点自己的程序版本；不知道版本的不写这一行', () => {
    const k = kids([A, B, GONE], 'PLANT-B');
    expect([k[1].attributes('data-tip')!.includes('程序版本 1.4.0'), k[2].attributes('data-tip')!.includes('程序版本')].join('|')).toBe('true|false');
  });
  it('侧栏站点行 名字里的尖括号、引号都转义', () => {
    const odd = "<b>&'x";
    const { w } = show(FleetSidebar, withSites([A, { ...B, name: odd }]));
    const k = w.findAll('.site-kid');
    // 名字是当文字画的：页面上不会多出 <b> 元素，属性和文字读回来还是原样
    expect([w.find('.site-kids b').exists(), k[1].attributes('data-site'), k[1].find('.site-kid-name').text()].join('|')).toBe('false|' + odd + '|' + odd);
  });
  it('只有当前服务器下面列站点；提示第一行写明默认站点装在安装目录里', () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: '', name: '二号机' }]));
    const { w } = show(FleetSidebar, withSites([A, B]));
    const order = w.find('#fleet-rows').findAll('.site-row, .site-kids').map((e) => e.classes()[0]).join();
    expect([order, w.findAll('.site-kid')[0].attributes('data-tip')!.split('\n')[0]].join('|')).toBe('site-row,site-kids,site-row|站点 PLANT-A（默认站点，装在安装目录里）');
  });
  it('点一条站点：切过去', async () => {
    const { w, fleet } = show(FleetSidebar, withSites([A, B]));
    await w.findAll('.site-kid')[1].trigger('click');
    expect([fleet.curSite, fleet.epoch, w.findAll('.site-kid')[1].classes().includes('active')].join('|')).toBe('PLANT-B|1|true');
  });
});

describe('侧栏：跨服务器按工程归并', () => {
  const PROJECT = 'AvevaMarineSample';
  const LOCAL: SiteRow = { ...A, name: PROJECT, code: 'AMS' };
  const REMOTE: SiteRow = { ...A, name: PROJECT, code: 'AMS', dir: PROJECT };
  const OTHER_PLANT: SiteRow = { ...B, name: 'OtherPlant', code: 'OTH' };
  const saved = () => localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't', name: '腾讯云' }]));
  const net = (configured: boolean, active: boolean, group = 'ams') => ({ configured, active, group_id: configured ? group : '', project_code: 'AMS', location: '' });
  const collabKey = (base: string, key = '') => base + '\u0000' + key;

  it('两台服务器上同名同代号：收成一个项目组，两个站点各一行', () => {
    saved();
    const { w } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [LOCAL];
      s.fleet.sitesByBase = { [OTHER]: [REMOTE] };
      s.fleet.siteCollab = { [collabKey('')]: net(true, true), [collabKey(OTHER)]: net(true, true) };
    });
    const kids = w.findAll('.project-group .site-kid');
    expect([
      w.findAll('.project-group').length,
      w.find('.project-name').text(),
      w.find('.project-code').text(),
      kids.length,
      w.findAll('.site-row').length,
      kids.map((k) => k.attributes('data-base') + ':' + k.find('.site-kid-name').text()).join(',')
    ].join('|')).toBe('1|' + PROJECT + '|AMS|2|0|:本机,' + OTHER + ':腾讯云');
    expect([w.find('.project-mark').classes().join(' '), w.findAll('.project-group .site-net').map((n) => n.classes().join(' ')).join(',')].join('|'))
      .toBe('project-mark ok|site-net ok,site-net ok');
  });

  it('组网状态不一样：项目组图标用提醒色，提示里写工程名和几个站点组了网', () => {
    saved();
    const { w } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [LOCAL];
      s.fleet.sitesByBase = { [OTHER]: [REMOTE] };
      s.fleet.siteCollab = { [collabKey('')]: net(true, false) };
    });
    expect([w.find('.project-mark').classes().join(' '), w.find('.project-head').attributes('data-tip')].join('|'))
      .toBe('project-mark warn|AvevaMarineSample (AMS)\n已组网 1/2 个站点 · ams · 已配置，未启动');
  });

  it('点项目组里的远程站点：切到那台服务器并落到那个站点', async () => {
    saved();
    const { w, fleet } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [LOCAL];
      s.fleet.sitesByBase = { [OTHER]: [REMOTE] };
    });
    await w.findAll('.project-group .site-kid')[1].trigger('click');
    expect([fleet.activeBase, fleet.curSite].join('|')).toBe(OTHER + '|');
  });

  it('一台服务器上还有别的站点：进组的那条从服务器行里拿走，别的站点单独成行', () => {
    saved();
    const { w } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [LOCAL, OTHER_PLANT];
      s.fleet.sitesByBase = { [OTHER]: [REMOTE] };
    });
    expect([
      w.findAll('.project-group').length,
      w.findAll('.project-group .site-kid').length,
      w.findAll('.site-row').length,
      w.find('.site-row .site-name').text()
    ].join('|')).toBe('1|2|1|OtherPlant');
  });

  it('没有同名工程：还是原来的服务器行和站点缩进，不多画项目组', () => {
    saved();
    const { w } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [A, B];
      s.fleet.sitesByBase = { [OTHER]: [{ ...B, name: 'RemoteOnly', code: 'RMT' }] };
    });
    expect([w.findAll('.project-group').length, w.findAll('.site-row').length, w.findAll('.site-kid').length].join('|')).toBe('0|2|2');
  });

  it('单行中missing站点保留 gone 类；syncCollabFromFleet 立即更新侧栏组网图标', async () => {
    saved();
    const { w, fleet } = show(FleetSidebar, (s) => {
      s.fleet.siteRows = [LOCAL, { ...GONE, code: 'GONE' }];
      s.fleet.sitesByBase = { [OTHER]: [REMOTE] };
    });
    expect([w.find('.site-row .site-main').classes().includes('gone'), w.find('.project-mark').classes().join(' ')].join('|'))
      .toBe('true|project-mark off');
    fleet.syncCollabFromFleet([
      { base: '', sites: [{ is_default: true, siteKey: '', status: { configured: true, active: true, group_id: 'ams', publisher: { state: 'connected' }, subscriber: { state: 'connected' }, conflicts: [] } }] },
      { base: OTHER, sites: [{ is_default: true, siteKey: '', status: { configured: true, active: true, group_id: 'ams', publisher: { state: 'connected' }, subscriber: { state: 'connected' }, conflicts: [] } }] }
    ]);
    await nextTick();
    expect(w.find('.project-mark').classes().join(' ')).toBe('project-mark ok');
  });
});

describe('侧栏：服务器行', () => {
  const twoServers = () => localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't', name: '二号机' }]));

  it('还没探测到：写「连接中」，标题是「当前站点」，地址是本页的地址', () => {
    const { w } = show(FleetSidebar);
    const m = w.find('.site-main');
    expect([w.findAll('.site-row').length, w.find('.site-row').classes().join(' '), m.attributes('data-base'), m.attributes('aria-current'), m.find('.site-name').text(), m.find('.site-word').text(), m.find('.site-sub').text(), m.attributes('data-tip')].join('|'))
      .toBe('1|site-row active||true|当前站点|连接中|10.0.0.5:8600|当前站点\n10.0.0.5:8600\n连接中');
  });
  it('探测到了：站点名、状态字和颜色跟着探测结果；别名比探测到的站点名优先', () => {
    twoServers();
    const { w } = show(FleetSidebar, ({ fleet }) => {
      fleet.fleetCache = { '': { name: 'PLANT-A', health: 'warn', word: '3/4', full: '部分异常 3/4' }, [OTHER]: { name: 'PLANT-X', health: 'bad', word: '离线', full: '连不上' } };
    });
    const rows = w.findAll('.site-main').map((m) => [m.find('.site-name').text(), m.find('.site-word').text(), m.find('.site-word').classes().join(' '), m.find('.site-mark').classes().join(' '), m.find('.site-mark use').attributes('href')].join(':'));
    expect(rows.join(' | ')).toBe('PLANT-A:3/4:site-word w-warn:site-mark warn:#i-alert | 二号机:离线:site-word w-bad:site-mark bad:#i-x');
  });
  it('当前服务器这一行：看着默认站点时用眼前这份状态，看着别的站点时用探测到的', async () => {
    const snap = { schema: 1, project: { name: 'PLANT-A' }, services: [{ name: 'backend', state: 'ok', pid: 1 }] };
    const { w, fleet, status } = show(FleetSidebar, ({ fleet: f, status: s }) => {
      f.fleetCache = { '': { name: 'PLANT-A', health: 'warn', word: '3/4' } };
      s.lastStatus = snap;
      s.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
    });
    const word = () => w.find('.site-main .site-word').text() + ':' + (w.find('.site-main .site-mark .dot.ok').exists() ? '绿点' : '图标');
    const onDefault = word();
    fleet.curSite = 'PLANT-B';
    status.lastStatus = { ...snap };
    await nextTick();
    expect([onDefault, word()].join(' / ')).toBe('1/1:绿点 / 3/4:图标');
  });
  it('另一台服务器：有分享、编辑、移除三个按钮；本页所在的这台只有分享', () => {
    twoServers();
    const { w } = show(FleetSidebar);
    const rows = w.findAll('.site-row').map((r) => r.findAll('button').slice(1).map((b) => b.classes().join('.') + '=' + b.attributes('aria-label')).join(','));
    expect(rows.join(' | ')).toBe('site-share.only=分享当前站点 | site-share=分享 10.0.0.9:8600,site-edit=编辑 10.0.0.9:8600,site-del=从列表移除 10.0.0.9:8600');
  });
  it('点另一台：切过去；点已经选中的那一台：不动', async () => {
    twoServers();
    const { w, fleet } = show(FleetSidebar);
    await w.findAll('.site-main')[0].trigger('click');
    const same = fleet.epoch;
    await w.findAll('.site-main')[1].trigger('click');
    expect([same, fleet.activeBase, fleet.epoch, w.findAll('.site-row')[1].classes().includes('active'), sent.includes('POST ' + OTHER + '/v1/refresh')].join('|')).toBe('0|' + OTHER + '|1|true|true');
  });
  it('点「从列表移除」：先问一句', async () => {
    twoServers();
    const { w, ui } = show(FleetSidebar);
    await w.find('.site-del').trigger('click');
    expect([ui.isModalOpen('confirm-modal'), ui.confirmBox.title].join('|')).toBe('true|从列表移除 10.0.0.9:8600？');
  });
  it('收起和展开：加减 collapsed 类，记进浏览器，按钮的状态和提示跟着变；上次收起的这次打开还是收起', async () => {
    const { w } = show(FleetSidebar);
    const b = w.find('#btn-sidebar-toggle');
    const look = () => [w.find('#fleet-sidebar').classes().includes('collapsed'), b.attributes('aria-expanded'), b.attributes('data-tip'), localStorage.getItem('aios_dash_sidebar_collapsed')].join(':');
    const open = look();
    await b.trigger('click');
    const shut = look();
    const again = show(FleetSidebar).w.find('#fleet-sidebar').classes().includes('collapsed');
    expect([open, shut, again].join(' | ')).toBe('false:true:收起站点列表（Ctrl+B）: | true:false:展开站点列表（Ctrl+B）:1 | true');
  });
});

describe('顶栏：站点下拉框', () => {
  const look = (rows: SiteRow[] | null, curSite = '') => {
    const { w } = show(TopHeader, withSites(rows, curSite));
    const wrap = w.find('#site-select-wrap');
    const sel = w.find('#target-site-select');
    return { wrap, sel, value: (sel.element as HTMLSelectElement).value, opts: sel.findAll('option').map((o) => [o.attributes('value'), o.text(), o.attributes('disabled') !== undefined].join(':')) };
  };

  it('站点下拉框 只有一个站点：不出现', () => {
    const s = look([A]);
    expect([s.wrap.classes().includes('hidden'), s.opts.length, s.wrap.attributes('data-tip')].join('|')).toBe('true|0|');
  });
  it('站点下拉框 两个以上站点：出现，选着当前站点', () => {
    const s = look([A, B, GONE], 'PLANT-B');
    expect([s.wrap.classes().includes('hidden'), s.value, s.wrap.attributes('data-tip')].join('|')).toBe('false|PLANT-B|现在看的是站点 PLANT-B');
  });
  it('站点下拉框 各项的写法：默认站点标出来，文件夹不在了的选不了', () => {
    expect(look([A, B, GONE], 'PLANT-B').opts.join(' | ')).toBe(':PLANT-A（默认）:false | PLANT-B:PLANT-B:false | 旧站:旧站（目录丢失）:true');
  });
  it('站点下拉框 看着默认站点：选着空值那一项，提示里是它的工程名', () => {
    const s = look([A, B, GONE]);
    expect([s.value, s.wrap.attributes('data-tip')].join('|')).toBe('|现在看的是站点 PLANT-A');
  });
  it('在下拉框里选另一个站点：切过去（场景是直接改 value 再派发 change 事件）', async () => {
    const { w, fleet } = show(TopHeader, withSites([A, B]));
    const sel = w.find('#target-site-select').element as HTMLSelectElement;
    sel.value = 'PLANT-B';
    sel.dispatchEvent(new Event('change'));
    await nextTick();
    expect([fleet.curSite, fleet.epoch, sel.value].join('|')).toBe('PLANT-B|1|PLANT-B');
  });
});

describe('顶栏：服务器下拉框、页签、深浅色、站点名', () => {
  it('服务器下拉框：第一项是本页所在的这台，接着是已保存的，最后两项是添加和导入的入口；选着当前服务器', () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't', name: '二号机' }]));
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { w } = show(TopHeader);
    const sel = w.find('#target-server-select');
    expect([sel.findAll('option').map((o) => o.attributes('value') + '=' + o.text()).join(' , '), (sel.element as HTMLSelectElement).value, w.find('.select-wrap').attributes('data-tip')].join(' | '))
      .toBe('=当前面板 (10.0.0.5:8600) , ' + OTHER + '=二号机 (10.0.0.9:8600) , __add__=+ 指定服务器 IP… , __import__=+ 粘贴分享链接导入… | ' + OTHER + ' | 现在管的是 10.0.0.9:8600');
  });
  it('在服务器下拉框里选另一台：切过去；选「添加」「导入」两个入口：下拉框回到当前服务器，不切换', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't', name: '' }]));
    const { w, fleet } = show(TopHeader);
    const sel = w.find('#target-server-select').element as HTMLSelectElement;
    const pick = async (v: string) => { sel.value = v; sel.dispatchEvent(new Event('change')); await nextTick(); };
    await pick(OTHER);
    const switched = [fleet.activeBase, fleet.epoch].join(':');
    await pick('__add__');
    const add = [sel.value, fleet.epoch].join(':');
    await pick('__import__');
    expect([switched, add, sel.value + ':' + fleet.epoch].join(' | ')).toBe(OTHER + ':1 | ' + OTHER + ':1 | ' + OTHER + ':1');
  });
  it('页签：点哪个哪个高亮，只有一个高亮；「异地协同」页签缺省收着', async () => {
    const { w, ui } = show(TopHeader);
    const active = () => w.findAll('#view-tabs .seg-btn.active').map((b) => b.attributes('data-view') + ':' + b.attributes('aria-current')).join();
    const first = active();
    await w.find('[data-view=jobs]').trigger('click');
    expect([first, active(), ui.curView, w.findAll('#view-tabs .seg-btn').map((b) => b.attributes('data-view')).join(), w.find('#tab-collab').classes().includes('hidden')].join(' | '))
      .toBe('overview:page | jobs:page | jobs | overview,queue,dbnums,rooms,project,collab,data,rule-check,meta-rules,config,jobs | true');
  });
  it('深浅色：点一下切深色（html 带 dark 类、记进浏览器、图标和提示换掉），再点切回来', async () => {
    const { w } = show(TopHeader);
    const b = w.find('#btn-theme');
    const look = () => [document.documentElement.classList.contains('dark'), localStorage.getItem('aios_dash_theme'), w.find('#theme-ico').attributes('href'), b.attributes('data-tip')].join(':');
    const light = look();
    await b.trigger('click');
    const dark = look();
    await b.trigger('click');
    expect([light, dark, look()].join(' | ')).toBe('false::#i-moon:切到深色 | true:dark:#i-sun:切到浅色 | false:light:#i-moon:切到深色');
  });
  it('上次选的是深色（页面头部的脚本已经给 html 加了 dark 类）：按钮一开始就是太阳', () => {
    document.documentElement.classList.add('dark');
    const { w } = show(TopHeader);
    expect(w.find('#theme-ico').attributes('href')).toBe('#i-sun');
  });
  it('站点名：还没读到状态写地址；读到了写工程名，工程的详情在提示里；看着别的站点写站点名', async () => {
    const { w, fleet, status } = show(TopHeader);
    const look = () => [w.find('#top-host').text(), w.find('#top-proj').classes().includes('hidden'), w.find('#top-proj').text()].join(':');
    const empty = look();
    status.lastStatus = { schema: 1, stack: { name: 'stack-name' }, project: { name: 'PLANT-A', code: '7001', mdb: 'ALL', e3d_version: '3.1', e3d_root: 'D:/e3d' } };
    await nextTick();
    const loaded = look() + ':' + w.find('#top-host').attributes('data-tip') + ':' + w.find('#top-proj').attributes('data-tip');
    fleet.curSite = 'PLANT-B';
    await nextTick();
    expect([empty, loaded, w.find('#top-host').text()].join(' | '))
      .toBe('10.0.0.5:8600:true: | PLANT-A:false:PLANT-A:站点 PLANT-A\nhttp://10.0.0.5:8600:工程 PLANT-A\n代号 7001\nMDB ALL\nE3D 3.1\nD:/e3d | PLANT-B');
  });
});

describe('页脚', () => {
  it('还没读到状态：只写「运行目录 —」；读到了：运行目录和各项版本', async () => {
    const { w, fleet, status } = show(FooterBar);
    const look = () => w.find('#foot-left').text() + ' / ' + w.find('#foot-right').text();
    const empty = look();
    fleet.agentInfo = { schema: 1, backend: 'mock' };
    status.lastStatus = { schema: 1, stack: { root: 'D:/aios', version: '0.4.0' }, agent_version: '1.4.0', backend_exe_note: '后端 2.1' };
    await nextTick();
    expect([empty, look()].join(' | ')).toBe('运行目录 — /  | 运行目录 D:/aios / stack 0.4.0 · 代理 1.4.0 · mock · 后端 2.1');
  });
});
