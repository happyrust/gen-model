// 启动 aios-database 前的存储架构版本预检门禁：
// 1. 缺失 storage_version:current.version 时静默补写后继续；
// 2. 一致时直接放行；
// 3. 不一致时弹出 StorageVersionModal，供用户选择强制写入并启动、取消并切换数据库配置或取消。
import { defineStore } from 'pinia';
import { ref, watch } from 'vue';
import { sleep } from '../domain/core.js';
import { errWhy, jobIdOf } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useJobsStore } from './jobsStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';
import { captureTarget, isTargetCurrent, type OperationTarget } from './operationTarget';

export type StorageVersionStatus = 'matched' | 'missing' | 'mismatch' | 'unavailable' | 'unknown';

export interface DbStorageVersionCheck {
  state: string;
  reason: string;
  status: StorageVersionStatus;
  stored: number | null;
  expected: number;
  schema_version?: number | null;
  shape?: string;
  rebuild?: string;
  addr: string;
  ns: string;
  db: string;
}

export interface DbStorageVersionStampResult {
  state: string;
  reason: string;
  written: boolean;
  forced: boolean;
  previous: number | null;
  current: number;
  addr: string;
  ns: string;
  db: string;
}

export interface PreflightOptions {
  triggerLabel: string;
  ensureDatabaseFirst?: boolean;
  refreshStatusFirst?: boolean;
}

const MODAL_ID = 'storage-version-modal';
const CAP_STORAGE_VERSION = 'db.storage_version.v1';

export const useStorageVersionGateStore = defineStore('storageVersionGate', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const jobs = useJobsStore();
  const status = useStatusStore();

  const check = ref<DbStorageVersionCheck | null>(null);
  const busy = ref(false);
  const errMsg = ref('');
  const triggerLabel = ref('');

  let openTarget: OperationTarget | null = null;
  let inFlight = false;
  let modalToken = 0;
  let activeModalToken = 0;
  let pendingResolve: ((ok: boolean) => void) | null = null;

  function settle(ok: boolean): void {
    const r = pendingResolve;
    pendingResolve = null;
    activeModalToken = 0;
    busy.value = false;
    errMsg.value = '';
    ui.hideModal(MODAL_ID);
    if (r) r(ok);
  }

  watch(() => fleet.epoch, () => {
    if (pendingResolve) settle(false);
  });

  function isSupported(): boolean {
    const caps = fleet.agentInfo && fleet.agentInfo.caps;
    return Array.isArray(caps) && caps.includes(CAP_STORAGE_VERSION);
  }

  async function ensureDatabaseRunning(t: OperationTarget, refreshStatusFirst = false): Promise<{ ok: boolean; startedHere: boolean }> {
    let services: ApiData[] = [];
    if (!refreshStatusFirst && status.lastStatus && Array.isArray(status.lastStatus.services)) {
      services.push(...status.lastStatus.services);
    } else {
      try {
        const st = await api('/v1/status');
        if (!isTargetCurrent(t)) return { ok: false, startedHere: false };
        if (st && Array.isArray(st.services)) services.push(...st.services);
      } catch (e) {
        if (isStale(e)) return { ok: false, startedHere: false };
        return { ok: true, startedHere: false };
      }
    }
    const dbSvc = services.find((s: ApiData) => s && s.name === 'database');
    if (!dbSvc || dbSvc.enabled === false || dbSvc.state === 'disabled' || dbSvc.state === 'ok') {
      return { ok: true, startedHere: false };
    }
    try {
      const startRes = await api('/v1/jobs', {
        method: 'POST',
        body: JSON.stringify({ kind: 'start', args: { service: 'database' }, confirm: false, note: 'storage-version-preflight' })
      });
      if (!isTargetCurrent(t)) return { ok: false, startedHere: false };
      const id = jobIdOf(startRes);
      if (id == null) {
        ui.toast('数据库未能启动，已中止启动后端', 'bad');
        return { ok: false, startedHere: false };
      }
      jobs.myJobs.add(String(id));
      await jobs.waitJobDone(id, 60000);
      if (!isTargetCurrent(t)) return { ok: false, startedHere: false };
      return { ok: true, startedHere: true };
    } catch (e) {
      if (isStale(e)) return { ok: false, startedHere: false };
      const err = e as ApiError;
      if (err && err.status === 401) return { ok: false, startedHere: false };
      const reason = err && err.status
        ? errWhy(err, fleet.activeBase, fleet.pageHost)
        : (err instanceof Error && !(err instanceof TypeError) && err.message
          ? err.message
          : errWhy(err, fleet.activeBase, fleet.pageHost));
      ui.toast('数据库未能启动：' + reason + '，已中止启动后端', 'bad');
      return { ok: false, startedHere: false };
    }
  }

  async function fetchCheckWithRetry(waitDbReady: boolean, t: OperationTarget): Promise<DbStorageVersionCheck> {
    const attempts = waitDbReady ? 4 : 1;
    let res = (await api('/v1/db/storage-version')) as DbStorageVersionCheck;
    for (let i = 1; i < attempts && res.status === 'unavailable' && res.state === 'db_down'; i++) {
      await sleep(400);
      if (!isTargetCurrent(t)) break;
      res = (await api('/v1/db/storage-version')) as DbStorageVersionCheck;
    }
    return res;
  }

  function promptMismatch(res: DbStorageVersionCheck, label: string, t: OperationTarget): Promise<boolean> {
    if (pendingResolve) settle(false);
    check.value = res;
    triggerLabel.value = label;
    errMsg.value = '';
    busy.value = false;
    openTarget = t;
    activeModalToken = ++modalToken;
    return new Promise((resolve) => {
      pendingResolve = resolve;
      ui.showModal(MODAL_ID, '#sv-config-btn');
    });
  }

  async function ensureBackendStorageVersionReady(opts: PreflightOptions): Promise<boolean> {
    if (!isSupported()) return true;
    if (inFlight) return false;
    inFlight = true;
    try {
      const t = captureTarget();

      let startedHere = false;
      if (opts.ensureDatabaseFirst) {
        const dbReady = await ensureDatabaseRunning(t, !!opts.refreshStatusFirst);
        if (!dbReady.ok) return false;
        startedHere = dbReady.startedHere;
      }

      let res: DbStorageVersionCheck;
      try {
        res = await fetchCheckWithRetry(startedHere, t);
      } catch (e) {
        if (isStale(e)) return false;
        const err = e as ApiError;
        if (err && err.status === 401) return false;
        if (err && err.status === 404) return true;
        ui.toast('读取数据库存储版本失败：' + errWhy(err, fleet.activeBase, fleet.pageHost) + '，将继续常规启动流程', 'info');
        return true;
      }
      if (!isTargetCurrent(t)) return false;

      if (res.status === 'matched') return true;

      if (res.status === 'missing') {
        try {
          const stamped = (await api('/v1/db/storage-version/stamp', {
            method: 'POST',
            body: JSON.stringify({ force: false, confirm: false })
          })) as DbStorageVersionStampResult;
          if (!isTargetCurrent(t)) return false;
          if (stamped.state === 'ok') return true;
          ui.toast(stamped.reason || '初始化写入数据库存储版本失败', 'bad');
          return false;
        } catch (e) {
          if (isStale(e)) return false;
          const err = e as ApiError;
          if (err && err.status === 401) return false;
          if (err && err.status === 403 && err.code === 'db_write_disabled') {
            ui.toast('当前代理已关闭数据库写模式（db_write = false），跳过自动补写存储版本，将继续启动后端', 'info');
            return true;
          }
          if (err && err.status === 409 && err.code === 'version_mismatch') {
            try {
              const latest = (await api('/v1/db/storage-version')) as DbStorageVersionCheck;
              if (!isTargetCurrent(t)) return false;
              if (latest.status === 'mismatch') return await promptMismatch(latest, opts.triggerLabel, t);
              if (latest.status === 'matched') return true;
            } catch (reErr) {
              if (isStale(reErr)) return false;
            }
          }
          ui.toast('初始化写入数据库存储版本失败：' + errWhy(err, fleet.activeBase, fleet.pageHost), 'bad');
          return false;
        }
      }

      if (res.status === 'mismatch') {
        return await promptMismatch(res, opts.triggerLabel, t);
      }

      if (res.reason) {
        ui.toast(`未完成存储版本预检（${res.reason}），将继续常规启动流程`, 'info');
      }
      return true;
    } finally {
      inFlight = false;
    }
  }

  async function forceWriteAndContinue(): Promise<void> {
    if (busy.value) return;
    const t = openTarget;
    const tok = activeModalToken;
    busy.value = true;
    errMsg.value = '';
    try {
      const res = (await api('/v1/db/storage-version/stamp', {
        method: 'POST',
        body: JSON.stringify({ force: true, confirm: true })
      })) as DbStorageVersionStampResult;
      if (!t || !isTargetCurrent(t) || tok !== activeModalToken) {
        return;
      }
      if (res.state !== 'ok') {
        errMsg.value = res.reason || '强制写入数据库存储版本失败';
        busy.value = false;
        return;
      }
      ui.toast(`已强制将数据库存储版本写入为 v${res.current}，正在继续${triggerLabel.value || '启动'}`, 'ok');
      settle(true);
    } catch (e) {
      if (!t || !isTargetCurrent(t) || tok !== activeModalToken) return;
      if (isStale(e)) {
        settle(false);
        return;
      }
      const err = e as ApiError;
      if (err && err.status === 403 && err.code === 'db_write_disabled') {
        errMsg.value = '当前代理已关闭数据库写模式（db_write = false），无法强制写入版本号，请取消并切换配置或在服务端开启 db_write';
      } else {
        errMsg.value = '强制写入失败：' + errWhy(err, fleet.activeBase, fleet.pageHost);
      }
      busy.value = false;
    }
  }

  function cancelAndOpenConfig(): void {
    if (busy.value) return;
    settle(false);
    ui.openServiceConfig('database');
    ui.toast('已取消启动，请检查数据库地址、命名空间或工程配置后重试', 'info');
  }

  function cancelModal(): void {
    if (busy.value) return;
    settle(false);
  }

  return {
    check,
    busy,
    errMsg,
    triggerLabel,
    isSupported,
    ensureBackendStorageVersionReady,
    forceWriteAndContinue,
    cancelAndOpenConfig,
    cancelModal
  };
});
