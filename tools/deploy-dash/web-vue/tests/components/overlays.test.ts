// 消息条、确认框、弹窗的焦点与按键、登录框、提示框、弹出层。旧单测没有覆盖这一块（它们直接操作页面），这一组是新加的，
// 对应验收标准 SC-9（弹窗的焦点圈定、焦点归还、Esc 关闭有组件测试）和契约 C4、C9、C10。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import AppPopover from '../../src/components/common/AppPopover.vue';
import AppToast from '../../src/components/common/AppToast.vue';
import AppTooltip from '../../src/components/common/AppTooltip.vue';
import ConfirmModal from '../../src/components/common/ConfirmModal.vue';
import TokenLoginModal from '../../src/modals/TokenLoginModal.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
let sent: { url: string; body: unknown }[];
let answer: (url: string) => unknown;
let clicks: string[];
let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

// 页面上另外摆几个元素：打开弹窗的按钮、置灰的按钮、带提示的文字、一个输入框
const Page = defineComponent({
  setup() {
    return () => [
      h('button', { id: 'opener' }, '打开'),
      h('button', { id: 'grey', 'aria-disabled': 'true', 'data-tip': '现在不能点', onClick: () => clicks.push('grey') }, '置灰的'),
      h('span', { id: 'tipped', 'data-tip': '提示文字' }, '有提示'),
      h('input', { id: 'typing' }),
      h(TokenLoginModal), h(ConfirmModal), h(AppTooltip), h(AppPopover), h(AppToast)
    ];
  }
});
// 弹出层里放的内容：三项
const Menu = defineComponent({
  props: { svc: { type: String, default: '' } },
  setup(props) {
    return () => ['日志', '重启', '停止'].map((t) => h('button', { class: 'pop-item', 'data-svc': props.svc, onClick: () => clicks.push(t) }, t));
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
  history.replaceState(null, '', '/');
  sent = [];
  clicks = [];
  answer = () => json({});
  vi.stubGlobal('fetch', async (url: string, o?: RequestInit) => {
    sent.push({ url, body: o && typeof o.body === 'string' ? JSON.parse(o.body) : null });
    return answer(url);
  });
});
afterEach(() => {
  if (uninstall) uninstall();
  uninstall = null;
  if (page) page.unmount();
  page = null;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  uninstall = ui.installGlobalListeners();
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
  const shown = (id: string) => !el(id).classList.contains('hidden');
  const focus = () => (document.activeElement && document.activeElement.id) || '';
  return { ui, fleet, status, el, shown, focus };
}
const key = (k: string, more: KeyboardEventInit = {}) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...more }));
const tick = async () => { await nextTick(); await nextTick(); };

describe('消息条', () => {
  it('没给种类时按文字判断是不是出错；出错的当作警报读出来，别的当作状态', async () => {
    const { ui } = open();
    ui.toast('保存失败：端口被占');
    ui.toast('已保存');
    ui.toast('升级完成', 'ok');
    ui.toast('磁盘快满了', 'warn');
    await tick();
    const got = [...document.querySelectorAll('#toasts .toast')].map((t) => [t.className, t.getAttribute('role'), t.querySelector('use')!.getAttribute('href'), t.querySelector('.toast-text')!.textContent].join(':'));
    expect(got.join(' | ')).toBe('toast bad:alert:#i-alert:保存失败：端口被占 | toast info:status:#i-info:已保存 | toast ok:status:#i-check:升级完成 | toast warn:status:#i-alert:磁盘快满了');
  });
  it('最多留 4 条，旧的先走', async () => {
    const { ui } = open();
    for (let i = 1; i <= 6; i++) ui.toast('第 ' + i + ' 条', 'info');
    await tick();
    expect([...document.querySelectorAll('#toasts .toast-text')].map((t) => t.textContent).join()).toBe('第 3 条,第 4 条,第 5 条,第 6 条');
  });
  it('出错的留 10 秒，别的留 4.5 秒，指明不自动消失的一直留着', () => {
    vi.useFakeTimers();
    const { ui } = open();
    ui.toast('出错了', 'bad');
    ui.toast('一般消息', 'info');
    ui.toast('一直留着', 'info', { sticky: true });
    const left = () => ui.toasts.map((t) => t.text).join();
    vi.advanceTimersByTime(4400);
    const a = left();
    vi.advanceTimersByTime(200);
    const b = left();
    vi.advanceTimersByTime(5500);
    expect([a, b, left()].join(' | ')).toBe('出错了,一般消息,一直留着 | 出错了,一直留着 | 一直留着');
  });
  it('带操作按钮的：点了执行并收起；点叉只收起', async () => {
    const { ui } = open();
    ui.toast('已停止', 'info', { actionLabel: '撤销', onAction: () => clicks.push('撤销') });
    ui.toast('另一条', 'info');
    await tick();
    const first = document.querySelector('#toasts .toast')!;
    const label = first.querySelector('.btn-sm')!.textContent;
    (first.querySelector('.btn-sm') as HTMLElement).click();
    await tick();
    (document.querySelector('#toasts .toast [aria-label="关闭这条消息"]') as HTMLElement).click();
    await tick();
    expect([label, clicks.join(), document.querySelectorAll('#toasts .toast').length].join('|')).toBe('撤销|撤销|0');
  });
});

describe('确认框', () => {
  it('点确定得到 true，点取消得到 false；标题、正文、按钮文字照给的写', async () => {
    const { ui, el, shown } = open();
    const yes = ui.askConfirm({ title: '全部停止？', body: '会停掉所有服务。', okLabel: '全部停止', cancelLabel: '先不停' });
    await tick();
    const look = [shown('confirm-modal'), el('confirm-modal').getAttribute('role'), el('confirm-title').textContent, el('confirm-body').textContent, el('confirm-ok').textContent, el('confirm-cancel').textContent].join(':');
    el('confirm-ok').click();
    const a = await yes;
    const no = ui.askConfirm({ title: '再问一次' });
    await tick();
    el('confirm-cancel').click();
    await tick();
    expect([look, a, await no, shown('confirm-modal')].join(' | ')).toBe('true:alertdialog:全部停止？:会停掉所有服务。:全部停止:先不停 | true | false | false');
  });
  it('危险操作：确认按钮是红色，打开时焦点在「取消」上；普通的焦点在「确定」上', async () => {
    const { ui, el, focus } = open();
    void ui.askConfirm({ title: '删除？', danger: true });
    await tick();
    const danger = [el('confirm-ok').className, focus()].join(':');
    ui.settleConfirm(false);
    void ui.askConfirm({ title: '保存？' });
    await tick();
    expect([danger, el('confirm-ok').className + ':' + focus()].join(' | ')).toBe('danger-solid:confirm-cancel | primary:confirm-ok');
  });
  it('正文是空的就不占位；只给一句话时这句话是正文，标题和按钮用缺省的', async () => {
    const { ui, el } = open();
    void ui.askConfirm({ title: '只有标题' });
    await tick();
    const empty = el('confirm-body').classList.contains('hidden');
    void ui.askConfirm('只有这一句');
    await tick();
    expect([empty, el('confirm-body').classList.contains('hidden'), el('confirm-title').textContent, el('confirm-body').textContent, el('confirm-ok').textContent, el('confirm-cancel').textContent].join('|')).toBe('true|false|请确认|只有这一句|确定|取消');
  });
  it('上一个还没答又问了一个：上一个当作取消', async () => {
    const { ui } = open();
    const first = ui.askConfirm({ title: '第一个' });
    const second = ui.askConfirm({ title: '第二个' });
    ui.settleConfirm(true);
    expect([await first, await second].join('|')).toBe('false|true');
  });
  it('按 Esc 当作取消', async () => {
    const { ui, shown } = open();
    const p = ui.askConfirm({ title: '删除？' });
    await tick();
    key('Escape');
    await tick();
    expect([await p, shown('confirm-modal')].join('|')).toBe('false|false');
  });
});

describe('弹窗的焦点和按键', () => {
  it('关闭后焦点回到打开它之前的那个元素', async () => {
    const { ui, el, focus } = open();
    el('opener').focus();
    ui.openTokenModal();
    await tick();
    const inside = focus();
    ui.closeTokenModal();
    expect([inside, focus()].join('|')).toBe('login-password|opener');
  });
  it('Tab 在弹窗里打转：最后一个再 Tab 回到第一个，第一个 Shift+Tab 到最后一个；焦点跑到外面时拉回来', async () => {
    const { ui, el } = open();
    ui.openTokenModal();
    await tick();
    const buttons = [...el('token-modal').querySelectorAll('button')];
    const first = buttons[0], last = buttons[buttons.length - 1];
    last.focus();
    key('Tab');
    const wrapped = document.activeElement === first;
    key('Tab', { shiftKey: true });
    const back = document.activeElement === last;
    el('opener').focus();
    key('Tab');
    expect([wrapped, back, document.activeElement === first].join('|')).toBe('true|true|true');
  });
  it('两层弹窗：Esc 只关最上面那一层，焦点回到下面那一层', async () => {
    const { ui, shown, focus } = open();
    ui.openTokenModal();
    await tick();
    void ui.askConfirm({ title: '放弃登录？' });
    await tick();
    key('Escape');
    await tick();
    const afterFirst = [shown('confirm-modal'), shown('token-modal'), focus()].join(':');
    key('Escape');
    await tick();
    expect([afterFirst, shown('token-modal')].join(' | ')).toBe('false:true:login-password | false');
  });
  it('弹窗带着对话框的无障碍属性', () => {
    const { el } = open();
    const attrs = (id: string) => ['role', 'aria-modal', 'aria-labelledby', 'aria-describedby'].map((a) => el(id).getAttribute(a)).join(':');
    expect([attrs('token-modal'), attrs('confirm-modal')].join(' | ')).toBe('dialog:true:token-modal-title: | alertdialog:true:confirm-title:confirm-body');
  });
});

describe('账号登录框', () => {
  it('打开时账号填上次用的、密码清空；已经开着时再要求打开只换提示文字，不清掉正在输的密码', async () => {
    localStorage.setItem('aios_agent_username', 'ops');
    const { ui, el } = open();
    el<HTMLInputElement>('login-password').value = '上次留下的';
    ui.openTokenModal('登录已失效或凭据无效，请重新登录');
    await tick();
    const first = [el<HTMLInputElement>('login-username').value, el<HTMLInputElement>('login-password').value, el('token-err').textContent].join(':');
    el<HTMLInputElement>('login-password').value = '输到一半';
    ui.openTokenModal('请先使用账号密码登录（默认 admin / admin）');
    await tick();
    expect([first, el<HTMLInputElement>('login-password').value + ':' + el('token-err').textContent].join(' | ')).toBe('ops::登录已失效或凭据无效，请重新登录 | 输到一半:请先使用账号密码登录（默认 admin / admin）');
  });
  it('没填密码：不发请求，说明并把焦点放回密码框', async () => {
    const { ui, el, focus } = open();
    ui.openTokenModal();
    await tick();
    el('opener').focus();
    (el('token-modal').querySelector('button.primary') as HTMLElement).click();
    await tick();
    expect([sent.length, el('token-err').textContent, focus()].join('|')).toBe('0|请输入密码（默认 admin）|login-password');
  });
  it('登录不了：框留着，写明原因；输入框的值以页面上的为准——直接改 value、不派发事件，重画以后也不会被改回去', async () => {
    const { ui, el, shown } = open();
    ui.openTokenModal();
    await tick();
    answer = () => json({ message: '账号或密码不对' }, 401);
    el<HTMLInputElement>('login-password').value = 'wrong';
    (el('token-modal').querySelector('button.primary') as HTMLElement).click();
    // 等登录请求的答复走完
    await new Promise((r) => setTimeout(r, 0));
    await tick();
    // 报错文字变了，登录框重画过；走查场景这时直接清空密码框再输入正确的密码
    const failed = [shown('token-modal'), el('token-err').textContent, JSON.stringify(sent[0].body)].join(':');
    el<HTMLInputElement>('login-password').value = '';
    ui.tokenErr = '换一句话，再重画一次';
    await tick();
    const kept = el<HTMLInputElement>('login-password').value;
    el<HTMLInputElement>('login-username').value = ' root ';
    el<HTMLInputElement>('login-password').value = 'right';
    ui.tokenErr = '又重画一次';
    await tick();
    expect([failed, kept, el<HTMLInputElement>('login-username').value + ':' + el<HTMLInputElement>('login-password').value].join(' | '))
      .toBe('true:账号或密码不对:{"username":"admin","password":"wrong"} |  |  root :right');
  });
  it('登录成功：框收起，令牌和账号名存进浏览器，不再标着「需要登录」，状态从头读', async () => {
    vi.useFakeTimers();
    const { ui, status, el, shown } = open();
    status.needsToken = true;
    ui.openTokenModal();
    await tick();
    answer = (url) => (url === '/v1/auth/login' ? json({ token: 'sess-1', username: 'root' }) : new Promise(() => {}));
    el<HTMLInputElement>('login-username').value = 'root';
    el<HTMLInputElement>('login-password').value = 'pw';
    el('login-password').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await vi.advanceTimersByTimeAsync(0);
    // 登录以后从头取数：代理信息、日志（先问一句现在到第几行）、各服务装着的版本、状态、侧栏巡检
    expect([shown('token-modal'), localStorage.getItem('aios_agent_token'), localStorage.getItem('aios_agent_username'), status.needsToken, JSON.stringify(sent[0].body), sent.slice(1).map((s) => s.url).sort().join()].join(' | '))
      .toBe('false | sess-1 | root | false | {"username":"root","password":"pw"} | /v1/info,/v1/logs?source=backend&after=0&max=1&wait=0,/v1/services/versions,/v1/status,/v1/status?summary=1');
    status.needsToken = true;
  });
  it('账号框里按回车跳到密码框', async () => {
    const { ui, el, focus } = open();
    ui.openTokenModal();
    await tick();
    el('login-username').focus();
    el('login-username').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect([focus(), sent.length].join('|')).toBe('login-password|0');
  });
});

describe('提示框', () => {
  it('鼠标停在带 data-tip 的元素上 350 毫秒后出现，文字是它的 data-tip；按下鼠标就收起', async () => {
    vi.useFakeTimers();
    const { el, shown } = open();
    el('tipped').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    await vi.advanceTimersByTimeAsync(300);
    const early = shown('tip');
    await vi.advanceTimersByTimeAsync(100);
    const late = [shown('tip'), el('tip').textContent, el('tip').getAttribute('role')].join(':');
    document.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    await vi.advanceTimersByTimeAsync(0);
    expect([early, late, shown('tip')].join(' | ')).toBe('false | true:提示文字:tooltip | false');
  });
  it('元素的 data-tip 变了跟着换；元素不在页面上了就收起', async () => {
    const { ui, el, shown } = open();
    ui.tipNow(el('tipped'));
    await tick();
    el('tipped').setAttribute('data-tip', '换了一句');
    await tick();
    await tick();
    const changed = el('tip').textContent;
    el('tipped').remove();
    await tick();
    await tick();
    expect([changed, shown('tip')].join('|')).toBe('换了一句|false');
  });
  it('点置灰的按钮：不执行它的点击处理，马上亮出它的提示', async () => {
    const { el, shown } = open();
    const ev = new MouseEvent('click', { bubbles: true, cancelable: true });
    el('grey').dispatchEvent(ev);
    await tick();
    expect([clicks.length, ev.defaultPrevented, shown('tip'), el('tip').textContent].join('|')).toBe('0|true|true|现在不能点');
  });
  it('按 Esc、打开弹窗都会收起提示', async () => {
    const { ui, el, shown } = open();
    ui.tipNow(el('tipped'));
    await tick();
    key('Escape');
    await tick();
    const afterEsc = shown('tip');
    ui.tipNow(el('tipped'));
    await tick();
    ui.openTokenModal();
    await tick();
    expect([afterEsc, shown('tip')].join('|')).toBe('false|false');
  });
});

describe('弹出层', () => {
  it('打开时内容画进 #pop、按钮标成已展开、焦点进到第一项；同一个按钮再点一次是关', async () => {
    const { ui, el, shown } = open();
    ui.popOpen(el('opener'), Menu, { svc: 'rs_server' }, { role: 'menu', align: 'end' });
    await tick();
    const opened = [shown('pop'), el('pop').getAttribute('role'), [...el('pop').querySelectorAll('.pop-item')].map((b) => b.textContent + '@' + b.getAttribute('data-svc')).join(), el('opener').getAttribute('aria-expanded'), document.activeElement === el('pop').querySelector('.pop-item'), ui.popIsOpen()].join(':');
    ui.popOpen(el('opener'), Menu);
    await tick();
    expect([opened, [shown('pop'), el('pop').querySelectorAll('.pop-item').length, el('opener').getAttribute('aria-expanded'), ui.popIsOpen()].join(':')].join(' | '))
      .toBe('true:menu:日志@rs_server,重启@rs_server,停止@rs_server:true:true:true | false:0:false:false');
  });
  it('方向键在各项之间移动焦点；Esc 关掉并把焦点还给按钮，不会连下面的弹窗一起关', async () => {
    const { ui, el, shown, focus } = open();
    ui.openTokenModal();
    await tick();
    const anchor = el('token-modal').querySelector('button.primary') as HTMLElement;
    ui.popOpen(anchor, Menu);
    await tick();
    const at = () => (document.activeElement && document.activeElement.textContent) || '';
    key('ArrowDown');
    const down = at();
    key('ArrowUp');
    key('ArrowUp');
    const up = at();
    key('Escape');
    await tick();
    expect([down, up, shown('pop'), shown('token-modal'), document.activeElement === anchor, focus()].join('|')).toBe('重启|停止|false|true|true|');
  });
  it('点了里面的一项就关；点别处也关；打开它的按钮不在页面上了也关', async () => {
    const { ui, el, shown } = open();
    ui.popOpen(el('opener'), Menu);
    await tick();
    (el('pop').querySelectorAll('.pop-item')[1] as HTMLElement).click();
    await tick();
    const afterItem = [clicks.join(), shown('pop')].join(':');
    ui.popOpen(el('opener'), Menu);
    await tick();
    el('typing').dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    await tick();
    const afterOutside = shown('pop');
    ui.popOpen(el('opener'), Menu);
    await tick();
    el('opener').remove();
    await tick();
    await tick();
    expect([afterItem, afterOutside, shown('pop'), ui.popIsOpen()].join(' | ')).toBe('重启:false | false | false | false');
  });
});

describe('整页的按键和切页', () => {
  it('Ctrl+B 收起或展开侧栏；正在输入框里输入时不算', () => {
    const { ui, el } = open();
    key('b', { ctrlKey: true });
    const a = ui.sidebarCollapsed;
    key('B', { metaKey: true });
    const b = ui.sidebarCollapsed;
    el('typing').focus();
    key('b', { ctrlKey: true });
    expect([a, b, ui.sidebarCollapsed, localStorage.getItem('aios_dash_sidebar_collapsed')].join('|')).toBe('true|false|false|0');
  });
  it('切页：不认识的页名回到概览；进页时调登记的取数函数，已经在这一页再切一次也调', () => {
    const { ui } = open();
    ui.onEnterView('jobs', () => clicks.push('读任务记录'));
    ui.switchView('jobs');
    ui.switchView('jobs');
    const onJobs = ui.curView;
    ui.switchView('no-such-view');
    expect([onJobs, clicks.length, ui.curView].join('|')).toBe('jobs|2|overview');
  });
  it('还没做的入口：点了有交代，不是没反应', () => {
    const { ui } = open();
    ui.notYet('M4', '创建站点');
    expect(ui.toasts.map((t) => t.kind + '|' + t.text).join()).toBe('info|「创建站点」在新页面里还没做（M4）');
  });
  it('切换以前占位入口都接上了：src/ 里除了定义，没有地方再调 notYet', () => {
    // M1 时通向弹窗的入口先接到 notYet，M4 起都接上了真的弹窗（tasks.md T405）；M6 收口时查一遍（T602）
    const src = path.join(__dirname, '..', '..', 'src');
    const files = (dir: string): string[] => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? files(path.join(dir, e.name)) : [path.join(dir, e.name)]));
    const all = files(src).filter((f) => /\.(ts|vue|js)$/.test(f));
    const calls: string[] = [];
    for (const f of all) {
      fs.readFileSync(f, 'utf8').split('\n').forEach((line, i) => {
        if (/\bnotYet\s*\(/.test(line) && !/function notYet\(/.test(line)) calls.push(path.basename(f) + ':' + (i + 1));
      });
    }
    expect(all.length > 10 ? calls.join(' ') : '源码没读全').toBe('');
  });
});
