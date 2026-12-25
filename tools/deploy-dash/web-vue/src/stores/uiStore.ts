// 界面层的公共状态，接替旧分片 c1-core.js 里的 Tip、Pop、toast、showModal/hideModal、askConfirm、主题切换，
// c0-servers.js 里的侧栏折叠，c3-actions.js 里的 switchView。
// 提示框 #tip、弹出层 #pop、消息栈 #toasts 全页各只有一个（契约 C4），所以它们的状态放在这里，由 common/ 下的三个组件画出来。
import { defineStore } from 'pinia';
import { markRaw, nextTick, reactive, ref, shallowRef, type Component } from 'vue';
import { focusables } from '../domain/core.js';
import { copyText } from '../services/clipboard';
import { SIDEBAR_KEY, THEME_KEY } from './storageKeys';

export const VIEWS = ['overview', 'wizard', 'queue', 'dbnums', 'rooms', 'project', 'collab', 'data', 'meta-rules', 'rule-check', 'config', 'jobs', 'history-archive'] as const;
export type ViewName = (typeof VIEWS)[number];

export type ToastKind = 'info' | 'ok' | 'warn' | 'bad';
export interface ToastOptions {
  actionLabel?: string;
  onAction?: () => void;
  /** 不自动消失 */
  sticky?: boolean;
}
export interface ToastItem {
  id: number;
  kind: ToastKind;
  text: string;
  actionLabel: string;
  onAction: (() => void) | null;
}

export interface ConfirmOptions {
  title?: string;
  body?: string;
  okLabel?: string;
  cancelLabel?: string;
  /** 危险操作：确认按钮用红色，打开时焦点落在「取消」上 */
  danger?: boolean;
}

export interface PopOptions {
  role?: string;
  /** end：右边缘和按钮对齐 */
  align?: 'end' | '';
}

const closestOf = (target: EventTarget | null, sel: string): Element | null => {
  const el = target as Element | null;
  return el && el.closest ? el.closest(sel) : null;
};

export const useUiStore = defineStore('ui', () => {
  // =========================================================================
  // 当前视图
  // =========================================================================
  const curView = ref<ViewName>('overview');
  // 面板教学直接使用房间页和设计库页，由部署 store 统一刷新，避免进页时重复取数。
  const panelGuide = ref(false);
  function showPanelGuide(view: 'rooms' | 'dbnums' | 'meta-rules'): void {
    panelGuide.value = true;
    curView.value = view;
    if (view === 'meta-rules') viewEnter.get(view)?.();
  }
  // 各视图的 store 在这里登记「进页时取数」。和旧实现一样，每次切到这一页都调，已经在这一页时再点一次也调
  const viewEnter = new Map<ViewName, () => void>();
  function onEnterView(name: ViewName, fn: () => void): void {
    viewEnter.set(name, fn);
  }
  function switchView(name: string): void {
    const next: ViewName = (VIEWS as readonly string[]).includes(name) ? (name as ViewName) : 'overview';
    panelGuide.value = false;
    curView.value = next;
    const enter = viewEnter.get(next);
    if (enter) enter();
  }
  // 服务菜单里的「设置…」和问题清单里的「看后端设置」：切到设置页，下一帧定位到这个服务的那一组。
  // 怎么定位由设置页登记（M3 接上）；还没登记时只切页
  let gotoCfgGroup: ((svc: string) => void) | null = null;
  function onGotoConfigGroup(fn: (svc: string) => void): void {
    gotoCfgGroup = fn;
  }
  function openServiceConfig(svc: string): void {
    if (curView.value !== 'config') switchView('config');
    requestAnimationFrame(() => { if (gotoCfgGroup) gotoCfgGroup(svc); });
  }

  // =========================================================================
  // 深浅色（缺省浅色，选过的记在浏览器里）。html 上的 dark 类由 index.html 头部那段脚本在首次绘制前加好（契约 C8）
  // =========================================================================
  const dark = ref(document.documentElement.classList.contains('dark'));
  function toggleTheme(): void {
    const isDark = document.documentElement.classList.toggle('dark');
    localStorage.setItem(THEME_KEY, isDark ? 'dark' : 'light');
    dark.value = isDark;
  }

  // =========================================================================
  // 侧栏折叠
  // =========================================================================
  const sidebarCollapsed = ref(localStorage.getItem(SIDEBAR_KEY) === '1');
  function toggleSidebar(): void {
    sidebarCollapsed.value = !sidebarCollapsed.value;
    localStorage.setItem(SIDEBAR_KEY, sidebarCollapsed.value ? '1' : '0');
  }

  // =========================================================================
  // 每秒跳一次的时刻：页面上「几秒前」「状态过期」这类随时间变的内容依赖它重算（旧实现是每秒整页重画一遍）
  // =========================================================================
  const now = ref(Date.now());
  function tick(): void {
    now.value = Date.now();
  }

  // =========================================================================
  // 消息条：代替 alert。kind 不给就按文字判断是不是出错
  // =========================================================================
  const toasts = ref<ToastItem[]>([]);
  let toastSeq = 0;
  function removeToast(id: number): void {
    const i = toasts.value.findIndex((t) => t.id === id);
    if (i >= 0) toasts.value.splice(i, 1);
  }
  function toast(msg: unknown, kind?: ToastKind | '', opts?: ToastOptions): { remove: () => void } {
    const text = String(msg == null ? '' : msg);
    const k: ToastKind = kind || (/失败|错误|出错|超时|异常|没有|没做成|无法/.test(text) ? 'bad' : 'info');
    const id = ++toastSeq;
    toasts.value.push({ id, kind: k, text, actionLabel: (opts && opts.actionLabel) || '', onAction: (opts && opts.onAction) || null });
    while (toasts.value.length > 4) toasts.value.shift();
    const ttl = opts && opts.sticky ? 0 : (k === 'bad' ? 10000 : 4500);
    if (ttl) setTimeout(() => removeToast(id), ttl);
    return { remove: () => removeToast(id) };
  }
  /** 这个入口对应的功能要到后面的里程碑才做。M6 切换之前源码里不能再有对它的调用 */
  function notYet(milestone: string, what: string): void {
    toast(`「${what}」在新页面里还没做（${milestone}）`, 'info');
  }
  async function copy(text: unknown, okMsg = '已复制到剪贴板'): Promise<boolean> {
    const ok = await copyText(text);
    if (ok) toast(okMsg, 'ok');
    else toast('复制不了：浏览器不让写剪贴板，请手动选中复制', 'warn');
    return ok;
  }

  // =========================================================================
  // 提示框：全页只有这一套（data-tip），鼠标停留和键盘焦点都会出
  // =========================================================================
  const tip = reactive({ visible: false, text: '', left: 0, top: 0 });
  let tipCur: Element | null = null;
  let tipTimer: ReturnType<typeof setTimeout> | undefined;
  const tipBox = () => document.getElementById('tip');
  function tipPlace(t: Element): void {
    const b = tipBox();
    if (!b) return;
    const r = t.getBoundingClientRect();
    const w = b.offsetWidth, h = b.offsetHeight;
    let top = r.top - h - 8;
    if (top < 8) top = Math.min(window.innerHeight - h - 8, r.bottom + 8);
    let left = r.left + r.width / 2 - w / 2;
    left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
    tip.left = Math.round(left);
    tip.top = Math.round(Math.max(8, top));
  }
  function tipShow(t: Element): void {
    const text = t.getAttribute('data-tip');
    if (!text) return;
    tip.text = text;
    tip.visible = true;
    // 文字画出来以后才量得到宽高；这一步在浏览器绘制之前做完，不会先在旧位置闪一下
    void nextTick(() => { if (tipCur === t && tip.visible) tipPlace(t); });
  }
  function tipHide(): void {
    clearTimeout(tipTimer);
    tipTimer = undefined;
    tipCur = null;
    tip.visible = false;
    watchAnchors();
  }
  function tipArm(t: Element | null, delay: number): void {
    tipHide();
    if (!t) return;
    tipCur = t;
    watchAnchors();
    tipTimer = setTimeout(() => { if (tipCur === t && document.contains(t)) tipShow(t); }, delay);
  }
  /** 马上亮出这个元素的提示（点了置灰的按钮时用） */
  function tipNow(t: Element | null): void {
    tipHide();
    if (t) {
      tipCur = t;
      watchAnchors();
      tipShow(t);
    }
  }
  /** 正显示着的提示跟上页面的变化：元素没了就收起，文字变了就换 */
  function tipSync(): void {
    if (!tipCur) return;
    if (!document.contains(tipCur)) { tipHide(); return; }
    if (!tip.visible) return;
    const text = tipCur.getAttribute('data-tip');
    if (!text) tipHide();
    else if (tip.text !== text) {
      tip.text = text;
      const t = tipCur;
      void nextTick(() => { if (tipCur === t && tip.visible) tipPlace(t); });
    }
  }

  // =========================================================================
  // 弹出层：行菜单、问题列表、失败列表、通知列表都用它。旧实现往里塞 HTML 字符串，现在塞一个组件
  // =========================================================================
  const pop = reactive({ open: false, role: '', left: 0, top: 0, props: {} as Record<string, unknown> });
  const popView = shallowRef<Component | null>(null);
  let popAnchor: HTMLElement | null = null;
  const popBox = () => document.getElementById('pop');
  function popShut(): void {
    pop.open = false;
    popView.value = null;
    pop.props = {};
  }
  function popClose(refocus: boolean): void {
    if (!popAnchor) return;
    const a = popAnchor;
    popAnchor = null;
    popShut();
    watchAnchors();
    a.setAttribute('aria-expanded', 'false');
    if (refocus && document.contains(a)) a.focus();
  }
  /** 在按钮 a 下面打开弹出层，内容是组件 view。同一个按钮再点一次是关掉 */
  function popOpen(a: HTMLElement, view: Component, props?: Record<string, unknown>, opts?: PopOptions): void {
    if (popAnchor === a) { popClose(false); return; }
    popClose(false);
    tipHide();
    popView.value = markRaw(view);
    pop.props = props || {};
    pop.role = (opts && opts.role) || '';
    pop.open = true;
    popAnchor = a;
    watchAnchors();
    a.setAttribute('aria-expanded', 'true');
    void nextTick(() => {
      const b = popBox();
      if (!b || popAnchor !== a) return;
      const r = a.getBoundingClientRect(), w = b.offsetWidth, h = b.offsetHeight;
      let left = opts && opts.align === 'end' ? r.right - w : r.left;
      left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
      let top = r.bottom + 4;
      if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 4);
      pop.left = Math.round(left);
      pop.top = Math.round(top);
      const first = b.querySelector<HTMLElement>('button, a[href]');
      if (first) first.focus();
    });
  }
  const popIsOpen = (): boolean => !!popAnchor;
  /** 打开弹出层的那个按钮已经不在页面上了：收起 */
  function popSync(): void {
    if (popAnchor && !document.contains(popAnchor)) {
      popAnchor = null;
      popShut();
      watchAnchors();
    }
  }

  // 旧实现在每次重画之后调 Tip.sync()、Pop.sync()。现在页面由框架按需更新，没有「每次重画之后」这个时刻，
  // 改为：提示或弹出层挂着某个元素的时候，盯着页面的变化，有变化就对一遍。不挂的时候不盯
  let anchorWatch: MutationObserver | null = null;
  function watchAnchors(): void {
    const need = !!(tipCur || popAnchor);
    if (need && !anchorWatch && typeof MutationObserver !== 'undefined') {
      anchorWatch = new MutationObserver(() => { tipSync(); popSync(); });
      anchorWatch.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-tip'] });
    } else if (!need && anchorWatch) {
      anchorWatch.disconnect();
      anchorWatch = null;
    }
  }

  // =========================================================================
  // 弹窗：常驻页面，用 .hidden 切换（方案 D6）。这里管层叠顺序、打开时的焦点、关闭后焦点归还（契约 C9）
  // =========================================================================
  const modalStack = ref<string[]>([]);
  const modalBack = new Map<string, Element | null>();
  const modalClosers = new Map<string, () => void>();
  const isModalOpen = (id: string): boolean => modalStack.value.includes(id);
  /** 弹窗组件登记自己的「关闭」做法，按 Esc 时调。没登记的直接收起 */
  function registerModal(id: string, close: () => void): void {
    modalClosers.set(id, close);
  }
  function unregisterModal(id: string): void {
    modalClosers.delete(id);
  }
  function showModal(id: string, focusSel?: string): void {
    tipHide();
    popClose(false);
    if (!modalStack.value.includes(id)) {
      modalBack.set(id, document.activeElement);
      modalStack.value.push(id);
    }
    // 弹窗显示出来以后才能落焦点
    void nextTick(() => {
      const m = document.getElementById(id);
      if (!m || !modalStack.value.includes(id)) return;
      const target = (focusSel && m.querySelector<HTMLElement>(focusSel)) || focusables(m.querySelector('.modal-body') || m)[0] || focusables(m)[0];
      if (target) target.focus();
    });
  }
  function hideModal(id: string): void {
    const i = modalStack.value.lastIndexOf(id);
    if (i < 0) return;
    modalStack.value.splice(i, 1);
    const back = modalBack.get(id) as HTMLElement | null | undefined;
    modalBack.delete(id);
    if (back && document.contains(back) && typeof back.focus === 'function') back.focus();
  }
  function onModalKeydown(e: KeyboardEvent): void {
    if (!modalStack.value.length) return;
    const id = modalStack.value[modalStack.value.length - 1];
    const m = document.getElementById(id);
    if (!m) return;
    if (e.key === 'Escape') {
      if (popIsOpen()) return;
      e.preventDefault();
      const close = modalClosers.get(id);
      if (close) close(); else hideModal(id);
    } else if (e.key === 'Tab') {
      const f: HTMLElement[] = focusables(m);
      if (!f.length) return;
      const first = f[0], last = f[f.length - 1], a = document.activeElement;
      if (!m.contains(a)) { e.preventDefault(); first.focus(); }
      else if (e.shiftKey && a === first) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && a === last) { e.preventDefault(); first.focus(); }
    }
  }

  // =========================================================================
  // 确认框
  // =========================================================================
  const confirmBox = reactive({ title: '请确认', body: '', okLabel: '确定', cancelLabel: '取消', danger: false });
  let confirmResolve: ((v: boolean) => void) | null = null;
  function askConfirm(o?: ConfirmOptions | string): Promise<boolean> {
    const opts: ConfirmOptions = typeof o === 'string' ? { body: o } : (o || {});
    // 上一个确认框还没答就又问：上一个当作取消
    if (confirmResolve) { const r = confirmResolve; confirmResolve = null; r(false); }
    return new Promise((resolve) => {
      Object.assign(confirmBox, {
        title: opts.title || '请确认',
        body: opts.body || '',
        okLabel: opts.okLabel || '确定',
        cancelLabel: opts.cancelLabel || '取消',
        danger: !!opts.danger
      });
      confirmResolve = resolve;
      showModal('confirm-modal', opts.danger ? '#confirm-cancel' : '#confirm-ok');
    });
  }
  function settleConfirm(v: boolean): void {
    const r = confirmResolve;
    confirmResolve = null;
    hideModal('confirm-modal');
    if (r) r(!!v);
  }

  // =========================================================================
  // 账号登录框：服务器返回 401 或点钥匙按钮时出现。框里的输入和登录动作在 TokenLoginModal，这里只管开关和那句提示
  // =========================================================================
  const tokenErr = ref('');
  /** 每次真正打开加一，登录框据此重新填账号、清空密码 */
  const tokenOpenSeq = ref(0);
  function openTokenModal(msg?: string): void {
    tokenErr.value = msg || '';
    if (isModalOpen('token-modal')) return;
    tokenOpenSeq.value++;
    showModal('token-modal', '#login-password');
  }
  function closeTokenModal(): void {
    hideModal('token-modal');
  }

  // =========================================================================
  // 整页只装一次的事件监听。顺序照旧分片的加载顺序：同一个节点、同一阶段的监听按登记顺序执行，
  // 比如按 Esc 时先收提示，再由弹出层截住（它开着时 Esc 只关它，不关下面的弹窗）
  // =========================================================================
  let uninstall: (() => void) | null = null;
  /** 装上整页的监听，返回卸载函数（页面上用不到卸载，测试之间要用）。重复调用不会装两遍 */
  function installGlobalListeners(): () => void {
    if (uninstall) return uninstall;
    const offs: (() => void)[] = [];
    function on<K extends keyof DocumentEventMap>(target: EventTarget, type: K, fn: (e: DocumentEventMap[K]) => void, capture = false): void {
      target.addEventListener(type, fn as EventListener, capture);
      offs.push(() => target.removeEventListener(type, fn as EventListener, capture));
    }
    uninstall = () => {
      for (const off of offs) off();
      uninstall = null;
    };
    // Ctrl+B 收起或展开侧栏，正在输入时不算
    on(document, 'keydown', (e) => {
      const tag = String((document.activeElement && document.activeElement.tagName) || '');
      if ((e.ctrlKey || e.metaKey) && String(e.key || '').toLowerCase() === 'b' && !/INPUT|TEXTAREA|SELECT/.test(tag)) {
        e.preventDefault();
        toggleSidebar();
      }
    });
    // 点置灰的按钮不执行，但马上亮出它的提示：按下鼠标时悬停提示已经收起，不补这一下就是「点了没反应」。
    // 停用用 aria-disabled 而不是 disabled：停用的按钮也要能停上去看到「为什么现在不能点」
    on(document, 'click', (e) => {
      const t = closestOf(e.target, '[aria-disabled="true"]');
      if (!t) return;
      e.preventDefault();
      e.stopPropagation();
      tipNow(t.closest('[data-tip]'));
    }, true);

    // 提示框
    on(document, 'mouseover', (e) => {
      const t = closestOf(e.target, '[data-tip]');
      if (t !== tipCur) tipArm(t, 350);
    });
    on(document.documentElement, 'mouseleave', () => tipHide());
    on(document, 'focusin', (e) => {
      const t = closestOf(e.target, '[data-tip]');
      let kb = false;
      try { kb = (e.target as Element).matches(':focus-visible'); } catch (_) { kb = false; }
      if (t && kb) tipArm(t, 0);
    });
    on(document, 'focusout', () => tipHide());
    on(document, 'mousedown', () => tipHide(), true);
    on(document, 'keydown', (e) => { if (e.key === 'Escape') tipHide(); }, true);
    on(window, 'scroll', (e) => {
      const tg = e.target as Node | null;
      if (tipCur && tg && (tg === document || (tg.contains && tg.contains(tipCur)))) tipHide();
    }, true);

    // 弹出层
    on(document, 'mousedown', (e) => {
      const b = popBox();
      if (popAnchor && b && !b.contains(e.target as Node) && !popAnchor.contains(e.target as Node)) popClose(false);
    }, true);
    on(document, 'keydown', (e) => {
      if (!popAnchor) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); popClose(true); return; }
      if (e.key === 'Tab') { e.preventDefault(); popClose(true); return; }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const b = popBox();
        const items = b ? [...b.querySelectorAll<HTMLElement>('button, a[href]')] : [];
        if (!items.length) return;
        e.preventDefault();
        const i = items.indexOf(document.activeElement as HTMLElement);
        const n = e.key === 'ArrowDown' ? (i + 1) % items.length : (i - 1 + items.length) % items.length;
        items[n].focus();
      }
    }, true);
    on(window, 'scroll', (e) => {
      const tg = e.target as Node | null;
      if (popAnchor && tg && (tg === document || (tg.contains && tg.contains(popAnchor)))) popClose(false);
    }, true);
    on(window, 'resize', () => popClose(false));
    on(document, 'click', (e) => {
      const b = popBox();
      const tg = e.target as Element | null;
      if (popAnchor && b && tg && b.contains(tg) && tg.closest('.pop-item, [data-pop-close]')) popClose(false);
    });

    // 弹窗：Esc 关最上面那个，Tab 圈在弹窗里
    on(document, 'keydown', onModalKeydown);
    return uninstall;
  }

  return {
    curView, panelGuide, showPanelGuide, switchView, onEnterView, openServiceConfig, onGotoConfigGroup,
    dark, toggleTheme,
    sidebarCollapsed, toggleSidebar,
    now, tick,
    toasts, toast, removeToast, notYet, copy,
    tip, tipHide, tipNow, tipSync,
    pop, popView, popOpen, popClose, popIsOpen, popSync,
    modalStack, isModalOpen, registerModal, unregisterModal, showModal, hideModal,
    confirmBox, askConfirm, settleConfirm,
    tokenErr, tokenOpenSeq, openTokenModal, closeTokenModal,
    installGlobalListeners
  };
});
