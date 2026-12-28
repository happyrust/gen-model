import { defineStore } from 'pinia';
import { computed, onScopeDispose, ref, watch } from 'vue';
import { classifyRooms, linkedLibraries, previewRooms, readDraft, roomDiagnostics, type GuideRoom } from '../domain/deployment';
import { designTasks, environmentChecks, recommendLibraries, type DirectoryState } from '../domain/deploymentGuide';
import { essentialLine, plantUiLinks, roomBusy, rootDisk, systemDisk } from '../domain/status.js';
import { roomsStale } from '../domain/rooms.js';
import { api, isStale, type ApiData } from '../services/apiClient';
import { useDbnumsStore, MAX_DBNUMS, needsSiteLogin } from './dbnumsStore';
import { useFleetStore } from './fleetStore';
import { useRoomsStore } from './roomsStore';
import { useSiteStore } from './siteStore';
import { useStatusStore } from './statusStore';
import { GUIDE_PREFIX } from './storageKeys';
import { idleReceipt, requestPreview } from '../services/previewReceipt';
import { useUiStore } from './uiStore';
import { compareRepairs, repairBaseline, type RepairEvidence } from '../domain/roomRepair';
import { collectRepairEvidence } from '../services/roomRepair';

export const useDeploymentStore = defineStore('deployment', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  const site = useSiteStore();
  const db = useDbnumsStore();
  const rooms = useRoomsStore();
  const st = computed(() => status.lastStatus);
  const active = computed(() => ui.curView === 'wizard' || ui.panelGuide);
  const first = computed(() => st.value?.stack?.first_run === true);
  const connected = computed(() => !!st.value && !!status.ctx && !status.ctx.down);
  const project = computed(() => st.value?.project);
  const key = computed(() => {
    const p = project.value;
    if (!st.value?.stack || (!first.value && !p?.name)) return '';
    return GUIDE_PREFIX + JSON.stringify([fleet.activeBase, fleet.curSite, st.value.stack.root,
      p?.name, p?.code, p?.mdb, p?.e3d_root, p?.dir]);
  });
  const draft = ref(readDraft(null));
  const step = computed(() => draft.value.step);
  const selected = computed(() => draft.value.selected);
  let startEpoch: number | null = null;
  const working = ref(false);
  const configIssue = ref('');
  const directory = ref<DirectoryState>('unknown');
  const registeredSites = ref<number | null>(null);
  const protectedPorts = ref<number[]>([]);
  const checks = computed(() => connected.value && !status.connView.wrapStale
    ? environmentChecks(st.value, directory.value, protectedPorts.value) : environmentChecks({}, 'unknown', []));
  // 复用概览的资源判定。报告只取数值和固定文案，不带出盘符、路径或告警原文。
  const resourceNotice = computed(() => {
    if (!connected.value || status.connView.wrapStale) return '';
    const notes: string[] = [];
    for (const p of status.ctx!.problems) {
      if (p.key === 'disk' || p.key === 'sysdisk') {
        const root = p.key === 'disk';
        const free = (root ? rootDisk : systemDisk)(st.value)?.free_gb;
        if (!Number.isFinite(free) || free < 0) continue;
        notes.push((root ? '部署盘' : '系统盘') + '剩余 ' + free.toFixed(1) + ' GB，' +
          (p.sev === 'bad' ? '低于红线，请先释放空间' : '请留意可用空间'));
      } else if (p.key === 'mem') notes.push('可提交内存不足，可降低资源预算或错峰运行');
      else if (p.key === 'bemem') notes.push('模型后端内存超限，请检查后端负载');
    }
    return notes.join('。');
  });
  const chosen = ref('');
  const receipt = ref(idleReceipt());
  const opened = computed(() => receipt.value.state === 'ready');
  let cancelPreview: (() => void) | undefined;
  const loading = ref(false);
  const message = ref('');
  const services = computed<ApiData[]>(() => (st.value?.services || []).filter((s: ApiData) =>
    s.enabled !== false && s.state !== 'disabled'));
  const essential = computed(() => essentialLine(st.value?.backend));
  const serviceIssue = computed(() => {
    const s = st.value;
    if (!connected.value) return '请检查服务器连接并刷新状态。';
    if (!key.value || first.value || s?.stack?.config_valid === false || s?.backend?.mode === 'setup') return '请先完成工程配置。';
    if (!services.value.some(row => row.name === 'backend')) return '请在设置中启用模型后端。';
    const bad = services.value.find(row => row.state !== 'ok');
    if (bad) return (bad.title || bad.name) + '尚未就绪。' + (bad.reason || bad.next || '');
    const b = s.backend;
    if (b?.blocking_conditions?.length || b?.worker_alive === false || b?.db_connected === false ||
        b?.storage_caught_up === false || ['failed', 'error', 'blocked'].includes(b?.status))
      return '模型后端未就绪。请检查数据库连接、版本和健康阻断项。';
    if (s.backend?.essential_verdict !== 'ready' && s.backend?.essential_verdict !== 'off')
      return essential.value?.text || '等待后端报告必备数据状态。若持续无响应，请检查后端和代理版本。';
    return '';
  });
  const busy = computed(() => !!status.ctx?.busy || working.value || db.initActive);
  const roomState = computed(() => {
    void rooms.ver;
    const r = rooms.peek();
    return { loading: r.loading, last: r.last, list: r.list };
  });
  const currentRooms = computed<GuideRoom[] | null>(() => {
    const { loading, last, list } = roomState.value;
    if (loading || last?.state !== 'ok' || !list || roomsStale(list.generation, st.value?.backend?.room_generation)) return null;
    return list.rows;
  });
  const roomRows = computed(() => currentRooms.value ?? []);
  const roomCount = computed(() => currentRooms.value?.length ?? null);
  const roomIssue = computed(() => {
    const b = st.value?.backend;
    const r = roomState.value;
    if (roomBusy(b) || r.loading) return '正在准备房间模型和清单…';
    if (b?.room_status === 'disabled') return '请启用房间模型，保存规则并重新初始化。';
    if (b?.room_status === 'blocked') return '房间初始化未通过，请检查规则并重新初始化。';
    if (b?.room_status !== 'ready' && b?.room_status !== 'degraded') return '等待房间模型就绪，请检查后端的房间计算功能。';
    if (r.last?.state !== 'ok' || !r.list) return r.last?.reason || '尚未取得房间清单，请重新读取。';
    if (roomsStale(r.list.generation, b.room_generation)) return '房间清单已过期，请重新读取。';
    if (!roomRows.value.length) return '没有识别到房间，请核对工程、MDB 和房间规则。';
    if (!roomRows.value.some(r => r.panel_count)) return '未找到房间面板，请检查面板层级。';
    return '';
  });

  const relatedJob = computed(() => !!draft.value.jobId && draft.value.jobId === String(db.initJob?.id));
  const entries = computed(() => new Map((relatedJob.value ? db.initReport?.entries || [] : []).map(e => [e.dbnum, e])));
  const problems = computed(() => new Set([...entries.value.values()]
    .filter(e => e.state !== 'succeeded' && e.state !== 'already_initialized').map(e => e.dbnum)));
  const loginFailed = computed(() => selected.value.filter(id => problems.value.has(id) && needsSiteLogin(entries.value.get(id)?.error)));
  const tasks = computed(() => designTasks(st.value?.jobs_summary?.rows));
  const queueKnown = computed(() => connected.value && !status.connView.wrapStale && Array.isArray(st.value?.jobs_summary?.rows));
  const previous = ref(new Set<number>());
  const queueMissing = computed(() => !queueKnown.value && previous.value.size > 0);
  const pendingChecks = ref<number[]>([]);
  const verifying = computed(() => pendingChecks.value.filter(id => !tasks.value.has(id) && !problems.value.has(id) &&
    db.design.some(d => d.dbnum === id && !d.initialized)));
  const recommendation = computed(() => {
    if (!connected.value || status.connView.wrapStale || queueMissing.value) return { ids: [], reason: '等待最新的任务状态。' };
    if (verifying.value.length && syncAttempts.value < syncLimit) return { ids: [], reason: '正在核对后台任务的生成结果。' };
    return recommendLibraries(db.design, roomRows.value, roomState.value.list?.owed ?? null, problems.value, tasks.value);
  });
  function chooseScope(mode: 'quick' | 'all' | 'clear') {
    if (!active.value || step.value !== 5 || busy.value || loading.value || db.err || !db.loaded) return;
    const ids = mode === 'all' ? db.design.map(d => d.dbnum) : mode === 'quick' ? recommendation.value.ids : [];
    if (ids.length > MAX_DBNUMS || (!ids.length && mode !== 'clear')) return;
    draft.value.selected = [...ids];
  }
  const picked = computed(() => {
    const scope = new Set(selected.value);
    return db.design.filter(d => scope.has(d.dbnum));
  });
  const missing = computed(() => picked.value.filter(d => d.initialized !== true || problems.value.has(d.dbnum)).map(d => d.dbnum as number));
  const available = computed(() => picked.value.filter(d => d.initialized === true && (d.pieces == null || d.pieces > 0) &&
    !problems.value.has(d.dbnum) && !tasks.value.has(d.dbnum)).map(d => d.dbnum as number));
  const retry = computed(() => loginFailed.value.length ? missing.value.filter(id => problems.value.has(id)) : missing.value);
  const syncSummary = computed(() => {
    if (!selected.value.length) return '未选库';
    if (!db.loaded || db.err || serviceIssue.value || loading.value || status.connView.wrapStale) return '待核对';
    const synced = picked.value.filter(d => d.initialized === true && !problems.value.has(d.dbnum) &&
      !tasks.value.has(d.dbnum) && ('model_verdict' in d ? d.model_verdict : entries.value.get(d.dbnum)?.model_verdict) === 'in_sync');
    return '所选库已确认 ' + synced.length + '/' + selected.value.length +
      (synced.length < selected.value.length ? '。未初始化、未判定或缺少水位的库须复查。' : '');
  });
  const syncLimit = 8;
  const syncAttempts = ref(0);
  const inQueue = computed(() => selected.value.find(id => tasks.value.has(id) && !loginFailed.value.includes(id)));
  const waitingCatalog = computed(() => !db.initActive && !loginFailed.value.length && (verifying.value.some(id => selected.value.includes(id)) ||
    (relatedJob.value && db.initReport?.entries.some(e =>
      (e.state === 'succeeded' || e.state === 'already_initialized') && missing.value.includes(e.dbnum)))));
  const checkCatalog = computed(() => !loginFailed.value.length && (waitingCatalog.value || !!verifying.value.length));
  const scopeIssue = computed(() => {
    if (loading.value || !db.loaded) return '正在读取设计库…';
    if (db.err) return db.err;
    if (!selected.value.length) return '请至少选择一个设计库。';
    if (selected.value.length > MAX_DBNUMS) return '单次最多 2000 个设计库，请分批选择。';
    if (selected.value.length !== picked.value.length) return '有库已移出工程，请清空后重新选择。';
    if (db.initActive) return '正在生成模型，请等待任务完成。';
    if (status.connView.wrapStale) return '任务状态已过期，请重新检查。';
    if (queueMissing.value && selected.value.some(id => previous.value.has(id) && !loginFailed.value.includes(id))) return '暂时无法确认后台任务状态，请重新检查。';
    if (inQueue.value) return '库 ' + inQueue.value + ' ' + tasks.value.get(inQueue.value) + '。完成后自动核对，无需重复提交。';
    if (waitingCatalog.value) return syncAttempts.value >= syncLimit
      ? '任务已完成，但清单仍未同步。请重新检查或到设计库页核对，无需重复生成。'
      : '任务已完成，正在自动核对库清单（' + (syncAttempts.value + 1) + '/' + syncLimit + '）…';
    return '';
  });
  const previews = computed(() => previewRooms(roomRows.value, available.value));
  const preview = computed(() => previews.value.find(p => p.room.refno === chosen.value) || previews.value[0]);
  const quality = computed(() => classifyRooms(roomRows.value, previews.value));
  const panels = computed(() => {
    const { room_panels_ready: ready, room_panels_total: total } = st.value?.backend || {};
    return Number.isSafeInteger(ready) && Number.isSafeInteger(total) && ready >= 0 && total >= ready
      ? { ready, total } : null;
  });
  const diagnostics = computed(() => roomDiagnostics(quality.value, roomRows.value, panels.value, step.value === 6));
  const canReport = computed(() => active.value && step.value === 6 && !busy.value && !loading.value &&
    !serviceIssue.value && !scopeIssue.value && !!roomRows.value.length);
  function includeLinked(refno: string) {
    if (!canReport.value) return;
    const row = quality.value.unmatched.find(r => r.refno === refno);
    if (!row) return;
    const ids = linkedLibraries(row);
    const scope = [...new Set([...selected.value, ...ids])];
    if (!ids.length || scope.length === selected.value.length) return;
    if (scope.length > MAX_DBNUMS || ids.some(id => !db.design.some(d => d.dbnum === id))) {
      message.value = '关联库不在设计库清单内或超出单次上限，请返回设计库页核对。';
      return;
    }
    chosen.value = row.refno;
    draft.value.selected = scope;
    go(5);
  }
  const coverage = computed(() => selected.value.filter(n => !preview.value?.dbnums.includes(n)));
  const previewIssue = computed(() => {
    if (!available.value.length) return '没有可查看的模型，请核对所选库的初始化和构件数。';
    const list = roomState.value.list;
    if (!Array.isArray(list?.owed) || !list.owed.every((n: number) => Number.isSafeInteger(n) && n > 0))
      return '暂时无法确认房间归属是否已重算。请重新检查后再按房间打开模型。';
    if (list.owed.some((n: number) => available.value.includes(n))) return '所选库的房间归属尚未重算，请完成重算并刷新。';
    if (!preview.value && quality.value.unknown.length) return list.countsReason || '部分房间统计未知，请重新检查分库构件统计或核对后端与代理版本。';
    if (!preview.value) return '没有同时包含面板和所选库构件的房间，请检查房间归属或返回更换设计库。';
    const links = plantUiLinks(st.value, fleet.origin);
    return links.plantUi ? '' : links.why || 'Plant UI 地址不可用，请检查服务。';
  });
  const issue = computed(() => {
    if (fleet.activeBase) return '已切换到其他服务器。请回到本机面板再开始。';
    if (!connected.value || !key.value) return '等候服务器状态，请检查登录和连接。';
    if (step.value <= 2) return '';
    return serviceIssue.value || (step.value === 5 ? (missing.value.length ? db.gateText : '') : step.value >= 4 && roomIssue.value) ||
      (step.value >= 5 && scopeIssue.value) || (step.value === 6 && previewIssue.value) || '';
  });

  let revision = 0;
  // 自动诊断独立于状态轮询，只有展开时才读取日志、预览规则与复核记录。
  const repairEvidence = ref<RepairEvidence | null>(null);
  const repairComparison = ref('');
  const repairLoading = ref(false);
  let inspection: AbortController | undefined;
  function resetInspection() {
    inspection?.abort();
    inspection = undefined;
    repairLoading.value = false;
    repairEvidence.value = null;
    repairComparison.value = '';
  }
  const memberIssue = computed(() => {
    if (step.value !== 6) return '';
    if (scopeIssue.value || missing.value.length) return '请先在设计库页核对所选库及模型生成进度。';
    const owed = roomState.value.list?.owed;
    if (!Array.isArray(owed) || !owed.every(id => Number.isSafeInteger(id) && id > 0)) return '归属重算状态未知，请刷新清单后复核。';
    if (owed.some(id => selected.value.includes(id))) return '所选库还有房间归属待重算，完成后请复查。';
    return '';
  });
  const libraryCoverage = computed(() => {
    if (step.value !== 6 || db.err || !db.loaded || !db.design.length) return '';
    const remaining = db.design.filter(d => d.initialized !== true).length;
    return '工程共 ' + db.design.length + ' 个设计库，已选 ' + picked.value.length + ' 个，' +
      (remaining ? '还有 ' + remaining + ' 个库未生成。' : '全部库已初始化。');
  });
  const repairTarget = computed(() => active.value && key.value && (step.value === 4 || step.value === 6)
    ? JSON.stringify([fleet.epoch, key.value, step.value, selected.value]) : '');
  const generation = computed(() => {
    const gen = roomState.value.list?.generation;
    return gen && gen === st.value?.backend?.room_generation ? gen : '';
  });
  watch([repairTarget, generation, () => roomState.value.list, () => roomState.value.loading, loading,
    () => JSON.stringify(st.value?.backend?.room_rule), () => st.value?.backend?.room_panels_ready,
    () => st.value?.backend?.room_panels_total, memberIssue, serviceIssue, () => status.connView.wrapStale],
    resetInspection, { flush: 'sync' });
  onScopeDispose(resetInspection);
  async function inspectRepairs() {
    if (repairEvidence.value || repairLoading.value || !repairTarget.value || !roomRows.value.length ||
        loading.value || serviceIssue.value || status.connView.wrapStale) return;
    if (!generation.value) {
      repairEvidence.value = { panels: new Map(), depth: new Map(), audit: '', notes: ['无法核对房间模型版本，请刷新清单或核对代理版本。'] };
      return;
    }
    const controller = new AbortController();
    inspection = controller;
    repairLoading.value = true;
    const timeout = setTimeout(() => controller.abort(), 60000);
    try {
      const result = await collectRepairEvidence({
        rows: roomRows.value, rule: st.value?.backend?.room_rule, problems: st.value?.backend?.room_problems,
        generation: generation.value, selected: step.value === 6 ? [...selected.value] : [], memberIssue: memberIssue.value
      }, controller.signal);
      if (inspection === controller) repairEvidence.value = result;
    } finally {
      clearTimeout(timeout);
      if (inspection === controller) { inspection = undefined; repairLoading.value = false; }
    }
  }
  async function recheckRepairs() {
    if (!repairTarget.value || busy.value || loading.value || repairLoading.value || !roomRows.value.length) return;
    const target = repairTarget.value;
    const list = roomState.value.list;
    const before = repairBaseline(diagnostics.value);
    const ticket = revision + 1;
    await refresh(false);
    if (ticket !== revision || target !== repairTarget.value) return;
    if (!roomRows.value.length || !generation.value || list === roomState.value.list || serviceIssue.value || status.connView.wrapStale) {
      repairComparison.value = '未取得可核对的新清单，无法确认修复结果。';
      return;
    }
    if (before.length) repairComparison.value = compareRepairs(before, roomRows.value, previews.value.map(p => p.room),
      !memberIssue.value, !diagnostics.value.panelNote);
    await inspectRepairs();
  }

  let syncTimer: ReturnType<typeof setTimeout> | undefined;
  function cancelSync() {
    clearTimeout(syncTimer);
    syncAttempts.value = 0;
  }
  async function refresh(readConfig = true) {
    cancelSync();
    const ticket = ++revision;
    if (step.value === 6) clearPreview();
    if (step.value >= 4) void status.refreshNow();
    message.value = '';
    loading.value = true;
    try {
      if (step.value <= 3) {
        void status.refreshNow();
        registeredSites.value = null;
        protectedPorts.value = [];
        const root = st.value?.stack?.root;
        directory.value = step.value === 1 && root ? 'checking' : 'unknown';
        if (directory.value === 'checking') {
          void api('/v1/fs/probe?path=' + encodeURIComponent(root), { silentAuth: true }).then(result => {
            if (ticket !== revision) return;
            directory.value = result?.exists === false || result?.is_dir === false ? 'missing' :
              result?.readable === false ? 'denied' : result?.exists && result.is_dir && result.readable ? 'readable' : 'unknown';
          }).catch(e => { if (ticket === revision) directory.value = e?.status === 403 ? 'denied' : 'unknown'; });
        }
        configIssue.value = '正在检查启动配置…';
        const c = await api('/v1/config');
        if (ticket === revision) registeredSites.value = c?.resource_advice?.registered_sites ?? null;
        if (ticket !== revision) return;
        protectedPorts.value = Array.isArray(c.guard?.protect_ports) ? c.guard.protect_ports : [];
        configIssue.value = c.init?.auto_new || c.init?.dbnums?.length
          ? '配置中启用了自动初始化。请先关闭 init.auto_new 并清空 init.dbnums，避免启动时处理未选择的库。' : '';
      } else {
        if (step.value >= 5) {
          if (draft.value.jobId && !db.initActive) await db.refreshInitJob(draft.value.jobId);
          if (ticket !== revision) return;
          await db.loadDbnums();
        }
        if (ticket === revision) await rooms.loadRooms(true, readConfig && !rooms.configRooms);
      }
    } catch (e) {
      if (ticket === revision && !isStale(e)) configIssue.value = '读取启动配置失败，请检查权限后重试。';
    } finally {
      if (ticket === revision) loading.value = false;
    }
  }

  function go(n: number) {
    if (n < 1 || n > 6 || n > step.value + 1 || (n > step.value && (issue.value || busy.value || loading.value))) return;
    if (!active.value || fleet.activeBase || (n === 6 && !available.value.length)) return;
    if (n === 3 && (first.value || draft.value.newSite)) return;
    if (n === 4 || n === 5 || n === 6) { showPanel(n); return; }
    if (ui.panelGuide) return;
    draft.value.step = n;
  }
  async function startServices() {
    if (fleet.activeBase || busy.value || serviceIssue.value === '' || first.value || !connected.value) return;
    const ep = fleet.epoch;
    working.value = true;
    try {
      await refresh();
      if (ep === fleet.epoch && active.value && !configIssue.value && step.value === 3 && !status.ctx?.busy)
        await status.startStack();
    } finally { working.value = false; }
  }
  async function generate() {
    if (!active.value || busy.value || issue.value || step.value !== 5 || !retry.value.length) return;
    const scope = [...retry.value];
    const reportId = db.initJob?.id;
    const previousJob = draft.value.jobId;
    const selection = selected.value.join();
    const ep = fleet.epoch;
    const id = key.value;
    working.value = true;
    try {
      const current = () => ep === fleet.epoch && id === key.value && active.value && !issue.value && !status.ctx?.busy &&
        step.value === 5 && db.initJob?.id === reportId && selection === selected.value.join() && draft.value.jobId === previousJob &&
        scope.join() === retry.value.join() && !scope.some(id => tasks.value.has(id));
      const ok = await ui.askConfirm(loginFailed.value.length ? {
        title: '已在普华重新登录，准备配对重试？',
        body: '仅重试本次未完成的库 ' + scope.join('、') + '。已有模型仍可查看。', okLabel: '确认重试'
      } : { title: '生成 ' + scope.length + ' 个设计库的模型？',
        body: '仅提交以下待生成或异常库，生成时自动计算房间归属。\n' + scope.join('、'), okLabel: '确认生成' });
      if (!ok || !current()) return;
      const jobId = await db.startGuidedInit(scope, current);
      if (id !== key.value || ep !== fleet.epoch) return;
      if (jobId) draft.value.jobId = jobId;
      else message.value = '任务未确认提交，请刷新并核对任务记录。';
    } finally { working.value = false; }
  }
  function clearPreview() {
    cancelPreview?.();
    cancelPreview = undefined;
    receipt.value = idleReceipt();
  }
  const previewUrl = computed(() => preview.value ? rooms.roomLink(preview.value.room.refno, preview.value.dbnums) : '');
  function openPreview() {
    if (!active.value || !previewUrl.value || issue.value || busy.value || loading.value || step.value !== 6) return;
    clearPreview();
    cancelPreview = requestPreview(previewUrl.value, result => { receipt.value = result; });
  }
  const ready = computed(() => !fleet.activeBase && !!key.value && !serviceIssue.value && !status.connView.wrapStale);
  function enter() {
    if (ui.panelGuide) return;
    if (fleet.activeBase) fleet.switchTarget('');
    ui.switchView('wizard');
  }
  function showPanel(n: 4 | 5 | 6) {
    if (!active.value || fleet.activeBase || !key.value || first.value || (!ui.panelGuide && !ready.value)) return;
    draft.value.step = n;
    ui.showPanelGuide(n === 5 ? 'dbnums' : 'rooms');
  }
  function finish() {
    clearPreview();
    if (ui.panelGuide) {
      if (ui.curView === 'dbnums') {
        const current = new Set(db.design.map(d => d.dbnum));
        db.selected = new Set(selected.value.filter(id => current.has(id)));
      }
      ui.panelGuide = false;
    } else ui.switchView('overview');
  }

  function restore() {
    revision++;
    pendingChecks.value = [];
    directory.value = 'unknown';
    protectedPorts.value = [];
    db.allowDegraded = false;
    chosen.value = '';
    configIssue.value = '';
    let raw = null;
    try { if (key.value) raw = localStorage.getItem(key.value); } catch { /* 存储不可用时仅保留本次会话 */ }
    draft.value = readDraft(raw);
    if (first.value) draft.value.step = Math.min(draft.value.step, 2);
    if (!first.value && ready.value && step.value <= 3) draft.value.newSite = false;
    if (startEpoch !== fleet.epoch && !first.value && step.value >= 4) {
      if (ready.value) showPanel(step.value as 4 | 5 | 6);
      else draft.value.step = 3;
    }
    if (startEpoch === fleet.epoch && key.value && !first.value) {
      startEpoch = null;
      draft.value = { ...readDraft(null), step: 3 };
    }
  }

  watch(() => site.guidedStarted, () => {
    startEpoch = fleet.epoch;
    if (key.value && !first.value) restore();
  });
  watch([active, key, () => fleet.epoch], ([on, current, ep], old) => {
    if (on && (fleet.activeBase || (ui.panelGuide && old[0] && (old[1] !== current || old[2] !== ep)))) {
      ui.switchView('overview');
      return;
    }
    if (on) restore();
    else { revision++; loading.value = false; }
  }, { immediate: true });
  watch([step, active, key, () => fleet.epoch], () => {
    if (active.value && !fleet.activeBase && key.value) void refresh();
  }, { immediate: true });
  watch(draft, value => {
    if (!key.value) return;
    try { localStorage.setItem(key.value, JSON.stringify(value)); } catch { /* 可禁用存储 */ }
  }, { deep: true, flush: 'sync' });
  watch([active, key, step, () => fleet.epoch, () => st.value?.backend?.room_generation, () => selected.value.join(),
    () => step.value === 6 ? previewUrl.value : '', () => st.value?.backend?.room_panels_ready,
    () => st.value?.backend?.room_panels_total, issue], clearPreview);
  // 队列行消失仅表示需要核对，不代表已成功。保留用户的勾选，缺少队列快照时不推断任务结束。
  watch([active, key, step, () => fleet.epoch, queueKnown, tasks], ([on, siteId, n, epoch, known, current], old) => {
    if (!on || !siteId || n !== 5 || siteId !== old[1] || epoch !== old[3]) {
      previous.value.clear();
      pendingChecks.value = [];
    }
    if (!on || !siteId || n !== 5 || !known) return;
    const ended = [...previous.value].filter(id => !current.has(id) && db.design.some(d => d.dbnum === id));
    previous.value = new Set(current.keys());
    if (!ended.length || db.initActive) return;
    const recent: ApiData[] = st.value?.jobs_summary?.recent || [];
    const completed = ended.filter(id => recent.find(r => r.dbnum === id)?.ok !== false);
    pendingChecks.value = [...new Set([...verifying.value, ...completed])];
    void refresh();
  }, { immediate: true });
  // 只重读清单。限次退避，离开向导、切站点或手动刷新后旧请求不再触发下一轮。
  watch([active, key, step, () => fleet.epoch, () => selected.value.join(), () => draft.value.jobId, loading, checkCatalog],
    () => {
      cancelSync();
      if (!active.value || !key.value || step.value < 5 || loading.value || !checkCatalog.value) return;
      const ticket = revision;
      const check = async () => {
        if (ticket !== revision || !checkCatalog.value || !active.value) return;
        await db.loadDbnums();
        if (ticket !== revision || !active.value) return;
        if (!checkCatalog.value) {
          await rooms.loadRooms(true);
        } else if (++syncAttempts.value < syncLimit) {
          syncTimer = setTimeout(check, Math.min(8000, 1500 * (syncAttempts.value + 1)));
        }
      };
      syncTimer = setTimeout(check, 1500);
    });
  onScopeDispose(() => { revision++; cancelSync(); clearPreview(); });
  watch(() => [st.value?.backend?.room_generation, st.value?.backend?.room_status, roomBusy(st.value?.backend), st.value?.backend?.room_owed_dbnums, db.initActive].join('|'),
    () => { if (active.value && key.value && step.value >= 4 && !loading.value && !db.initActive && !roomBusy(st.value?.backend)) void refresh(); });
  return { active, enter, ready, showPanel, draft, step, first, connected, project, services, essential, busy, configIssue, issue, loading, message,
    serviceIssue, roomRows, roomCount, picked, missing, loginFailed, retry, available, syncSummary, tasks, inQueue, relatedJob, previews, preview, chosen, opened,
    repairEvidence, repairLoading, repairComparison, inspectRepairs, recheckRepairs, libraryCoverage, resourceNotice,
    registeredSites, diagnostics, canReport, includeLinked, checks, recommendation, chooseScope, waitingCatalog, quality, panels, coverage, receipt, refresh, go, generate, startServices, openPreview, finish };
});
