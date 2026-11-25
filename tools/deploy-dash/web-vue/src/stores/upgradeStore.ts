// 版本与升级。M2 先做读的这一半：四个服务装着什么版本（GET /v1/services/versions）、和另一台服务器的版本对比、
// 「服务」卡片上那行摘要和对比下拉框。接替旧分片 g2-upgrade-cmp.js 的 renderCompareServerSelects / onCompareServerChange /
// updatePeerCompareSummary / loadPeerServerVersions / refreshVersionsAndPeer / loadServiceVersions。
// 对比本地包、推送升级、回滚和「版本与升级」弹窗在 M4 接进来：那时才会有 localComparisons、svcCompareMap、pkgCmpArts 的内容。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { hostOf } from '../domain/core.js';
import { upgradeOffWhy } from '../domain/servers.js';
import { resolveEffectivePeerServer } from '../domain/upgrade.js';
import { api, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded } from './guarded';
import { CMP_SERVER_KEY } from './storageKeys';
import { useUiStore } from './uiStore';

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

const NO_PEER: PeerCompare = { base: null, host: '', role: '', loading: false, err: '', services: {}, runServices: {} };

export const useUpgradeStore = defineStore('upgrade', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  /** 各服务装着的版本（ServiceVersionEntry），键是服务名 */
  const svcVersions = shallowRef<Record<string, ApiData>>({});
  /** 按路径对比的临时结果：服务名 -> { artifact, diff }。M4 接上 */
  const svcCompareMap = shallowRef<Record<string, ApiData>>({});
  /** 对比本地包的结果：服务名 -> { artifact, diff, kind, file, files }。M4 接上 */
  const localComparisons = shallowRef<Record<string, ApiData>>({});
  /** 上次「对比本地包」认出的 服务名 -> artifact。M4 接上 */
  const pkgCmpArts = shallowRef<Record<string, ApiData> | null>(null);
  /** 版本对比选的另一台：''（没选过）、__none__、__local__ 或一台服务器的地址 */
  const cmpServerPref = ref(localStorage.getItem(CMP_SERVER_KEY) || '');
  const peerCompare = shallowRef<PeerCompare>(NO_PEER);
  /** 「服务」标题旁边那行摘要（#pkg-cmp-summary） */
  const cmpSummary = ref('');

  const offWhy = (): string => upgradeOffWhy(fleet.curSite);
  const peerTarget = (saved: unknown[]): PeerTarget | null => resolveEffectivePeerServer(fleet.activeBase, cmpServerPref.value, saved, fleet.origin);

  /** 「服务」卡片上的对比下拉框（升级弹窗里那个在 M4 用同一份）。off：看着默认站点以外的站点时停用，提示换成原因 */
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
    return { options, value: eff ? eff.selectVal : '__none__', off: !!why, tip: why || tip };
  });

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
    for (const svc of ['database', 'backend', 'rs_server', 'frontend']) {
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
    } catch (e) {
      if (!still()) return;
      const err = e as ApiError;
      const msg = err && err.status === 401 ? '需要该服务器访问令牌（点左侧站点编辑填入）' : (err && err.message ? err.message : String(e));
      peerCompare.value = { ...head, loading: false, err: msg, services: {}, runServices: {} };
      updatePeerCompareSummary();
      if (!silent) ui.toast(`读取对比服务器 ${target.host} 版本失败：${msg}`, 'warn');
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
        updatePeerCompareSummary();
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

  /** 从列表里移除了一台服务器：对比选的正是它就清掉 */
  function forgetServer(base: string): void {
    if (cmpServerPref.value !== base) return;
    cmpServerPref.value = '';
    localStorage.removeItem(CMP_SERVER_KEY);
  }

  /** 切换目标时：旧目标的版本和对比结果全部丢掉。摘要行不动，由随后的重读改写（和旧实现一样） */
  function resetForTarget(): void {
    svcVersions.value = {};
    svcCompareMap.value = {};
    localComparisons.value = {};
    pkgCmpArts.value = null;
  }
  /** 切换目标以后：为新目标重读版本，对比也重来 */
  function afterSwitch(): void {
    void loadServiceVersions(true);
    void loadPeerServerVersions(true);
  }

  return {
    svcVersions, svcCompareMap, localComparisons, pkgCmpArts, cmpServerPref, peerCompare, cmpSummary, cmpSelect,
    loadServiceVersions, loadPeerServerVersions, onCompareServerChange, refreshVersionsAndPeer, updatePeerCompareSummary,
    pickCompareServer, forgetServer, resetForTarget, afterSwitch
  };
});
