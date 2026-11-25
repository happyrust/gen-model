// 连接服务器、分享、导入三个弹窗的组件用例：弹窗的角色和标题、打开时的焦点、焦点圈定、Esc 关闭、关闭后焦点归还（验收标准 SC-9），
// 输入框的值以页面上的为准（契约 C10），清单标记里的 checked 属性和旧页面一样，别人给的名字只当文字显示。
// 流程本身（发什么请求、存什么）的用例在 tests/stores/fleetShare.test.ts。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import AppToast from '../../src/components/common/AppToast.vue';
import ConfirmModal from '../../src/components/common/ConfirmModal.vue';
import ImportSitesModal from '../../src/modals/ImportSitesModal.vue';
import ServerConnectModal from '../../src/modals/ServerConnectModal.vue';
import ShareSitesModal from '../../src/modals/ShareSitesModal.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';

const OTHER = 'http://10.0.0.9:8600';
const INFO = { schema: 1, name: 'plant-stack', agent_version: '0.1.6', stack_version: '0.4.0', backend: '模拟数据', listen: '127.0.0.1:8600', lan_ips: ['192.0.2.10', '198.51.100.7'] };
type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
let hold: Promise<void> | null;
let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

const Page = defineComponent({
  setup() {
    return () => [h('button', { id: 'opener' }, '打开'), h(ServerConnectModal), h(ShareSitesModal), h(ImportSitesModal), h(ConfirmModal), h(AppToast)];
  }
});

beforeAll(() => {
  // 测试用的页面不做排版，offsetParent 永远是空的；页面代码靠它判断元素看不看得见。这里按 .hidden 类来答
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) { return this.closest('.hidden') ? null : document.body; }
  });
});
beforeEach(() => {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 'tok-self');
  history.replaceState(null, '', '/');
  hold = null;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    if (hold) await hold;
    const auth = ((o.headers || {}) as Record<string, string>)['Authorization'] || '';
    const p = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    if (p === '/v1/ping') return json({ agent: 'deploy-dash-agent', schema: 1, agent_version: '0.1.6' });
    if (p === '/v1/auth/login') return JSON.parse(String(o.body)).password === 'admin' ? json({ token: 'tok-new', username: 'admin' }) : json({ message: '账号或密码不对' }, 401);
    if (!auth) return json({}, 401);
    if (p === '/v1/info') return json(INFO);
    return json({ schema: 1, services: [] });
  });
});
afterEach(() => {
  if (uninstall) uninstall();
  uninstall = null;
  if (page) page.unmount();
  page = null;
  vi.unstubAllGlobals();
});

function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const fleet = useFleetStore();
  uninstall = ui.installGlobalListeners();
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const val = (id: string) => el<HTMLInputElement>(id).value;
  const shown = (id: string) => !el(id).classList.contains('hidden');
  const focus = () => (document.activeElement && document.activeElement.id) || '';
  return { ui, fleet, el, val, shown, focus };
}
const key = (k: string, more: KeyboardEventInit = {}) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...more }));
const tick = async () => { await nextTick(); await nextTick(); };
const settle = async () => { for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0)); await nextTick(); };
const type = (input: HTMLInputElement | HTMLTextAreaElement, text: string) => { input.value = text; input.dispatchEvent(new Event('input', { bubbles: true })); };

describe('三个弹窗的外框', () => {
  it('常驻页面、缺省收着；role=dialog、aria-modal，标题由 aria-labelledby 指明', () => {
    const { el } = open();
    const got = ['server-modal', 'site-share-modal', 'site-import-modal'].map((id) => {
      const m = el(id);
      const title = el(m.getAttribute('aria-labelledby') || '');
      return [id, m.classList.contains('hidden'), m.getAttribute('role'), m.getAttribute('aria-modal'), title && title.textContent].join(':');
    });
    expect(got.join(' | ')).toBe('server-modal:true:dialog:true:连到另一台服务器 | site-share-modal:true:dialog:true:分享服务器站点配置 | site-import-modal:true:dialog:true:快速同步 / 导入服务器站点');
  });
});

describe('连接服务器的框', () => {
  it('打开：地址、备注名、账号写进输入框，密码清空，焦点落在地址框；按 Esc 关掉，焦点回到打开它的按钮', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
    const { fleet, el, val, shown, focus } = open();
    el<HTMLInputElement>('server-password').value = '上次留下的';
    el('opener').focus();
    fleet.openEditServerModal(OTHER);
    await tick();
    const opened = [shown('server-modal'), val('server-host'), val('server-name'), val('server-username'), val('server-password'), focus(), shown('btn-server-to-import'), el('server-modal-title').textContent, el('btn-server-submit').textContent].join('|');
    key('Escape');
    await tick();
    expect(opened + ' # ' + [shown('server-modal'), focus()].join('|')).toBe('true|10.0.0.9:8600|二号机|admin||server-host|false|编辑服务器|保存 # false|opener');
  });
  it('账号框标记里带着 value="admin"（和旧页面的标记一样）', () => {
    const { el } = open();
    expect([el('server-username').getAttribute('value'), el<HTMLInputElement>('server-username').value].join('|')).toBe('admin|admin');
  });
  it('Tab 在框里转圈：从最后一个回到第一个，Shift+Tab 反过来', async () => {
    const { fleet, el, focus } = open();
    fleet.promptAddServer();
    await tick();
    el('btn-server-submit').focus();
    key('Tab');
    const fwd = focus();
    key('Tab', { shiftKey: true });
    expect(fwd + '|' + focus()).toBe('btn-server-to-import|btn-server-submit');
  });
  it('输入框的值以页面上的为准：直接改值、不派发事件，「测试连接」用的就是页面上的值；在密码框按回车就是「连接」', async () => {
    const { fleet, el, shown } = open();
    fleet.promptAddServer();
    await tick();
    el<HTMLInputElement>('server-host').value = '10.0.0.9';
    el<HTMLInputElement>('server-name').value = '二号机';
    el<HTMLInputElement>('server-password').value = 'admin';
    el('btn-server-test').click();
    await settle();
    const msg = el('server-test-msg');
    const tested = [msg.className, (msg.textContent || '').replace(/\d+ ms$/, 'N ms')].join('|');
    el('server-password').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await settle();
    const s = JSON.parse(localStorage.getItem('aios_dash_servers') || '[]');
    expect(tested + ' # ' + [shown('server-modal'), s.map((x: { base: string; name: string; token: string }) => [x.base, x.name, x.token].join(',')).join(), fleet.activeBase].join('|'))
      .toBe(`field-msg ok|✓ 连接成功 · 代理 0.1.6 · 站点 plant-stack · stack 0.4.0 · 模拟数据 · N ms # false|${OTHER},二号机,tok-new|${OTHER}`);
  });
  it('地址空着点「测试连接」：红字说先填地址，焦点回到地址框；「粘贴分享链接导入…」只在新建时出现', async () => {
    const { fleet, el, shown, focus } = open();
    fleet.promptAddServer();
    await tick();
    el('btn-server-test').focus();
    el('btn-server-test').click();
    await tick();
    expect([el('server-err').textContent, el('server-err').getAttribute('role'), focus(), shown('btn-server-to-import')].join('|')).toBe('先填地址|alert|server-host|true');
  });
  it('测试还没做完：「测试连接」灰着，提示正在测试；做完恢复', async () => {
    const { fleet, el } = open();
    let release: () => void = () => {};
    hold = new Promise<void>((r) => { release = r; });
    fleet.promptAddServer();
    await tick();
    el<HTMLInputElement>('server-host').value = '10.0.0.9';
    el('btn-server-test').click();
    await tick();
    const busy = [el<HTMLButtonElement>('btn-server-test').disabled, el('server-test-msg').textContent].join('|');
    release();
    hold = null;
    await settle();
    expect(busy + ' # ' + el<HTMLButtonElement>('btn-server-test').disabled).toBe('true|正在测试连接（/v1/ping + /v1/info）… # false');
  });
});

describe('导入框', () => {
  it('粘贴两行地址出预览：勾着的行标记里带 checked 属性、没勾的不带；点勾选框改导入按钮上的台数（属性照旧留着画出来时的样子）；探测结果写进每一行', async () => {
    const { fleet, el, shown } = open();
    fleet.openImportSitesModal();
    await tick();
    type(el<HTMLTextAreaElement>('site-import-input'), 'http://10.0.0.5:8600\n' + OTHER);
    await settle();
    const boxes = () => [...document.querySelectorAll<HTMLInputElement>('#site-import-preview input[data-imp-idx]')];
    const before = [boxes().map((b) => b.hasAttribute('checked') + '/' + b.checked).join(), el('btn-site-import-confirm').textContent, shown('site-import-preview'), shown('btn-import-reprobe')].join('|');
    boxes()[0].click();
    await tick();
    const after = [boxes().map((b) => b.hasAttribute('checked') + '/' + b.checked).join(), el('btn-site-import-confirm').textContent].join('|');
    const probes = [el('imp-probe-0').className + ':' + el('imp-probe-0').textContent, el('imp-probe-1').className + ':' + el('imp-probe-1').textContent].join(' / ');
    expect([before, after, probes].join(' # '))
      .toBe('false/false,true/true|导入选中站点（1 台）|true|true # false/true,true/true|导入选中站点（2 台） # share-probe ok:✓ 在线 · 站点 plant-stack · 代理 v0.1.6 / share-probe warn:代理在线（v0.1.6）· 需访问令牌');
  });
  it('一台都没勾：导入按钮灰着；「导入后立即切换」标记里带 checked，取消以后导入不切换，下次打开还是取消的', async () => {
    const { fleet, el } = open();
    fleet.openImportSitesModal();
    await tick();
    const empty = [el<HTMLButtonElement>('btn-site-import-confirm').disabled, el('site-import-switch').hasAttribute('checked')].join('|');
    type(el<HTMLTextAreaElement>('site-import-input'), OTHER);
    await tick();
    el('site-import-switch').click();
    el('btn-site-import-confirm').click();
    await tick();
    fleet.openImportSitesModal();
    await tick();
    expect(empty + ' # ' + [fleet.activeBase, JSON.parse(localStorage.getItem('aios_dash_servers') || '[]').length, el<HTMLInputElement>('site-import-switch').checked].join('|')).toBe('true|true # |1|false');
  });
  it('地址栏带来的分享内容：输入框只写一句来历并整句选中，焦点在输入框，预览直接出来', async () => {
    const { fleet, el, focus } = open();
    fleet.openImportSitesModal('', { ok: true, sites: [{ base: OTHER, name: '四号机', note: '', token: '' }], active: OTHER });
    await settle();
    const t = el<HTMLTextAreaElement>('site-import-input');
    expect([t.value, t.selectionStart, t.selectionEnd === t.value.length, focus(), document.querySelectorAll('#site-import-preview .share-row').length].join('|'))
      .toBe('（来自打开的分享链接，共 1 台站点，地址栏密文已自动擦除）|0|true|site-import-input|1');
  });
  it('分享内容里的名字和备注只当文字显示，不当成标记', async () => {
    const { fleet } = open();
    const evil = '<img src=x onerror=alert(1)>';
    fleet.openImportSitesModal('', { ok: true, sites: [{ base: OTHER, name: evil, note: '<b>备注</b>', token: '' }], active: OTHER });
    await tick();
    const row = document.querySelector('#site-import-preview .share-row')!;
    expect([row.querySelector('.share-row-title span')!.textContent, row.querySelector('.share-row-sub')!.textContent, row.querySelectorAll('img, b').length].join('|'))
      .toBe(`${evil}|${OTHER} · <b>备注</b>|0`);
  });
  it('「手动填单台 IP…」：导入框关掉、连接框打开，焦点在地址框；再关掉连接框，焦点回到最初打开导入框的按钮', async () => {
    const { fleet, el, shown, focus } = open();
    el('opener').focus();
    fleet.openImportSitesModal();
    await tick();
    (document.querySelector('#site-import-modal .modal-head-tools .btn-sm') as HTMLElement).click();
    await tick();
    const mid = [shown('site-import-modal'), shown('server-modal'), focus()].join('|');
    key('Escape');
    await tick();
    expect(mid + ' # ' + focus()).toBe('false|true|server-host # opener');
  });
});

describe('分享框', () => {
  it('打开：清单按勾选画出（勾着的带 checked 属性），「包含访问令牌」带 checked 属性；取消它，提醒换成一行普通说明', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-other-1234', name: '二号机', note: '' }]));
    const { fleet, el, shown } = open();
    await fleet.openShareSitesModal();
    await tick();
    const rows = [...document.querySelectorAll<HTMLInputElement>('#share-site-list input[data-share-key]')].map((b) => b.dataset.shareKey + ':' + b.hasAttribute('checked'));
    const note = el('share-sec-note');
    const before = [rows.join(), shown('site-share-modal'), el('share-with-token').hasAttribute('checked'), note.className, !!note.querySelector('svg')].join('|');
    el('share-with-token').click();
    await tick();
    expect(before + ' # ' + [note.className, note.textContent, note.querySelector('svg')].join('|'))
      .toBe(`__self__:false,${OTHER}:true|true|true|cfg-alert|true # field-msg|当前未包含访问令牌：客户机导入后可看到站点地址与名称，执行操作前需单独填入令牌。|`);
  });
  it('客户机面板入口：标记里带着缺省值；改了它（input 事件），链接跟着换', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: '', name: '', note: '' }]));
    const { fleet, el, val } = open();
    await fleet.openShareSitesModal();
    const attr = el('share-client-origin').getAttribute('value');
    type(el<HTMLInputElement>('share-client-origin'), '192.0.2.99:8600');
    await tick();
    expect(attr + ' | ' + val('share-link-out').split('#')[0]).toBe('http://127.0.0.1:8600 | http://192.0.2.99:8600/');
  });
  it('复制不了：链接框换成要复制的口令并整段选中，焦点在链接框', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: '', name: '', note: '' }]));
    vi.stubGlobal('navigator', { clipboard: { writeText: async () => { throw new Error('denied'); } } });
    const doc = document as unknown as { execCommand?: unknown };
    const prevExec = doc.execCommand;
    Object.defineProperty(document, 'execCommand', { configurable: true, writable: true, value: () => false });
    const { fleet, el, focus } = open();
    await fleet.openShareSitesModal();
    el('btn-copy-share-code').click();
    await settle();
    if (prevExec === undefined) delete doc.execCommand; else Object.defineProperty(document, 'execCommand', { configurable: true, writable: true, value: prevExec });
    const out = el<HTMLInputElement>('share-link-out');
    expect([out.value.slice(0, 12), out.selectionStart, out.selectionEnd === out.value.length, focus()].join('|')).toBe('aios-site://|0|true|share-link-out');
  });
  describe('页面从本机回环地址打开', () => {
    const happy = (window as unknown as { happyDOM: { setURL: (u: string) => void } }).happyDOM;
    beforeEach(() => happy.setURL('http://127.0.0.1:8600/'));
    afterEach(() => happy.setURL('http://10.0.0.5:8600/'));
    it('勾了本页这台：问局域网地址的那一块出来，地址框填好第一个；点下面列的另一个，填进地址框，链接跟着换', async () => {
      const { fleet, el, val, shown } = open();
      fleet.agentInfo = INFO;
      await fleet.openShareSitesModal();
      await tick();
      const chips = [...document.querySelectorAll<HTMLElement>('#share-lan-chips [data-lan-host]')];
      const before = [shown('share-loopback-box'), val('share-self-host'), chips.map((c) => c.textContent).join(), shown('share-listen-warn')].join('|');
      chips[1].click();
      await tick();
      expect(before + ' # ' + [val('share-self-host'), val('share-link-out').length > 30].join('|'))
        .toBe('true|192.0.2.10:8600|192.0.2.10:8600,198.51.100.7:8600|true # 198.51.100.7:8600|true');
    });
  });
});
