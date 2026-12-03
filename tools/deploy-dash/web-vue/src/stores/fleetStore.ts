// 服务器列表与持久化、当前目标（服务器加站点）、纪元、站点清单、10 秒巡检，以及连接（编辑）服务器、分享、导入三个弹窗。
// 接替旧分片 c0-servers.js，以及 c2-status.js 的 loadAgentInfo（代理信息是「当前目标」的一部分：有没有多站点能力要看它）。
// 分享链接和导入口令里的东西（站点名、备注、地址）是别人给的，只交给模板插值显示，不拼 HTML。
//
// 并发规则（方案 §3.5）：
//   S1 切换服务器或站点只走 switchTarget()，它把 epoch 加一；
//   S4 切换时各 store 清掉属于旧目标的数据，在 onTargetSwitch() 登记的几个钩子里做，登记顺序在 boot.ts 里写明。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef } from 'vue';
import { collabUnwrap } from '../domain/collabPlan.js';
import { hostOf } from '../domain/core.js';
import { collabKeyOf } from '../domain/fleetTree.js';
import {
  encodeSiteSharePayload, hasSitesCap, isLoopbackOriginOrHost, isSiteName, maskTokenPreview, normalizeServerBase, parseCurSites,
  parseSavedServers, parseSiteShareInput, planSiteShareMerge, rememberedSiteIn, sanitizeStrictShareOrigin, shownSites,
  takeHashImport, takeHashToken, upsertServerEntry, withRememberedSite
} from '../domain/servers.js';
import { siteGone, siteGoneWhy, summarizeSiteHealth } from '../domain/status.js';
import { api, bindApiHost, loginWithPassword, probeSummary, rawRequest, type ApiError } from '../services/apiClient';
import { copyText } from '../services/clipboard';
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
  /** 工程代号（原样，不改大小写）；读不到或没填是空串 */
  code?: string;
}

/** GET /v1/collab/status 里侧栏关心的几项：有没有组网、组标识、同步是不是开着、收发是否异常 */
export interface SiteCollabState {
  configured: boolean;
  active: boolean;
  degraded?: boolean;
  group_id: string;
  project_code: string;
  location: string;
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

/** 连接服务器框里四个输入框的值（从页面上读的） */
export interface ServerFormValues {
  host: string;
  name: string;
  username: string;
  password: string;
}

/** 连接、编辑、导入服务器以后别的 store 要跟着做的事，在 boot.ts 里登记 */
export interface ServerEditHooks {
  /** 「添加待升级/对比服务器」存好了一台：版本对比改选它 */
  compareAdded?: (base: string) => void;
  /** 编辑服务器时地址改了：为旧地址记着的东西挪到新地址 */
  moved?: (from: string, to: string) => void;
  /** 导入了站点，列表已经更新 */
  imported?: () => void;
  /** 导入时换了本页所在那台的令牌，而且正看着它（没有切到别的服务器）：从头同步 */
  selfTokenChanged?: () => void;
}

/** 分享框里可以勾选的一台。key 是服务器地址，本页所在的那台是 __self__ */
export interface ShareCandidate {
  key: string;
  isSelf: boolean;
  base: string;
  name: string;
  note: string;
  token: string;
}
/** 分享框清单里的一行。checked0：画出来那一刻勾没勾（旧实现整段重画，勾选写在标记里，之后的勾选只改勾选框自己） */
export interface ShareRow extends ShareCandidate {
  title: string;
  mask: string;
  checked0: boolean;
}
/** 分享框里三个输入的当前值（从页面上读的） */
export interface ShareInputs {
  selfHost: string;
  withToken: boolean;
  clientOrigin: string;
}
interface ShareEncoded {
  ok: true;
  payload: { v: number; sites: unknown[]; active?: string };
  b64: string;
  code: string;
  link: string;
}

/** 分享内容解析出来的结果（parseSiteShareInput、地址栏的 #import= 给的） */
export interface ParsedShare {
  ok: boolean;
  error?: string;
  sites?: Array<{ base: string; name: string; note: string; token: string }>;
  active?: string;
}
/** 导入预览里的一台：planSiteShareMerge 给的，加上探测结果。checked0 同 ShareRow */
export interface ImportItem {
  base: string;
  name: string;
  note: string;
  token: string;
  effectiveToken: string;
  keptLocalToken: boolean;
  /** add / update / same / self-token / self-same */
  action: string;
  actionLabel: string;
  pillCls: string;
  defaultChecked: boolean;
  probeText: string;
  probeTone: string;
  discoveredName?: string;
  checked0: boolean;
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
  /** 各台服务器上的站点清单。本页所在的那台通常以 siteRows 为准，这里只放巡检顺带读到的 */
  const sitesByBase = ref<Record<string, SiteRow[]>>({});
  /** 各站点有没有组网，键是 collabKeyOf(服务器地址, 站点取值) */
  const siteCollab = ref<Record<string, SiteCollabState>>({});
  /** 已保存的服务器，画下拉框和侧栏用；由 refreshSaved() 跟上浏览器里存的那份 */
  const savedServers = shallowRef<SavedServer[]>(loadSavedServers());
  let savedRaw = localStorage.getItem(SERVERS_KEY);
  let sitesSeq = 0;
  let treeSeq = 0;
  let probing = false;
  const noSitesBases = new Set<string>();
  const noCollabBases = new Set<string>();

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
        noSitesBases.delete('');
        noCollabBases.delete('');
        token.value = tok;
        localStorage.setItem(TOKEN_KEY, tok);
      }
      return '';
    }
    noSitesBases.delete(b);
    noCollabBases.delete(b);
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
      const curBase = activeBase.value || '';
      sitesByBase.value = { ...sitesByBase.value, [curBase]: res.sites as SiteRow[] };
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
    forgetProbe(base);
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

  /** 跨服务器探测用的超时：读不到就按上一轮的结果画，不能把巡检拖住 */
  function treeSignal(): AbortSignal | undefined {
    const T = (globalThis as { AbortSignal?: { timeout?: (ms: number) => AbortSignal } }).AbortSignal;
    return T && typeof T.timeout === 'function' ? T.timeout(4000) : undefined;
  }

  function collabStateFromStatus(data: Record<string, unknown> | null | undefined, fallbackGroupId = ''): SiteCollabState {
    const d = data || {};
    const configured = !!d.configured;
    const active = !!d.active;
    const pub = typeof d.publisher === 'object' && d.publisher ? String((d.publisher as { state?: unknown }).state || '') : '';
    const sub = typeof d.subscriber === 'object' && d.subscriber ? String((d.subscriber as { state?: unknown }).state || '') : '';
    const conflicts = Array.isArray(d.conflicts) ? d.conflicts.length : 0;
    const degraded = active && ((!!pub && pub !== 'connected') || (!!sub && sub !== 'connected') || conflicts > 0);
    return {
      configured,
      active,
      degraded,
      group_id: String(d.group_id || fallbackGroupId || ''),
      project_code: String(d.project_code || ''),
      location: String(d.location || '')
    };
  }

  /** 由异地协同页的探测或状态轮询同步侧栏的组网状态，不再多发一次网络请求 */
  function syncCollabFromFleet(probedServers: Array<{ base?: string; sites?: Array<{ is_default?: boolean; siteKey?: string; name?: string; site?: string; code?: string; configGroupId?: string; status?: Record<string, unknown> | null }> }> | null): void {
    if (!Array.isArray(probedServers)) return;
    const nextCollab = { ...siteCollab.value };
    for (const srv of probedServers) {
      if (!srv) continue;
      const base = srv.base || '';
      const sitesList = Array.isArray(srv.sites) ? srv.sites : [];
      for (const s of sitesList) {
        const key = s && s.siteKey != null ? String(s.siteKey) : (s && s.is_default ? '' : String((s && (s.site || s.name)) || ''));
        if (!key && s && !s.is_default) continue;
        const ck = collabKeyOf(base, key);
        if (s && s.status) {
          nextCollab[ck] = collabStateFromStatus(s.status, String(s.configGroupId || ''));
        } else if (s && s.configGroupId) {
          nextCollab[ck] = { configured: true, active: false, degraded: false, group_id: String(s.configGroupId), project_code: String(s.code || ''), location: '' };
        } else if (s) {
          nextCollab[ck] = { configured: false, active: false, degraded: false, group_id: '', project_code: String(s.code || ''), location: '' };
        }
      }
    }
    siteCollab.value = nextCollab;
  }

  function syncCollabStatusRows(entries: Array<{ base?: string; siteKey?: string; status?: Record<string, unknown> | null; group_id?: string }>): void {
    if (!Array.isArray(entries) || !entries.length) return;
    const nextCollab = { ...siteCollab.value };
    for (const item of entries) {
      if (!item) continue;
      const ck = collabKeyOf(item.base || '', item.siteKey || '');
      if (item.status) nextCollab[ck] = collabStateFromStatus(item.status, item.group_id || '');
    }
    siteCollab.value = nextCollab;
  }

  function isServerFailureCache(cached: SiteHealth | undefined): boolean {
    if (!cached || cached.health !== 'bad') return false;
    const w = String(cached.word || '');
    return w === '离线' || w === '未授权' || w === '版本不符' || w === '内容异常' || w.startsWith('HTTP ');
  }

  /**
   * 侧栏的跨服务器站点清单和组网状态。只复用与当前选中服务器一致的 siteRows，
   * 其余每台在未缓存能力缺失时问一次 /v1/sites，再给已配置的站点问 /v1/collab/status。
   */
  async function probeFleetTree(okTargets?: Array<{ base: string; tok: string }>): Promise<void> {
    const seq = ++treeSeq;
    const targets = okTargets || [{ base: '', tok: localStorage.getItem(TOKEN_KEY) || '' }].concat(
      loadSavedServers().filter((x) => x.base && x.base !== origin).map((x) => ({ base: x.base, tok: x.token || '' }))
    ).filter((t) => !isServerFailureCache(fleetCache.value[t.base]));
    if (!targets.length) return;
    const fetchedSites: Record<string, SiteRow[]> = {};
    const collabPatches: Record<string, SiteCollabState> = {};
    const collabDeletes = new Set<string>();
    const curBase = activeBase.value || '';
    await Promise.all(targets.map(async (t) => {
      let rows: SiteRow[] | null = null;
      if (t.base === curBase && Array.isArray(siteRows.value)) {
        rows = siteRows.value;
      } else if (!noSitesBases.has(t.base)) {
        try {
          const res = await api('/v1/sites', { silentAuth: true, signal: treeSignal() }, { base: t.base, token: t.tok });
          if (res && res.schema === 1 && Array.isArray(res.sites)) {
            rows = res.sites as SiteRow[];
            fetchedSites[t.base] = rows;
          }
        } catch (e) {
          const st = (e as ApiError | undefined)?.status;
          if (st === 404 || st === 501) noSitesBases.add(t.base);
        }
      }
      if (seq !== treeSeq) return;
      if (rows) {
        const validKeys = new Set(rows.filter((r) => r.state !== 'missing').map((r) => r.is_default ? '' : String(r.name || '')));
        const prefix = t.base + '\u0000';
        for (const existing of Object.keys(siteCollab.value)) {
          if (existing.startsWith(prefix) && !validKeys.has(existing.slice(prefix.length))) {
            collabDeletes.add(existing);
          }
        }
      }
      if (noCollabBases.has(t.base)) return;
      const cached = fleetCache.value[t.base] || {};
      const priorSites = sitesByBase.value[t.base];
      const list: SiteRow[] = rows && rows.length ? rows : (Array.isArray(priorSites) && priorSites.length ? priorSites : [{ name: cached.name || '', is_default: true, state: 'configured', dir: '', ports: null, version: '', services: null, code: '' }]);
      await Promise.all(list.map(async (row) => {
        const key = row.is_default ? '' : String(row.name || '');
        if (!row.is_default && !key) return;
        if (row.state === 'missing' || row.state === 'unconfigured') return;
        const ck = collabKeyOf(t.base, key);
        try {
          const res = await api('/v1/collab/status', { site: key, silentAuth: true, signal: treeSignal() }, { base: t.base, token: t.tok });
          const data = collabUnwrap(res) as Record<string, unknown> | null;
          if (seq !== treeSeq) return;
          collabPatches[ck] = collabStateFromStatus(data);
        } catch (e) {
          if (seq !== treeSeq) return;
          const st = (e as ApiError | undefined)?.status;
          if (st === 404 || st === 501) {
            noCollabBases.add(t.base);
          } else if (st === 409) {
            const prev = collabPatches[ck] || siteCollab.value[ck];
            if (prev && prev.configured) collabPatches[ck] = { ...prev, active: false, degraded: false };
          }
        }
      }));
    }));
    if (seq !== treeSeq) return;
    if (Object.keys(fetchedSites).length) sitesByBase.value = { ...sitesByBase.value, ...fetchedSites };
    if (Object.keys(collabPatches).length || collabDeletes.size) {
      const mergedCollab: Record<string, SiteCollabState> = {};
      for (const [k, v] of Object.entries(siteCollab.value)) {
        if (!collabDeletes.has(k)) mergedCollab[k] = v;
      }
      Object.assign(mergedCollab, collabPatches);
      siteCollab.value = mergedCollab;
    }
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
      const okTargets: Array<{ base: string; tok: string }> = [];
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
          okTargets.push(t);
        } catch (_) {
          // 连不上、超时、答复不是 JSON：这台按离线画
          noteProbe(t.base, { name: keep, health: 'bad', word: '离线', full: '连不上' });
        }
      }));
      // 站点清单和组网状态排在状态摘要后面：只探测本轮摘要正常应答的服务器
      if (okTargets.length) {
        try { await probeFleetTree(okTargets); } catch (_) { /* 侧栏多出来的信息读不到不影响状态巡检 */ }
      }
    } finally {
      probing = false;
    }
  }

  // =========================================================================
  // 连接、编辑、导入服务器以后别的 store 要做的事；分享框要用的「当前站点好不好」由 statusStore 给
  // =========================================================================
  const editHooks: ServerEditHooks[] = [];
  function onServerEdit(hooks: ServerEditHooks): void {
    editHooks.push(hooks);
  }
  let activeSiteInfoOf: () => SiteHealth | null = () => null;
  function bindActiveSiteInfo(fn: () => SiteHealth | null): void {
    activeSiteInfoOf = fn;
  }

  // =========================================================================
  // 连接服务器的框（接替 promptAddServer、promptAddCompareServer、openEditServerModal、closeServerModal、
  // testServerModalConnection、submitServerModal）。四个输入框的值以页面上的为准（契约 C10）：
  // 打开时由 fill 写进去，测试和提交时由弹窗读出来传进来
  // =========================================================================
  const serverForm = reactive({
    /** 框的标题 */
    heading: '连到另一台服务器',
    submitLabel: '连接',
    /** 标题栏右边的「粘贴分享链接导入…」出不出 */
    toImport: true,
    err: '',
    testCls: 'field-msg',
    testText: '',
    testBusy: false,
    submitBusy: false,
    /** 打开时要写进输入框的值（密码总是清空）；seq 每次打开加一 */
    fill: { seq: 0, host: '', name: '', username: 'admin' },
    /** 加一：光标放回地址框 */
    focusSeq: 0
  });
  let serverForCompare = false;
  let editingServerBase = '';

  function openServerForm(heading: string, submitLabel: string, toImport: boolean, f: { host: string; name: string; username: string }, note: string): void {
    serverForm.heading = heading;
    serverForm.submitLabel = submitLabel;
    serverForm.toImport = toImport;
    serverForm.fill = { seq: serverForm.fill.seq + 1, ...f };
    serverForm.err = '';
    serverForm.testCls = 'field-msg';
    serverForm.testText = note;
    ui.showModal('server-modal', '#server-host');
  }
  /** 连到另一台服务器。地址先填着正看着的那台（本页所在的那台不填） */
  function promptAddServer(): void {
    serverForCompare = false;
    editingServerBase = '';
    openServerForm('连到另一台服务器', '连接', true, { host: activeBase.value ? hostOf(activeBase.value) : '', name: '', username: 'admin' }, '');
  }
  /** 添加待升级/对比服务器：存好以后留在当前页面，版本对比改选它 */
  function promptAddCompareServer(): void {
    serverForCompare = true;
    editingServerBase = '';
    openServerForm('添加待升级/对比服务器', '保存并对比', true, { host: '', name: '', username: 'admin' }, '保存后留在当前页面，直接拉取该服务器四个服务的版本号做实时对比。');
  }
  /** 编辑已保存的一台。本页所在的那台不能编辑 */
  function openEditServerModal(base: string): void {
    const b: string = normalizeServerBase(base);
    if (!b || b === origin) return;
    // 旧实现这里预填存着的账号，但列表读出来不带这个字段（legacy-changes.md 的 L2），实际总是 admin
    const saved = loadSavedServers().find((x) => x.base === b) as (SavedServer & { username?: string }) | undefined;
    serverForCompare = false;
    editingServerBase = b;
    openServerForm('编辑服务器', '保存', false, { host: hostOf(b), name: (saved && saved.name) || '', username: (saved && saved.username) || 'admin' }, '留空密码表示保持当前登录状态不变；填写新密码会重新登录。');
  }
  function closeServerModal(): void {
    serverForCompare = false;
    editingServerBase = '';
    ui.hideModal('server-modal');
  }
  /** 地址先过一道：空的、写法不认的当场拦下（光标回到地址框）。过了返回规范化的地址（local、current 是空串），没过返回 null */
  function checkServerHost(raw: string): string | null {
    if (!raw) {
      serverForm.err = '先填地址';
      serverForm.focusSeq++;
      return null;
    }
    const b: string = normalizeServerBase(raw);
    if (!b && raw !== 'local' && raw !== 'current') {
      serverForm.err = '地址格式不对（请填 IP 或 http(s):// 地址）';
      serverForm.focusSeq++;
      return null;
    }
    return b;
  }
  /** 「测试连接」：探测代理、（填了密码就）登录、读代理信息、试一次立即刷新，结果写在框里。只是测试，什么都不存 */
  async function testServerForm(v: ServerFormValues): Promise<void> {
    serverForm.err = '';
    const b = checkServerHost(v.host.trim());
    if (b === null) return;
    const targetBase = b === origin ? '' : b;
    const username = v.username.trim() || 'admin';
    const password = v.password;
    let tok = getTokenForBase(targetBase || editingServerBase);
    serverForm.testBusy = true;
    serverForm.testCls = 'field-msg';
    serverForm.testText = password ? '正在登录并测试连接（/v1/auth/login + /v1/info）…' : '正在测试连接（/v1/ping + /v1/info）…';
    try {
      const t0 = performance.now();
      const pr = await rawRequest((targetBase || '') + '/v1/ping', { timeoutMs: 4000 });
      if (!pr.ok) throw new Error('/v1/ping 返回 HTTP ' + pr.status);
      const ping = await pr.json();
      if (!ping || ping.agent !== 'deploy-dash-agent') throw new Error('端口上的程序不是 deploy-dash-agent');
      if (ping.schema !== 1) {
        throw new Error(ping.schema < 1
          ? `代理协议过旧（schema ${ping.schema}，需要 1），请整包更新服务器代理`
          : `代理协议过新（schema ${ping.schema}，面板仅支持 1），请更新面板`);
      }
      if (password) tok = (await loginWithPassword(targetBase, username, password)).token;
      const ir = await rawRequest((targetBase || '') + '/v1/info', { token: tok, timeoutMs: 4000 });
      if (ir.status === 401) throw new Error(`代理在线（v${ping.agent_version || '—'}），但未登录或凭据已失效 (401)`);
      if (!ir.ok) throw new Error('/v1/info 返回 HTTP ' + ir.status);
      const info = await ir.json();
      if (!info || info.schema !== 1) throw new Error('/v1/info 协议版本不兼容');
      let writeModeNote = '';
      try {
        const wr = await rawRequest((targetBase || '') + '/v1/refresh', { method: 'POST', json: '{}', token: tok, timeoutMs: 4000 });
        if (wr.status === 401) {
          if (tok) throw new Error(`代理在线（v${ping.agent_version || '—'}），但登录凭据无效 (401)`);
          writeModeNote = ' · 免登录只读（执行操作需先登录）';
        }
      } catch (we) {
        // 试刷新只用来判断能不能写：只有「带着令牌还被拒」算测试失败，连不上、超时不算
        if (we instanceof Error && /401/.test(we.message)) throw we;
      }
      const rtt = Math.max(1, Math.round(performance.now() - t0));
      serverForm.testCls = 'field-msg ok';
      serverForm.testText = `✓ 连接成功 · 代理 ${info.agent_version || ping.agent_version || '—'} · 站点 ${info.name || '未命名'} · stack ${info.stack_version || '—'} · ${info.backend || ''}${writeModeNote} · ${rtt} ms`;
    } catch (e) {
      serverForm.testCls = 'field-msg err';
      serverForm.testText = '✕ ' + (e instanceof Error && e.message ? e.message : '连不上');
    } finally {
      serverForm.testBusy = false;
    }
  }
  /**
   * 「连接」「保存」「保存并对比」：填了密码先登录（登录不了框留着、原因写在框里），然后关框、存好、按打开时的用途往下走：
   * 填的是本页自己就切回本页；对比用的留在当前页面；编辑的换掉旧的那一条；其余切到这一台
   */
  async function submitServerForm(v: ServerFormValues): Promise<void> {
    serverForm.err = '';
    const b = checkServerHost(v.host.trim());
    if (b === null) return;
    const username = v.username.trim() || 'admin';
    const password = v.password;
    const alias = v.name.trim().slice(0, 64);
    const prevEdit = editingServerBase;
    const wasCompare = serverForCompare;
    const targetBase = (!b || b === origin) ? '' : b;

    let tok = '';
    if (password) {
      serverForm.submitBusy = true;
      try {
        tok = (await loginWithPassword(targetBase, username, password)).token;
      } catch (e) {
        serverForm.err = e instanceof Error && e.message ? e.message : '登录失败';
        return;
      } finally {
        serverForm.submitBusy = false;
      }
    }
    closeServerModal();

    if (!b || b === origin) {
      if (prevEdit && prevEdit !== origin) {
        localStorage.setItem(SERVERS_KEY, JSON.stringify(loadSavedServers().filter((x) => x.base !== prevEdit)));
        forgetProbe(prevEdit);
      }
      if (b === origin) ui.toast('输入的是当前面板地址，已切换回当前面板', 'info');
      if (tok) {
        localStorage.setItem(USERNAME_KEY, username);
        switchTarget('', tok);
      } else switchTarget('');
      return;
    }

    if (wasCompare && !prevEdit) {
      saveServerEntry(b, tok || undefined, { name: alias, username });
      void probeAll();
      for (const h of editHooks) if (h.compareAdded) h.compareAdded(b);
      return;
    }

    if (prevEdit) {
      const oldTok = getTokenForBase(prevEdit);
      const finalTok = tok || oldTok;
      if (prevEdit !== b) {
        localStorage.setItem(SERVERS_KEY, JSON.stringify(loadSavedServers().filter((x) => x.base !== prevEdit)));
        forgetProbe(prevEdit);
        for (const h of editHooks) if (h.moved) h.moved(prevEdit, b);
      }
      saveServerEntry(b, finalTok, { name: alias, username });
      if (activeBase.value === prevEdit || activeBase.value === b) switchTarget(b, finalTok);
      else void probeAll();
      return;
    }

    const known = loadSavedServers().find((x) => x.base === b);
    saveServerEntry(b, tok || (known ? undefined : ''), { name: alias || (known ? known.name : ''), username });
    switchTarget(b);
  }
  function forgetProbe(base: string): void {
    treeSeq++;
    noSitesBases.delete(base);
    noCollabBases.delete(base);
    const cache = { ...fleetCache.value };
    delete cache[base];
    fleetCache.value = cache;
    const sites = { ...sitesByBase.value };
    delete sites[base];
    sitesByBase.value = sites;
    const collab: Record<string, SiteCollabState> = {};
    for (const [key, value] of Object.entries(siteCollab.value)) {
      if (!key.startsWith(base + '\u0000')) collab[key] = value;
    }
    siteCollab.value = collab;
  }
  /** 连接框标题栏的「粘贴分享链接导入…」 */
  function switchManualToImport(): void {
    closeServerModal();
    openImportSitesModal();
  }
  /** 导入框标题栏的「手动填单台 IP…」 */
  function switchImportToManual(): void {
    closeImportSitesModal();
    promptAddServer();
  }

  // =========================================================================
  // 分享（接替 collectShareSiteCandidates、ensureLocalAgentLanIps、renderShareLoopbackHelper、renderShareSiteChecklist、
  // refreshShareOutput、openShareSitesModal、toggleAllShareSites、copyShareOutput）。三个输入框的值由弹窗登记的 reader 现读
  // =========================================================================
  const shareForm = reactive({
    rows: [] as ShareRow[],
    /** 清单每画一次加一，行的 key 带着它：和旧实现一样每次换成新的行 */
    rowsSeq: 0,
    /** 问客户机访问本机用哪个局域网地址的那一块 */
    loopShown: false,
    /** 代理报的局域网地址（带端口）。null：没报，换成一句请填的说明 */
    chips: null as string[] | null,
    port: '',
    listenWarn: '',
    /** 不带令牌：安全提醒换成一行普通说明 */
    plainNote: false,
    link: '',
    /** 两个复制按钮灰着 */
    off: true,
    msgCls: 'field-msg',
    msgText: '',
    /** 要写进「本机局域网地址」框的值；seq 每次加一 */
    selfHostFill: { seq: 0, value: '' },
    /** 加一：选中链接框里的字（复制不了时让人自己按 Ctrl+C） */
    selectOutSeq: 0
  });
  const shareSelected = new Set<string>();
  let shareLast: ShareEncoded | null = null;
  let readShareInputs: () => ShareInputs = () => ({ selfHost: '', withToken: true, clientOrigin: '' });
  /** 分享弹窗登记：怎么读页面上那三个输入 */
  function bindShareInputs(read: () => ShareInputs): void {
    readShareInputs = read;
  }

  function collectShareSiteCandidates(): ShareCandidate[] {
    const selfInfo: SiteHealth = (!activeBase.value ? activeSiteInfoOf() : null) || fleetCache.value[''] || {};
    const info = agentInfo.value;
    const selfName = selfInfo.name || (info && !activeBase.value ? String(info.name || '') : '') || '当前面板站点';
    const selfTok = localStorage.getItem(TOKEN_KEY) || token.value || '';
    const list: ShareCandidate[] = [{ key: '__self__', isSelf: true, base: origin, name: selfName, note: '', token: selfTok }];
    for (const s of loadSavedServers()) {
      const fInfo: SiteHealth = (activeBase.value === s.base ? activeSiteInfoOf() : null) || fleetCache.value[s.base] || {};
      list.push({ key: s.base, isSelf: false, base: s.base, name: s.name || fInfo.name || '', note: s.note || '', token: s.token || '' });
    }
    return list;
  }
  /** 重读本页所在那台的代理信息（要它报的局域网地址）。读不到返回 null */
  async function ensureLocalAgentLanIps(): Promise<AgentInfo | null> {
    try {
      const resp = await rawRequest('/v1/info', { token: localStorage.getItem(TOKEN_KEY) || token.value || '', timeoutMs: 3000 });
      if (!resp.ok) return null;
      const info = await resp.json();
      return info && info.schema === 1 ? info : null;
    } catch (_) {
      return null;
    }
  }
  function writeSelfHost(value: string): void {
    shareForm.selfHostFill = { seq: shareForm.selfHostFill.seq + 1, value };
  }
  /**
   * 勾了本页这台、页面又是从本机回环地址打开的：要问客户机访问本机用哪个局域网地址。地址框空着就填代理报的第一个，
   * 下面列出代理报的几个；代理只听回环地址时提醒。不用问时只收起那一块，里面不动
   */
  function renderShareLoopbackHelper(localInfo?: AgentInfo | null): void {
    const needSelf = shareSelected.has('__self__') && isLoopbackOriginOrHost(location.hostname);
    shareForm.loopShown = needSelf;
    if (!needSelf) return;
    const port = location.port || '8600';
    const info = localInfo || (!activeBase.value ? agentInfo.value : null);
    const ips: string[] = info && Array.isArray(info.lan_ips) ? (info.lan_ips as string[]) : [];
    if (!readShareInputs().selfHost.trim() && ips.length) writeSelfHost(`${ips[0]}:${port}`);
    shareForm.chips = ips.length ? ips.map((ip) => `${ip}:${port}`) : null;
    shareForm.port = port;
    const listenStr = info && typeof info.listen === 'string' ? info.listen : '';
    shareForm.listenWarn = listenStr && isLoopbackOriginOrHost(listenStr)
      ? `提醒：当前本机代理仅监听 ${listenStr}（回环模式），其他客户机连过来前请确保服务端以 --listen 0.0.0.0:${port} 启动并放行防火墙。`
      : '';
  }
  function renderShareSiteChecklist(): void {
    shareForm.rows = collectShareSiteCandidates().map((c) => ({ ...c, title: c.name || hostOf(c.base), mask: maskTokenPreview(c.token), checked0: shareSelected.has(c.key) }));
    shareForm.rowsSeq++;
  }
  function shareOff(cls: string, text: string): void {
    shareLast = null;
    shareForm.link = '';
    shareForm.off = true;
    shareForm.msgCls = cls;
    shareForm.msgText = text;
  }
  /** 按勾选和三个输入重算链接和口令 */
  function refreshShareOutput(): void {
    const withToken = readShareInputs().withToken;
    shareForm.plainNote = !withToken;
    renderShareLoopbackHelper();
    const cands = collectShareSiteCandidates();
    shareForm.msgCls = 'field-msg';
    shareForm.msgText = '';
    const chosen: Array<{ base: string; name: string; note: string; token: string }> = [];
    for (const c of cands) {
      if (!shareSelected.has(c.key)) continue;
      let effBase = c.base;
      if (c.isSelf && isLoopbackOriginOrHost(location.hostname)) {
        const overrideBase: string = sanitizeStrictShareOrigin(readShareInputs().selfHost.trim());
        if (!overrideBase || isLoopbackOriginOrHost(overrideBase)) {
          shareOff('field-msg warn', '请先在上方填写客户机可访问本机的真实局域网 IP（不能用 127.0.0.1 / localhost，否则客户机会连回它自己）。');
          return;
        }
        effBase = overrideBase;
      }
      chosen.push({ base: effBase, name: c.name, note: c.note, token: c.token });
    }
    const clientOrigRaw = readShareInputs().clientOrigin.trim() || 'http://127.0.0.1:8600';
    const enc = encodeSiteSharePayload(chosen, { withToken, clientOrigin: clientOrigRaw, active: activeBase.value || (chosen[0] && chosen[0].base) || '' }) as ShareEncoded | { ok: false; error: string };
    if (!enc.ok) {
      shareOff('field-msg warn', enc.error);
      return;
    }
    shareLast = enc;
    shareForm.link = enc.link;
    shareForm.off = false;
    shareForm.msgText = `已就绪：共 ${enc.payload.sites.length} 台站点（${withToken ? '含访问令牌' : '不含令牌'}）。客户机点开链接或在「连接 / 导入站点」中粘贴即可同步。`;
  }
  /**
   * 打开分享框。onlyKey：只勾这一台（侧栏某一行的分享按钮，'' 是本页所在的那台）；不给：勾存着的几台，一台都没存就勾本页这台。
   * 页面是从本机回环地址打开的，再向本页这台要一次它报的局域网地址补上
   */
  async function openShareSitesModal(onlyKey?: string): Promise<void> {
    const cands = collectShareSiteCandidates();
    shareSelected.clear();
    if (onlyKey !== undefined) {
      shareSelected.add(onlyKey === '' ? '__self__' : onlyKey);
    } else {
      const remotes = cands.filter((c) => !c.isSelf);
      if (remotes.length) remotes.forEach((c) => shareSelected.add(c.key));
      else shareSelected.add('__self__');
    }
    renderShareSiteChecklist();
    refreshShareOutput();
    ui.showModal('site-share-modal');
    if (isLoopbackOriginOrHost(location.hostname)) {
      const localInfo = await ensureLocalAgentLanIps();
      if (localInfo && ui.isModalOpen('site-share-modal')) {
        renderShareLoopbackHelper(localInfo);
        refreshShareOutput();
      }
    }
  }
  function closeShareSitesModal(): void {
    ui.hideModal('site-share-modal');
  }
  function toggleAllShareSites(on: boolean): void {
    shareSelected.clear();
    if (on) collectShareSiteCandidates().forEach((c) => shareSelected.add(c.key));
    renderShareSiteChecklist();
    refreshShareOutput();
  }
  /** 清单里勾了或取消了一台。只重算链接，清单不重画 */
  function setSharePicked(key: string, on: boolean): void {
    if (on) shareSelected.add(key);
    else shareSelected.delete(key);
    refreshShareOutput();
  }
  /** 点了下面列的一个局域网地址：填进地址框 */
  function pickLanHost(hostPort: string): void {
    writeSelfHost(hostPort);
    refreshShareOutput();
  }
  async function copyShareOutput(kind: 'code' | 'link'): Promise<void> {
    if (!shareLast) return;
    const enc = shareLast;
    const text = kind === 'code' ? enc.code : enc.link;
    const ok = await copyText(text);
    const label = kind === 'code' ? '通用分享口令' : '客户机导入链接';
    if (ok) {
      ui.toast(`已复制${label}（共 ${enc.payload.sites.length} 台站点）`, 'ok');
    } else {
      shareForm.link = text;
      shareForm.selectOutSeq++;
      ui.toast('浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制', 'info');
    }
  }

  // =========================================================================
  // 导入（接替 openImportSitesModal、onImportInputChanged、applyParsedImportResult、probeImportCandidates、
  // renderImportPreviewList、syncImportConfirmButton、confirmImportSites、closeImportSitesModal）
  // =========================================================================
  const importForm = reactive({
    msgCls: 'field-msg',
    msgText: '',
    items: [] as ImportItem[],
    /** 预览每画一次加一，行的 key 带着它（同分享清单） */
    itemsSeq: 0,
    /** 要写进输入框的内容；seq 每次加一 */
    inputFill: { seq: 0, value: '' },
    /** 加一：选中输入框里的字 */
    selectSeq: 0
  });
  /** 勾了哪几台（预览里的序号） */
  const importPicked = reactive(new Set<number>());
  let importActiveHint = '';
  let importProbeSeq = 0;

  function writeImportInput(value: string): void {
    importForm.inputFill = { seq: importForm.inputFill.seq + 1, value };
  }
  function setImportItems(items: ImportItem[]): void {
    importForm.items = items;
    importForm.itemsSeq++;
  }
  /**
   * 打开导入框。prefillRaw：先填进输入框并解析；preParsed：地址栏带来的、已经解析好的分享内容
   * （输入框里只写一句来历，密文不再出现在页面上）
   */
  function openImportSitesModal(prefillRaw = '', preParsed: ParsedShare | null = null): void {
    importProbeSeq++;
    writeImportInput(prefillRaw || '');
    importForm.msgCls = 'field-msg';
    importForm.msgText = '';
    importPicked.clear();
    setImportItems([]);
    ui.showModal('site-import-modal', preParsed ? '#btn-site-import-confirm' : '#site-import-input');
    if (preParsed) {
      if (!preParsed.ok) {
        importForm.msgCls = 'field-msg err';
        importForm.msgText = '✕ 分享链接解析失败：' + (preParsed.error || '格式无效');
      } else {
        writeImportInput(`（来自打开的分享链接，共 ${(preParsed.sites || []).length} 台站点，地址栏密文已自动擦除）`);
        importForm.selectSeq++;
        applyParsedImportResult(preParsed);
      }
    } else if (prefillRaw) {
      onImportInput(prefillRaw);
    }
  }
  function closeImportSitesModal(): void {
    importProbeSeq++;
    ui.hideModal('site-import-modal');
  }
  /** 输入框里的内容变了：重新解析。清空了就收起预览 */
  function onImportInput(rawInput: string): void {
    const raw = String(rawInput || '').trim();
    if (!raw) {
      importPicked.clear();
      importForm.msgCls = 'field-msg';
      importForm.msgText = '';
      setImportItems([]);
      return;
    }
    applyParsedImportResult(parseSiteShareInput(raw));
  }
  function applyParsedImportResult(res: ParsedShare | null): void {
    importPicked.clear();
    if (!res || !res.ok) {
      importForm.msgCls = 'field-msg err';
      importForm.msgText = res && res.error ? '✕ ' + res.error : '';
      setImportItems([]);
      return;
    }
    const curTok = localStorage.getItem(TOKEN_KEY) || token.value || '';
    const planned: Array<Omit<ImportItem, 'probeText' | 'probeTone' | 'checked0'>> = planSiteShareMerge(res.sites, loadSavedServers(), origin, curTok);
    importActiveHint = res.active || '';
    planned.forEach((it, idx) => { if (it.defaultChecked) importPicked.add(idx); });
    if (importPicked.size === 0 && planned.length === 1 && planned[0].action === 'same') importPicked.add(0);
    importForm.msgCls = 'field-msg ok';
    importForm.msgText = `已解析出 ${planned.length} 台服务器站点，请核对勾选后确认导入：`;
    setImportItems(planned.map((it, idx) => ({ ...it, probeText: '', probeTone: '', checked0: importPicked.has(idx) })));
    void probeImportCandidates();
  }
  /** 预览里的每一台探一遍：是不是面板代理、带着要导入的令牌读不读得到代理信息。只采纳最后一次探的结果 */
  async function probeImportCandidates(): Promise<void> {
    const seq = ++importProbeSeq;
    const items = importForm.items;
    if (!items.length) return;
    for (const it of items) {
      it.probeText = '正在检测连通…';
      it.probeTone = '';
    }
    await Promise.all(items.map(async (it) => {
      try {
        const targetUrl = it.base === origin ? '' : it.base;
        const pr = await rawRequest(targetUrl + '/v1/ping', { timeoutMs: 3500 });
        if (seq !== importProbeSeq) return;
        if (!pr.ok) throw new Error('HTTP ' + pr.status);
        const ping = await pr.json();
        if (!ping || ping.agent !== 'deploy-dash-agent') throw new Error('非面板代理端口');
        const ir = await rawRequest(targetUrl + '/v1/info', { token: it.effectiveToken, timeoutMs: 3500 });
        if (seq !== importProbeSeq) return;
        if (ir.status === 401) {
          it.probeTone = 'warn';
          it.probeText = `代理在线（v${ping.agent_version || '—'}）· 需访问令牌`;
        } else if (ir.ok) {
          const info = await ir.json();
          if (!it.name && info && info.name) it.discoveredName = String(info.name).trim().slice(0, 64);
          it.probeTone = 'ok';
          it.probeText = `✓ 在线 · 站点 ${info && info.name ? info.name : '未命名'} · 代理 v${(info && info.agent_version) || ping.agent_version || '—'}`;
        } else {
          it.probeTone = 'warn';
          it.probeText = `代理在线 · /v1/info HTTP ${ir.status}`;
        }
      } catch (e) {
        if (seq !== importProbeSeq) return;
        it.probeTone = 'bad';
        it.probeText = '✕ 暂不可达（' + (e instanceof Error && e.message ? e.message : '连接超时或离线') + '，仍可先导入保存）';
      }
    }));
  }
  function setImportPicked(idx: number, on: boolean): void {
    if (on) importPicked.add(idx);
    else importPicked.delete(idx);
  }
  /**
   * 「导入选中站点」：勾着的存进列表（本页这台只换令牌），关框。doSwitch（「导入后立即切换」勾着）就切过去：
   * 分享时指明的那台在里面就切它，不然切第一台
   */
  function confirmImportSites(doSwitch: boolean): void {
    if (!importPicked.size) return;
    let added = 0, updated = 0, selfUpdated = false;
    let firstRemoteBase = '';
    let switchCandidate = '';
    importForm.items.forEach((it, i) => {
      if (!importPicked.has(i)) return;
      if (it.base === origin) {
        if (it.token) {
          token.value = it.token;
          localStorage.setItem(TOKEN_KEY, it.token);
          selfUpdated = true;
        }
        return;
      }
      saveServerEntry(it.base, it.token ? it.token : undefined, { name: it.name || it.discoveredName || '', note: it.note || undefined });
      if (it.action === 'add') added++;
      else updated++;
      if (!firstRemoteBase) firstRemoteBase = it.base;
      if (importActiveHint && it.base === importActiveHint) switchCandidate = it.base;
    });
    const targetSwitch = switchCandidate || firstRemoteBase;
    closeImportSitesModal();
    refreshSaved();
    void probeAll();
    for (const h of editHooks) if (h.imported) h.imported();
    if (doSwitch && targetSwitch && targetSwitch !== origin) {
      switchTarget(targetSwitch);
    } else if (selfUpdated && !activeBase.value) {
      for (const h of editHooks) if (h.selfTokenChanged) h.selfTokenChanged();
    }
    const parts: string[] = [];
    if (added) parts.push(`新增 ${added} 台`);
    if (updated) parts.push(`更新 ${updated} 台`);
    if (selfUpdated) parts.push('已更新当前面板令牌');
    ui.toast('站点同步完成：' + (parts.join('，') || '配置已就绪'), 'ok');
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
  /** 不经过 api() 的请求（升级包的分块上传）被当前服务器用 401 拒绝：和 api() 一样处理 */
  function requireAuth(message: string): void {
    authRequired(message);
  }

  return {
    origin, pageHost,
    token, activeBase, curSite, siteRows, epoch, agentInfo, fleetCache, sitesByBase, siteCollab, savedServers,
    sites, serverChoices, serverRows,
    loadSavedServers, refreshSaved, rememberedSite, rememberSite,
    getTokenForBase, getActiveToken, saveServerEntry, loginNameHint, signIn, takeTokenFromHash, takePendingImport,
    loadSites, settleCurSite, leaveLostSite, switchSite, loadAgentInfo,
    onTargetSwitch, switchTarget, removeSavedServer, onServerRemoved, probeAll, probeFleetTree, syncCollabFromFleet, syncCollabStatusRows, onAuthRequired, requireAuth,
    onServerEdit, bindActiveSiteInfo,
    serverForm, promptAddServer, promptAddCompareServer, openEditServerModal, closeServerModal, testServerForm, submitServerForm,
    switchManualToImport, switchImportToManual,
    shareForm, bindShareInputs, openShareSitesModal, closeShareSitesModal, toggleAllShareSites, setSharePicked, pickLanHost,
    refreshShareOutput, copyShareOutput,
    importForm, importPicked, openImportSitesModal, closeImportSitesModal, onImportInput, probeImportCandidates, setImportPicked,
    confirmImportSites
  };
});
