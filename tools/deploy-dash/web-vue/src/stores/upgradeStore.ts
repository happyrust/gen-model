// 版本与升级，接替旧分片 g-upgrade-open.js、g2-upgrade-cmp.js、g3-upgrade-exec.js、h-upgrade-progress.js：
// 四个服务装着什么版本、和另一台服务器的版本对比、「服务」卡片上那行摘要和对比下拉框；
// 「版本与升级」弹窗：对比本地包、按路径对比和暂存、带签名的分块上传、升级、回滚、整包升级和历史。
//
// 弹窗里各块写什么由 renderUpgradeModal 等几个函数算好放进 view，UpgradeModal.vue 照着画。什么时候重画和旧实现一样：
// 打开、换页签、版本读回来、忙闲变化、状态轮询里这个服务的运行状态变了。输入框的值以页面上的为准（契约 C10），
// 弹窗挂上去时把读写函数登记进来。
//
// 这一组请求（/v1/upgrade/*、/v1/services/*，以及升级、回滚这几种任务）只对默认站点开放（规范 042）：一律写明 site: ''，
// 签名签的也是不带站点的那条路径。发往当前服务器的这些请求指定了服务器、不绑定纪元，答复回来时自己比对服务器和纪元。
//
// 升级密钥只放在内存里：不写浏览器存储，不进地址，不进日志。移除服务器时连同它的升级状态一起丢掉，
// 编辑服务器改了地址时跟着挪过去。
import { defineStore } from 'pinia';
import { computed, reactive, ref, shallowRef, type ShallowRef } from 'vue';
import { authFailText, fmtDateTime, fmtNow, hostOf, sleep } from '../domain/core.js';
import { shownSites, upgradeOffWhy } from '../domain/servers.js';
import {
  analyzeFrontendDirFiles, analyzeLocalSingleFile, computeClientVersionDiff, diffUiMeta, fmtBytesMB, hmacSha256, normalizeFrontendDirItems,
  parseHexKeyBytes, sha256Hex
} from '../domain/sha256.js';
import { describeCandidateComparison, errWhy, normalizeServiceVersionCell, stateWord } from '../domain/status.js';
import {
  artifactBuildText, artifactTimeText, fmtBytesWithDelta, localKeyIdSafe, resolveEffectivePeerServer, runStateSig, svcPushUse
} from '../domain/upgrade.js';
import { api, rawUpload, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded } from './guarded';
import { useStatusStore } from './statusStore';
import { CMP_SERVER_KEY } from './storageKeys';
import { useUiStore } from './uiStore';
import { captureTarget, confirmForTarget, isTargetCurrent } from './operationTarget';
import type { OperationKind } from './operationPolicy';

/** 和另一台服务器对比的结果。base 为 null：现在不对比；'' 是拿本页所在的那台来比 */
export interface PeerCompare {
  base: string | null;
  host: string;
  /** target：对方是待升级的那台；ref：对方是参考（本页这台）；peer：第三台 */
  role: string;
  loading: boolean;
  err: string;
  /** 对方各服务装着的版本，键是服务名 */
  services: Record<string, ApiData>;
  /** 对方各服务的运行状态，键是服务名 */
  runServices: Record<string, ApiData>;
}

interface PeerTarget {
  base: string;
  selectVal: string;
  role: string;
  host: string;
}

/** 升级弹窗里要读的输入框和勾选框（密钥只经过这里，不存进任何状态里去） */
export interface UpgradeFormValues {
  key: string;
  serverPath: string;
  incAgent: boolean;
  allowStorage: boolean;
  overwrite: boolean;
  ignoreUnhealthy: boolean;
  autoStart: boolean;
  forceStop: boolean;
}
export interface UpgradeFormBinding {
  read: () => UpgradeFormValues;
  write: (vals: Partial<UpgradeFormValues>) => void;
}

/** 弹窗顶上的一个页签。pressed、tip 为 null：还没同步过（和旧标记一样不带这两个属性） */
export interface UpTab {
  svc: string;
  title: string;
  active: boolean;
  pressed: 'true' | 'false' | null;
  dot: boolean;
  tip: string | null;
}
/** 「要推送的新版本」里会标出异同的一格：tone 是 is-same / is-diff / is-warn 或空 */
export interface CmpField {
  text: string;
  tone: string;
}
export interface HistoryRow {
  when: string;
  outcome: string;
  ver: string;
  message: string;
}

interface ReleaseSelection {
  dirName: string;
  release: { name: string; version: string; channel: string; created_at: string };
  components: Array<{ id: string; title: string; version: string; path: string; sha256: string; dirty: boolean; bytes: number }>;
  files: Array<{ path: string; bytes: number; sha256: string }>;
  agent: { kind: string; version: string; sha256: string; bytes: number } | null;
  releaseJsonBytes: Uint8Array;
  releaseJsonSha: string;
  totalBytes: number;
  byShaHint: Map<string, File>;
}

const NO_PEER: PeerCompare = { base: null, host: '', role: '', loading: false, err: '', services: {}, runServices: {} };
const SVC_KEYS = ['database', 'backend', 'rs_server', 'frontend'];
const UP_TAB_TITLES: Record<string, string> = { database: '数据库', backend: '后端', rs_server: 'rs-server', frontend: '前端', release: '整包与历史' };
const SVC_DEFAULT_FILE: Record<string, string> = { database: 'surreal.exe', backend: 'aios-database.exe', rs_server: 'rs-server.exe', frontend: 'www/' };
/** 「服务」卡片右上角和版本、升级有关的几个按钮平时的提示（「版本推送」本来就没有） */
export const UPGRADE_ENTRY_TIPS: Record<string, string> = {
  'btn-pkg-compare': '选一个本地发布包目录，和服务器上装的版本逐个对比',
  'btn-open-upgrade': '',
  'btn-refresh-versions': '刷新当前与对比服务器的版本信息'
};

/** 整包升级的历史（旧的 renderReleaseHistoryHtml）：最近 6 条，没有就是一句话 */
export function releaseHistoryView(items: unknown): { text: string; rows: HistoryRow[] } {
  if (!Array.isArray(items) || !items.length) return { text: '暂无整包升级与回滚记录', rows: [] };
  return {
    text: '',
    rows: items.slice(0, 6).map((it: ApiData) => ({
      when: fmtDateTime(it.finished_at || it.started_at || ''),
      outcome: it.outcome === 'ok' ? '✓ 成功' : it.outcome === 'rolled_back' ? '↺ 已换回' : it.outcome === 'nothing_to_do' ? '· 无需变更' : '✕ 失败',
      ver: (it.from && it.from.version ? it.from.version : '—') + ' → ' + (it.to && it.to.version ? it.to.version : '—'),
      message: it.message || ''
    }))
  };
}

export const useUpgradeStore = defineStore('upgrade', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  /** 各服务装着的版本（ServiceVersionEntry），键是服务名 */
  const svcVersions = shallowRef<Record<string, ApiData>>({});
  /** 按路径对比的临时结果（只有 stage:false 的对比写这里，绝不当成已暂存）：服务名 -> { artifact, diff } */
  const svcCompareMap = shallowRef<Record<string, ApiData>>({});
  /** 本机选的文件或目录：服务名 -> { artifact, diff, kind, file, files } */
  const localComparisons = shallowRef<Record<string, ApiData>>({});
  /** 上次「对比本地包」认出的 服务名 -> artifact。推送以后 localComparisons 会删，摘要靠它和线上重新比 */
  const pkgCmpArts = shallowRef<Record<string, ApiData> | null>(null);
  /** 版本对比选的另一台：''（没选过）、__none__、__local__ 或一台服务器的地址 */
  const cmpServerPref = ref(localStorage.getItem(CMP_SERVER_KEY) || '');
  const peerCompare = shallowRef<PeerCompare>(NO_PEER);
  /** 「服务」标题旁边那行摘要（#pkg-cmp-summary） */
  const cmpSummary = ref('');
  /** 弹窗停在哪个页签：四个服务之一或 release */
  const upgradeModalSvc = ref('backend');
  /** 正在传输、升级或回滚 */
  const upgradeBusy = ref(false);

  // 按服务器记的几样。键是服务器地址（本页所在的那台是 ''）
  /** 升级密钥：64 位十六进制，只在内存里 */
  const upgradeKeys: Record<string, string> = {};
  /** GET /v1/upgrade/inventory 的答复；读不到时是 { _err } */
  const upgradeInventory: Record<string, ApiData> = {};
  /** GET /v1/upgrade/history 的条目 */
  const upgradeHistory: Record<string, ApiData[]> = {};
  /** 选好的整包发布目录 */
  let releaseSelection: ReleaseSelection | null = null;
  /** 上次画弹窗时这个服务的运行状态（runStateSig） */
  let upgradeRunSig = '';
  /** renderUpgradeModal 画过几次（用例用来看「该不该重画」） */
  let renders = 0;

  // 没挂弹窗时（用例）用一份内存里的表单
  const memForm: UpgradeFormValues = { key: '', serverPath: '', incAgent: true, allowStorage: false, overwrite: false, ignoreUnhealthy: false, autoStart: true, forceStop: false };
  let form: UpgradeFormBinding = { read: () => ({ ...memForm }), write: (vals) => { Object.assign(memForm, vals); } };
  function bindUpgradeForm(b: UpgradeFormBinding): void {
    form = b;
  }

  const view = reactive({
    tabs: ['database', 'backend', 'rs_server', 'frontend', 'release'].map((svc): UpTab => ({ svc, title: UP_TAB_TITLES[svc], active: svc === 'backend', pressed: null, dot: false, tip: null })),
    /** rich：对比服务器那种写法（加粗的结论、摘要，待升级服务器还有一个「切过去」的按钮） */
    banner: { cls: 'cmp-diff-banner', text: '正在读取服务器上的版本…', rich: false, strong: '', summary: '', switchHost: '' },
    keyCls: 'field-msg',
    keyText: '正在检查服务端升级状态…',
    /** 变了就把焦点放到密钥框上 */
    keyFocusSeq: 0,
    curTitle: '服务器上现在的版本',
    curTag: '—',
    curVer: '--',
    curBuild: '--',
    curPath: '--',
    curBytes: '--',
    curTime: '--',
    curSha: '--',
    newTitle: '要推送的新版本',
    newTag: '未选择',
    newVer: { text: '--', tone: '' } as CmpField,
    newBuild: { text: '--', tone: '' } as CmpField,
    newPath: '--',
    newBytes: { text: '--', tone: '' } as CmpField,
    newTime: '--',
    newSha: { text: '--', tone: '' } as CmpField,
    sourceTitle: '新版本从哪来：从本机选文件上传、填服务器路径，或选择另一台服务器对比版本',
    pickHidden: false,
    pickText: '选择本地程序或压缩包（.zip / .tar.gz）',
    feHidden: false,
    relHidden: true,
    clearHidden: false,
    pathRowHidden: false,
    peerHidden: false,
    releaseExtraHidden: true,
    pickNote: '',
    historyRows: [] as HistoryRow[],
    historyText: '暂无升级历史',
    progressHidden: true,
    progressText: '准备中…',
    progressPct: '0%',
    progressWidth: '',
    logsHidden: true,
    logs: '',
    /** 变了就把日志滚到底 */
    logSeq: 0,
    rbHidden: true,
    rbDisabled: false,
    rbTip: null as string | null,
    stageHidden: false,
    stageDisabled: false,
    applyDisabled: false,
    applyText: '推送并立即升级…'
  });

  const offWhy = (): string => upgradeOffWhy(fleet.curSite);
  const peerTarget = (saved: unknown[]): PeerTarget | null => resolveEffectivePeerServer(fleet.activeBase, cmpServerPref.value, saved, fleet.origin);
  const modalOpen = (): boolean => ui.isModalOpen('svc-upgrade-modal');
  const stale = (base: string, ep: number): boolean => base !== fleet.activeBase || ep !== fleet.epoch;
  const put = (m: ShallowRef<Record<string, ApiData>>, k: string, val: ApiData): void => { m.value = { ...m.value, [k]: val }; };
  const drop = (m: ShallowRef<Record<string, ApiData>>, k: string): void => {
    if (!(k in m.value)) return;
    const next = { ...m.value };
    delete next[k];
    m.value = next;
  };
  const runSvcOf = (svc: string): ApiData => {
    const st = status.lastStatus;
    return st && Array.isArray(st.services) ? st.services.find((x: ApiData) => x.name === svc) || null : null;
  };

  /** 升级、回滚、暂存的确认框和日志也用服务列表里的中文名；状态还没到时用版本列表里的（旧的 upSvcName，f-svc.js） */
  function upSvcName(svc: string): string {
    const s = runSvcOf(svc);
    return (s && s.title) || (svcVersions.value[svc] && svcVersions.value[svc].title) || svc;
  }

  // =========================================================================
  // 「服务」卡片：对比下拉框、摘要、几个入口
  // =========================================================================

  /** 对比下拉框（卡片上一个、弹窗里一个用同一份）。off：看着默认站点以外的站点时卡片上那个停用，提示换成原因；弹窗里那个不动，用 peerTip */
  const cmpSelect = computed(() => {
    const saved: string[] = fleet.savedServers.map((x) => x.base).filter((b) => b && b !== fleet.origin);
    const eff = peerTarget(saved);
    const options: Array<{ value: string; label: string }> = [];
    if (fleet.activeBase) {
      options.push({ value: '__local__', label: `对比本机 (${fleet.pageHost})` });
      for (const b of saved) {
        if (b !== fleet.activeBase) options.push({ value: b, label: `对比服务器 ${hostOf(b)}` });
      }
      options.push({ value: '__none__', label: '不对比其他服务器' });
      options.push({ value: '__add__', label: '+ 添加待升级/对比服务器…' });
    } else {
      options.push({ value: '__none__', label: saved.length ? '不对比其他服务器' : '对比服务器：未选' });
      for (const b of saved) options.push({ value: b, label: `对比待升级服 ${hostOf(b)}` });
      options.push({ value: '__add__', label: '+ 添加待升级服务器…' });
    }
    const tip = eff
      ? (eff.role === 'target' ? `正在对比待升级服务器 ${eff.host} 的四个服务版本` : `正在与参考服务器 ${eff.host} 对比四个服务版本`)
      : '选择或添加一台服务器，实时对比双方四个服务的版本号与哈希';
    const why = offWhy();
    return { options, value: eff ? eff.selectVal : '__none__', off: !!why, tip: why || tip, peerTip: tip };
  });

  /** 「服务」卡片右上角和版本、升级有关的几个按钮（旧的 renderUpgradeEntries）：看着默认站点以外的站点时置灰，提示换成原因 */
  const entries = computed(() => {
    const why = offWhy();
    const out: Record<string, { off: boolean; tip: string }> = {};
    for (const id of Object.keys(UPGRADE_ENTRY_TIPS)) out[id] = { off: !!why, tip: why || UPGRADE_ENTRY_TIPS[id] };
    return out;
  });

  /** 弹窗里「这次换的是谁的程序」那一行（规范 042）：这台服务器上有两个以上站点时才写，只有一个站点时是空串、不显示 */
  const siteNote = computed(() => {
    if (shownSites(fleet.siteRows).length < 2) return '';
    const d = (fleet.siteRows || []).find((r) => r.is_default);
    const name = d ? String(d.name || '') : '';
    return `升级换的是默认站点${name ? '「' + name + '」' : ''}的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。`;
  });

  // 「对比本地包」那行摘要每次拿包里的候选和此刻线上的版本重新比：升级、回滚后跟着变。
  // 有变化的服务若已经没有本地候选（推送时用掉了）也没有暂存，就不再说「即可推送」。
  function updatePkgCompareSummary(): void {
    const arts = pkgCmpArts.value;
    if (!arts) return;
    const names = Object.keys(arts);
    const changed = names.filter((svc) => {
      const diff = computeClientVersionDiff(svcVersions.value[svc] ? svcVersions.value[svc].installed : null, arts[svc]);
      return diff && diff.status !== 'up_to_date';
    });
    const ready = changed.every((svc) => localComparisons.value[svc] || (svcVersions.value[svc] && svcVersions.value[svc].staged));
    cmpSummary.value = !changed.length
      ? `已识别 ${names.length} 个服务：都和线上一致`
      : `已识别 ${names.length} 个服务：${changed.length} 个有版本变化`
        + (ready ? '（点击服务行标签或“版本推送”即可推送）' : '（要推送请重新「对比本地包」）');
  }

  /** 摘要行按对比的进展重写。有「对比本地包」的结果时不动：那行归本地包的摘要用 */
  function updatePeerCompareSummary(): void {
    if (pkgCmpArts.value || Object.keys(localComparisons.value).length > 0) return;
    const pc = peerCompare.value;
    if (pc.loading) {
      cmpSummary.value = `正在读取对比服务器 ${pc.host} 的版本号…`;
      return;
    }
    if (pc.err) {
      cmpSummary.value = `对比服务器 ${pc.host} 版本未读到：${pc.err}`;
      return;
    }
    if (pc.base === null) {
      // 不对比了：只擦掉对比留下的那句，别的话不动
      if (/对比.*服务器|已对比/.test(cmpSummary.value)) cmpSummary.value = '';
      return;
    }
    let compared = 0, diffCount = 0;
    for (const svc of SVC_KEYS) {
      const cur = svcVersions.value[svc] && svcVersions.value[svc].installed;
      const peer = pc.services[svc] && pc.services[svc].installed;
      if (!cur && !peer) continue;
      compared++;
      const sameSha = cur && peer && cur.exists !== false && peer.exists !== false
        && cur.sha256 && peer.sha256 && cur.sha256.toLowerCase() === peer.sha256.toLowerCase();
      if (!sameSha) diffCount++;
    }
    if (!compared) {
      cmpSummary.value = '';
      return;
    }
    const roleWord = pc.role === 'target' ? '待升级服' : '参考服';
    cmpSummary.value = diffCount
      ? `已对比${roleWord} ${pc.host}：${diffCount} 个服务有版本差异`
      : `已对比${roleWord} ${pc.host}：${compared} 个服务版本与哈希一致`;
  }

  /**
   * 读另一台服务器的版本来对比。这两个请求发往的是另一台，不绑定纪元：答复回来时自己核对
   * 「目标没换过、现在要比的还是这一台」，对不上就丢掉。
   */
  async function loadPeerServerVersions(silent = true): Promise<void> {
    // 看着默认站点以外的站点时不对比（没有这个站点的版本可比），和选了「不对比」一样，不发请求
    const target = offWhy() ? null : peerTarget(fleet.loadSavedServers());
    if (!target) {
      peerCompare.value = NO_PEER;
      updatePeerCompareSummary();
      if (modalOpen()) renderUpgradeModal();
      return;
    }
    const ep = fleet.epoch;
    const still = (): boolean => {
      const nowEff = peerTarget(fleet.loadSavedServers());
      return ep === fleet.epoch && !!nowEff && nowEff.base === target.base;
    };
    const head = { base: target.base, host: target.host, role: target.role };
    peerCompare.value = { ...head, loading: true, err: '', services: {}, runServices: {} };
    updatePeerCompareSummary();
    try {
      // 比的是对方的默认站点：版本和状态都不带站点。状态读不到不碍事，只是少了对方在跑的版本
      const [verRes, stRes] = await Promise.all([
        api('/v1/services/versions', { silentAuth: true, site: '' }, { base: target.base }),
        api('/v1/status?summary=1', { silentAuth: true, site: '' }, { base: target.base }).catch(() => null)
      ]);
      if (!still()) return;
      const svcMap: Record<string, ApiData> = {};
      if (verRes && Array.isArray(verRes.services)) {
        for (const s of verRes.services) svcMap[s.service] = s;
      }
      const runMap: Record<string, ApiData> = {};
      if (stRes && Array.isArray(stRes.services)) {
        for (const s of stRes.services) runMap[s.name] = s;
      }
      peerCompare.value = { ...head, loading: false, err: '', services: svcMap, runServices: runMap };
      updatePeerCompareSummary();
      if (modalOpen()) renderUpgradeModal();
    } catch (e) {
      if (!still()) return;
      const err = e as ApiError;
      const msg = err && err.status === 401 ? '需要该服务器访问令牌（点左侧站点编辑填入）' : (err && err.message ? err.message : String(e));
      peerCompare.value = { ...head, loading: false, err: msg, services: {}, runServices: {} };
      updatePeerCompareSummary();
      if (!silent) ui.toast(`读取对比服务器 ${target.host} 版本失败：${msg}`, 'warn');
      if (modalOpen()) renderUpgradeModal();
    }
  }

  /** 读当前服务器各服务装着的版本 */
  async function loadServiceVersions(silent = true): Promise<void> {
    // 默认站点以外的站点读不到这一项（代理回 501）：不发请求，版本那一格只显示状态里报的运行版本
    if (offWhy()) return;
    await guarded(async () => {
      const res = await api('/v1/services/versions', { site: '' });
      if (res && Array.isArray(res.services)) {
        const next: Record<string, ApiData> = {};
        for (const s of res.services) next[s.service] = s;
        svcVersions.value = next;
        updatePkgCompareSummary();
        updatePeerCompareSummary();
        if (modalOpen()) {
          renderUpgradeModal();
          syncUpgradeTabs();
        }
      }
    }, (e) => {
      const err = e as ApiError;
      if (!silent && !(err && err.status === 401)) ui.toast('读取服务端版本失败: ' + err.message, 'bad');
    });
  }

  /** 对比下拉框换了一项。返回 false：选的是「添加…」，不算换了对比对象，下拉框要回到原来那一项 */
  function onCompareServerChange(val: string): boolean {
    if (val === '__add__') {
      fleet.promptAddCompareServer();
      return false;
    }
    cmpServerPref.value = val || '__none__';
    localStorage.setItem(CMP_SERVER_KEY, cmpServerPref.value);
    void loadPeerServerVersions(false);
    return true;
  }

  /** 「服务」卡片上的刷新按钮：两边的版本都重读，读不到要说 */
  function refreshVersionsAndPeer(): void {
    void loadServiceVersions(false);
    void loadPeerServerVersions(false);
  }

  /** 「添加待升级/对比服务器」存好了一台：对比就选它，马上读它的版本（读不到要说） */
  function pickCompareServer(base: string): void {
    cmpServerPref.value = base;
    localStorage.setItem(CMP_SERVER_KEY, base);
    void loadPeerServerVersions(false);
  }

  /** 从列表里移除了一台服务器：它的升级密钥、升级状态和历史一起丢掉；对比选的正是它就清掉 */
  function forgetServer(base: string): void {
    delete upgradeKeys[base];
    delete upgradeInventory[base];
    delete upgradeHistory[base];
    if (cmpServerPref.value !== base) return;
    cmpServerPref.value = '';
    localStorage.removeItem(CMP_SERVER_KEY);
  }

  /** 编辑服务器改了地址：升级密钥跟着挪到新地址（新地址上已经有的不覆盖） */
  function moveUpgradeKey(from: string, to: string): void {
    if (upgradeKeys[from] && !upgradeKeys[to]) upgradeKeys[to] = upgradeKeys[from];
    delete upgradeKeys[from];
  }

  /** 切换目标时：旧目标的版本、对比结果和选好的整包全部丢掉，摘要行清空（随后的重读再写） */
  function resetForTarget(): void {
    svcVersions.value = {};
    svcCompareMap.value = {};
    localComparisons.value = {};
    pkgCmpArts.value = null;
    releaseSelection = null;
    cmpSummary.value = '';
  }
  /** 切换目标以后：为新目标重读版本，对比也重来 */
  function afterSwitch(): void {
    void loadServiceVersions(true);
    void loadPeerServerVersions(true);
  }

  // =========================================================================
  // 弹窗：打开、关闭、页签、画
  // =========================================================================

  function hasSvcUpgradeDiff(k: string): boolean {
    const vEntry = svcVersions.value[k];
    const curInst = vEntry && vEntry.installed;
    const pc = peerCompare.value;
    const cand = (localComparisons.value[k] && localComparisons.value[k].artifact)
      || (svcCompareMap.value[k] && svcCompareMap.value[k].artifact)
      || (vEntry && vEntry.staged)
      || (pc.base !== null && !pc.loading && !pc.err && pc.services[k] && pc.services[k].installed);
    if (!cand || !curInst) return false;
    if (curInst.exists === false || cand.exists === false) return curInst.exists !== cand.exists;
    if (curInst.sha256 && cand.sha256) return curInst.sha256.toLowerCase() !== cand.sha256.toLowerCase();
    return curInst.version !== cand.version;
  }

  function syncUpgradeTabs(): void {
    for (const t of view.tabs) {
      const on = t.svc === upgradeModalSvc.value;
      t.active = on;
      t.pressed = on ? 'true' : 'false';
      if (t.svc === 'release') continue;
      const vm = normalizeServiceVersionCell(runSvcOf(t.svc), svcVersions.value[t.svc]);
      const diff = hasSvcUpgradeDiff(t.svc);
      t.dot = diff;
      t.tip = vm.main && vm.main !== '—' ? `${t.title} · 当前版本 ${vm.main}${diff ? '（有对比差异）' : ''}` : t.title;
    }
  }

  // 线上版本一格的运行状态取自状态轮询。回滚 / 升级刚做完那一拍拿到的状态里服务可能还没起来，
  // 弹窗只在打开、换服务、版本刷新时重画的话，就会一直停在「已停止」。statusStore 每收到一份状态调一次。
  function syncUpgradeModalRunState(): void {
    if (upgradeModalSvc.value === 'release' || !modalOpen()) return;
    if (runStateSig(runSvcOf(upgradeModalSvc.value)) !== upgradeRunSig) renderUpgradeModal();
  }

  function setBanner(cls: string, text: string): void {
    view.banner = { cls, text, rich: false, strong: '', summary: '', switchHost: '' };
  }

  function renderUpgradeKeyStatus(): void {
    const key = fleet.activeBase || '';
    const inv = upgradeInventory[key];
    const raw = (upgradeKeys[key] || '').trim();
    const say = (cls: string, text: string): void => { view.keyCls = cls; view.keyText = text; };
    if (!inv) return say('field-msg', '正在检查服务端升级状态…');
    if (inv._err) return say('field-msg err', '读取服务端升级状态失败：' + inv._err);
    if (inv.managed !== false && !inv.enabled) {
      return say('field-msg warn', '服务端要求升级密钥（[upgrade] require_key = true），但没有 upgrade.key：先在服务器运行 upgrade-key。');
    }
    const srvId = String(inv.key_id || '').toLowerCase();
    // 免密钥是缺省：服务端没密钥时留空即可直推
    if (!srvId) {
      return say('field-msg ok', raw
        ? '服务端未设密钥（免密钥模式）：填的密钥不会用于验签，留空即可。'
        : '✓ 服务端未设密钥（免密钥模式）：可以直接推送，不用填密钥。');
    }
    if (!raw) return say('field-msg', `服务端已设密钥（指纹 ${srvId}），要推送需填入 64 位十六进制密钥（仅存当前内存）。`);
    const bytes = parseHexKeyBytes(raw);
    if (!bytes) return say('field-msg err', `密钥格式不对：需要 64 位十六进制字符（当前 ${raw.length} 位）；服务端指纹 ${srvId}`);
    const localId = sha256Hex(bytes).slice(0, 8);
    if (localId !== srvId) say('field-msg err', `✕ 指纹不一致：本机输入密钥指纹 ${localId}，服务端为 ${srvId}`);
    else say('field-msg ok', `✓ 升级密钥已就绪（指纹 ${localId}，与服务端一致，仅保存在当前内存）`);
  }

  function renderUpgradeModal(): void {
    renders++;
    const svc = upgradeModalSvc.value;
    syncUpgradeTabs();
    const curHost = fleet.activeBase ? hostOf(fleet.activeBase) : fleet.pageHost;
    const isRel = svc === 'release';
    view.relHidden = !isRel;
    view.peerHidden = isRel;
    view.clearHidden = isRel;
    view.pathRowHidden = isRel;
    view.releaseExtraHidden = !isRel;
    for (const f of [view.newVer, view.newBuild, view.newBytes, view.newSha]) f.tone = '';

    if (isRel) {
      view.feHidden = true;
      view.pickHidden = true;
      view.curTitle = `当前服务器 (${curHost}) 托管整包`;
      view.newTitle = '要推送的新整包';
      view.sourceTitle = '选择本机解开的整包发布目录（含 release.json）：按内容去重上传并支持代理自更新';
      const keySlot = fleet.activeBase || '';
      const inv = upgradeInventory[keySlot];
      const rel = inv && inv.release ? inv.release : null;
      const ag = inv && inv.agent_exe ? inv.agent_exe : null;
      view.curTag = inv && inv.managed ? '已托管整包' : '未托管';
      view.curVer = rel ? `${rel.version || '--'}${rel.channel ? ' (' + rel.channel + ')' : ''}` : '--';
      view.curBuild = (rel && rel.name) || '--';
      view.curPath = ag ? `代理 ${ag.kind || ''} v${ag.version || '--'}` : '--';
      view.curBytes = inv && Array.isArray(inv.components) ? `${inv.components.length} 个部件` : '--';
      view.curTime = (rel && rel.created_at) || '--';
      view.curSha = (inv && (inv.release_json_sha256 || inv.digest)) || '--';

      const sel = releaseSelection;
      view.newTag = sel ? '待整包升级' : '未选择';
      view.newVer.text = sel ? `${sel.release.version}${sel.release.channel ? ' (' + sel.release.channel + ')' : ''}` : '--';
      view.newBuild.text = sel ? (sel.release.name || '--') : '--';
      view.newPath = sel ? `${sel.dirName} (${sel.files.length} 个文件)` : '--';
      view.newBytes.text = sel ? fmtBytesMB(sel.totalBytes) : '--';
      view.newTime = sel ? (sel.release.created_at || '--') : '--';
      view.newSha.text = sel ? sel.releaseJsonSha : '--';
      view.pickNote = sel
        ? `已载入整包目录 ${sel.dirName}：部件 ${(sel.components || []).length} 个，文件 ${sel.files.length} 个${sel.agent ? '，含无界面代理 ' + sel.agent.version : ''}`
        : '请选择包含 release.json 的离线发布包解压目录（或使用下方按钮回滚最近一次整包升级）。';

      if (inv && !inv.managed) setBanner('cmp-diff-banner changed', '当前服务器根目录下没有 release.json：暂不支持整包会话升级，请切回单服务页签推送。');
      else if (sel) setBanner('cmp-diff-banner upgrade', `准备从 ${rel ? rel.version : '当前版本'} 升级到 ${sel.release.version}`);
      else setBanner('cmp-diff-banner', '整包升级与历史回滚（对齐桌面端 /v1/upgrade/* 事务状态机）');

      const hist = releaseHistoryView(upgradeHistory[keySlot] || []);
      view.historyRows = hist.rows;
      view.historyText = hist.text;

      const canRb = !!(inv && inv.can_rollback);
      view.rbHidden = !canRb;
      const rbWhy = opBlock('rollback');
      view.rbDisabled = !canRb || upgradeBusy.value || !!rbWhy;
      view.rbTip = !canRb ? '暂无可回滚的整包备份' : (rbWhy || '整包回滚到上一次成功提交的版本备份');

      view.stageHidden = true;
      view.applyDisabled = !sel || !(inv && inv.managed) || upgradeBusy.value || !!opBlock('upgrade');
      view.applyText = '推送整包并升级…';
      renderUpgradeKeyStatus();
      return;
    }

    view.pickHidden = false;
    view.stageHidden = false;
    view.applyText = '推送并立即升级…';
    view.sourceTitle = '新版本从哪来：从本机选文件上传、填服务器路径，或选择另一台服务器对比版本';
    if (svc === 'frontend') {
      view.feHidden = false;
      view.pickText = '选择 frontend zip 包';
    } else {
      view.feHidden = true;
      view.pickText = '选择新 ' + (SVC_DEFAULT_FILE[svc] || '文件');
    }

    view.curTitle = `当前服务器 (${curHost}) 线上版本`;
    const vEntry = svcVersions.value[svc];
    const inst = vEntry && vEntry.installed ? vEntry.installed : null;
    const curRunSvc = runSvcOf(svc);
    const curVm = normalizeServiceVersionCell(curRunSvc, vEntry);
    const diskVer = (inst && inst.version) || '';
    const runVer = (curRunSvc && curRunSvc.version) || '';
    view.curVer = (curVm.main && curVm.main !== '—')
      ? (runVer && runVer !== curVm.main && runVer !== diskVer ? `${curVm.main}（${runVer}）` : curVm.main)
      : (diskVer || runVer || '--');
    view.curBuild = artifactBuildText(inst);
    view.curPath = (inst && inst.path) || '--';
    view.curBytes = inst ? fmtBytesMB(inst.bytes) : '--';
    view.curTime = artifactTimeText(inst);
    view.curSha = (inst && inst.sha256) || '--';
    view.curTag = curRunSvc ? (curRunSvc.state === 'ok' ? '运行中 PID ' + (curRunSvc.pid || '--') : stateWord(curRunSvc.state)) : '已安装';
    upgradeRunSig = runStateSig(curRunSvc);

    const localCmp = localComparisons.value[svc];
    const pathCmp = svcCompareMap.value[svc];
    const staged = vEntry && vEntry.staged ? vEntry.staged : null;
    const cand = localCmp ? localCmp.artifact : (pathCmp ? pathCmp.artifact : staged);
    const diff = localCmp ? localCmp.diff : (pathCmp ? pathCmp.diff : (staged && vEntry ? vEntry.diff : null));
    const pc = peerCompare.value;
    const hasPeer = !cand && pc.base !== null && !pc.loading && !pc.err;
    const peerEntry = hasPeer && pc.services ? pc.services[svc] : null;
    const peerInst = peerEntry && peerEntry.installed ? peerEntry.installed : null;
    const peerRun = hasPeer && pc.runServices ? pc.runServices[svc] : null;

    if (localCmp) {
      view.newTitle = '要推送的新版本';
      view.newTag = '待推送 (本地已选)';
      view.pickNote = `已选择本地文件: ${cand.path} (${fmtBytesMB(cand.bytes)})`;
    } else if (pathCmp) {
      view.newTitle = '路径对比候选版本';
      view.newTag = '路径对比 (未暂存)';
      view.pickNote = '仅对比了服务器路径（尚未暂存）。若要升级该版本，请点击「从服务器路径暂存」或选择本地文件。'
        + (staged ? `（服务器暂存区另有一份已暂存版本：${staged.path || staged.version || '--'}）` : '');
    } else if (staged) {
      view.newTitle = '服务器暂存待推版本';
      view.newTag = '已暂存到服务器';
      view.pickNote = '服务器已存在该服务的待升级暂存包，可直接点击升级或重新选择文件覆盖。';
    } else if (peerInst) {
      const isTarget = pc.role === 'target';
      view.newTitle = isTarget ? `待升级服务器 (${pc.host}) 当前版本` : `对比服务器 (${pc.host}) 版本`;
      view.newTag = peerRun
        ? (peerRun.state === 'ok' ? '对端运行中 PID ' + (peerRun.pid || '--') : stateWord(peerRun.state))
        : (peerInst.exists === false ? '对端未安装' : '对端已安装');
      view.pickNote = isTarget
        ? `上方已展示待升级服务器 ${pc.host} 的线上版本详情。若要升级该服务器，可点击上方横幅按钮切换过去推送文件。`
        : `上方已展示参考服务器 ${pc.host} 的版本详情；要在当前服务器 (${curHost}) 执行升级，请选择本地新文件或输入服务器路径。`;
    } else {
      view.newTitle = '要推送的新版本';
      view.newTag = '未选择';
      view.pickNote = pc.err
        ? `对比服务器 ${pc.host} 读取失败（${pc.err}）；可直接选择本地文件或输入服务器路径对比。`
        : '尚未选择新版本：可选择本地文件 / 前端目录、输入服务端路径，或通过右侧下拉框选择要对比的服务器。';
    }

    const showArt = cand || peerInst;
    const showVm = showArt ? normalizeServiceVersionCell(cand ? null : peerRun, { installed: showArt }) : null;
    const peerRawVer = (peerRun && peerRun.version) || (peerInst && peerInst.version) || '';
    view.newVer.text = cand
      ? ((showVm && showVm.main && showVm.main !== '—') ? showVm.main : (cand.version || '--'))
      : (showVm ? (showVm.main !== '—' && peerRawVer && peerRawVer !== showVm.main && peerRawVer !== (peerInst && peerInst.version) ? `${showVm.main}（${peerRawVer}）` : showVm.main) : '--');
    view.newBuild.text = artifactBuildText(showArt);
    view.newPath = showArt ? ((peerInst && !cand ? `${pc.host}: ` : '') + (showArt.path || '--')) : '--';
    view.newBytes.text = showArt && showArt.exists !== false
      ? fmtBytesWithDelta(showArt.bytes, inst && inst.exists !== false ? inst.bytes : null)
      : (peerInst && peerInst.exists === false ? '未安装' : '--');
    view.newTime = artifactTimeText(showArt);
    const sameSha = !!(showArt && inst && showArt.sha256 && inst.sha256 && showArt.sha256.toLowerCase() === inst.sha256.toLowerCase());
    view.newSha.text = showArt && showArt.sha256 ? (showArt.sha256 + (sameSha ? '（✓ 与当前一致）' : '')) : '--';

    if (showArt && inst && inst.exists !== false && showArt.exists !== false) {
      const verSame = showVm && curVm && showVm.main === curVm.main;
      view.newVer.tone = verSame ? (sameSha ? 'is-same' : '') : 'is-diff';
      const newBuild = artifactBuildText(showArt), curBuild = artifactBuildText(inst);
      if (newBuild !== '--' || curBuild !== '--') view.newBuild.tone = newBuild === curBuild ? '' : 'is-diff';
      if (typeof showArt.bytes === 'number' && typeof inst.bytes === 'number' && showArt.bytes !== inst.bytes) view.newBytes.tone = 'is-diff';
      if (showArt.sha256 && inst.sha256) view.newSha.tone = sameSha ? 'is-same' : 'is-warn';
    }

    if (cand && diff) {
      const srcLabel = localCmp ? '本地包' : (pathCmp ? '路径对比' : '待推暂存');
      const cmpMeta = describeCandidateComparison(svc, curVm, inst, cand, null, diff, { badgePrefix: srcLabel, detailPrefix: srcLabel });
      const dm = diffUiMeta(diff);
      setBanner(('cmp-diff-banner ' + (cmpMeta ? cmpMeta.cssCls : dm.cssCls)).trim(), cmpMeta ? `${cmpMeta.transitionText} — ${diff.summary || dm.label}` : `${dm.label} — ${dm.summary}`);
    } else {
      const isTarget = pc.role === 'target';
      const roleShort = isTarget ? '待升级服' : '对比参考服';
      const cmpMeta = peerInst ? describeCandidateComparison(svc, curVm, inst, peerInst, peerRun, null, {
        badgePrefix: roleShort,
        detailPrefix: `${roleShort} ${pc.host}`,
        reverseDirection: isTarget,
        isPeer: true
      }) : null;
      if (cmpMeta) {
        view.banner = { cls: ('cmp-diff-banner ' + cmpMeta.cssCls).trim(), text: '', rich: true, strong: cmpMeta.transitionText, summary: cmpMeta.summary, switchHost: isTarget ? pc.host : '' };
      } else {
        setBanner('cmp-diff-banner', `当前目标服务器：${curHost} — 请选择待升级文件、服务端路径或右上角对比服务器确认版本差异`);
      }
    }

    const hasBackup = !!(vEntry && vEntry.backup && vEntry.backup.exists);
    view.rbHidden = !hasBackup;
    const svcRbWhy = opBlock('rollback');
    view.rbDisabled = !hasBackup || upgradeBusy.value || !!svcRbWhy;
    view.rbTip = svcRbWhy && hasBackup ? svcRbWhy : hasBackup ? `回滚到备份 (${vEntry.backup.saved_at || ''})` : '当前暂无可回滚备份';

    const canApply = !!(localCmp || staged);
    view.stageDisabled = !localCmp || upgradeBusy.value;
    view.applyDisabled = !canApply || upgradeBusy.value || !!opBlock('upgrade');

    renderUpgradeKeyStatus();
  }

  function openUpgradeModal(svc?: string): void {
    // 只对默认站点：入口已经置灰，这里再挡一道，免得看着一个站点却去换另一个站点的程序
    const why = offWhy();
    if (why) {
      ui.toast(why, 'info');
      return;
    }
    upgradeModalSvc.value = svc || 'backend';
    form.write({ key: upgradeKeys[fleet.activeBase || ''] || '' });
    ui.showModal('svc-upgrade-modal');
    renderUpgradeModal();
    syncUpgradeTabs();
    void loadUpgradeInventory();
    void loadUpgradeHistory();
    void loadServiceVersions(true);
    void loadPeerServerVersions(true);
  }

  async function closeUpgradeModal(): Promise<void> {
    if (upgradeBusy.value) {
      const ok = await ui.askConfirm({
        title: '还在传输或升级，要关掉这个窗口吗？',
        body: '已经发给服务器的升级请求会在后台继续做完。',
        okLabel: '关掉窗口',
        cancelLabel: '留在这里'
      });
      if (!ok) return;
    }
    ui.hideModal('svc-upgrade-modal');
  }

  function switchUpgradeSvc(svc: string): void {
    if (svc === upgradeModalSvc.value) return;
    if (upgradeBusy.value) {
      ui.toast('正在传输或升级，做完再换服务', 'info');
      return;
    }
    upgradeModalSvc.value = svc;
    view.progressHidden = true;
    if (svc === 'release') {
      void loadUpgradeInventory();
      void loadUpgradeHistory();
    }
    renderUpgradeModal();
    syncUpgradeTabs();
  }

  /** 弹窗里的目标服务器下拉框。返回 false：没有换服务器，下拉框要回到当前那一项（旧的 onModalTargetServerChange，c0-servers.js） */
  function onModalTargetServerChange(val: string): boolean {
    if (upgradeBusy.value) {
      ui.toast('正在传输或升级，完成后再切换目标服务器', 'info');
      return false;
    }
    if (val === '__add__') {
      fleet.promptAddServer();
      return false;
    }
    if (val === '__import__') {
      fleet.openImportSitesModal();
      return false;
    }
    const keepSvc = upgradeModalSvc.value;
    fleet.switchTarget(val);
    upgradeModalSvc.value = keepSvc;
    if (modalOpen()) {
      form.write({ key: upgradeKeys[fleet.activeBase || ''] || '' });
      renderUpgradeModal();
      syncUpgradeTabs();
      void loadUpgradeInventory();
      void loadUpgradeHistory();
    }
    return true;
  }

  /** 横幅上的「切到 … 执行升级」：换到待升级的那台，对比改成和本机比 */
  function switchToPeerServerUpgrade(): void {
    const pc = peerCompare.value;
    if (!pc.base) return;
    const targetBase = pc.base;
    const keepSvc = upgradeModalSvc.value;
    cmpServerPref.value = '__local__';
    localStorage.setItem(CMP_SERVER_KEY, '__local__');
    fleet.switchTarget(targetBase);
    upgradeModalSvc.value = keepSvc;
    renderUpgradeModal();
    syncUpgradeTabs();
    ui.toast(`已切换到待升级服务器 ${hostOf(targetBase)}（自动对比本机版本）`, 'info');
  }

  // =========================================================================
  // 密钥、升级状态和历史
  // =========================================================================

  function onUpgradeKeyInput(): void {
    upgradeKeys[fleet.activeBase || ''] = (form.read().key || '').trim();
    renderUpgradeKeyStatus();
  }

  async function loadUpgradeInventory(): Promise<void> {
    const base = fleet.activeBase, ep = fleet.epoch;
    const key = base || '';
    try {
      const res = await api('/v1/upgrade/inventory?files=0', { silentAuth: true, site: '' }, { base });
      if (stale(base, ep)) return;
      upgradeInventory[key] = res;
    } catch (e) {
      if (stale(base, ep)) return;
      upgradeInventory[key] = { _err: errWhy(e, fleet.activeBase, fleet.pageHost) };
    }
    renderUpgradeKeyStatus();
    if (upgradeModalSvc.value === 'release' && modalOpen()) renderUpgradeModal();
  }

  async function loadUpgradeHistory(): Promise<void> {
    const base = fleet.activeBase, ep = fleet.epoch;
    const key = base || '';
    try {
      const res = await api('/v1/upgrade/history?limit=10', { silentAuth: true, site: '' }, { base });
      if (stale(base, ep)) return;
      upgradeHistory[key] = res && Array.isArray(res.items) ? res.items : [];
    } catch (_) {
      if (stale(base, ep)) return;
      upgradeHistory[key] = [];
    }
    if (upgradeModalSvc.value === 'release' && modalOpen()) renderUpgradeModal();
  }

  // =========================================================================
  // 新版本从哪来：本机文件、前端目录、整包目录、发布包目录、服务器路径
  // =========================================================================

  async function onPickReleaseDir(fileList: ArrayLike<File> | null): Promise<void> {
    const arr = Array.from(fileList || []);
    if (!arr.length) return;
    try {
      const relOf = (f: File): string => {
        const rp = String(f.webkitRelativePath || f.name || '').replace(/\\/g, '/');
        const slash = rp.indexOf('/');
        return slash >= 0 ? rp.slice(slash + 1) : rp;
      };
      const firstRp = String(arr[0].webkitRelativePath || '').replace(/\\/g, '/');
      const dirName = firstRp.includes('/') ? firstRp.split('/')[0] : '本地发布目录';
      const byRel = new Map<string, File>();
      const byShaHint = new Map<string, File>();
      for (const f of arr) {
        const r = relOf(f);
        if (r) byRel.set(r, f);
      }
      const rjFile = byRel.get('release.json');
      if (!rjFile) {
        ui.toast('所选目录根下没有找到 release.json（请选择由 New-StackRelease 生成的解压目录）', 'bad');
        return;
      }
      const rjBytes = new Uint8Array(await rjFile.arrayBuffer());
      const rjText = new TextDecoder('utf-8').decode(rjBytes).replace(/^\uFEFF/, '');
      const doc = JSON.parse(rjText);
      if (!doc || !doc.version || !Array.isArray(doc.files) || !doc.files.length) {
        ui.toast('release.json 缺少 version 或 files 清单', 'bad');
        return;
      }
      const rjSha: string = sha256Hex(rjBytes);
      let totalBytes = rjBytes.length;
      const filesOut: ReleaseSelection['files'] = [];
      for (const f of doc.files) {
        if (!f || !f.path || !f.sha256) continue;
        const diskF = byRel.get(f.path);
        if (!diskF) {
          ui.toast(`发布目录缺少清单声明的文件：${f.path}`, 'bad');
          return;
        }
        const bLen = Number(f.bytes || diskF.size || 0);
        totalBytes += bLen;
        filesOut.push({ path: String(f.path), bytes: bLen, sha256: String(f.sha256).toLowerCase() });
        byShaHint.set(String(f.sha256).toLowerCase(), diskF);
      }
      let agentObj: ReleaseSelection['agent'] = null;
      if (doc.agent && doc.agent.sha256) {
        const agSha = String(doc.agent.sha256).toLowerCase();
        agentObj = {
          kind: String(doc.agent.kind || 'headless'),
          version: String(doc.agent.version || ''),
          sha256: agSha,
          bytes: Number(doc.agent.bytes || 0)
        };
        if (!byShaHint.has(agSha)) {
          const agPath = (doc.deploy_tools && doc.deploy_tools.deploy_agent && doc.deploy_tools.deploy_agent.path) || 'deploy-dash-agent.exe';
          const agFile = byRel.get(agPath);
          if (agFile) byShaHint.set(agSha, agFile);
        }
      }
      releaseSelection = {
        dirName,
        release: {
          name: String(doc.name || dirName),
          version: String(doc.version),
          channel: String(doc.channel || ''),
          created_at: String(doc.created_at || '')
        },
        components: Array.isArray(doc.components) ? doc.components.map((c: ApiData) => ({
          id: String(c.id || ''),
          title: String(c.title || ''),
          version: String(c.version || ''),
          path: String(c.path || ''),
          sha256: String(c.sha256 || '').toLowerCase(),
          dirty: !!c.dirty,
          bytes: Number(c.bytes || 0)
        })) : [],
        files: filesOut,
        agent: agentObj,
        releaseJsonBytes: rjBytes,
        releaseJsonSha: rjSha,
        totalBytes,
        byShaHint
      };
      renderUpgradeModal();
    } catch (e) {
      ui.toast('解析整包目录失败: ' + (e as Error).message, 'bad');
    }
  }

  async function onPickSingleUpgradeFile(files: ArrayLike<File> | null): Promise<void> {
    if (!files || !files.length) return;
    const f = files[0];
    const svc = upgradeModalSvc.value;
    const base = fleet.activeBase, ep = fleet.epoch;
    view.pickNote = `正在计算 ${f.name} 哈希与版本信息…`;
    try {
      const art = await analyzeLocalSingleFile(svc, f);
      if (stale(base, ep)) return;
      const inst = svcVersions.value[svc] ? svcVersions.value[svc].installed : null;
      drop(svcCompareMap, svc);
      put(localComparisons, svc, { kind: 'single', file: f, artifact: art, diff: computeClientVersionDiff(inst, art) });
      renderUpgradeModal();
    } catch (e) {
      if (stale(base, ep)) return;
      ui.toast('解析文件失败: ' + (e as Error).message, 'bad');
    }
  }

  async function onPickFrontendDir(fileList: ArrayLike<File> | null): Promise<void> {
    if (!fileList || !fileList.length) return;
    const items = normalizeFrontendDirItems(fileList);
    if (!items.length) {
      ui.toast('所选目录中没有有效的前端文件', 'bad');
      return;
    }
    const base = fleet.activeBase, ep = fleet.epoch;
    view.pickNote = `正在扫描前端目录 (${items.length} 个文件)…`;
    try {
      const art = await analyzeFrontendDirFiles(items);
      if (stale(base, ep)) return;
      const inst = svcVersions.value.frontend ? svcVersions.value.frontend.installed : null;
      drop(svcCompareMap, 'frontend');
      put(localComparisons, 'frontend', { kind: 'dir', files: items, artifact: art, diff: computeClientVersionDiff(inst, art) });
      upgradeModalSvc.value = 'frontend';
      renderUpgradeModal();
    } catch (e) {
      if (stale(base, ep)) return;
      ui.toast('扫描前端目录失败: ' + (e as Error).message, 'bad');
    }
  }

  /** 「服务」卡片上的「对比本地包…」：从选的发布包目录里认出四个服务的程序，和服务器上装的逐个比 */
  async function handleComparePackageDir(fileList: ArrayLike<File> | null): Promise<void> {
    if (!fileList || !fileList.length) return;
    const base = fleet.activeBase, ep = fleet.epoch;
    pkgCmpArts.value = null;
    cmpSummary.value = '正在扫描本地发布包与计算版本差异…';
    try {
      const files = Array.from(fileList);
      let pkgReleaseMeta: ApiData = null;
      for (const f of files) {
        const rel = (f.webkitRelativePath || f.name).replace(/\\/g, '/').toLowerCase();
        if (rel.endsWith('/release.json') || rel === 'release.json') {
          try { pkgReleaseMeta = JSON.parse(await f.text()); } catch (_) { /* 清单读不出来就不用它 */ }
          break;
        }
      }
      const bySvc: Record<string, File | null> = { database: null, backend: null, rs_server: null };
      const frontendItems: Array<{ relPath: string; file: File }> = [];
      for (const f of files) {
        const rel = (f.webkitRelativePath || f.name).replace(/\\/g, '/');
        const lower = rel.toLowerCase();
        const fname = lower.split('/').pop() || '';
        if (fname === 'surreal.exe') bySvc.database = f;
        else if (fname === 'aios-database.exe') bySvc.backend = f;
        else if (fname === 'rs-server.exe') bySvc.rs_server = f;
        else if (lower.includes('/www/') && !fname.endsWith('.bak')) {
          const sub = rel.slice(lower.indexOf('/www/') + 5);
          if (sub) frontendItems.push({ relPath: sub, file: f });
        }
      }
      const arts: Record<string, ApiData> = {};
      for (const svc of ['database', 'backend', 'rs_server']) {
        const file = bySvc[svc];
        if (!file) continue;
        const art = await analyzeLocalSingleFile(svc, file, pkgReleaseMeta);
        if (stale(base, ep)) return;
        const inst = svcVersions.value[svc] ? svcVersions.value[svc].installed : null;
        drop(svcCompareMap, svc);
        put(localComparisons, svc, { kind: 'single', file, artifact: art, diff: computeClientVersionDiff(inst, art) });
        arts[svc] = art;
      }
      if (frontendItems.length) {
        const art = await analyzeFrontendDirFiles(frontendItems);
        if (stale(base, ep)) return;
        const inst = svcVersions.value.frontend ? svcVersions.value.frontend.installed : null;
        drop(svcCompareMap, 'frontend');
        put(localComparisons, 'frontend', { kind: 'dir', files: frontendItems, artifact: art, diff: computeClientVersionDiff(inst, art) });
        arts.frontend = art;
      }
      if (Object.keys(arts).length) {
        pkgCmpArts.value = arts;
        updatePkgCompareSummary();
      } else {
        cmpSummary.value = '未在所选目录中识别出 surreal.exe / aios-database.exe / rs-server.exe / www/';
      }
      if (modalOpen()) renderUpgradeModal();
    } catch (e) {
      if (stale(base, ep)) return;
      const msg = e && (e as Error).message ? (e as Error).message : String(e);
      cmpSummary.value = '扫描本地发布包失败：' + msg;
      ui.toast('扫描本地发布包失败: ' + msg, 'bad');
    }
  }

  async function compareServerPath(stageAlso: boolean): Promise<void> {
    const pathVal = (form.read().serverPath || '').trim();
    if (!pathVal) {
      ui.toast('请先输入服务器可访问的路径', 'bad');
      return;
    }
    const base = fleet.activeBase, ep = fleet.epoch, svc = upgradeModalSvc.value;
    setUpgradeBusy(true, stageAlso ? '正在对比并暂存服务端路径…' : '正在对比服务端路径…');
    try {
      const res = await postSvcSigned('/v1/services/compare-path', { service: svc, path: pathVal, stage: !!stageAlso }, base, ep);
      if (stale(base, ep)) return;
      if (res && Array.isArray(res.services)) {
        for (const s of res.services) {
          if (stageAlso) {
            put(svcVersions, s.service, s);
            drop(localComparisons, s.service);
            drop(svcCompareMap, s.service);
          } else {
            const prev = svcVersions.value[s.service] || {};
            put(svcVersions, s.service, Object.assign({}, prev, {
              service: s.service,
              title: s.title || prev.title,
              installed: s.installed || prev.installed,
              backup: s.backup || prev.backup
            }));
            if (s.candidate) {
              put(svcCompareMap, s.service, { artifact: s.candidate, diff: s.diff || computeClientVersionDiff(s.installed || prev.installed, s.candidate) });
              drop(localComparisons, s.service);
            }
          }
        }
        appendUpLog((stageAlso ? '[暂存] ' : '[对比] ') + pathVal + ' 完成');
        renderUpgradeModal();
      }
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[错误] ' + (e as Error).message);
      ui.toast('路径对比失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  async function clearServiceStage(): Promise<void> {
    const svc = upgradeModalSvc.value, base = fleet.activeBase, ep = fleet.epoch;
    drop(localComparisons, svc);
    drop(svcCompareMap, svc);
    try {
      await postSvcSigned('/v1/services/stage-clear', { service: svc }, base, ep);
      if (stale(base, ep)) return;
      await loadServiceVersions(true);
      if (stale(base, ep)) return;
      appendUpLog(`[清理] 已清空 ${upSvcName(svc)} 暂存`);
    } catch (e) {
      if (stale(base, ep)) return;
      ui.toast('清空暂存失败: ' + (e as Error).message, 'bad');
    }
    renderUpgradeModal();
  }

  // =========================================================================
  // 带 HMAC-SHA256（svc_push）签名的分块上传、推送升级与回滚
  // =========================================================================
  // 推包签名的「用途」是 svc_push:<METHOD> <路径>[?k=v&k=v]（svcPushUse）。代理那头用同一条规则从它收到的请求重拼，
  // 所以签名换不了路由，也换不了 service / rel_path / offset 这些参数。

  async function buildUpgradeUseHeaders(bodyBytes: Uint8Array, base: string, ep: number, signUse: string): Promise<Record<string, string>> {
    if (stale(base, ep)) throw new Error('已切换服务器，操作已中止');
    const keySlot = base || '';
    const rawKey = (upgradeKeys[keySlot] || form.read().key || '').trim();
    if (rawKey) upgradeKeys[keySlot] = rawKey;
    let inv = upgradeInventory[keySlot];
    if ((!inv || inv._err) && base === fleet.activeBase) {
      await loadUpgradeInventory();
      if (stale(base, ep)) throw new Error('已切换服务器，操作已中止');
      inv = upgradeInventory[keySlot];
    }
    const invKnown = inv && !inv._err;
    const srvId = invKnown ? String(inv.key_id || '').toLowerCase() : '';
    const keyDisabledByPolicy = invKnown && inv.managed !== false && !inv.enabled;
    // 免密钥是缺省：服务端没设密钥、也没填密钥时（包括无 release.json 的手工目录），不签名、不领 nonce
    if (!rawKey && invKnown && !srvId && !keyDisabledByPolicy) return {};
    const focusKey = (): void => { if (modalOpen()) view.keyFocusSeq++; };
    if (!rawKey) {
      if (keyDisabledByPolicy) throw new Error('服务端要求升级密钥（[upgrade] require_key = true）但没有 upgrade.key');
      focusKey();
      throw new Error(srvId ? '这台要求升级密钥：请填入 64 位十六进制密钥' : '请先填入 64 位十六进制升级密钥');
    }
    const keyBytes = parseHexKeyBytes(rawKey);
    if (!keyBytes) {
      focusKey();
      throw new Error('升级密钥格式错误：需要 64 位十六进制字符');
    }
    const keyId: string = sha256Hex(keyBytes).slice(0, 8);
    if (invKnown) {
      if (keyDisabledByPolicy) throw new Error('服务端要求升级密钥（[upgrade] require_key = true）但没有 upgrade.key');
      if (srvId && keyId !== srvId) {
        focusKey();
        throw new Error(`升级密钥指纹不匹配（输入 ${localKeyIdSafe(keyId)} ≠ 服务端 ${inv.key_id}）`);
      }
    }
    const nonceRes = await api('/v1/upgrade/nonce', { method: 'POST', body: '{}', site: '' }, { base });
    if (stale(base, ep)) throw new Error('已切换服务器，操作已中止');
    if (!nonceRes || !nonceRes.nonce) throw new Error('服务器未返回升级一次性随机数');
    const bodySha = sha256Hex(bodyBytes);
    const sig = hmacSha256(keyBytes, `aios-upgrade-v1\n${signUse}\n${nonceRes.nonce}\n${bodySha}`);
    return { 'X-Upgrade-Key-Id': keyId, 'X-Upgrade-Nonce': nonceRes.nonce, 'X-Upgrade-Signature': sig };
  }

  async function buildSvcPushHeaders(bodyBytes: Uint8Array, base: string, ep: number, method: string, urlPath: string): Promise<Record<string, string>> {
    return await buildUpgradeUseHeaders(bodyBytes, base, ep, svcPushUse(method, urlPath));
  }

  async function postSvcSigned(path: string, payloadObj: unknown, base: string, ep: number): Promise<ApiData> {
    const bodyStr = JSON.stringify(payloadObj || {});
    const sigHeaders = await buildSvcPushHeaders(new TextEncoder().encode(bodyStr), base, ep, 'POST', path);
    return await api(path, { method: 'POST', body: bodyStr, headers: sigHeaders, site: '' }, { base });
  }

  // 单服务升级、回滚的接口做完整个过程才返回（升级后端 40 秒上下）。等的时候跟着代理为它开的任务（note 是
  // svc_upgrade / svc_rollback）读输出，步骤一出来就贴进弹窗；列不出任务时照旧贴返回里的 logs，跟到一半的只补后面没贴的。
  // 这个任务开在默认站点的任务表里，所以列任务、读输出也固定问默认站点。
  async function postSvcFollowingJob(path: string, payloadObj: unknown, note: string, base: string, ep: number): Promise<ApiData> {
    let sinceId: number | null = null;
    try {
      const r = await api('/v1/jobs?limit=1', { silentAuth: true, site: '' }, { base });
      if (r && Array.isArray(r.jobs)) sinceId = r.jobs.length ? Number(r.jobs[0].id) || 0 : 0;
    } catch (_) { /* 列不出任务就不跟，等返回里的 logs */ }
    const follow: { id: ApiData; after: number; shown: number } = { id: null, after: 0, shown: 0 };
    const pull = async (): Promise<void> => {
      if (sinceId == null) return;
      if (follow.id == null) {
        const r = await api('/v1/jobs?limit=5', { silentAuth: true, site: '' }, { base });
        const job = (r.jobs || []).find((j: ApiData) => j.note === note && Number(j.id) > (sinceId as number));
        if (!job) return;
        follow.id = job.id;
      }
      for (let guard = 0; guard < 20; guard++) {
        if (stale(base, ep)) return;
        const page = await api(`/v1/jobs/${encodeURIComponent(follow.id)}/output?after=${follow.after}&max=200`, { silentAuth: true, site: '' }, { base });
        if (stale(base, ep)) return;
        for (const ln of page.lines || []) {
          const text = ln && ln.text != null ? String(ln.text) : String(ln);
          appendUpLog(text, ln && ln.t);
          noteUpStep(text);
          follow.shown++;
        }
        const next = typeof page.next === 'number' ? page.next : follow.after;
        const more = !!page.more && next > follow.after;
        follow.after = next;
        if (!more) return;
      }
    };
    let settled = false;
    const req = postSvcSigned(path, payloadObj, base, ep);
    req.then(() => { settled = true; }, () => { settled = true; });
    while (!settled) {
      await Promise.race([req.catch(() => {}), sleep(1000)]);
      if (!settled) await pull().catch(() => {});
    }
    await pull().catch(() => {});
    const res = await req;
    if (res && Array.isArray(res.logs)) {
      for (const line of res.logs.slice(follow.shown)) appendUpLog(line);
    }
    return res;
  }

  // 不经过 api()：路径原样发出去，不带站点，落在默认站点
  async function uploadChunkRaw(urlPath: string, u8: Uint8Array, base: string, ep: number): Promise<ApiData> {
    const sigHeaders = await buildSvcPushHeaders(u8, base, ep, 'PUT', urlPath);
    if (stale(base, ep)) throw new Error('已切换服务器，上传已中止');
    const tok = fleet.getTokenForBase(base);
    const resp = await rawUpload((base || '') + urlPath, u8, { token: tok, headers: sigHeaders });
    if (stale(base, ep)) throw new Error('已切换服务器，上传已中止');
    if (resp.status === 401) {
      if (base === fleet.activeBase) fleet.requireAuth(authFailText(!!tok));
      const err: ApiError = new Error('需要目标服务器访问令牌 (401)');
      err.status = 401;
      err.hadToken = !!tok;
      throw err;
    }
    const text = await resp.text();
    let data: ApiData = {};
    try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { raw: text }; }
    if (!resp.ok) {
      const err: ApiError = new Error(data.message || data.error || ('HTTP ' + resp.status));
      err.status = resp.status;
      err.code = data.error || '';
      throw err;
    }
    return data;
  }

  async function uploadLocalSelectionToStage(svc: string, base: string, ep: number): Promise<ApiData> {
    const localCmp = localComparisons.value[svc];
    if (!localCmp) return null;
    const CHUNK = 2 * 1024 * 1024;
    let lastRes: ApiData = null;
    const gone = (): Error => new Error('已切换服务器，上传已中止');

    if (localCmp.kind === 'single') {
      const file: File = localCmp.file;
      const total = file.size;
      let off = 0;
      let first = true;
      while (off < total || first) {
        if (stale(base, ep)) throw gone();
        const end = Math.min(off + CHUNK, total);
        const u8 = total === 0 ? new Uint8Array(0) : new Uint8Array(await file.slice(off, end).arrayBuffer());
        const fin = end >= total ? 1 : 0;
        const rst = first ? 1 : 0;
        const wantSha = (fin && !/\.(zip|tar\.gz|tgz)$/i.test(file.name) && localCmp.artifact && localCmp.artifact.sha256)
          ? `&sha256=${encodeURIComponent(localCmp.artifact.sha256)}`
          : '';
        const qs = `service=${encodeURIComponent(svc)}&rel_path=${encodeURIComponent(file.name)}&offset=${off}&total=${total}&reset=${rst}&finalize=${fin}${wantSha}`;
        setUploadProgress(total ? (end * 100 / total) : 100, `正在推送 ${file.name} (${fmtBytesMB(end)} / ${fmtBytesMB(total)})`);
        lastRes = await uploadChunkRaw('/v1/services/upload?' + qs, u8, base, ep);
        first = false;
        off = end;
        if (total === 0) break;
      }
    } else {
      const items: Array<{ relPath: string; file: File }> = localCmp.files;
      const totalAll = items.reduce((acc, it) => acc + it.file.size, 0) || 1;
      let sentAll = 0;
      for (let idx = 0; idx < items.length; idx++) {
        const it = items[idx];
        const f = it.file;
        const total = f.size;
        let off = 0;
        let firstChunkOfFile = true;
        while (off < total || firstChunkOfFile) {
          if (stale(base, ep)) throw gone();
          const end = Math.min(off + CHUNK, total);
          const u8 = total === 0 ? new Uint8Array(0) : new Uint8Array(await f.slice(off, end).arrayBuffer());
          const isVeryFirst = idx === 0 && firstChunkOfFile;
          const isVeryLast = idx === items.length - 1 && end >= total;
          const qs = `service=${encodeURIComponent(svc)}&rel_path=${encodeURIComponent(it.relPath)}&offset=${off}&total=${total}&reset=${isVeryFirst ? 1 : 0}&finalize=${isVeryLast ? 1 : 0}`;
          setUploadProgress(((sentAll + (end - off)) * 100) / totalAll, `正在推送 ${it.relPath} (${idx + 1}/${items.length})`);
          lastRes = await uploadChunkRaw('/v1/services/upload?' + qs, u8, base, ep);
          sentAll += end - off;
          firstChunkOfFile = false;
          off = end;
          if (total === 0) break;
        }
      }
    }

    if (stale(base, ep)) throw gone();
    if (lastRes && lastRes.entry) {
      put(svcVersions, svc, lastRes.entry);
      drop(localComparisons, svc);
      drop(svcCompareMap, svc);
    }
    return lastRes;
  }

  async function pushSelectedToStage(): Promise<void> {
    const svc = upgradeModalSvc.value, base = fleet.activeBase, ep = fleet.epoch;
    if (!localComparisons.value[svc]) return;
    setUpgradeBusy(true, '正在推送到服务端暂存区…');
    try {
      appendUpLog(`开始推送 ${upSvcName(svc)} 到服务器暂存区…`);
      await uploadLocalSelectionToStage(svc, base, ep);
      if (stale(base, ep)) return;
      appendUpLog(`${upSvcName(svc)} 推送暂存完成，服务端已校验 SHA-256。`);
      await loadServiceVersions(true);
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[失败] ' + (e as Error).message);
      ui.toast('推送暂存失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  async function waitUpgradeJobResilient(jobId: ApiData, base: string, ep: number): Promise<ApiData> {
    const end = Date.now() + 600000;
    let transientErrors = 0;
    while (Date.now() < end) {
      if (stale(base, ep)) throw new Error('已切换服务器，等待已中止');
      try {
        const res = await api('/v1/jobs/' + encodeURIComponent(jobId), { silentAuth: true, site: '' }, { base });
        transientErrors = 0;
        const j = res.job || res;
        if (j && j.state && j.state !== 'running' && j.state !== 'queued') {
          if (j.exit_code !== 0) throw new Error(j.message || `升级任务 #${jobId} 未成功（退出码 ${j.exit_code}）`);
          return j;
        }
      } catch (e) {
        const err = e as ApiError;
        if (err && err.status && err.status >= 400 && err.status < 500) throw e;
        transientErrors++;
        if (transientErrors > 25) throw e;
      }
      await sleep(1200);
    }
    throw new Error('等待整包升级任务超时');
  }

  // 不经过 api()：路径原样发出去，不带站点，落在默认站点
  async function uploadReleaseBlob(session: string, sha: string, totalBytes: number, source: Uint8Array | File, base: string, ep: number, onSentDelta: (n: number) => void): Promise<void> {
    const CHUNK = 4 * 1024 * 1024;
    let off = 0;
    while (off < totalBytes || totalBytes === 0) {
      if (stale(base, ep)) throw new Error('已切换服务器，上传已中止');
      const end = Math.min(off + CHUNK, totalBytes);
      const u8 = source instanceof Uint8Array
        ? source.subarray(off, end)
        : (totalBytes === 0 ? new Uint8Array(0) : new Uint8Array(await source.slice(off, end).arrayBuffer()));
      const resp = await rawUpload((base || '') + `/v1/upgrade/sessions/${encodeURIComponent(session)}/blobs/${encodeURIComponent(sha)}?offset=${off}`, u8, { token: fleet.getTokenForBase(base) });
      if (!resp.ok) {
        const txt = await resp.text();
        let d: ApiData = {};
        try { d = JSON.parse(txt); } catch (_) { /* 答复不是 JSON 就报 HTTP 状态 */ }
        throw new Error(d.message || d.error || ('上传分片失败 HTTP ' + resp.status));
      }
      onSentDelta(end - off);
      off = end;
      if (totalBytes === 0) break;
    }
  }

  /** 升级弹窗按钮与执行函数共用 status.decide；不允许时返回原因 */
  function opBlock(kind: OperationKind): string {
    const d = status.decide(kind);
    return d.allowed ? '' : (d.message || '现在不能操作');
  }
  function gateUpgradeOp(kind: OperationKind): boolean {
    const why = opBlock(kind);
    if (why) ui.toast(why, 'bad');
    return !why;
  }

  async function executeReleaseUpgrade(): Promise<void> {
    if (!gateUpgradeOp('upgrade')) return;
    const t = captureTarget();
    const base = t.base, ep = t.epoch;
    const sel = releaseSelection;
    if (!sel) {
      ui.toast('请先选择包含 release.json 的整包发布目录', 'bad');
      return;
    }
    const opts = form.read();
    const inv = upgradeInventory[base || ''];
    const srvAgentKind = inv && inv.agent_exe ? inv.agent_exe.kind : 'headless';
    const effectiveAgent = opts.incAgent && sel.agent && sel.agent.kind === srvAgentKind ? sel.agent : null;

    const ok = await confirmForTarget(t, {
      title: `整包升级到 ${sel.release.version}？`,
      body: '会开启升级会话、按内容去重传输缺失分片，并在服务端安全暂停增量队列、替换文件与健康检查（失败自动回滚）。',
      okLabel: '开始整包升级',
      danger: true
    });
    if (!ok || stale(base, ep) || !isTargetCurrent(t) || !gateUpgradeOp('upgrade')) return;

    setUpgradeBusy(true, '正在开启整包升级会话…');
    try {
      appendUpLog(`1/4 开启升级会话 (${sel.release.version})…`);
      const created = await api('/v1/upgrade/sessions', { method: 'POST', body: '{}', site: '' }, { base });
      if (stale(base, ep)) return;
      const session: string = created.session;
      const manifestObj: Record<string, unknown> = {
        release: sel.release,
        components: sel.components,
        files: sel.files,
        release_json: { bytes: sel.releaseJsonBytes.length, sha256: sel.releaseJsonSha }
      };
      if (effectiveAgent) manifestObj.agent = effectiveAgent;
      const manifestStr = JSON.stringify(manifestObj);
      appendUpLog(`2/4 提交发布清单并计算缺失分片 (${session})…`);
      const mSig = await buildUpgradeUseHeaders(new TextEncoder().encode(manifestStr), base, ep, 'manifest:' + session);
      const sessView = await api(`/v1/upgrade/sessions/${encodeURIComponent(session)}/manifest`, { method: 'PUT', body: manifestStr, headers: mSig, site: '' }, { base });
      if (stale(base, ep)) return;

      const missing: ApiData[] = Array.isArray(sessView.missing) ? sessView.missing : [];
      const totalMissingBytes = Number(sessView.missing_bytes || 0);
      let sentBytes = 0;
      appendUpLog(`3/4 需传输缺失内容 ${missing.length} 份（共 ${fmtBytesMB(totalMissingBytes)}）…`);
      for (let i = 0; i < missing.length; i++) {
        const m = missing[i];
        const sha = String(m.sha256 || '').toLowerCase();
        let src: Uint8Array | File | null = null;
        if (sha === sel.releaseJsonSha) src = sel.releaseJsonBytes;
        else if (sel.byShaHint.has(sha)) src = sel.byShaHint.get(sha) || null;
        if (!src) throw new Error(`本地所选目录找不到缺失内容 sha256=${sha}`);
        setUploadProgress(totalMissingBytes ? (sentBytes * 100 / totalMissingBytes) : 100, `正在传输内容 ${i + 1}/${missing.length}`);
        await uploadReleaseBlob(session, sha, Number(m.bytes || 0), src, base, ep, (delta) => {
          sentBytes += delta;
          setUploadProgress(totalMissingBytes ? Math.min(99, sentBytes * 100 / totalMissingBytes) : 99, `正在传输 ${fmtBytesMB(sentBytes)} / ${fmtBytesMB(totalMissingBytes)}`);
        });
      }

      const overwriteList = opts.overwrite && sessView.plan && Array.isArray(sessView.plan.conflicts) ? sessView.plan.conflicts : [];
      const jobReq = {
        kind: 'upgrade',
        args: { upgrade: { session, allow_storage_rebuild: opts.allowStorage, ignore_unhealthy: opts.ignoreUnhealthy, overwrite_modified: overwriteList } },
        confirm: true,
        note: 'web-release-upgrade'
      };
      const jobStr = JSON.stringify(jobReq);
      const jobSig = await buildUpgradeUseHeaders(new TextEncoder().encode(jobStr), base, ep, 'job');
      setUploadProgress(100, '4/4 正在服务端执行事务替换与服务校验…');
      appendUpLog('4/4 已提交服务端升级任务，等待完成…');
      const acc = await api('/v1/jobs', { method: 'POST', body: jobStr, headers: jobSig, site: '' }, { base });
      const jid = acc.job_id != null ? acc.job_id : (acc.job && acc.job.id);
      const done = await waitUpgradeJobResilient(jid, base, ep);
      appendUpLog('✓ ' + (done.message || '整包升级完成'));
      setUploadProgress(100, '整包升级完成');
      releaseSelection = null;
      await status.refreshNow();
      await loadUpgradeInventory();
      await loadUpgradeHistory();
      await loadServiceVersions(true);
      ui.toast('整包升级完成', 'ok');
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[整包升级失败] ' + (e as Error).message);
      view.progressText = '整包升级失败，详见下方日志';
      await loadUpgradeInventory();
      await loadUpgradeHistory();
      ui.toast('整包升级失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  async function executeReleaseRollback(): Promise<void> {
    if (!gateUpgradeOp('rollback')) return;
    const t = captureTarget();
    const base = t.base, ep = t.epoch;
    const ok = await confirmForTarget(t, {
      title: '回滚最近一次整包升级？',
      body: '会按上一次整包升级日志反向还原全部已替换文件及 release.json，并恢复服务状态。',
      okLabel: '执行整包回滚',
      danger: true
    });
    if (!ok || stale(base, ep) || !isTargetCurrent(t) || !gateUpgradeOp('rollback')) return;

    setUpgradeBusy(true, '正在执行整包回滚…');
    setUploadProgress(50, '正在停止服务并还原上一版整包备份…');
    try {
      const jobStr = JSON.stringify({ kind: 'rollback', args: { upgrade: {} }, confirm: true, note: 'web-release-rollback' });
      const jobSig = await buildUpgradeUseHeaders(new TextEncoder().encode(jobStr), base, ep, 'job');
      const acc = await api('/v1/jobs', { method: 'POST', body: jobStr, headers: jobSig, site: '' }, { base });
      const jid = acc.job_id != null ? acc.job_id : (acc.job && acc.job.id);
      const done = await waitUpgradeJobResilient(jid, base, ep);
      setUploadProgress(100, '整包回滚完成');
      appendUpLog('✓ ' + (done.message || '整包回滚完成'));
      await status.refreshNow();
      await loadUpgradeInventory();
      await loadUpgradeHistory();
      await loadServiceVersions(true);
      ui.toast('整包回滚完成', 'ok');
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[整包回滚失败] ' + (e as Error).message);
      view.progressText = '整包回滚失败，详见下方日志';
      await loadUpgradeHistory();
      ui.toast('整包回滚失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  async function pushAndUpgradeSelected(): Promise<void> {
    if (upgradeModalSvc.value === 'release') {
      await executeReleaseUpgrade();
      return;
    }
    if (!gateUpgradeOp('upgrade')) return;
    const t = captureTarget();
    const svc = upgradeModalSvc.value, base = t.base, ep = t.epoch;
    const { forceStop: force, autoStart } = form.read();
    const hasLocal = !!localComparisons.value[svc];
    const hasStaged = !!(svcVersions.value[svc] && svcVersions.value[svc].staged);
    if (!hasLocal && !hasStaged) {
      ui.toast('请先选择本地文件或先将服务端路径暂存后再升级', 'bad');
      return;
    }
    const name = upSvcName(svc);
    const ok = await confirmForTarget(t, {
      title: `推送并升级 ${name}？`,
      body: '流程：推送新版本 → 停止服务 → 备份当前版本 → 原子替换 → 启动并健康检查。\n启动失败会自动回滚。',
      okLabel: '推送并升级'
    });
    if (!ok || stale(base, ep) || !isTargetCurrent(t) || !gateUpgradeOp('upgrade')) return;

    setUpgradeBusy(true, '准备升级 ' + name + '…');
    try {
      if (hasLocal) {
        appendUpLog(`步骤 1/2：推送本地新版本到服务器暂存区 (${name})…`);
        await uploadLocalSelectionToStage(svc, base, ep);
        if (stale(base, ep)) return;
      }
      setUploadProgress(0, `正在服务端应用升级 (${name})：停服 → 备份 → 替换 → 启动校验…`);
      appendUpLog(`步骤 2/2：执行服务端升级 ${name}（替换后启动并校验：${autoStart ? '是' : '否'}，若忙则强制停止：${force ? '是' : '否'}）…`);
      const res = await postSvcFollowingJob('/v1/services/upgrade', { service: svc, force, auto_start: autoStart }, 'svc_upgrade', base, ep);
      if (stale(base, ep)) return;
      if (res && res.entry) {
        put(svcVersions, svc, res.entry);
        drop(svcCompareMap, svc);
      }
      appendUpLog(`升级完成：${name}`);
      setUploadProgress(100, `${name} 升级完成`);
      await status.refreshNow();
      await loadServiceVersions(true);
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[升级异常] ' + (e as Error).message);
      view.progressText = `${name} 升级失败，详见下方日志`;
      await loadServiceVersions(true);
      ui.toast('升级失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  async function rollbackServiceVersion(): Promise<void> {
    if (upgradeModalSvc.value === 'release') {
      await executeReleaseRollback();
      return;
    }
    if (!gateUpgradeOp('rollback')) return;
    const t = captureTarget();
    const svc = upgradeModalSvc.value, base = t.base, ep = t.epoch;
    const { forceStop: force, autoStart } = form.read();
    const name = upSvcName(svc);
    const ok = await confirmForTarget(t, { title: `回滚 ${name}？`, body: '会换回最近一次升级前的备份。', okLabel: '回滚', danger: true });
    if (!ok || stale(base, ep) || !isTargetCurrent(t) || !gateUpgradeOp('rollback')) return;

    setUpgradeBusy(true, `正在回滚 ${name}…`);
    setUploadProgress(0, `正在停止并恢复 ${name} 备份…`);
    try {
      appendUpLog(`开始回滚 ${name}…`);
      const res = await postSvcFollowingJob('/v1/services/rollback', { service: svc, force, auto_start: autoStart }, 'svc_rollback', base, ep);
      if (stale(base, ep)) return;
      if (res && res.entry) {
        put(svcVersions, svc, res.entry);
        drop(svcCompareMap, svc);
      }
      setUploadProgress(100, `${name} 回滚完成`);
      await status.refreshNow();
      await loadServiceVersions(true);
    } catch (e) {
      if (stale(base, ep)) return;
      appendUpLog('[回滚失败] ' + (e as Error).message);
      view.progressText = `${name} 回滚失败，详见下方日志`;
      ui.toast('回滚失败: ' + (e as Error).message, 'bad');
    } finally {
      if (!stale(base, ep)) setUpgradeBusy(false);
      else upgradeBusy.value = false;
    }
  }

  // =========================================================================
  // 进度与日志（旧分片 h-upgrade-progress.js）
  // =========================================================================

  /** at：代理记下这行的时刻（任务输出的 t，如 20:13:38.547）；不给就用此刻 */
  function appendUpLog(msg: string, at?: unknown): void {
    view.logsHidden = false;
    const when = typeof at === 'string' && /^\d\d:\d\d:\d\d/.test(at) ? at.slice(0, 8) : fmtNow();
    view.logs = (view.logs ? view.logs + '\n' : '') + `[${when}] ${msg}`;
    view.logSeq++;
  }

  // 代理的升级、回滚步骤行形如「[升级 后端] 2/4 备份当前版本...」：进度条走到这一步的起点，文字换成这一行。
  function noteUpStep(text: string): void {
    const m = /^\[(?:升级|回滚) [^\]]+\] (\d+)\/(\d+) /.exec(text);
    if (m && Number(m[2]) > 0) setUploadProgress((Number(m[1]) - 1) * 100 / Number(m[2]), text);
  }

  function setUpgradeBusy(busy: boolean, label = ''): void {
    upgradeBusy.value = busy;
    if (busy && label) {
      view.progressHidden = false;
      view.progressText = label;
    }
    renderUpgradeModal();
  }

  function setUploadProgress(pct: number, text?: string): void {
    view.progressHidden = false;
    view.progressPct = Math.round(pct) + '%';
    view.progressWidth = Math.min(100, Math.max(0, pct)) + '%';
    if (text) view.progressText = text;
  }

  /** 用例看里面的几样：画了几次、升级状态、有没有密钥（只给有没有，不给密钥本身），以及直接算签名头 */
  const probe = {
    renders: (): number => renders,
    inventory: (base: string): ApiData => upgradeInventory[base || ''],
    setInventory: (base: string, inv: ApiData): void => { upgradeInventory[base || ''] = inv; },
    history: (base: string): ApiData[] | undefined => upgradeHistory[base || ''],
    hasKey: (base: string): boolean => !!upgradeKeys[base || ''],
    release: (): ReleaseSelection | null => releaseSelection,
    signHeaders: buildSvcPushHeaders
  };

  return {
    svcVersions, svcCompareMap, localComparisons, pkgCmpArts, cmpServerPref, peerCompare, cmpSummary, cmpSelect, entries, siteNote,
    upgradeModalSvc, upgradeBusy, view, probe, bindUpgradeForm,
    loadServiceVersions, loadPeerServerVersions, onCompareServerChange, refreshVersionsAndPeer, updatePeerCompareSummary, updatePkgCompareSummary,
    pickCompareServer, forgetServer, moveUpgradeKey, resetForTarget, afterSwitch,
    openUpgradeModal, closeUpgradeModal, switchUpgradeSvc, renderUpgradeModal, syncUpgradeTabs, syncUpgradeModalRunState,
    onModalTargetServerChange, switchToPeerServerUpgrade, onUpgradeKeyInput, loadUpgradeInventory, loadUpgradeHistory,
    onPickReleaseDir, onPickSingleUpgradeFile, onPickFrontendDir, handleComparePackageDir, compareServerPath, clearServiceStage,
    pushSelectedToStage, pushAndUpgradeSelected, rollbackServiceVersion
  };
});
