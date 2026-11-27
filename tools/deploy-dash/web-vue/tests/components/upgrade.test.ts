// 「版本与升级」弹窗和「服务」卡片上几个入口的组件用例。旧单测分段 8、19、17 里查页面标记和入口的几条按原名移植：
// 旧断言查的是页面骨架的源码和假的元素，这里挂真的组件查画出来的标记。另有弹窗本身的几条：角色和标题、Esc 和焦点归还（SC-9）、
// 输入框以页面上的值为准（契约 C10）、正忙时关窗口先问一句、置灰的入口点了只亮出原因。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import AppTooltip from '../../src/components/common/AppTooltip.vue';
import UpgradeModal from '../../src/modals/UpgradeModal.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { CMP_SERVER_KEY } from '../../src/stores/storageKeys';
import { useUiStore } from '../../src/stores/uiStore';
import { UPGRADE_ENTRY_TIPS, useUpgradeStore } from '../../src/stores/upgradeStore';
import ServicesCard from '../../src/views/overview/ServicesCard.vue';

type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const settle = async () => { for (let i = 0; i < 8; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };
const key = (k: string) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));

const OTHER = 'http://10.0.0.9:8600';
const WHY = '升级目前只对默认站点开放。这个站点用的是新建时拷过来的那份程序，暂时不能在这里升级。';
const CMP_TIP = '正在对比待升级服务器 10.0.0.9:8600 的四个服务版本';
const ENTRY_IDS = ['btn-pkg-compare', 'btn-open-upgrade', 'btn-refresh-versions'];
const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: null, version: '1.4.0', services: null };
const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: null, version: '1.3.0', services: null };
const KEY = '3f'.repeat(32);

let answer: (path: string) => unknown;
let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) { return this.closest('.hidden') ? null : document.body; }
  });
});
beforeEach(() => {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 't');
  answer = () => ({});
  vi.stubGlobal('fetch', async (url: string) => json(answer(url.replace(/^https?:\/\/[^/]+/, ''))));
});
afterEach(() => {
  if (uninstall) uninstall();
  uninstall = null;
  if (page) page.unmount();
  page = null;
  vi.unstubAllGlobals();
});

/** 挂上一页：打开弹窗用的按钮、「服务」卡片、升级弹窗和悬停提示。prepare 在建 store 之前跑（往浏览器存储里放东西） */
function open(prepare?: () => void) {
  if (prepare) prepare();
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const up = useUpgradeStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  uninstall = ui.installGlobalListeners();
  const Page = defineComponent({ setup: () => () => [h('button', { id: 'opener' }, '打开'), h(ServicesCard), h(UpgradeModal), h(AppTooltip)] });
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const shown = (id: string) => !el(id).classList.contains('hidden');
  const focus = () => (document.activeElement && document.activeElement.id) || '';
  return { ui, up, fleet, status, el, shown, focus };
}

describe('升级弹窗的标记', () => {
  it('升级弹窗顶部包含目标服务器与对比参考对称确认栏', () => {
    const { el } = open();
    const bar = el('up-srv-bar');
    expect(!!bar && !!bar.querySelector('#up-target-srv-select') && !!bar.querySelector('#up-peer-select')).toBe(true);
  });
  it('升级弹窗的说明 页面骨架里有这一行：在目标服务器那一栏后面、对比结论前面，起初不显示', () => {
    const { el } = open();
    const note = el('up-site-note');
    const after = (a: HTMLElement, b: HTMLElement) => !!(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    expect([document.querySelectorAll('#up-site-note').length, after(el('up-srv-bar'), note) && after(note, el('up-diff-banner')),
      note.className === 'field-msg hidden' && note.getAttribute('role') === 'note' && note.textContent === ''].join('|')).toBe('1|true|true');
  });
  it('升级弹窗的说明 画弹窗时重写这一行', async () => {
    const { up, fleet, el, shown } = open();
    fleet.siteRows = [A, B] as typeof fleet.siteRows;
    up.openUpgradeModal('backend');
    await settle();
    const two = shown('up-site-note') + '~' + el('up-site-note').textContent;
    fleet.siteRows = [A] as typeof fleet.siteRows;
    await settle();
    expect(two + ' / ' + shown('up-site-note')).toBe('true~升级换的是默认站点「PLANT-A」的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。 / false');
  });
});

describe('「服务」卡片上和版本、升级有关的入口', () => {
  const btns = (el: (id: string) => HTMLElement) => ENTRY_IDS.map((id) => [el(id).getAttribute('aria-disabled') || '', el(id).getAttribute('data-tip') || ''].join('~')).join(' / ');
  const selState = (el: (id: string) => HTMLElement, id: string) => [(el(id) as HTMLSelectElement).disabled, el(id).parentElement!.getAttribute('data-tip')].join('~');
  const twoSites = () => {
    const s = open(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    s.fleet.saveServerEntry(OTHER, 'x');
    s.fleet.siteRows = [A, B] as typeof s.fleet.siteRows;
    return s;
  };

  it('升级入口 看着别的站点：三个按钮都置灰，提示换成原因', async () => {
    const { fleet, el } = twoSites();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    expect(btns(el)).toBe(ENTRY_IDS.map(() => 'true~' + WHY).join(' / '));
  });
  it('升级入口 回到默认站点：都能点，提示换回原来的（「版本推送」本来就没有提示）', async () => {
    const { fleet, el } = twoSites();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    fleet.curSite = '';
    await nextTick();
    expect(btns(el)).toBe('~选一个本地发布包目录，和服务器上装的版本逐个对比 / ~ / ~刷新当前与对比服务器的版本信息');
  });
  it('升级入口 换回去的提示和页面骨架里写的是同一句', async () => {
    const { fleet, el } = twoSites();
    const tips = () => JSON.stringify(Object.fromEntries(ENTRY_IDS.map((id) => [id, el(id).getAttribute('data-tip') || ''])));
    const atStart = tips();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    fleet.curSite = '';
    await nextTick();
    expect([tips() === atStart, tips() === JSON.stringify(UPGRADE_ENTRY_TIPS)].join('|')).toBe('true|true');
  });
  it('对比服务器下拉框 看着别的站点：卡片上那个停用并说明原因，弹窗里那个不动', async () => {
    const { fleet, el } = twoSites();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    expect(selState(el, 'cmp-server-select') + ' / ' + selState(el, 'up-peer-select')).toBe('true~' + WHY + ' / false~' + CMP_TIP);
  });
  it('对比服务器下拉框 回到默认站点：能选，提示换回来', async () => {
    const { fleet, el } = twoSites();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    fleet.curSite = '';
    await nextTick();
    expect(selState(el, 'cmp-server-select')).toBe('false~' + CMP_TIP);
  });
  it('对比服务器下拉框 停用时鼠标停在外面那层上能看到原因', () => {
    const css = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'styles', 'base.css'), 'utf8');
    expect(css.includes('#cmp-server-select:disabled{pointer-events:none;')).toBe(true);
  });
  it('读站点清单 读到了：版本、升级那几个入口也跟着重画', async () => {
    const { fleet, el, shown } = open();
    fleet.agentInfo = { schema: 1, caps: ['jobs', 'sites.v1'] };
    answer = (p) => (p === '/v1/sites' ? { schema: 1, agent_version: '1.4.0', sites: [A, B] } : {});
    const before = shown('up-site-note');
    await fleet.loadSites();
    await settle();
    expect([before, shown('up-site-note'), /「PLANT-A」/.test(el('up-site-note').textContent || ''), btns(el)].join(' | '))
      .toBe('false | true | true | ~选一个本地发布包目录，和服务器上装的版本逐个对比 / ~ / ~刷新当前与对比服务器的版本信息');
  });
  it('在别的站点上点灰着的「版本推送…」：弹窗不打开，只给出原因', async () => {
    const { fleet, el, shown } = twoSites();
    fleet.curSite = 'PLANT-B';
    await nextTick();
    el('btn-open-upgrade').click();
    await settle();
    expect(shown('svc-upgrade-modal') + '|' + (el('tip').textContent || '').trim()).toBe('false|' + WHY);
  });
  it('「版本推送…」打开弹窗，停在后端', async () => {
    const { up, el, shown } = open();
    el('btn-open-upgrade').click();
    await settle();
    expect(shown('svc-upgrade-modal') + '|' + up.upgradeModalSvc + '|' + document.querySelector('#up-svc-tabs .seg-btn.active')!.getAttribute('data-svc')).toBe('true|backend|backend');
  });
});

describe('升级弹窗', () => {
  it('role=dialog、aria-modal，标题由 aria-labelledby 指明；按 Esc 关掉，焦点回到打开它的按钮', async () => {
    const { up, el, shown, focus } = open();
    const m = el('svc-upgrade-modal');
    const head = [m.getAttribute('role'), m.getAttribute('aria-modal'), el(m.getAttribute('aria-labelledby') || '').textContent, shown('svc-upgrade-modal')].join('|');
    el('opener').focus();
    up.openUpgradeModal('rs_server');
    await settle();
    const tab = document.querySelector('#up-svc-tabs .seg-btn.active')!;
    const opened = [shown('svc-upgrade-modal'), tab.getAttribute('data-svc'), tab.getAttribute('aria-pressed'), document.querySelectorAll('#up-svc-tabs .seg-btn[aria-pressed="false"]').length].join('|');
    key('Escape');
    await settle();
    expect([head, opened, shown('svc-upgrade-modal'), focus()].join(' # ')).toBe('dialog|true|版本对比与推送升级|false # true|rs_server|true|4 # false # opener');
  });
  it('点「整包与历史」：选整包目录的按钮和整包选项出来，选文件、服务器路径、对比参考和「仅推送暂存」收起来', async () => {
    const { up, shown } = open();
    answer = (p) => (p === '/v1/upgrade/inventory?files=0' ? { managed: true, enabled: true, key_id: '', release: { version: '0.4.0' } } : p === '/v1/upgrade/history?limit=10' ? { items: [] } : {});
    up.openUpgradeModal('backend');
    await settle();
    (document.querySelector('#up-svc-tabs .seg-btn[data-svc="release"]') as HTMLElement).click();
    await settle();
    const ids = ['btn-pick-reldir', 'up-release-extra', 'btn-pick-file', 'btn-pick-fedir', 'up-server-path-row', 'up-peer-wrap', 'btn-up-stage-only'];
    expect(ids.map((id) => id + ':' + shown(id)).join(' ') + ' | ' + document.getElementById('up-history-box')!.textContent!.trim() + ' | ' + document.getElementById('btn-up-apply')!.textContent)
      .toBe('btn-pick-reldir:true up-release-extra:true btn-pick-file:false btn-pick-fedir:false up-server-path-row:false up-peer-wrap:false btn-up-stage-only:false | 暂无整包升级与回滚记录 | 推送整包并升级…');
  });
  it('密钥框：输入以后马上核对（以页面上的值为准），密钥不写进任何属性；重新打开时从内存里填回去', async () => {
    const { up, el } = open();
    answer = (p) => (p === '/v1/upgrade/inventory?files=0' ? { managed: true, enabled: true, key_id: '' } : {});
    up.openUpgradeModal('backend');
    await settle();
    const inp = el<HTMLInputElement>('up-key-input');
    inp.value = KEY;
    inp.dispatchEvent(new Event('input', { bubbles: true }));
    await nextTick();
    const said = el('up-key-status').className + '|' + el('up-key-status').textContent;
    up.closeUpgradeModal();
    inp.value = '';
    up.openUpgradeModal('backend');
    await settle();
    const inMarkup = [...document.querySelectorAll('*')].some((e) => [...e.attributes].some((a) => a.value.includes(KEY))) || (document.body.textContent || '').includes(KEY);
    expect([said, inp.type, inp.getAttribute('value'), inp.value === KEY, inMarkup].join(' | '))
      .toBe('field-msg ok|服务端未设密钥（免密钥模式）：填的密钥不会用于验签，留空即可。 | password |  | true | false');
  });
  it('「替换后启动并校验」和「附带升级无界面代理」标记里带 checked（和旧标记一样），另外几个不带', () => {
    open();
    const ids = ['up-auto-start', 'up-rel-inc-agent', 'up-force-stop', 'up-rel-allow-storage', 'up-rel-overwrite', 'up-rel-ignore-unhealthy'];
    expect(ids.map((id) => document.getElementById(id)!.hasAttribute('checked')).join(',')).toBe('true,true,false,false,false,false');
  });
  it('还在传输或升级时关窗口先问一句：选「留在这里」不关，选「关掉窗口」才关', async () => {
    const { ui, up, shown } = open();
    up.openUpgradeModal('backend');
    await settle();
    up.upgradeBusy = true;
    const asked: string[] = [];
    let reply = false;
    ui.askConfirm = async (o) => { asked.push(typeof o === 'string' ? o : (o && o.title) || ''); return reply; };
    const closeBtn = [...document.querySelectorAll('#svc-upgrade-modal .modal-foot > button')].find((b) => b.textContent === '关闭') as HTMLElement;
    closeBtn.click();
    await settle();
    const stayed = shown('svc-upgrade-modal');
    reply = true;
    closeBtn.click();
    await settle();
    expect([asked.join(','), stayed, shown('svc-upgrade-modal')].join(' | ')).toBe('还在传输或升级，要关掉这个窗口吗？,还在传输或升级，要关掉这个窗口吗？ | true | false');
  });
  it('和待升级服务器对比时：横幅加粗写结论，点「切到 … 执行升级 →」换到那台，弹窗还开着、停在同一个服务', async () => {
    const { up, fleet, status, shown } = open(() => localStorage.setItem(CMP_SERVER_KEY, OTHER));
    fleet.saveServerEntry(OTHER, 'x');
    status.lastStatus = { services: [{ name: 'rs_server', title: 'rs-server', state: 'ok', pid: 42, version: 'rs-server 0.2.0' }] };
    answer = (p) => (p === '/v1/services/versions' ? { services: [{ service: 'rs_server', installed: { exists: true, version: '0.2.5', sha256: 'bb'.repeat(32), bytes: 310, path: 'E:\\bin\\rs-server.exe' } }] } : {});
    up.openUpgradeModal('rs_server');
    await settle();
    const banner = document.getElementById('up-diff-banner')!;
    const btn = banner.querySelector('button')!;
    const before = [!!banner.querySelector('span > strong'), btn.textContent].join('|');
    btn.click();
    await settle();
    expect([before, fleet.activeBase, shown('svc-upgrade-modal'), up.upgradeModalSvc, (document.getElementById('up-target-srv-select') as HTMLSelectElement).value].join(' | '))
      .toBe(`true|切到 10.0.0.9:8600 执行升级 → | ${OTHER} | true | rs_server | ${OTHER}`);
  });
  it('目标服务器下拉框选「+ 指定服务器 IP…」：打开连接服务器的框，下拉框回到当前服务器；正忙时不让换', async () => {
    const { ui, up, fleet, el } = open();
    up.openUpgradeModal('backend');
    await settle();
    const sel = el<HTMLSelectElement>('up-target-srv-select');
    sel.value = '__add__';
    sel.dispatchEvent(new Event('change'));
    await settle();
    const add = [ui.isModalOpen('server-modal'), sel.value].join('|');
    ui.hideModal('server-modal');
    fleet.saveServerEntry(OTHER, 'x');
    await settle();
    up.upgradeBusy = true;
    sel.value = OTHER;
    sel.dispatchEvent(new Event('change'));
    await settle();
    expect([add, sel.value || '当前面板', fleet.activeBase || '没换', ui.toasts.map((t) => t.text).pop()].join(' | ')).toBe('true| | 当前面板 | 没换 | 正在传输或升级，完成后再切换目标服务器');
  });
});
