// 异地协同：总览（各台服务器上的同工程站点）、向导草稿（新建、加成员、改分库地址）、预检和下发、组状态的轮询、拓扑实况。
// 接替旧分片 j-collab.js、j3-collab-live.js 里碰状态和网络的部分，逐个函数对照；拼 HTML 的部分在 views/collab/ 下的组件里。
//
// 状态是一份普通对象（旧的 collabStage … collabReplayTimers，去掉 collab 前缀），不做深层响应：旧实现每改一处就
// renderCollab() 一次，这里改完调 render()，视图跟着 paint 重算，什么时候重画和旧实现一样。
// 共享密钥和 Broker 口令（旧的 collabSecrets）只放在本模块的 secrets 里，不进这份状态、不落任何存储；下发计划里带着它们
// （和旧实现一样），计划也只挂在内存里的草稿上。
//
// 协同的请求都指明了服务器，不绑定纪元：和旧实现一样靠 s.epoch（旧的 collabEpoch）自己核对，换了阶段就不再改界面。
// 页面上输入框的值以页面上的为准（契约 C10）：向导登记读法（bindCollabDom），旧实现读 #collab-body 的地方在这里现读。
import { defineStore } from 'pinia';
import { markRaw, ref } from 'vue';
import { sleep } from '../domain/core.js';
import {
  collabAllGroups, collabApiBase, collabBroadcastSteps, collabBrokerBase, collabGroupSig, collabCandidates, collabClassifyBackend,
  collabCodeKey, collabDeadItems, collabDissolveMatch, collabDissolveSteps, collabDraftMember,
  collabEntryVisible, collabErrMessage, collabFillHosts, collabFirewallText, collabGenerateSecrets, collabGroupIdConflict,
  collabGroupOf, collabIdOk, collabIntendGroupId, collabMakeDraft, collabMemberBlock, collabMemberByKey, collabMemberKey,
  collabOpLabel, collabOpenBucket, collabPlanFromDraft, collabPollDue, collabPrecheck, collabProjectByKey, collabRemoveSteps,
  collabRetryPlan, collabRunDeploy, collabRunSteps, collabSameMember, collabSelectedEdge, collabServerCapsOf,
  collabServerNameOf, collabSiteArg, collabStatusEntries, collabStatusPlan, collabSummaryText, collabUnwrap, collabUsername,
  convergence, validateCollabPlan
} from '../domain/collabPlan.js';
import { EVENTS_CAP, HISTORY_LIMIT, eventsMissing, eventsPath, inboxPath, mergeAfter, opOutcome } from '../domain/collabHistory';
import { liveEvents, liveMerge, livePollMs } from '../domain/collabLive.js';
import { api, type ApiData, type ApiOptions } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useLogStore } from './logStore';
import { COLLAB_VIEW_KEY } from './storageKeys';
import { useUiStore } from './uiStore';

/** 协同接口的答复和旧实现里的对象（站点、草稿、计划…）都按旧实现的字段用，这一层不逐个定类型；协同页的组件也用它 */
export type CollabData = ApiData;
type Loose = CollabData;

/** 操作弹窗（旧的 #collab-op-modal 是静态标记，打开时改标题、步骤、确定按钮）。哪一块显示看 s.opKind */
export interface CollabOp {
  /** 弹窗标题（#collab-op-title） */
  heading: string;
  /** 解散那一块输入框上的字 */
  dissolveLabel: string;
  dissolveSteps: string[];
  removeSteps: string[];
  rotateSteps: string[];
  okLabel: string;
  /** 确定按钮的类名：danger-solid 或 primary */
  okClass: string;
}

/** 操作弹窗里两个输入框的值（从页面上读的） */
export interface CollabOpForm {
  /** 解散要输入的组标识（#collab-dissolve-input） */
  dissolve: string;
  /** 移出以后轮换密钥（#collab-remove-rotate） */
  removeRotate: boolean;
}

/** 页面状态：名字对应旧的顶层变量（去掉 collab 前缀） */
export interface CollabState {
  stage: string;
  fleet: Loose[] | null;
  projects: Loose[];
  draft: Loose;
  busy: boolean;
  epoch: number;
  entryEpoch: number;
  fleetBusy: boolean;
  tickN: number;
  precheckRows: Loose;
  result: Loose;
  live: string;
  groupKey: string;
  snap: Loose;
  doctor: Loose;
  viewMode: string;
  memberOpen: string;
  topoSel: string;
  topoCache: Loose;
  opKind: string;
  opMember: string;
  opened: boolean;
  converge: Loose;
  booted: boolean;
  statusInFlight: boolean;
  refreshSeq: number;
  livePaused: boolean;
  liveOnlyActive: boolean;
  liveState: Loose;
  liveEvents: Loose[];
  guideOpen: boolean | null;
  guideStep: number;
  /** 中继那一块「组标识撞了」的提示（旧的 collabPatchBrokerMsg 直接改元素） */
  brokerMsg: string;
  op: CollabOp;
  /** 打开着的某一成员的同步记录（事件 / 收件箱）；没打开是 null */
  history: Loose;
  /** 组上操作没全做成时逐个成员的结果（opOutcome 加上 act）；没有是 null */
  opResult: Loose;
}

/** 向导登记的读法：旧实现在这些地方直接读 #collab-body 里的输入框 */
export interface CollabDom {
  /** 成员勾选框（data-collab-field=pick） */
  picks(): { member: string; checked: boolean; disabled: boolean }[];
  /** 组标识、端口两个输入框；页面上没有就是 null */
  groupId(): string | null;
  port(): string | null;
  /** 分库与地址：location、broker-host、advertise 三种输入框 */
  assignFields(): { member: string; field: string; value: string }[];
  /** 分库与地址：每个成员一组库勾选框（只算里面有勾选框的），nums 是勾着的库号 */
  assignDbs(): { member: string; nums: number[] }[];
  /** 操作弹窗的两个输入框：要用时现读，打开弹窗时立刻写进去 */
  opForm(): CollabOpForm;
  setOpForm(v: Partial<CollabOpForm>): void;
}

/** 点了哪个按钮：视图从按钮和它外层取的 data-* 属性（旧实现在 collabOnAct 里自己取） */
export interface CollabActCtx {
  /** 最近的 [data-collab-project] */
  project?: string;
  /** 最近的 [data-member] */
  member?: string;
  step?: string;
  taskId?: string;
  inboxId?: string;
  loc?: string;
  edgeKey?: string;
  nodeKey?: string;
}

// 没打开过时和旧页面的静态标记一样：标题「请确认」、确定按钮 danger-solid
const emptyOp = (): CollabOp => ({
  heading: '', dissolveLabel: '', dissolveSteps: [], removeSteps: [], rotateSteps: [], okLabel: '确定', okClass: 'danger-solid'
});

export const useCollabStore = defineStore('collab', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  // =========================================================================
  // 状态。secrets 只在这里，任何写入浏览器存储的路径都不经过它
  // =========================================================================
  // 旧的 collabStoredView()：组状态上次看的是列表还是拓扑
  function storedView(): string {
    try {
      const v = localStorage.getItem(COLLAB_VIEW_KEY);
      if (v === 'topo') return 'topo';
    } catch (_) { /* 读不到存储就按列表 */ }
    return 'list';
  }
  const s: CollabState = markRaw({
    stage: 'list', fleet: null, projects: [], draft: null, busy: false, epoch: 0, entryEpoch: 0, fleetBusy: false, tickN: 0,
    precheckRows: null, result: null, live: '', groupKey: '', snap: null, doctor: null, viewMode: storedView(), memberOpen: '',
    topoSel: '', topoCache: null, opKind: '', opMember: '', opened: false, converge: null, booted: false, statusInFlight: false,
    refreshSeq: 0, livePaused: false, liveOnlyActive: false, liveState: null, liveEvents: [], guideOpen: null, guideStep: 0,
    brokerMsg: '', op: emptyOp(), history: null, opResult: null
  });
  let secrets: Loose = null;
  let liveRequest = 0;
  let replayTimers: ReturnType<typeof setTimeout>[] = [];
  /** 重画的次数：视图读状态时依赖它 */
  const paint = ref(0);
  /** 顶栏「异地协同」页签显不显示（旧的 setHidden('tab-collab', …)） */
  const tabVisible = ref(false);
  function render(): void {
    paint.value += 1;
  }

  // 协同页登记的读写函数。没登记时（测试里只用 store）向导那几处什么都读不到，和旧实现找不到 #collab-body 一样；
  // 操作弹窗读写一份内存里的值
  let opMem: CollabOpForm = { dissolve: '', removeRotate: true };
  const noDom: CollabDom = {
    picks: () => [], groupId: () => null, port: () => null, assignFields: () => [], assignDbs: () => [],
    opForm: () => ({ ...opMem }),
    setOpForm: (v) => { opMem = { ...opMem, ...v }; }
  };
  let dom: CollabDom = noDom;
  let confirmedPlan: Loose = null;
  let retryOperation: (() => Promise<void>) | null = null;
  function bindCollabDom(io: CollabDom | null): void {
    dom = io || noDom;
  }

  /** 本页里有没有这次下发的密钥（视图只看有没有） */
  const hasSecrets = (): boolean => !!secrets;
  // 改签名的函数要的顶层状态，在这里现取
  const openBucket = (): Loose => collabOpenBucket(s.projects, s.groupKey);
  const planFromDraft = (): Loose => collabPlanFromDraft({ collabDraft: s.draft, collabFleet: s.fleet, collabSecrets: secrets });
  const statusPlan = (): Loose => collabStatusPlan({ collabProjects: s.projects, collabGroupKey: s.groupKey, collabFleet: s.fleet, collabSecrets: secrets, location: window.location });
  const serverCapsOf = (m: Loose): Loose => collabServerCapsOf({ collabFleet: s.fleet, agentInfo: fleet.agentInfo }, m);
  const brokerBase = (group: Loose): string => collabBrokerBase({ collabFleet: s.fleet, location: window.location }, group);
  const summaryText = (): string => collabSummaryText({ collabStage: s.stage, collabSecrets: secrets, collabBusy: s.busy, collabLive: s.live, collabResult: s.result, collabFleet: s.fleet });
  const statusEntries = (open: Loose): Loose[] => collabStatusEntries(s.snap, open);
  const firewallText = (): string => collabFirewallText(s.draft, s.fleet);

  // 旧签名 api(path, opts, base, token)：指明了服务器，不绑定纪元（和 walkBridge 里转旧签名的写法一样）
  const oldApi = (path: string, opts: ApiOptions, base: string, token: string): Promise<ApiData> =>
    api(path, opts, { base, token, bind: false });

  // =========================================================================
  // 去读各台服务器的库号、读页面上的输入框
  // =========================================================================
  // 旧的 collabLoadDbnums(member, epoch)
  async function loadDbnums(member: Loose, epoch: number): Promise<void> {
    try {
      const res = await oldApi('/v1/dbnums', { site: collabSiteArg(member), silentAuth: true }, collabApiBase(member), fleet.getTokenForBase(collabApiBase(member)));
      if (epoch !== s.epoch) return;
      if (res && res.at == null && (!(res.dbnums) || !res.dbnums.length)) {
        member.dbnums = [];
        member.dbnumsErr = '设计库清单还没到，过一会儿再读';
      } else {
        member.dbnums = (res && res.dbnums) || [];
        member.dbnumsErr = '';
      }
    } catch (e) {
      if (epoch !== s.epoch) return;
      member.dbnums = [];
      member.dbnumsErr = collabErrMessage(e);
    }
    // 旧的 collabFillDbs()：重画库勾选框
    render();
  }
  // 旧的 collabEnsureDbnums()
  function ensureDbnums(): void {
    const epoch = s.epoch;
    (s.draft.members || []).forEach((m: Loose) => {
      if (!m.picked || m.dbnums) return;
      m.dbnums = null;
      loadDbnums(m, epoch);
    });
  }
  // 旧的 collabReadBrokerDom()
  function readBrokerDom(): void {
    if (!s.draft) return;
    const gid = dom.groupId();
    if (gid != null && s.draft.mode !== 'add') s.draft.group_id = gid.trim();
    const port = dom.port();
    if (port != null) s.draft.brokerPort = Number(port);
  }
  // 旧的 collabReadAssignDom()
  function readAssignDom(): void {
    if (!s.draft) return;
    dom.assignFields().forEach((el) => {
      const m = collabDraftMember(s.draft, el.member);
      if (!m) return;
      const f = el.field;
      if (f === 'location') m.location = el.value.trim();
      else if (f === 'broker-host' && m.broker_host !== el.value.trim()) { m.broker_host = el.value.trim(); m.broker_host_edited = true; }
      else if (f === 'advertise') { m.advertise_base = el.value.trim(); m.advertise_edited = true; }
    });
    dom.assignDbs().forEach((box) => {
      const m = collabDraftMember(s.draft, box.member);
      if (!m) return;
      m.location_dbs = box.nums;
    });
  }
  function portIssue(): string {
    const port = s.draft.brokerPort;
    return Number.isInteger(port) && port >= 1 && port <= 65535 ? '' : '端口要在 1 到 65535';
  }
  // 旧的 collabPatchBrokerMsg()：组标识或端口改了，重算「组标识撞了」的提示
  function patchBrokerMsg(): void {
    if (!s.draft) return;
    readBrokerDom();
    const conflict = collabGroupIdConflict(collabIntendGroupId(s.draft), s.draft.project_code, collabAllGroups(s.projects));
    s.brokerMsg = conflict.conflict ? '组标识和工程「' + conflict.project_code + '」的组撞了' : portIssue();
    render();
  }

  // =========================================================================
  // 列表：哪几台服务器、各台有什么站点、哪些已经建了组
  // =========================================================================
  // 旧的 collabServerList()：本页这台加上浏览器里存着的另外几台
  function serverList(): Loose[] {
    const selfOrigin = (typeof location !== 'undefined' && location.origin) ? location.origin : '';
    const info = fleet.agentInfo as Loose;
    const selfName = (info && !fleet.activeBase && info.name) ? info.name : '';
    const list: Loose[] = [{ base: '', origin: selfOrigin, name: selfName }];
    const saved = fleet.loadSavedServers();
    for (let i = 0; i < saved.length; i++) {
      const sv = saved[i] as Loose;
      if (!sv || !sv.base || sv.base === selfOrigin) continue;
      list.push({ base: sv.base, origin: sv.base, name: sv.name || '' });
    }
    return list;
  }
  // 旧的 collabProbeSite(server, row, stale)
  async function probeSite(server: Loose, row: Loose, stale: () => boolean, skipStatus = false): Promise<Loose> {
    const base = server.base;
    const token = fleet.getTokenForBase(base);
    const isDefault = !!(row && row.is_default);
    const siteArg = isDefault ? '' : String((row && row.name) || '');
    const opt = { site: siteArg, silentAuth: true };
    let code = String((row && row.code) || '').trim();
    let backendPort = row && row.ports && row.ports.backend || 0;
    let siteName = String((row && row.name) || '');
    if (!code || !backendPort) {
      try {
        const cfg = await oldApi('/v1/config', opt, base, token);
        const p = cfg && cfg.project;
        if (!code && p && p.code) code = String(p.code).trim();
        if (!siteName && p && p.name) siteName = String(p.name);
        if (!backendPort && cfg && Array.isArray(cfg.services)) {
          const be = cfg.services.find((x: Loose) => x && x.name === 'backend');
          if (be && be.port) backendPort = Number(be.port) || 0;
        }
      } catch (_) { /* 读不到配置就按站点清单里的 */ }
    }
    if (stale()) return null;
    let backend = 'unknown';
    let status: Loose = null;
    if (!skipStatus) try {
      const res = await oldApi('/v1/collab/status', opt, base, token);
      status = collabUnwrap(res);
      backend = 'up';
    } catch (e) {
      backend = collabClassifyBackend(e);
    }
    if (stale()) return null;
    let configGroupId = '';
    let config: Loose = null;
    let writeGuard: Loose = null;
    let managementIssue = '没有读到协同配置，请刷新后重试';
    try {
      const res = await oldApi('/v1/collab/config', opt, base, token);
      const cfg = collabUnwrap(res);
      const c = cfg && cfg.config ? cfg.config : null;
      config = c;
      writeGuard = cfg.write_guard;
      managementIssue = !server.caps.includes('collab.management.v1') ? '请升级站点代理'
        : cfg.parse_error ? '协同配置解析失败'
        : !writeGuard || writeGuard.protocol !== 1 ? '请升级协同后端或核对运行配置'
        : cfg.backend_project_code !== writeGuard.project_code || collabCodeKey(cfg.backend_project_code) !== collabCodeKey(code) ? '工程代号不匹配'
        : res.site && siteName && res.site !== siteName ? '站点标识不匹配' : '';
      if (res.site) siteName = res.site;
      if (skipStatus) backend = cfg?.parse_error ? 'unknown' : 'up';
      if (c && c.group_id) configGroupId = String(c.group_id);
    } catch (_) { /* 没有协同配置就是没进组 */ }
    let group: Loose = null;
    let parseError = false;
    try {
      const res = await oldApi('/v1/collab/group', opt, base, token);
      const data = collabUnwrap(res);
      parseError = !!data.parse_error || !Object.hasOwn(data, 'group') || !!(res.site && res.site !== siteName);
      group = collabGroupOf(res);
    } catch (_) { parseError = true; }
    if (parseError) managementIssue = '无法核实组定义';
    if (row.read_only) managementIssue = '站点为只读';
    if (stale()) return null;
    return {
      name: siteName, site: siteName, is_default: isDefault, siteKey: siteArg, code: code, state: (row && row.state) || '',
      ports: { backend: backendPort }, backend: backend, backendPort: backendPort,
      config, writeGuard, managementIssue, configGroupId: configGroupId, group: group, parseError: parseError, status: status
    };
  }
  // 旧的 collabProbeServer(server, stale)
  async function probeServer(server: Loose, stale: () => boolean, skipStatus = false): Promise<Loose> {
    const base = server.base || '';
    const token = fleet.getTokenForBase(base);
    const quiet = { site: '', silentAuth: true };
    let info: Loose = null;
    try {
      info = await oldApi('/v1/info', quiet, base, token);
    } catch (e) {
      if (stale()) return null;
      return { origin: server.origin, base: base, name: server.name || '', caps: [], error: collabErrMessage(e), sites: [], broker: null };
    }
    if (stale()) return null;
    const caps = info && Array.isArray(info.caps) ? info.caps.slice() : [];
    const out: Loose = { origin: server.origin, base: base, name: server.name || (info && info.name) || '', caps: caps, error: '', sites: [], broker: null };
    if (caps.indexOf('broker.v1') >= 0) {
      try { out.broker = await oldApi('/v1/broker/status', quiet, base, token); }
      catch (e) { out.broker = { error: collabErrMessage(e) }; }
    }
    if (stale()) return null;
    if (caps.indexOf('collab.v1') < 0) return out;
    let rows: Loose = null;
    try {
      const list = await oldApi('/v1/sites', quiet, base, token);
      if (list && Array.isArray(list.sites)) rows = list.sites;
    } catch (_) { /* 老代理没有站点清单，当作只有默认站点 */ }
    if (stale()) return null;
    if (!rows) rows = [{ name: '', is_default: true, state: 'configured', ports: null, code: '' }];
    const sites: Loose[] = [];
    for (let i = 0; i < rows.length; i++) {
      if (rows[i] && rows[i].state === 'missing') continue;
      const one = await probeSite(out, rows[i], stale, skipStatus);
      if (stale()) return null;
      if (one && String(one.code || '').trim()) sites.push(one);
    }
    out.sites = sites;
    return stale() ? null : out;
  }
  // 旧的 collabRefreshEntry()：只问各台的能力，决定「异地协同」页签显不显示
  async function refreshEntry(): Promise<void> {
    const epoch = ++s.entryEpoch;
    const servers = serverList();
    const caps = await Promise.all(servers.map(async (sv) => {
      try {
        const info = await oldApi('/v1/info', { site: '', silentAuth: true }, sv.base, fleet.getTokenForBase(sv.base));
        return info && Array.isArray(info.caps) ? info.caps : [];
      } catch (_) { return []; }
    }));
    if (epoch !== s.entryEpoch) return;
    const show = collabEntryVisible(caps.map((c) => ({ caps: c })));
    tabVisible.value = show;
    if (!show && ui.curView === 'collab') ui.switchView('overview');
  }
  // 旧的 collabRefreshFleet()
  async function refreshFleet(forStatus = false): Promise<void> {
    if (s.fleetBusy) return;
    s.fleetBusy = true;
    render();
    const epoch = s.epoch;
    try {
      const servers = serverList();
      const probed = await Promise.all(servers.map((sv) => probeServer(sv, () => epoch !== s.epoch, forStatus)));
      if (epoch !== s.epoch) return;
      s.fleet = probed.filter(Boolean);
      const found = collabCandidates(s.fleet);
      s.projects = found.projects;
      tabVisible.value = !!found.visible;
      if (!found.visible && ui.curView === 'collab') ui.switchView('overview');
    } finally {
      s.fleetBusy = false;
      render();
    }
  }

  // =========================================================================
  // 向导：选成员和中继 → 分库与地址 → 预检 → 下发
  // =========================================================================
  // 旧的 collabSend(req)
  function send(req: Loose): Promise<ApiData> {
    const base = req.base || '';
    const opts: ApiOptions = { method: req.method || 'GET', site: req.site == null ? '' : req.site };
    if (req.silent) opts.silentAuth = true;
    if (req.body !== undefined) opts.body = JSON.stringify(req.body);
    return oldApi(req.path, opts, base, fleet.getTokenForBase(base));
  }
  // 旧的 collabIo(epoch)：下发引擎（domain 里的 collabRunDeploy、collabRunSteps）用的发请求和等待
  function io(epoch: number): Loose {
    return {
      activateWaitMs: 120000,
      activateGapMs: 5000,
      sleep: (ms: number) => sleep(ms),
      alive: () => epoch === s.epoch,
      call: async (req: Loose) => {
        s.live = collabOpLabel(req.op);
        if (ui.curView === 'collab') render();
        const sent = Object.assign({}, req, { silent: false });
        return send(sent);
      }
    };
  }
  // 旧的 collabMakeDraft(project, mode)：新草稿和要留的密钥写回来，预检和下发的结果清掉
  function makeDraft(project: Loose, mode: string): void {
    const made = collabMakeDraft(project, mode, secrets);
    s.draft = made.draft;
    secrets = made.secrets;
    s.precheckRows = null;
    s.result = null;
    s.converge = null;
  }
  // 旧的 collabGoWizard(project, mode)
  function goWizard(project: Loose, mode: string): void {
    const issue = mode !== 'create' && groupIssue(project);
    if (issue) {
      ui.toast(issue, 'warn');
      return;
    }
    s.epoch += 1;
    makeDraft(project, mode);
    if (mode === 'edit' && (s.draft.members || []).filter((m: Loose) => m.picked).length >= 2) {
      collabFillHosts(s.draft, s.fleet);
      s.stage = 'assign';
      s.groupKey = '';
      render();
      ensureDbnums();
      return;
    }
    s.stage = 'members';
    s.groupKey = '';
    render();
  }
  // 旧的 collabNext()
  function next(): void {
    if (!s.draft) return;
    if (s.stage === 'members' || s.stage === 'broker') {
      dom.picks().forEach((el) => {
        const m = collabDraftMember(s.draft, el.member);
        if (m && !m.locked && !el.disabled) m.picked = !!el.checked;
      });
      readBrokerDom();
      const gidNow = collabIntendGroupId(s.draft);
      s.draft.group_id = gidNow;
      (s.draft.members || []).forEach((m: Loose) => {
        if (m.locked) m.picked = true;
        else if (collabMemberBlock(m, gidNow)) m.picked = false;
      });
      const picked = (s.draft.members || []).filter((m: Loose) => m.picked);
      const fresh = picked.filter((m: Loose) => !m.locked);
      if (picked.length < 2) { ui.toast('至少勾选 2 个成员', 'warn'); return; }
      if (s.draft.mode === 'add' && !fresh.length) { ui.toast('先勾一个还没进组的站点', 'warn'); return; }
      if (!collabIdOk(s.draft.group_id)) { ui.toast('组标识不合格式', 'warn'); return; }
      const conflict = collabGroupIdConflict(s.draft.group_id, s.draft.project_code, collabAllGroups(s.projects));
      if (conflict.conflict) { ui.toast('这个组标识已经用在工程「' + conflict.project_code + '」上', 'warn'); return; }
      if (!s.draft.brokerOrigin) { ui.toast('先选一台中继', 'warn'); return; }
      if (portIssue()) { ui.toast(portIssue(), 'warn'); return; }
      collabFillHosts(s.draft, s.fleet);
      s.stage = 'assign';
      render();
      ensureDbnums();
      return;
    }
    if (s.stage === 'assign' || s.stage === 'check') {
      readAssignDom();
      const check = validateCollabPlan(planFromDraft());
      if (!check.ok) { ui.toast(check.errors[0].message, 'warn'); render(); return; }
      if (!secrets && (s.draft.mode === 'add' || s.draft.mode === 'edit')) {
        s.draft.forceRotate = true;
        ui.toast('本页没有上次的密钥，本次下发会一并轮换全组密钥', 'warn');
      }
      startPrecheck();
    }
  }
  // 旧的 collabStartPrecheck()
  async function startPrecheck(): Promise<void> {
    const epoch = ++s.epoch;
    s.stage = 'precheck';
    s.busy = true;
    s.precheckRows = null;
    if (!secrets) secrets = collabGenerateSecrets();
    const plan = planFromDraft();
    s.draft._plan = plan;
    render();
    try {
      const rows = await collabPrecheck(plan, secrets, (req: Loose) => send(Object.assign({ silent: true }, req)));
      if (epoch !== s.epoch) return;
      s.precheckRows = rows;
    } catch (e) {
      if (epoch !== s.epoch) return;
      s.precheckRows = { ok: false, rows: [{ kind: 'broker', ok: false, message: collabErrMessage(e) }] };
    } finally {
      if (epoch === s.epoch) s.busy = false;
    }
    if (epoch === s.epoch) render();
  }
  // 旧的 collabStartDeploy(plan)
  async function startDeploy(plan: Loose): Promise<void> {
    const epoch = ++s.epoch;
    s.stage = 'progress';
    s.busy = true;
    s.result = null;
    s.converge = null;
    s.snap = null;
    s.live = '正在下发…';
    // 从组状态直接轮换时没有向导草稿。只保存本轮实际下发的成员，供进度和单站重试使用。
    s.draft ??= { mode: plan.mode, project_code: plan.project_code };
    s.draft._plan = plan;
    render();
    let result: Loose = null;
    try {
      result = await collabRunDeploy(plan, io(epoch));
    } catch (e) {
      result = { ok: false, error: collabErrMessage(e) };
    } finally {
      if (epoch === s.epoch) s.busy = false;
    }
    if (epoch !== s.epoch) return;
    s.result = result;
    s.live = '';
    render();
    if (result && result.ok && !result.stopped) {
      await waitConverge(plan, epoch);
    }
    if (epoch === s.epoch) render();
  }
  // 旧的 collabConfirmDeploy()
  async function confirmDeploy(): Promise<void> {
    if (!s.precheckRows || !s.precheckRows.ok || !secrets) return;
    const plan = s.draft?._plan;
    const before = s.epoch;
    if (!plan) return;
    const ok = await ui.askConfirm({
      title: '下发并激活？',
      body: '将向 ' + plan.members.length + ' 个成员写入协同配置并激活。' + (plan.forceRotate ? '将同时轮换全组密钥和中继口令。' : '口令和共享密钥不写进组定义。'),
      okLabel: '下发并激活'
    });
    if (!ok || s.busy || before !== s.epoch || plan !== s.draft?._plan) return;
    s.draft.plannedRev = plan.plannedRev;
    await startDeploy(plan);
  }
  // 旧的 collabRetryFrom(act, memberKey)
  function retryFrom(act: string, memberKey: string): void {
    const plan = s.draft && s.draft._plan;
    if (!plan || !s.result || !secrets) { rotate(); return; }
    const nextPlan = act === 'retry-broker' ? collabRetryPlan(plan, s.result) : collabRetryPlan(plan, s.result, memberKey);
    if (!nextPlan) { ui.toast('没有可以单独重试的那一步', 'warn'); return; }
    nextPlan.secrets = secrets;
    startDeploy(nextPlan);
  }
  // 旧的 collabWaitConverge(plan, epoch)：下发做完以后每 5 秒看一次全组连没连上，最多 120 秒；没收敛就问各成员的预检
  async function waitConverge(plan: Loose, epoch: number): Promise<void> {
    const t0 = Date.now();
    while (Date.now() - t0 < 120000) {
      if (epoch !== s.epoch) return;
      const rows = await readSnap(plan, epoch);
      if (!rows || epoch !== s.epoch) return;
      s.snap = { rows: rows, doctors: [] };
      const got = convergence(rows.map((r: Loose) => r.status), rows.map((r: Loose) => r.peers), rows.length, rows.map((r: Loose) => r.location));
      for (const row of rows) {
        const generation = s.result?.generations?.[row.key];
        if (generation && (!row.status?.active || row.status?.running_generation !== generation || row.status?.config_generation !== generation)) {
          got.ok = false;
          got.reasons.push(row.location + ' 尚未确认目标配置');
        }
      }
      s.converge = got;
      render();
      if (got.ok) return;
      await sleep(5000);
    }
    if (epoch !== s.epoch) return;
    s.converge = { ...s.converge, timedOut: true };
    const rows = (s.snap && s.snap.rows) || [];
    const doctors: Loose[] = [];
    for (let i = 0; i < rows.length; i++) {
      if (epoch !== s.epoch) return;
      try {
        const m = (plan.members || [])[i];
        const res = await oldApi('/v1/collab/doctor', { site: collabSiteArg(m), silentAuth: true }, collabApiBase(m), fleet.getTokenForBase(collabApiBase(m)));
        const data = collabUnwrap(res);
        (data.checks || []).forEach((c: Loose) => {
          if (c && (c.status === 'fail' || c.status === 'warn')) doctors.push(Object.assign({ location: m.location }, c));
        });
      } catch (_) { /* 问不到就少一台的 */ }
    }
    if (s.snap) s.snap.doctors = doctors;
    render();
  }

  // =========================================================================
  // 组状态：各成员的状态、对端、收件箱、实况，中继的状态
  // =========================================================================
  // 旧的 collabReadSnap(plan, epoch)
  async function readSnap(plan: Loose, epoch: number | null, withActivity = true): Promise<Loose[] | null> {
    const members = (plan && plan.members) || [];
    const rows = await Promise.all(members.map(async (m: Loose) => {
      const key = collabMemberKey(m);
      if (m.missing) return { key, location: m.location, activityDegraded: true };
      const base = collabApiBase(m);
      const site = collabSiteArg(m);
      const caps = serverCapsOf(m);
      const hasActivityCap = !caps || caps.indexOf('collab.activity.v1') >= 0;
      let status: Loose = null;
      let peers: Loose = null;
      try { status = collabUnwrap(await oldApi('/v1/collab/status', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base))); }
      catch (e) { status = null; }
      try { peers = collabUnwrap(await oldApi('/v1/collab/peers', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base))); }
      catch (e) { peers = null; }
      let inbox: Loose = null;
      try { inbox = collabUnwrap(await oldApi('/v1/collab/inbox?limit=15', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base))); }
      catch (e) { inbox = null; }
      let activity: Loose = null;
      let activityDegraded = !hasActivityCap;
      if (withActivity && hasActivityCap && !document.hidden) {
        try {
          activity = collabUnwrap(await oldApi('/v1/collab/activity?recent=20', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base)));
        } catch (e) {
          activity = null;
          activityDegraded = true;
        }
      }
      return { key: key, location: m.location, status: status, peers: peers, inbox: inbox, activity: activity, activityDegraded: activityDegraded, caps: caps };
    }));
    if (epoch != null && epoch !== s.epoch) return null;
    return rows;
  }
  // 旧的 collabReadBroker(latest)
  async function readBroker(latest: Loose): Promise<Loose> {
    if (!s.fleet?.some(server => server.origin && server.origin === latest?.broker?.server)) return null;
    const base = brokerBase(latest);
    const port = Number(latest.broker.port) || 1883;
    try {
      return collabUnwrap(await oldApi('/v1/broker/status?port=' + encodeURIComponent(String(port)), { site: '', silentAuth: true }, base, fleet.getTokenForBase(base)));
    } catch (_) {
      return null;
    }
  }
  // 站点提供请求路由，组定义提供 location。未发现的站点不能回落到本机。
  const membersOf = (open: Loose): Loose[] => collabStatusEntries(null, open).map(({ site, member }: Loose) =>
    site ? { ...site, location: member.location } : { ...member, missing: true });
  function groupIssue(project: Loose): string {
    const buckets = project.group?.buckets;
    if (!buckets?.length) return '';
    if (buckets.length > 1) return '同一工程存在多个组标识（' + buckets.map((b: Loose) => b.group_id).join('、') + '），仅展示 ' + buckets[0].group_id + '。请核对各站点的组定义。';
    const bucket = buckets[0];
    if (!s.fleet?.some(server => server.origin && server.origin === bucket.latest.broker?.server)) return '未找到中继服务器，请核对服务器列表和组定义。';
    if (bucket.behind?.some((r: Loose) => r.rev === bucket.maxRev)) return '相同版本的组定义内容不同，请核对各站点后再操作。';
    const missing = membersOf({ project, bucket }).filter(m => m.missing);
    if (missing.length) return '未找到站点 ' + missing.map(m => m.location).join('、') + '。请检查服务器连接，返回工程列表刷新。';
    const invalid = membersOf({ project, bucket }).filter(m => m.managementIssue || !m.group || !m.config);
    if (invalid.length) return '组管理只读。' + invalid.map(m => m.location + ' · ' + (m.managementIssue || '未读到组定义或已保存配置')).join('，') + '。现有同步保持运行。';
    return '';
  }
  function memberSite(key: string): Loose {
    return statusEntries(openBucket()).find(e => e.key === key)?.site;
  }
  // 旧的 collabRefreshStatus()
  async function refreshStatus(): Promise<void> {
    const open = openBucket();
    if (!open || s.busy) return;
    const epoch = s.epoch;
    const seq = ++s.refreshSeq;
    s.statusInFlight = true;
    render();
    const latest = open.bucket.latest;
    const members = membersOf(open);
    try {
      const pair = await Promise.all([readSnap({ members }, epoch, !s.livePaused), readBroker(latest)]);
      if (!pair[0] || epoch !== s.epoch || seq !== s.refreshSeq || s.stage !== 'status') return;
      const now = Date.now();
      s.snap = { rows: pair[0], doctors: (s.snap && s.snap.doctors) || [], broker: pair[1], at: now };
      if (!s.livePaused && !document.hidden) updateLive(latest, pair[0], now);
    } finally {
      if (seq === s.refreshSeq) {
        s.statusInFlight = false;
        render();
      }
    }
  }
  // 旧的 collabRefreshLiveOnly()：拓扑视图下每 2 秒只拉一次各成员的 activity，全量刷新在途时让路，免得旧结果反盖
  function updateLive(latest: Loose, rows: Loose[], now: number): void {
    // 第一帧只作基线，避免把打开面板前已完成的历史任务当成新传输回放。
    s.liveEvents = s.liveState ? liveEvents(s.liveState, { rows }, now) : [];
    s.liveState = liveMerge(latest, rows, now, s.liveState);
    if (s.viewMode === 'topo') scheduleSyntheticReplay(s.liveEvents, latest, rows, now);
  }
  async function refreshLiveOnly(): Promise<void> {
    const open = openBucket();
    if (document.hidden || !open || s.busy || s.livePaused || s.statusInFlight || s.stage !== 'status' || (liveRequest && liveRequest === s.refreshSeq)) return;
    const epoch = s.epoch;
    const seq = ++s.refreshSeq;
    liveRequest = seq;
    const latest = open.bucket.latest;
    const prevRows = (s.snap && s.snap.rows) || [];
    const members = membersOf(open);
    const rows = await Promise.all(members.map(async (m: Loose) => {
      const key = collabMemberKey(m);
      const base = collabApiBase(m);
      const site = collabSiteArg(m);
      const caps = serverCapsOf(m);
      const prev = prevRows.find((row: Loose) => row.key === key);
      if (m.missing) return { key, location: m.location, activityDegraded: true };
      const hasActivityCap = (!caps || caps.indexOf('collab.activity.v1') >= 0) && !(prev?.activityDegraded && prev.inbox);
      let activity: Loose = null;
      let activityDegraded = !hasActivityCap;
      let inbox = prev ? prev.inbox : null;
      if (hasActivityCap) {
        try {
          activity = collabUnwrap(await oldApi('/v1/collab/activity?recent=20', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base)));
        } catch (e) {
          activity = null;
          activityDegraded = true;
        }
      }
      if (activityDegraded) {
        try {
          inbox = collabUnwrap(await oldApi('/v1/collab/inbox?limit=15', { site: site, silentAuth: true }, base, fleet.getTokenForBase(base)));
        } catch (_) { inbox = null; }
      }
      return {
        key: key,
        location: m.location,
        status: prev ? prev.status : null,
        peers: prev ? prev.peers : null,
        inbox: inbox,
        activity: activity,
        activityDegraded: activityDegraded,
        caps: caps
      };
    })).finally(() => { if (liveRequest === seq) liveRequest = 0; });
    if (epoch !== s.epoch || seq !== s.refreshSeq || s.stage !== 'status' || s.livePaused) return;
    s.snap = { ...s.snap, rows };
    updateLive(latest, rows, Date.now());
    render();
  }
  // 旧的 collabReducedMotion()
  function reducedMotion(): boolean {
    try {
      return typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
    } catch (_) {
      return false;
    }
  }
  // 旧的 collabClearReplayTimers()：清理上一轮未执行完的小文件合成回放定时器
  function clearReplayTimers(): void {
    while (replayTimers.length) {
      clearTimeout(replayTimers.pop());
    }
  }
  // 旧的 collabScheduleSyntheticReplay(events, latest, baseRows, baseNow)：
  // 小文件在两次轮询之间直接落盘的四步合成事件（0 / 400 / 800 / 1400ms）驱动到拓扑图过渡帧
  function endReplay(): void {
    if (!replayTimers.length) return;
    clearReplayTimers();
    const open = openBucket();
    if (open && s.snap) s.liveState = liveMerge(open.bucket.latest, s.snap.rows, Date.now(), s.liveState);
  }
  function scheduleSyntheticReplay(events: Loose[], latest: Loose, baseRows: Loose[], baseNow: number): void {
    clearReplayTimers();
    if (!Array.isArray(events) || !events.length || reducedMotion()) return;
    const syn = events.filter((ev) => ev && ev.synthetic && ev.from && ev.to);
    if (!syn.length) return;
    const offsets = [0, 400, 800, 1400];
    offsets.forEach((offsetMs) => {
      const frameEvs = syn.filter((ev) => Number(ev.offsetMs) === offsetMs);
      if (!frameEvs.length) return;
      const applyFrame = (): void => {
        if (s.stage !== 'status' || s.livePaused || !s.liveState) return;
        for (let i = 0; i < frameEvs.length; i++) {
          const ev = frameEvs[i];
          const code = (ev.dbnum != null ? String(ev.dbnum) : '文件') + (ev.sesno != null ? ('·s' + ev.sesno) : '');
          const mKey = 'mqtt:' + ev.from;
          const subKey = 'mqtt:' + ev.to;
          const dKey = 'dl:' + ev.from + '->' + ev.to;
          if (ev.stage === 'publish') {
            s.liveState.nodeLive[ev.from] = {
              location: ev.from, state: 'publish', text: '回放 · 发布 ' + code, percent: null, flash: true, taskId: '', incrementState: ''
            };
            s.liveState.edgeLive[mKey] = {
              key: mKey, liveState: 'broadcast', flying: true, flowing: false, chip: '广播 ' + code, concurrentCount: 1, items: [code]
            };
          } else if (ev.stage === 'broadcast') {
            s.liveState.edgeLive[subKey] = {
              key: subKey, liveState: 'broadcast', flying: true, flowing: false, chip: '投递 ' + code, concurrentCount: 1, items: [code]
            };
          } else if (ev.stage === 'download') {
            delete s.liveState.edgeLive[mKey];
            delete s.liveState.edgeLive[subKey];
            s.liveState.edgeLive[dKey] = {
              key: dKey, liveState: 'downloading', flying: false, flowing: true, percent: null, chip: '回放 · ' + code, concurrentCount: 1, items: [code]
            };
            s.liveState.nodeLive[ev.to] = {
              location: ev.to, state: 'downloading', text: '回放 · 下载 ' + code, percent: null, flash: false, taskId: '', incrementState: ''
            };
          } else if (ev.stage === 'landed') {
            s.liveState = liveMerge(latest, baseRows, (baseNow || Date.now()) + offsetMs, s.liveState);
          }
        }
        // 旧的 collabPaintStatus()
        render();
      };
      if (offsetMs <= 0) {
        applyFrame();
      } else {
        replayTimers.push(setTimeout(applyFrame, offsetMs));
      }
    });
  }
  // 旧的 collabGoStatus(project)
  function goStatus(project: Loose): void {
    clearReplayTimers();
    s.snap = null;
    s.liveState = null;
    s.liveEvents = [];
    s.livePaused = false;
    s.liveOnlyActive = false;
    s.stage = 'status';
    s.groupKey = project.key;
    s.draft = null;
    secrets = null;
    retryOperation = null;
    s.doctor = null;
    s.memberOpen = '';
    s.topoSel = '';
    s.topoCache = null;
    s.history = null;
    s.opResult = null;
    s.epoch += 1;
    render();
    refreshStatus();
  }
  // 旧的 collabSetView(view)：组状态看列表还是拓扑，记在浏览器里
  function setView(view: string): void {
    s.viewMode = view === 'topo' ? 'topo' : 'list';
    if (s.viewMode === 'list') endReplay();
    try { localStorage.setItem(COLLAB_VIEW_KEY, s.viewMode); } catch (_) { /* 存不了就只在这一次 */ }
    render();
  }
  // 旧的 collabToggleDoctor(memberKey)：问这一台重新预检
  async function toggleDoctor(memberKey: string): Promise<void> {
    const m = memberSite(memberKey);
    if (!m) return;
    s.memberOpen = memberKey;
    const pending = { key: memberKey, loading: true, checks: [], error: '' };
    s.doctor = pending;
    render();
    try {
      const res = await oldApi('/v1/collab/doctor', { site: collabSiteArg(m), silentAuth: true }, collabApiBase(m), fleet.getTokenForBase(collabApiBase(m)));
      if (s.stage !== 'status' || s.doctor !== pending) return;
      const data = collabUnwrap(res);
      s.doctor = { key: memberKey, loading: false, checks: data.checks || [], error: '', latency_ms: data.latency_ms };
    } catch (e) {
      if (s.stage !== 'status' || s.doctor !== pending) return;
      s.doctor = { key: memberKey, loading: false, checks: [], error: collabErrMessage(e) };
    }
    render();
  }

  // =========================================================================
  // 组上的操作：轮换、启停推拉、移出、解散、覆盖、重试死信
  // =========================================================================
  // 旧的 collabRunOpList(steps, plan)
  async function runOpList(steps: Loose[], plan: Loose): Promise<Loose> {
    const epoch = ++s.epoch;
    s.busy = true;
    render();
    try {
      const result = await collabRunSteps(steps, plan, io(epoch));
      if (epoch !== s.epoch) return null;
      return result;
    } catch (e) {
      // 下发引擎自己出了错（不是哪个成员没做成）：说一声，「忙」照样放下
      if (epoch === s.epoch) ui.toast('下发出错：' + collabErrMessage(e), 'bad');
      return null;
    } finally {
      if (epoch === s.epoch) {
        s.busy = false;
        s.live = '';
        render();
      }
    }
  }
  // 旧的 collabRotate(skipConfirm)
  async function rotate(skipConfirm?: boolean, overridePlan?: Loose): Promise<void> {
    const plan = overridePlan || (s.stage === 'status' ? statusPlan() : ((s.draft && s.draft._plan) || statusPlan()));
    if (!plan || !(plan.members && plan.members.length)) return;
    if (!skipConfirm) { opOpenRotate(); return; }
    secrets = collabGenerateSecrets();
    const nextPlan = Object.assign({}, plan, { mode: 'rotate', secrets: secrets, revSame: true });
    await startDeploy(nextPlan);
  }
  // 旧的 collabBroadcast(act)：启动全组、停止全组、推送、拉齐
  // only 给了就只发给这几个成员（「重试没做成的」）；没全做成时把逐个成员的结果记进 s.opResult
  async function broadcast(act: string, only?: string[]): Promise<void> {
    const plan = statusPlan();
    if (!plan) return;
    const before = s.epoch;
    plan.mode = act;
    const op = act === 'start' ? 'activate' : act;
    if (act === 'stop') {
      const ok = await ui.askConfirm({ title: '停止全组？', body: '每个成员的中继都会停。组定义还在，可以再启动。', okLabel: '停止', danger: true });
      if (!ok || before !== s.epoch || s.busy) return;
    }
    let steps: Loose[] = collabBroadcastSteps(plan, op);
    if (only) steps = steps.filter((x: Loose) => x && x.member && only.indexOf(x.member) >= 0);
    const result = await runOpList(steps, plan);
    if (!result) return;
    const label = collabOpLabel(op);
    retryOperation = null;
    s.opResult = result.ok ? null : Object.assign(opOutcome(label + '：有成员没做成', result, plan, steps), { act });
    ui.toast(result.ok ? (label + '已发给每个成员') : '有成员没做成', result.ok ? 'ok' : 'bad');
    render();
    if (act === 'start' || act === 'stop') await refreshFleet(true);
    refreshStatus();
  }
  // 旧的 collabRemove(memberKey, rotateAfter)
  function rememberFailure(title: string, result: Loose, plan: Loose, steps: Loose[], retry: () => Promise<void>): void {
    retryOperation = result.preflightError ? null : retry;
    s.opResult = { ...opOutcome(title, result, plan, steps), resumable: !!retryOperation, act: '' };
    render();
  }
  async function remove(memberKey: string, rotateAfter: boolean, plan = statusPlan()): Promise<void> {
    if (!plan || !memberKey || !collabMemberByKey(plan, memberKey)) return;
    if (plan.members.length <= 1) {
      ui.toast('最后一个成员不能单独移出。请使用解散协同组并输入组标识确认。', 'warn');
      return;
    }
    if (plan.mode !== 'remove') {
      const old = plan.groupDoc;
      plan = { ...plan, mode: 'remove', groupDoc: { ...old, updated_at: new Date().toISOString(), updated_by: 'web-dashboard',
        rev: old.rev + 1, members: old.members.filter((m: Loose) => collabMemberKey(m) !== memberKey) } };
    }
    const steps = collabRemoveSteps(plan, memberKey);
    const result = await runOpList(steps, plan);
    if (!result) return;
    if (!result.ok) {
      rememberFailure('移出未完成', result, plan, steps, () => remove(memberKey, rotateAfter, plan));
      return;
    }
    s.opResult = null;
    retryOperation = null;
    ui.toast('已移出', 'ok');
    const epoch = ++s.epoch;
    await refreshFleet(true);
    if (epoch !== s.epoch || s.stage !== 'status') return;
    if (rotateAfter) {
      const current = statusPlan();
      if (!current || current.groupDoc.rev !== plan.groupDoc.rev || collabGroupSig(current.groupDoc) !== collabGroupSig(plan.groupDoc) ||
          current.members.some((m: Loose) => collabMemberKey(m) === memberKey || m.managementIssue || m.group?.rev !== plan.groupDoc.rev)) {
        ui.toast('已移出，剩余成员的版本未核实。请刷新后再轮换密钥。', 'warn');
        return;
      }
      await rotate(true, current);
      return;
    }
    ui.toast('建议轮换密钥。', 'warn', { actionLabel: '轮换密钥', onAction: () => { rotate(); }, sticky: true });
    refreshStatus();
  }
  async function dissolve(plan = confirmedPlan, typed = dom.opForm().dissolve): Promise<void> {
    if (!plan || !collabDissolveMatch(typed, plan.group_id)) {
      ui.toast('输入的组标识与待解散的组不一致', 'warn');
      return;
    }
    plan.mode = 'dissolve';
    plan.confirm = typed.trim();
    const steps = collabDissolveSteps(plan);
    const result = await runOpList(steps, plan);
    if (!result) return;
    if (!result.ok) {
      rememberFailure('解散未完成', result, plan, steps, () => dissolve(plan, typed));
      return;
    }
    ui.toast('组已解散', 'ok');
    retryOperation = null;
    s.opResult = null;
    secrets = null;
    s.stage = 'list';
    s.memberOpen = '';
    s.topoSel = '';
    s.epoch += 1;
    await refreshFleet();
  }
  async function retryInbox(memberKey: string, ids: string[]): Promise<void> {
    if (s.busy || !statusPlan()) return;
    const m = memberSite(memberKey);
    const list = (ids || []).filter(Boolean);
    if (!m) { ui.toast('没有这个成员', 'warn'); return; }
    if (!list.length) { ui.toast('没有可重试的死信', 'warn'); return; }
    // 多条时只给一句总结（逐条弹会刷屏），带上第一个原因
    let bad = 0;
    let why = '';
    s.busy = true;
    render();
    for (let i = 0; i < list.length; i++) {
      try {
        await send({
          method: 'POST',
          path: '/v1/collab/inbox/' + encodeURIComponent(String(list[i])) + '/retry',
          site: collabSiteArg(m),
          base: collabApiBase(m),
          silent: true,
          body: {}
        });
      } catch (e) {
        bad += 1;
        if (!why) why = collabErrMessage(e);
      }
    }
    s.busy = false;
    if (!bad) ui.toast(s.history?.inbox?.some((it: Loose) => list.includes(it.id) && it.state === 'settlement_pending') ? '已提交副本核对请求' : '已把死信放回队列', 'ok');
    else if (list.length === 1) ui.toast(why, 'bad');
    else if (bad === list.length) ui.toast(bad + ' 条死信都没能重试：' + why, 'bad');
    else ui.toast('还有 ' + bad + ' 条死信没能重试：' + why, 'warn');
    refreshStatus();
  }

  // =========================================================================
  // 某一成员的同步记录（GET /v1/collab/events，能力 collab.events.v1）和收件箱；老后端退到收件箱
  // =========================================================================
  async function historyGet(h: Loose, path: string): Promise<Loose> {
    return collabUnwrap(await oldApi(path, { site: h.site, silentAuth: true }, h.base, fleet.getTokenForBase(h.base)));
  }
  function openHistory(memberKey: string): void {
    const open = openBucket();
    const entry = statusEntries(open).find(e => e.key === memberKey);
    if (!open || !entry?.site) return;
    const m = { ...entry.site, location: entry.member.location };
    const caps = serverCapsOf(m);
    const hasCap = !caps || caps.indexOf(EVENTS_CAP) >= 0;
    const members: Loose[] = ((open.bucket.latest || {}).members) || [];
    const dbs: string[] = [];
    const peers: string[] = [];
    members.forEach((x: Loose) => {
      (x.location_dbs || []).forEach((n: Loose) => { if (dbs.indexOf(String(n)) < 0) dbs.push(String(n)); });
      if (x.location && x.location !== m.location && peers.indexOf(x.location) < 0) peers.push(x.location);
    });
    s.history = {
      key: memberKey, name: m.location || m.site || '', base: collabApiBase(m), site: collabSiteArg(m),
      tab: hasCap ? 'events' : 'inbox', old: !hasCap, group: 'all', dbnum: '', peer: '', dbs, peers,
      events: [], done: false, loading: false, following: false, error: '', seq: 0,
      inboxState: '', inbox: [], inboxLoading: false, inboxErr: '', inboxSeq: 0
    };
    render();
    if (hasCap) loadEvents(false);
    else loadInbox();
  }
  async function loadEvents(more: boolean): Promise<void> {
    const h = s.history;
    if (!h || h.old) return;
    const seq = ++h.seq;
    const last = h.events.length ? h.events[h.events.length - 1].id : null;
    h.loading = true;
    render();
    try {
      const res = await historyGet(h, eventsPath(h, more && last != null ? { before: last } : {}));
      if (s.history !== h || seq !== h.seq) return;
      const list: Loose[] = (res && res.events) || [];
      h.events = more ? h.events.concat(list) : list;
      const tail = h.events.length ? h.events[h.events.length - 1].id : null;
      h.done = list.length < HISTORY_LIMIT || (res.oldest_id != null && tail != null && tail <= res.oldest_id);
      h.error = '';
    } catch (e) {
      if (s.history !== h || seq !== h.seq) return;
      if (eventsMissing(e)) {
        h.old = true;
        h.tab = 'inbox';
        h.loading = false;
        loadInbox();
        return;
      }
      h.error = '读不到同步记录：' + collabErrMessage(e);
    } finally {
      if (s.history === h && seq === h.seq) { h.loading = false; render(); }
    }
  }
  // 开着时每次实况心跳追新的（after= 最新的那条），插到最上面
  async function followEvents(): Promise<void> {
    const h = s.history;
    if (!h || h.old || h.tab !== 'events' || h.loading || h.following || h.error) return;
    const seq = h.seq;
    const after = h.events.length ? h.events[0].id : 0;
    h.following = true;
    try {
      const res = await historyGet(h, eventsPath(h, { after }));
      if (s.history !== h || seq !== h.seq) return;
      const newer: Loose[] = (res && res.events) || [];
      if (newer.length) { h.events = mergeAfter(h.events, newer); render(); }
    } catch (_) { /* 追新失败等下一次心跳 */ }
    finally { h.following = false; }
  }
  async function loadInbox(): Promise<void> {
    const h = s.history;
    if (!h) return;
    const seq = ++h.inboxSeq;
    h.inboxLoading = true;
    render();
    try {
      const res = await historyGet(h, inboxPath(h.inboxState));
      if (s.history !== h || seq !== h.inboxSeq) return;
      h.inbox = (res && res.items) || [];
      h.inboxErr = '';
    } catch (e) {
      if (s.history !== h || seq !== h.inboxSeq) return;
      h.inboxErr = '读不到收件箱：' + collabErrMessage(e);
    } finally {
      if (s.history === h && seq === h.inboxSeq) { h.inboxLoading = false; render(); }
    }
  }
  // 「看后端日志」：换到那一台、那个站点，切到概览页看后端日志
  function historyLogs(): void {
    const h = s.history;
    if (!h) return;
    fleet.switchTarget(h.base, undefined, h.site || '');
    useLogStore().focusLog('backend');
  }
  // 旧的 collabRetryMemberDead(memberKey)
  function retryMemberDead(memberKey: string): void {
    const entries = statusEntries(openBucket());
    let entry: Loose = null;
    for (let i = 0; i < entries.length; i++) if (entries[i].key === memberKey) entry = entries[i];
    if (!entry) return;
    const ids: string[] = [];
    const dead = collabDeadItems(entry.snap);
    for (let i = 0; i < dead.length; i++) if (dead[i].id) ids.push(dead[i].id);
    retryInbox(memberKey, ids);
  }
  // 旧的 collabRetrySelected()：拓扑里选中的那条下载连线上的死信
  function retrySelected(): void {
    const edge = collabSelectedEdge({ collabTopoSel: s.topoSel, collabTopoCache: s.topoCache });
    if (!edge) return;
    const entries = statusEntries(openBucket());
    let entry: Loose = null;
    for (let i = 0; i < entries.length; i++) if (entries[i].member.location === edge.to) entry = entries[i];
    if (!entry) return;
    const ids: string[] = [];
    const items = edge.deadItems || [];
    for (let i = 0; i < items.length; i++) if (items[i].id) ids.push(items[i].id);
    retryInbox(entry.key, ids);
  }
  // 旧的 collabPushLocations(locs)：让这几个成员推送
  async function pushLocations(locs: string[]): Promise<void> {
    const plan = statusPlan();
    if (!plan) return;
    const keys: string[] = [];
    const members = plan.members || [];
    for (let i = 0; i < members.length; i++) {
      if (locs.indexOf(members[i].location) >= 0) keys.push(collabMemberKey(members[i]));
    }
    if (!keys.length) { ui.toast('没有这个成员', 'warn'); return; }
    const steps: Loose[] = [];
    for (let i = 0; i < keys.length; i++) steps.push({ phase: 'member', op: 'push', member: keys[i], wave: 0, seq: 0 });
    const result = await runOpList(steps, plan);
    if (!result) return;
    ui.toast(result.ok ? '已让它推送' : '推送没做成', result.ok ? 'ok' : 'bad');
    refreshStatus();
  }
  // 旧的 collabCover()：用最新的组定义盖住落后的成员
  async function cover(): Promise<void> {
    const open = openBucket();
    if (!open || groupIssue(open.project)) return;
    const latest = open.bucket.latest;
    const plan = statusPlan();
    if (!plan) return;
    plan.mode = 'cover';
    const sites = membersOf(open).filter(m => !m.parseError && m.groupRev != null && m.groupRev < open.bucket.maxRev && collabCodeKey(m.group?.group_id) === open.bucket.key);
    if (!sites.length) { ui.toast('没有可安全覆盖的旧版本，请核对各站点。', 'warn'); return; }
    const before = s.epoch;
    const ok = await ui.askConfirm({
      title: '覆盖旧版组定义？',
      body: '将 ' + sites.map(m => m.location).join('、') + ' 的组定义更新到 rev ' + open.bucket.maxRev + '。保留其他站点的定义。',
      okLabel: '确认覆盖'
    });
    if (!ok || before !== s.epoch || s.busy) return;
    const steps = sites.map(site => ({ phase: 'member', op: 'group', member: collabMemberKey(site), wave: 0 }));
    const result = await runOpList(steps, plan);
    if (!result) return;
    if (!result.ok) {
      ui.toast(result.preflightError?.message || '组定义更新未完成，请刷新核对', 'warn');
      return;
    }
    ui.toast('已更新组定义', 'ok');
    await refreshFleet(true);
    if (s.stage === 'status') refreshStatus();
  }
  // 旧的 collabCopyFw()：复制放行中继端口的防火墙命令。和旧实现一样只用 navigator.clipboard，不行就让人自己复制
  async function copyFw(): Promise<void> {
    const text = firewallText();
    if (!text) return;
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        ui.toast('已复制防火墙命令', 'ok');
        return;
      }
    } catch (_) { /* 写不进剪贴板 */ }
    ui.toast('没能复制，请选中命令自己复制', 'warn');
  }

  // =========================================================================
  // 操作弹窗：移出、轮换、解散
  // =========================================================================
  // 确定按钮能不能点（解散要输对组标识），是旧的 collabOpSync() 里算 on 的那一段；视图按它画 disabled 和 aria-disabled
  function opOkOn(): boolean {
    let on = s.opKind === 'remove' || s.opKind === 'rotate';
    if (s.opKind === 'dissolve') {
      on = !!(confirmedPlan && collabDissolveMatch(dom.opForm().dissolve, confirmedPlan.group_id));
    }
    return on;
  }
  // 旧的 collabOpSync()：弹窗里的输入框改了，重画确定按钮
  function opSync(): void {
    render();
  }
  // 旧的 collabOpCancel()
  function opCancel(): void {
    confirmedPlan = null;
    s.opKind = '';
    ui.hideModal('collab-op-modal');
  }
  // 旧的 collabOpOpenDissolve()
  function opOpenDissolve(): void {
    const open = openBucket();
    if (!open || groupIssue(open.project)) return;
    const latest = open.bucket.latest || {};
    const n = (latest.members || []).length;
    const b = latest.broker || {};
    const who = collabServerNameOf(s.fleet, b.server) || '中继';
    const user = b.username || collabUsername(latest.group_id || open.bucket.group_id);
    confirmedPlan = statusPlan();
    if (!confirmedPlan) return;
    s.opKind = 'dissolve';
    s.opMember = '';
    s.op.heading = '解散协同组 ' + (latest.group_id || open.bucket.group_id || '') + '？';
    s.op.dissolveLabel = '输入组标识 ' + (latest.group_id || open.bucket.group_id || '') + ' 确认';
    s.op.dissolveSteps = [
      n + ' 个成员依次：停止中继 → 删除协同配置 → 删除组定义',
      '核对 ' + who + ' 的账号归属，最后删除 ' + user + '。仅剩此账号时中继将停止。',
      '保留：各站的台账和压缩包，再加入时接着用'
    ];
    dom.setOpForm({ dissolve: '' });
    s.op.okClass = 'danger-solid';
    s.op.okLabel = '解散组';
    opSync();
    ui.showModal('collab-op-modal', '#collab-dissolve-input');
  }
  // 旧的 collabOpOpenRemove(memberKey)
  function opOpenRemove(memberKey: string): void {
    const plan = statusPlan();
    const who = plan && collabMemberByKey(plan, memberKey);
    if (!who) return;
    if ((plan.members || []).length <= 1) {
      ui.toast('最后一个成员不能单独移出。请使用解散协同组并输入组标识确认。', 'warn');
      return;
    }
    const left = Math.max(0, ((plan.members || []).length) - 1);
    confirmedPlan = plan;
    s.opKind = 'remove';
    s.opMember = memberKey;
    s.op.heading = '移出成员 ' + (who.location || '') + '？';
    s.op.removeSteps = [
      '先停止它的中继',
      '删除它的协同配置和组定义',
      '其余 ' + left + ' 个成员改写组定义，不再包含它'
    ];
    dom.setOpForm({ removeRotate: true });
    s.op.okClass = 'danger-solid';
    s.op.okLabel = '移出';
    opSync();
    ui.showModal('collab-op-modal', '#collab-op-cancel');
  }
  // 旧的 collabOpOpenRotate()
  function opOpenRotate(): void {
    const plan = s.stage === 'status' ? statusPlan() : ((s.draft && s.draft._plan) || statusPlan());
    if (!plan) return;
    const n = (plan.members || []).length;
    const who = collabServerNameOf(s.fleet, plan.broker && (plan.broker.origin || plan.broker.server)) || '中继';
    confirmedPlan = plan;
    s.opKind = 'rotate';
    s.opMember = '';
    s.op.heading = '轮换全组密钥？';
    s.op.rotateSteps = [
      '重新生成共享密钥和 broker 口令（只在本页内存）',
      'broker ' + who + '：更新账号的口令并重启',
      '复核全部站点后，向 ' + n + ' 个成员写入配置并核对运行代次'
    ];
    s.op.okClass = 'primary';
    s.op.okLabel = '开始轮换';
    opSync();
    ui.showModal('collab-op-modal', '#collab-op-cancel');
  }
  // 旧的 collabOpOk()
  async function opOk(): Promise<void> {
    if (!opOkOn() || s.busy) return;
    const kind = s.opKind;
    const member = s.opMember;
    const form = dom.opForm();
    const plan = confirmedPlan;
    opCancel();
    if (!plan) return;
    if (kind === 'dissolve') await dissolve(plan, form.dissolve);
    else if (kind === 'remove') await remove(member, !!form.removeRotate, plan);
    else if (kind === 'rotate') await rotate(true, plan);
  }

  // =========================================================================
  // 点击和输入：视图把协同页里的点击、输入转到这里（旧实现在 #view-collab 上委托）
  // =========================================================================
  // 旧的 collabOnAct(act, el)。带 aria-disabled="true" 的按钮点了不算，由视图先拦掉（和旧实现一样）
  async function onAct(act: string, ctx: CollabActCtx = {}): Promise<void> {
    const viewOnly = act === 'back-list' || act === 'view-list' || act === 'view-topo' || act === 'member-open' || act === 'topo-edge' || act === 'topo-node'
      || act === 'op-result-close' || (act.indexOf('history') === 0 && act !== 'history-retry');
    if (s.busy && !viewOnly) return;
    const projectKey = ctx.project || '';
    const memberKey = ctx.member || '';
    if (act === 'refresh') { refreshFleet(); return; }
    if (act === 'refresh-status') { if (!s.statusInFlight && !s.fleetBusy) { await refreshFleet(true); if (s.stage === 'status') await refreshStatus(); } return; }
    if (act === 'open-wizard' || act === 'open-add' || act === 'open-edit' || act === 'open-status' || act === 'add' || act === 'edit') {
      const key = projectKey || s.groupKey;
      const project = collabProjectByKey(s.projects, key);
      if (!project) return;
      if (act === 'open-status') goStatus(project);
      else if (act === 'open-edit' || act === 'edit') goWizard(project, 'edit');
      else goWizard(project, (act === 'open-add' || act === 'add') ? 'add' : 'create');
      return;
    }
    if (act === 'back' || act === 'back-list') {
      if (s.stage !== 'list' && s.stage !== 'status' && act === 'back' && ['broker', 'assign', 'check', 'precheck'].indexOf(s.stage) >= 0) {
        if (s.stage === 'assign' || s.stage === 'broker') readAssignDom();
        if (s.stage === 'broker') readBrokerDom();
        if (s.stage === 'precheck') s.stage = 'assign';
        else s.stage = 'members';
        render();
        return;
      }
      if (s.busy) return;
      s.epoch += 1;
      s.busy = false;
      const afterDeploy = s.stage === 'progress';
      clearReplayTimers();
      s.stage = 'list';
      confirmedPlan = null;
      retryOperation = null;
      s.draft = null;
      secrets = null;
      s.memberOpen = '';
      s.topoSel = '';
      s.history = null;
      s.opResult = null;
      if (afterDeploy) refreshFleet();
      else render();
      return;
    }
    if (act === 'view-list' || act === 'view-topo') { setView(act === 'view-topo' ? 'topo' : 'list'); return; }
    if (act === 'toggle-guide') {
      const autoOpen = !s.projects.some((p: Loose) => p && p.group && p.group.buckets && p.group.buckets.length);
      const curOpen = s.guideOpen == null ? autoOpen : !!s.guideOpen;
      s.guideOpen = !curOpen;
      render();
      return;
    }
    if (act === 'guide-step' || act === 'guide-prev' || act === 'guide-next') {
      const step = act === 'guide-step' ? Number(ctx.step) : s.guideStep + (act === 'guide-prev' ? -1 : 1);
      s.guideStep = Math.max(0, Math.min(4, step || 0));
      s.guideOpen = true;
      render();
      return;
    }
    if (act === 'guide-import') {
      fleet.openImportSitesModal();
      return;
    }
    if (act === 'guide-start-wizard') {
      const project = collabProjectByKey(s.projects, projectKey);
      if (project) goWizard(project, 'create');
      return;
    }
    if (act === 'guide-open-topo') {
      const project = collabProjectByKey(s.projects, projectKey);
      if (project) {
        setView('topo');
        goStatus(project);
      }
      return;
    }
    if (act === 'live-pause') {
      s.livePaused = !s.livePaused;
      endReplay();
      if (s.livePaused) {
        if (liveRequest === s.refreshSeq && liveRequest) s.refreshSeq++;
      } else refreshLiveOnly();
      render();
      return;
    }
    if (act === 'live-filter') { s.liveOnlyActive = !s.liveOnlyActive; render(); return; }
    if (act === 'go-task') {
      const dest = statusEntries(openBucket()).find(e => e.member.location === ctx.loc)?.site;
      if (!dest || !ctx.taskId) { ui.toast('未找到接收站或任务，请刷新协同组', 'warn'); return; }
      const base = collabApiBase(dest), site = collabSiteArg(dest);
      const atReceiver = fleet.activeBase === base && fleet.curSite === site;
      if (!atReceiver) fleet.switchTarget(base, undefined, site);
      const epoch = fleet.epoch;
      ui.switchView('queue');
      for (let i = 0; i < 40; i++) {
        await sleep(200);
        if (fleet.epoch !== epoch || fleet.activeBase !== base || fleet.curSite !== site || ui.curView !== 'queue') return;
        const target = Array.from(document.querySelectorAll<HTMLElement>('[data-queue-task]')).find(el => el.dataset.queueTask === ctx.taskId);
        if (!target) continue;
        target.focus({ preventScroll: true });
        target.scrollIntoView?.({ behavior: reducedMotion() ? 'instant' : 'smooth', block: 'center' });
        target.classList.add('ct-flash-highlight');
        setTimeout(() => target.classList.remove('ct-flash-highlight'), 1800);
        ui.toast(ctx.loc + ' · 已定位任务 ' + ctx.taskId, 'info');
        return;
      }
      ui.toast(ctx.loc + ' 的当前队列和最近记录中未找到任务 ' + ctx.taskId, 'warn');
      return;
    }
    if (act === 'member-open') {
      s.memberOpen = s.memberOpen === memberKey ? '' : memberKey;
      render();
      return;
    }
    if (act === 'topo-edge') {
      const sel = 'edge:' + (ctx.edgeKey || '');
      s.topoSel = s.topoSel === sel ? '' : sel;
      render();
      return;
    }
    if (act === 'topo-node') {
      const sel = 'node:' + (ctx.nodeKey || '');
      s.topoSel = s.topoSel === sel ? '' : sel;
      render();
      return;
    }
    if (act === 'history') { openHistory(memberKey); return; }
    if (act === 'history-close') { s.history = null; render(); return; }
    if (act === 'history-logs') { historyLogs(); return; }
    if (s.history && act.indexOf('history-') === 0) {
      const h = s.history;
      if (act === 'history-tab') {
        const tab = ctx.step === 'inbox' ? 'inbox' : 'events';
        if (tab === 'events' && h.old) return;
        h.tab = tab;
        render();
        if (tab === 'inbox') loadInbox(); else loadEvents(false);
        return;
      }
      if (act === 'history-group') { h.group = ctx.step || 'all'; loadEvents(false); return; }
      if (act === 'history-more') { loadEvents(true); return; }
      if (act === 'history-state') { h.inboxState = ctx.step || ''; loadInbox(); return; }
      if (act === 'history-retry') {
        await retryInbox(h.key, [ctx.inboxId || '']);
        if (s.history === h) loadInbox();
        return;
      }
    }
    if (act === 'op-result-close') { retryOperation = null; s.opResult = null; render(); return; }
    if (act === 'op-retry-failed') {
      const r = s.opResult;
      if (r?.resumable && retryOperation) await retryOperation();
      else if (r?.act && r.failed?.length) await broadcast(r.act, r.failed.slice());
      return;
    }
    if (act === 'retry-inbox') { retryInbox(memberKey, [ctx.inboxId || '']); return; }
    if (act === 'retry-member-dead') { retryMemberDead(memberKey); return; }
    if (act === 'retry-selected') { retrySelected(); return; }
    if (act === 'push-loc') { pushLocations([ctx.loc || '']); return; }
    if (act === 'next') { next(); return; }
    if (act === 'deploy') { confirmDeploy(); return; }
    if (act === 'copy-fw') { copyFw(); return; }
    if (act === 'reload-dbs') {
      const m = collabDraftMember(s.draft, memberKey);
      if (!m) return;
      m.dbnums = null;
      m.dbnumsErr = '';
      render();
      loadDbnums(m, s.epoch);
      return;
    }
    if (act === 'retry-broker' || act === 'retry-member') { retryFrom(act, memberKey); return; }
    if (act === 'rotate') { rotate(); return; }
    if (act === 'stop' || act === 'start' || act === 'push' || act === 'pull') { broadcast(act); return; }
    if (act === 'remove') { opOpenRemove(memberKey); return; }
    if (act === 'dissolve') { opOpenDissolve(); return; }
    if (act === 'dissolve-go') { dissolve(); return; }
    if (act === 'cover') { cover(); return; }
    if (act === 'doctor') { toggleDoctor(memberKey); return; }
  }
  // 旧的 collabOnField(el)：输入框改了。field 是 data-collab-field，member 是 data-member，value、checked 是它当时的值
  function onField(el: { field: string; member?: string; value: string; checked?: boolean }): void {
    const field = el.field;
    if (field === 'dissolve') { opSync(); return; }
    if (field === 'history-dbnum' || field === 'history-peer') {
      if (!s.history) return;
      const filter = field === 'history-dbnum' ? 'dbnum' : 'peer';
      if (s.history[filter] === el.value) return;
      s.history[filter] = el.value;
      loadEvents(false);
      return;
    }
    if (!s.draft) return;
    if (field === 'group-id' || field === 'port') { patchBrokerMsg(); return; }
    if (field === 'broker') { s.draft.brokerOrigin = el.value; render(); return; }
    if (field === 'pick') {
      const m = collabDraftMember(s.draft, el.member || '');
      if (m && !m.locked) m.picked = !!el.checked;
      render();
      return;
    }
    const m = collabDraftMember(s.draft, el.member || '');
    if (!m) return;
    if (field === 'location') m.location = el.value.trim();
    else if (field === 'broker-host') { m.broker_host = el.value.trim(); m.broker_host_edited = true; }
    else if (field === 'advertise') { m.advertise_base = el.value.trim(); m.advertise_edited = true; }
    // 旧的 collabPaintAssignPreview()
    if (s.stage === 'assign') render();
  }
  // 旧的 collabOnDb(el)：一个成员的库勾选框改了，nums 是这一组里勾着的库号（勾选框外面那一层的高亮由视图跟着勾选框画）
  function onDb(box: { member: string; nums: number[] }): void {
    const m = collabDraftMember(s.draft, box.member);
    if (!m) return;
    m.location_dbs = box.nums;
    if (s.stage === 'assign') render();
  }

  // =========================================================================
  // 进页和定时器
  // =========================================================================
  // 旧的 enterCollab()：切到协同页
  function enter(): void {
    if (!s.opened) {
      s.opened = true;
      s.stage = 'list';
    }
    render();
    if (s.stage === 'list') refreshFleet();
    else if (s.stage === 'status') refreshStatus();
  }
  // 旧的 collabLiveTick()：每 2 秒一次，拓扑视图下读实况
  function liveTick(): void {
    if (ui.curView !== 'collab') return;
    const hidden = typeof document !== 'undefined' && !!document.hidden;
    const ms = livePollMs({ hidden: hidden, viewMode: s.viewMode, stage: s.stage, paused: s.livePaused });
    if (ms === 2000 && !s.busy) refreshLiveOnly();
    // 打开着某一成员的同步记录：页面看得见就追新的（列表、拓扑都追）
    if (!hidden && s.stage === 'status' && s.history) followEvents();
  }
  // 旧的 collabTick()：每 10 秒一次
  function tick(): void {
    s.tickN += 1;
    const hidden = typeof document !== 'undefined' && !!document.hidden;
    if (!collabPollDue(hidden, s.tickN)) return;
    const info = fleet.agentInfo as Loose;
    if (info && Array.isArray(info.caps) && info.caps.indexOf('collab.v1') >= 0) tabVisible.value = true;
    if (ui.curView === 'collab' && s.stage === 'status' && !s.busy) { if (!s.statusInFlight) refreshStatus(); return; }
    if (s.tickN % 6 === 0) {
      if (ui.curView === 'collab' && s.stage === 'list' && !s.busy) refreshFleet();
      else refreshEntry();
    }
  }
  // 旧的 collabBoot()：进页取数登记给 uiStore；先问一次各台的能力决定页签显不显示，之后每 10 秒巡检、每 2 秒看要不要读实况。
  // 点击和输入的委托在视图里
  function boot(): void {
    if (s.booted) return;
    s.booted = true;
    ui.onEnterView('collab', enter);
    refreshEntry();
    setInterval(tick, 10000);
    setInterval(liveTick, 2000);
  }

  return {
    s, paint, tabVisible, render, bindCollabDom,
    hasSecrets, openBucket, groupIssue, planFromDraft, statusPlan, summaryText, statusEntries, firewallText, opOkOn, reducedMotion,
    boot, enter, tick, liveTick, refreshEntry, refreshFleet, refreshStatus, refreshLiveOnly,
    goWizard, goStatus, next, startPrecheck, confirmDeploy, startDeploy, retryFrom, setView, toggleDoctor,
    openHistory, loadEvents, loadInbox,
    rotate, broadcast, remove, dissolve, retryInbox, retryMemberDead, retrySelected, pushLocations, cover, copyFw,
    opOpenDissolve, opOpenRemove, opOpenRotate, opSync, opCancel, opOk, onAct, onField, onDb,
    // 只给用例用：小文件四步合成重放平时由刷新组状态时顺手调，旧单测是直接调它的
    probe: { scheduleSyntheticReplay }
  };
});
