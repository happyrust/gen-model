// 服务器列表与持久化、当前目标（服务器加站点）、纪元、站点清单、10 秒巡检。接替旧分片 c0-servers.js 里和这些有关的部分，
// 以及 c2-status.js 的 loadAgentInfo（代理信息是「当前目标」的一部分：有没有多站点能力要看它）。
//
// 并发规则（方案 §3.5）：
//   S1 切换服务器或站点只走 switchTarget()，它把 epoch 加一；
//   S4 切换时各 store 清掉属于旧目标的数据，在 onTargetSwitch() 登记的几个钩子里做，登记顺序在 boot.ts 里写明。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { hostOf } from '../domain/core.js';
import {
  hasSitesCap, isSiteName, normalizeServerBase, parseCurSites, parseSavedServers, rememberedSiteIn, shownSites,
  takeHashImport, takeHashToken, upsertServerEntry, withRememberedSite
} from '../domain/servers.js';
import { siteGone, siteGoneWhy, summarizeSiteHealth } from '../domain/status.js';
import { api, bindApiHost, loginWithPassword, probeSummary } from '../services/apiClient';
import { guarded, keepAsIs } from './guarded';
import { ACTIVE_SERVER_KEY, CUR_SITES_KEY, SERVERS_KEY, TOKEN_KEY, USERNAME_KEY } from './storageKeys';
import { useUiStore } from './uiStore';

/** 浏览器里存着的另一台服务器 */
export interface SavedServer {
  base: string;
  token: string;
  name: string;
  note: string;
}

/** 一台服务器或一个站点好不好：侧栏画的就是这个 */
export interface SiteHealth {
  /** ok / warn / bad / stopped / busy / idle / connecting */
  health?: string;
  word?: string;
  full?: string;
  name?: string;
}

/** GET /v1/sites 答复里的一行 */
export interface SiteRow {
  name: string;
  is_default: boolean;
  /** configured / unconfigured / missing */
  state: string;
  dir?: string;
  ports?: { database: number; backend: number; rs_server: number; frontend: number } | null;
  version?: string;
  services?: { enabled: number; ok: number } | null;
}

/** GET /v1/info 的答复，只列出页面用到的字段 */
export interface AgentInfo {
  schema: number;
  caps?: string[];
  name?: string;
  backend?: string;
  mock?: boolean;
  agent_version?: string;
  stack_version?: string;
  [key: string]: unknown;
}

/** 切换目标时各 store 要做的事，按登记顺序执行 */
export interface TargetHooks {
  /** 切换之前：还看得到旧目标（比如把旧站点的历史曲线先存好） */
  beforeSwitch?: () => void;
  /** 目标已经换成新的：清掉属于旧目标的数据 */
  resetForTarget?: () => void;
  /** 清完以后：为新目标重新取数 */
  afterSwitch?: () => void;
}

/** 从列表里移除了一台服务器时，别的 store 要做的事 */
export interface ServerRemovedHooks {
  /** 这台已经从列表里删掉：清掉为它记着的东西 */
  forget?: (base: string) => void;
  /** 删的不是当前服务器，列表已经更新。删的是当前服务器时不调：那边走切换目标的路 */
  afterListChange?: () => void;
}

export interface ServerMeta {
  username?: string;
  name?: string;
  note?: string;
}

export const useFleetStore = defineStore('fleet', () => {
  const ui = useUiStore();
  const origin = location.origin;
  const pageHost = location.host;

  // =========================================================================
  // 浏览器里存着的东西。和旧实现一样每次用时现读，这样别的标签页改了也跟得上
  // =========================================================================
  function loadSavedServers(): SavedServer[] {
    return parseSavedServers(localStorage.getItem(SERVERS_KEY), origin);
  }
  function rememberedSite(base: string): string {
    return rememberedSiteIn(parseCurSites(localStorage.getItem(CUR_SITES_KEY)), base);
  }
  function rememberSite(base: string, name: string): void {
    const all = withRememberedSite(parseCurSites(localStorage.getItem(CUR_SITES_KEY)), base, name);
    // 存不进去（存储满了或被禁用）不影响这次切换，只是下次打开看默认站点
    try { localStorage.setItem(CUR_SITES_KEY, JSON.stringify(all)); } catch (_) { return; }
  }

  // =========================================================================
  // 启动顺序：地址栏里的 #token= 和 #import= 在第一个请求发出之前就取走并擦掉（旧实现是 c0-servers.js 的顶层语句）
  // =========================================================================
  /** 本页所在那台服务器的令牌 */
  const token = ref<string>(takeHashToken(location, window.history, localStorage, TOKEN_KEY) || localStorage.getItem(TOKEN_KEY) || '');
  /** 打开页面时地址栏里带着的分享内容（已解析），等导入弹窗来取 */
  let pendingBootImport: unknown = takeHashImport(location, window.history);
  let firstBase: string = normalizeServerBase(localStorage.getItem(ACTIVE_SERVER_KEY) || '');
  if (firstBase === origin) firstBase = '';

  /** 当前服务器。空串是本页所在的那台 */
  const activeBase = ref<string>(firstBase);
  /** 当前站点的名字。空串是默认站点：请求的路径不带站点，老版本的代理也认 */
  const curSite = ref<string>(rememberedSite(firstBase));
  /** 当前服务器的站点清单。null：这台服务器的代理没有多站点能力，或者还没读到，站点这一层不显示 */
  const siteRows = shallowRef<SiteRow[] | null>(null);
  /** 切换服务器或站点一次加一；旧目标在路上的请求据此作废 */
  const epoch = ref(0);
  /** 当前服务器的代理信息 */
  const agentInfo = shallowRef<AgentInfo | null>(null);
  /** 各台服务器探测到的状况，键是服务器地址（本页所在的那台是空串） */
  const fleetCache = ref<Record<string, SiteHealth>>({});
  /** 已保存的服务器，画下拉框和侧栏用；由 refreshSaved() 跟上浏览器里存的那份 */
  const savedServers = shallowRef<SavedServer[]>(loadSavedServers());
  let savedRaw = localStorage.getItem(SERVERS_KEY);
  let sitesSeq = 0;
  let probing = false;

  function refreshSaved(): void {
    const raw = localStorage.getItem(SERVERS_KEY);
    if (raw === savedRaw) return;
    savedRaw = raw;
    savedServers.value = parseSavedServers(raw, origin);
  }

  // =========================================================================
  // 令牌与服务器列表
  // =========================================================================
  function getTokenForBase(base: string): string {
    if (!base || base === origin) return token.value;
    const hit = loadSavedServers().find((x) => x.base === base);
    return (hit && hit.token) || '';
  }
  function getActiveToken(): string {
    return getTokenForBase(activeBase.value);
  }
  /** 记下一台服务器（或改它的令牌、别名）。base 是本页自己时只存令牌。返回规范化后的地址，本页自己返回空串 */
  function saveServerEntry(base: string, tok?: string, meta?: ServerMeta): string {
    const b: string = normalizeServerBase(base);
    if (!b || b === origin) {
      if (tok !== undefined) {
        token.value = tok;
        localStorage.setItem(TOKEN_KEY, tok);
      }
      return '';
    }
    localStorage.setItem(SERVERS_KEY, JSON.stringify(upsertServerEntry(loadSavedServers(), b, tok, meta)));
    refreshSaved();
    return b;
  }
  /** 账号登录框打开时预填的账号名 */
  function loginNameHint(): string {
    // 旧实现这里先看已保存服务器的 username，但 loadSavedServers() 读的时候没有带出这个字段，实际总是落到下面这两个值上。
    // 新页面先保持一样的表现，这一点记在 specs/048-deploy-dash-vue/legacy-changes.md 里等决定
    return localStorage.getItem(USERNAME_KEY) || 'admin';
  }
  /** 用账号密码登录当前服务器，存好换回来的令牌。登录不了时抛出的错误由登录框显示 */
  async function signIn(username: string, password: string): Promise<void> {
    const base = activeBase.value;
    const res = await loginWithPassword(base, username, password);
    if (base) saveServerEntry(base, res.token, { username: res.username });
    else {
      token.value = res.token;
      localStorage.setItem(TOKEN_KEY, res.token);
      localStorage.setItem(USERNAME_KEY, res.username);
    }
  }
  /** 地址栏又带来一个 #token=（页面开着时改了地址）：取走存好。取到了并且正看着本页所在的那台，返回 true */
  function takeTokenFromHash(): boolean {
    const newTok: string = takeHashToken(location, window.history, localStorage, TOKEN_KEY);
    if (!newTok || activeBase.value) return false;
    token.value = newTok;
    return true;
  }
  /** 取走等着导入的分享内容：先是打开页面时地址栏里带的那份，没有就再看一眼地址栏。没有返回 null */
  function takePendingImport(): unknown {
    const boot = pendingBootImport;
    pendingBootImport = null;
    return boot || takeHashImport(location, window.history);
  }

  // =========================================================================
  // 站点这一层（Spec 042）：当前服务器上的站点清单、当前站点、切换
  // =========================================================================
  /** 读当前服务器的站点清单。要等代理信息到了才知道它有没有多站点能力；没有这项能力的不读，站点这一层不显示 */
  async function loadSites(): Promise<void> {
    if (!agentInfo.value) return;
    if (!hasSitesCap(agentInfo.value)) {
      if (siteRows.value !== null) siteRows.value = null;
      return;
    }
    const seq = ++sitesSeq;
    await guarded(async () => {
      const res = await api('/v1/sites', { silentAuth: true });
      // 先发的后到：以后发的那次为准
      if (seq !== sitesSeq) return;
      if (!res || res.schema !== 1 || !Array.isArray(res.sites)) return;
      siteRows.value = res.sites;
      settleCurSite();
    }, keepAsIs);
  }

  /**
   * 记着的当前站点和清单对一遍。对得上（不分大小写）就照清单里的写法；清单里没有它、或者它的文件夹不在了，回到默认站点。
   * 返回 true：已经换了站点
   */
  function settleCurSite(): boolean {
    if (!curSite.value) return false;
    const want = curSite.value.toLowerCase();
    const hit = (siteRows.value || []).find((r) => String(r.name || '').toLowerCase() === want);
    if (hit && hit.is_default) {
      // 记着的名字现在是默认站点的：默认站点只走不带站点的路径（升级那一组只认这种写法），不用提示
      switchSite('');
      return true;
    }
    if (hit && hit.state !== 'missing') {
      if (hit.name !== curSite.value) {
        curSite.value = hit.name;
        rememberSite(activeBase.value, curSite.value);
      }
      return false;
    }
    leaveLostSite(hit ? `站点「${hit.name}」的文件夹不在了` : '');
    return true;
  }

  /**
   * 正看着的站点打不开了（被删了、文件夹不在了，或者这个地址上现在是不认站点的老代理）：说明原因，回到默认站点。
   * why 是一句说原因的话，没给就说它不在这台服务器上了
   */
  function leaveLostSite(why?: string): void {
    const name = curSite.value;
    if (!name) return;
    ui.toast((why || `站点「${name}」已经不在这台服务器上了`) + '。已回到默认站点', 'warn');
    switchSite('');
  }

  /** 换一个站点（同一台服务器）。和换服务器走同一条路：旧站点在路上的请求全部作废，各页重新取数 */
  function switchSite(name: string): void {
    const next = isSiteName(name) ? name : '';
    if (next === curSite.value) return;
    switchTarget(activeBase.value, undefined, next);
  }

  // =========================================================================
  // 代理信息（GET /v1/info）
  // =========================================================================
  async function loadAgentInfo(): Promise<void> {
    await guarded(async () => {
      const res = await api('/v1/info', { silentAuth: true });
      if (res && res.schema === 1) {
        agentInfo.value = res;
        // 有没有多站点能力要看这份信息，所以站点清单排在它后面读（不等它）
        void loadSites();
      }
    }, (e) => {
      // 别的错误不提示：连不上、没登录这些由状态轮询那边说
      if (siteGone(e, curSite.value)) leaveLostSite(siteGoneWhy(e));
    });
  }

  // =========================================================================
  // 切换目标
  // =========================================================================
  const targetHooks: TargetHooks[] = [];
  function onTargetSwitch(hooks: TargetHooks): void {
    targetHooks.push(hooks);
  }

  /**
   * 换一台服务器，或者在同一台服务器上换一个站点（site 给了值）：旧的那边在路上的请求全部作废，界面回到「正在读取」。
   * site 没给：看这台服务器上次看的那个站点；给了（'' 是默认站点）：看指定的，并记下来。
   * 升级弹窗开着的时候换服务器、没指明站点的一律看默认站点：升级只对默认站点，不能弹窗还开着、页面却落在那台上次看的另一个站点上。
   */
  function switchTarget(base: string, tok?: string, site?: string): void {
    if (site === undefined && ui.isModalOpen('svc-upgrade-modal')) site = '';
    for (const h of targetHooks) if (h.beforeSwitch) h.beforeSwitch();
    let nextBase: string = normalizeServerBase(base);
    if (nextBase === origin) nextBase = '';
    epoch.value++;
    if (nextBase !== activeBase.value) siteRows.value = null;
    activeBase.value = nextBase;
    if (tok !== undefined) saveServerEntry(nextBase, tok);
    localStorage.setItem(ACTIVE_SERVER_KEY, nextBase);
    if (site !== undefined) rememberSite(nextBase, site);
    curSite.value = rememberedSite(nextBase);
    agentInfo.value = null;
    for (const h of targetHooks) if (h.resetForTarget) h.resetForTarget();
    refreshSaved();
    for (const h of targetHooks) if (h.afterSwitch) h.afterSwitch();
  }

  /** 从列表里移除一台服务器（先问一句） */
  async function removeSavedServer(base: string): Promise<void> {
    const ok = await ui.askConfirm({
      title: `从列表移除 ${hostOf(base)}？`,
      body: '只是不再在这里显示，那台服务器不受影响。保存在这个浏览器里的令牌会一起删掉。',
      okLabel: '移除'
    });
    if (!ok) return;
    localStorage.setItem(SERVERS_KEY, JSON.stringify(loadSavedServers().filter((x) => x.base !== base)));
    const cache = { ...fleetCache.value };
    delete cache[base];
    fleetCache.value = cache;
    rememberSite(base, '');
    for (const h of removedHooks) if (h.forget) h.forget(base);
    if (activeBase.value === base) switchTarget('');
    else {
      refreshSaved();
      for (const h of removedHooks) if (h.afterListChange) h.afterListChange();
    }
  }
  const removedHooks: ServerRemovedHooks[] = [];
  /** 登记「从列表里移除了一台服务器」时要做的事 */
  function onServerRemoved(hooks: ServerRemovedHooks): void {
    removedHooks.push(hooks);
  }

  // =========================================================================
  // 巡检：每 10 秒问一遍每台服务器的状态摘要，侧栏画的是这个
  // =========================================================================
  function noteProbe(base: string, info: SiteHealth): void {
    fleetCache.value = { ...fleetCache.value, [base]: info };
  }
  async function probeAll(): Promise<void> {
    if (probing) return;
    probing = true;
    try {
      // 顺带把当前服务器的站点清单读一遍（不等它）：别人建了站点、各站点起停了，这边跟着变
      void loadSites();
      refreshSaved();
      const targets = [{ base: '', tok: localStorage.getItem(TOKEN_KEY) || '' }].concat(
        loadSavedServers().filter((x) => x.base && x.base !== origin).map((x) => ({ base: x.base, tok: x.token || '' }))
      );
      await Promise.all(targets.map(async (t) => {
        const keep = (fleetCache.value[t.base] || {}).name || '';
        try {
          const resp = await probeSummary(t.base, t.tok);
          if (!resp.ok) {
            const word = resp.status === 401 ? '未授权' : 'HTTP ' + resp.status;
            noteProbe(t.base, { name: keep, health: 'bad', word, full: word });
            return;
          }
          const res = await resp.json();
          if (!res || res.schema !== 1 || !Array.isArray(res.services)) {
            const word = res && typeof res.schema === 'number' && res.schema !== 1 ? '版本不符' : '内容异常';
            noteProbe(t.base, { name: keep, health: 'bad', word, full: '代理协议或响应格式不兼容' });
            return;
          }
          noteProbe(t.base, summarizeSiteHealth(res, agentInfo.value));
        } catch (_) {
          // 连不上、超时、答复不是 JSON：这台按离线画
          noteProbe(t.base, { name: keep, health: 'bad', word: '离线', full: '连不上' });
        }
      }));
    } finally {
      probing = false;
    }
  }

  // =========================================================================
  // 给界面用的几个派生值
  // =========================================================================
  /** 要显示的站点（没有多站点能力、或只有一个还没配置的默认站点时是空的） */
  const sites = computed<SiteRow[]>(() => shownSites(siteRows.value));
  /** 顶栏服务器下拉框里「另外几台」：已保存的，加上正看着但不在列表里的那一台 */
  const serverChoices = computed(() => {
    const saved = savedServers.value.filter((x) => x.base && x.base !== origin);
    const names = new Map(saved.map((x) => [x.base, x.name || '']));
    const bases = saved.map((x) => x.base);
    if (activeBase.value && activeBase.value !== origin && !bases.includes(activeBase.value)) bases.push(activeBase.value);
    return bases.map((b) => {
      const alias = names.get(b);
      return { base: b, label: alias ? `${alias} (${hostOf(b)})` : (hostOf(b) as string) };
    });
  });
  /** 侧栏的服务器行：本页所在的那台排第一，后面是已保存的 */
  const serverRows = computed(() =>
    [{ base: '', isCurrent: true, name: '', note: '' }].concat(
      savedServers.value.filter((x) => x.base && x.base !== origin).map((x) => ({ base: x.base, isCurrent: false, name: x.name || '', note: x.note || '' }))
    )
  );

  bindApiHost({
    origin: () => origin,
    activeBase: () => activeBase.value,
    curSite: () => curSite.value,
    epoch: () => epoch.value,
    tokenFor: getTokenForBase,
    onAuthRequired: (message) => authRequired(message)
  });
  let authRequired: (message: string) => void = (message) => ui.openTokenModal(message);
  /** statusStore 登记：发往当前服务器的请求被 401 拒绝时要做的事（记下「需要登录」并弹登录框） */
  function onAuthRequired(fn: (message: string) => void): void {
    authRequired = fn;
  }

  return {
    origin, pageHost,
    token, activeBase, curSite, siteRows, epoch, agentInfo, fleetCache, savedServers,
    sites, serverChoices, serverRows,
    loadSavedServers, refreshSaved, rememberedSite, rememberSite,
    getTokenForBase, getActiveToken, saveServerEntry, loginNameHint, signIn, takeTokenFromHash, takePendingImport,
    loadSites, settleCurSite, leaveLostSite, switchSite, loadAgentInfo,
    onTargetSwitch, switchTarget, removeSavedServer, onServerRemoved, probeAll, onAuthRequired
  };
});
