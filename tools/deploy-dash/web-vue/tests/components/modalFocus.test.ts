// 8 个弹窗逐个查焦点圈定、焦点归还、Esc 关闭（验收标准 SC-9，契约 C9）。
// 都用 uiStore.showModal 打开：各弹窗自己的打开函数最后都落到它，带预填和起始焦点的那些打开路径在各自的用例文件里
// （overlays、serverModals、createSite、upgrade、collabWizard）。这里看的是每个弹窗登记的「按 Esc 怎么关」真能把自己收起、
// 焦点还给打开它的按钮，以及 Tab 在每个弹窗里都打转。
// happy-dom 里按 Tab 不会自己挪焦点，只查边上的几种：最后一个再 Tab、第一个 Shift+Tab、焦点在框外时 Tab。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import ConfirmModal from '../../src/components/common/ConfirmModal.vue';
import { focusables } from '../../src/domain/core.js';
import CollabOpModal from '../../src/modals/CollabOpModal.vue';
import CreateSiteModal from '../../src/modals/CreateSiteModal.vue';
import ImportSitesModal from '../../src/modals/ImportSitesModal.vue';
import ServerConnectModal from '../../src/modals/ServerConnectModal.vue';
import ShareSitesModal from '../../src/modals/ShareSitesModal.vue';
import TokenLoginModal from '../../src/modals/TokenLoginModal.vue';
import UpgradeModal from '../../src/modals/UpgradeModal.vue';
import { useCollabStore } from '../../src/stores/collabStore';
import { useUiStore } from '../../src/stores/uiStore';

// 旧页面 b-body.html 里的 8 个弹窗，顺序和 App.vue 一样；第三列是对话框的角色
const MODALS: [string, string, string][] = [
  ['site-modal', '创建站点', 'dialog'],
  ['svc-upgrade-modal', '版本与升级', 'dialog'],
  ['server-modal', '连接服务器', 'dialog'],
  ['site-share-modal', '分享站点', 'dialog'],
  ['site-import-modal', '导入站点', 'dialog'],
  ['token-modal', '账号登录', 'dialog'],
  ['collab-op-modal', '协同组操作', 'dialog'],
  ['confirm-modal', '确认框', 'alertdialog']
];
// 协同组操作框空着打开时只有「取消」一个能聚焦的元素，绕不绕看不出来；按「移出成员」那一块打开，多一个勾选框
const prepare: Record<string, () => void> = {
  'collab-op-modal': () => {
    const collab = useCollabStore();
    collab.s.opKind = 'remove';
    collab.render();
  }
};

let page: VueWrapper | null = null;
let uninstall: (() => void) | null = null;

// 一个打开弹窗的按钮，加上全部 8 个弹窗
const Page = defineComponent({
  setup() {
    return () => [
      h('button', { id: 'opener' }, '打开'),
      h(CreateSiteModal), h(UpgradeModal), h(ServerConnectModal), h(ShareSitesModal), h(ImportSitesModal),
      h(TokenLoginModal), h(CollabOpModal), h(ConfirmModal)
    ];
  }
});

beforeAll(() => {
  // 测试用的页面不做排版，offsetParent 永远是空的；页面代码（含 focusables）靠它判断元素看不看得见。这里按 .hidden 类来答
  Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
    configurable: true,
    get(this: HTMLElement) { return this.closest('.hidden') ? null : document.body; }
  });
});
beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal('fetch', async () => ({ status: 200, ok: true, text: async () => '{}', json: async () => ({}) }));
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
  uninstall = ui.installGlobalListeners();
  page = mount(Page, { global: { plugins: [pinia] }, attachTo: document.body });
  return ui;
}
const key = (k: string, more: KeyboardEventInit = {}) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...more }));
const tick = async () => { await nextTick(); await nextTick(); };

describe('8 个弹窗的焦点和 Esc', () => {
  it.each(MODALS)('%s（%s）：对话框属性齐全；打开以后焦点进到框里，Tab 在框里打转；按 Esc 关掉，焦点回到打开它的按钮', async (id, _name, role) => {
    const ui = open();
    const m = document.getElementById(id) as HTMLElement;
    const opener = document.getElementById('opener') as HTMLElement;
    const label = m.getAttribute('aria-labelledby') || '';
    const attrs = [m.getAttribute('role'), m.getAttribute('aria-modal'), !!label && !!document.getElementById(label)].join(':');
    if (prepare[id]) prepare[id]();
    opener.focus();
    ui.showModal(id);
    await tick();
    const shown = !m.classList.contains('hidden');
    const inside = m.contains(document.activeElement);
    const f = focusables(m) as HTMLElement[];
    const first = f[0], last = f[f.length - 1];
    // 最后一个再 Tab 回到第一个，第一个 Shift+Tab 到最后一个，焦点跑到框外时 Tab 拉回第一个
    last.focus();
    key('Tab');
    const wrapped = document.activeElement === first;
    key('Tab', { shiftKey: true });
    const back = document.activeElement === last;
    opener.focus();
    key('Tab');
    const pulled = document.activeElement === first;
    key('Escape');
    await tick();
    const closed = m.classList.contains('hidden') && !ui.isModalOpen(id);
    const returned = document.activeElement === opener;
    // 至少两个能聚焦的元素，打转才看得出来
    expect([attrs, shown, inside, f.length >= 2, wrapped, back, pulled, closed, returned].join('|'))
      .toBe(`${role}:true:true|true|true|true|true|true|true|true|true`);
  });
});
