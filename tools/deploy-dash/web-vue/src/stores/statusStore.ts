// 状态轮询与连接状态、近 15 分钟的历史、问题清单与结论、通知、服务动作、增量同步开关、服务守护。
// 接替旧分片 c2-status.js 里的 conn / hist* / stateSince / renderStatus 开头算出的那份上下文 / fetchNotices / pollStatus / ingestStatus，
// c3-actions.js 的 refreshNow、toggleQueue、toggleWatchdog、resumeWatchdog、confirmDown、confirmRebuildRooms、openFrontend、openServiceWeb，
// f-svc.js 的单个服务启停。任务做完以后的事（提示、自检结论）在 jobsStore，日志在 logStore，版本在 upgradeStore。
//
// jobsStore、upgradeStore 创建时要用到这个 store，所以这里只在动作和计算里现取它们（还有 logStore），不在创建时取。
import { defineStore } from 'pinia';
import { resourceCap } from '../domain/resources';
import { useStorageVersionGateStore } from './storageVersionGate';
import { computed, ref, shallowRef } from 'vue';
import { fmtAgo, fmtClock, fmtDateTime, parseTs, safeUrl, sleep } from '../domain/core.js';
import {
  HIST_STEP, HIST_WIN, STALE_MS, STATUS_TIMEOUT, actErrText, activeJob, canStopSingleService, connErrText, connState, deriveOverall, deriveProblems,
  diskTrend, enabledSvcs, hasProc, hasWatchdogCap, histKey, histNote, histParse, histPoint, jobIdOf, jobLabel, newConn, noteStateSince,
  plantUiAutoOpenBlocker, rsServerDownReason, serviceWebUrl, singleStopDisabledTip, siteGone, siteGoneWhy, siteInfo, svcLabel, waitingMs
} from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore, type SiteHealth, type TargetHooks } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useJobsStore } from './jobsStore';
import { useLogStore } from './logStore';
import { useRoomsStore } from './roomsStore';
import { useRsForwardStore } from './rsForwardStore';
import { HIST_KEY_PREFIX } from './storageKeys';
import { useUiStore } from './uiStore';
import { useUpgradeStore } from './upgradeStore';

export interface Conn {
  /** 从什么时候开始连的 */
  since: number;
  /** 最近一次收到回应的时刻，0 是还没收到过 */
  lastOkAt: number;
  /** 连着失败了几次 */
  fails: number;
  lastErr: string;
}

export type ConnState = 'loading' | 'ok' | 'stale' | 'error' | 'token';

/** 近 15 分钟历史里的一个采样点（每 5 秒一个） */
export interface HistPoint {
  t: number;
  /** 各服务这一段里最差的状态：ok / off / busy / warn / bad */
  s: Record<string, string>;
  /** 各服务的 CPU 百分比 */
  c: Record<string, number>;
  /** 各服务的内存（GB） */
  m: Record<string, number>;
  /** 运行目录所在盘的可用空间（GB） */
  d?: number;
  /** 可提交内存余量（GB） */
  cf?: number;
  /** 后端在跑加排队的任务数 */
  q?: number;
}

/** 问题能直接动手时要做的事。旧实现是一个闭包，现在只写「做什么」，由 runAct 执行 */
export interface ProblemAct {
  label: string;
  kind?: 'restart-service' | 'focus-log' | 'service-config' | 'rebuild-rooms' | 'view' | 'show-job';
  svc?: string;
  view?: string;
  job?: string | number;
  /** 给了就是打开这个地址（新标签页） */
  href?: string;
}

export interface Problem {
  rank: number;
  sev: 'bad' | 'warn';
  key: string;
  svc?: string;
  text: string;
  sub: string;
  why?: string;
  act?: ProblemAct;
}

/** 首屏结论：key 是 ok / partial / stopped / starting / stopping / unconfigured / badconfig，拿不到状态时是 error / token */
export interface Overall {
  key: string;
  word: string;
  icon: string;
  tone: string;
  count: string;
}

export interface DiskTrend {
  spanMin: number;
  delta: number;
  /** 每分钟掉多少 GB；不是一直在掉时是 0 */
  rate: number;
}

/** 画首屏、四张卡、服务表、增量任务页都要用的一份上下文（旧的 renderStatus 里的 ctx） */
export interface StatusCtx {
  cs: ConnState;
  /** 拿不到状态（连不上或要登录），页面上留着的是上一份 */
  down: boolean;
  o: Overall;
  problems: Problem[];
  trend: DiskTrend | null;
  /** 面板正在跑或排着的任务 */
  job: ApiData | null;
  /** 别处（命令行、另一个面板）占着启停的锁 */
  extLock: ApiData | null;
  busyTip: string;
  busy: boolean;
  /** 服务守护的状态；代理不会守护时是 null */
  wd: ApiData | null;
  /** 后端健康快照（st.backend）；老快照或测试不给时按 lastStatus.backend 兜底 */
  bh?: ApiData | null;
}

export const useStatusStore = defineStore('status', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  /** 连接状态：新鲜 / 过期 / 拿不到 */
  const conn = ref<Conn>(newConn());
  /** 当前服务器要先登录（请求被 401 拒绝过）。为真时轮询停着，登录或切换目标后再起 */
  const needsToken = ref(false);
  /** 最近一份状态（GET /v1/status 的答复）。整体替换，不做深层代理（S6） */
  const lastStatus = shallowRef<ApiData | null>(null);
  // lastOkAt 是代理回应；sampleAt 才是服务最近成功采样，两者不能互相续期。
  const sampleAt = ref<number | null>(null);
  const sampleFailures = ref(0);
  let sampleKey = '';
  function sampleExpired(now: number): boolean {
    return sampleAt.value === null || sampleFailures.value > 0 || now - sampleAt.value > STALE_MS;
  }
  function clearSample(): void {
    sampleAt.value = null;
    sampleFailures.value = 0;
    sampleKey = '';
    histWorst = {};
  }
  function noteSample(st: ApiData, generated: number, now: number): boolean {
    const h = st.sample_health;
    const valid = h && Number.isSafeInteger(h.id) && h.id > 0 && Number.isFinite(h.age_ms) && h.age_ms >= 0
      && Number.isSafeInteger(h.consecutive_failures) && h.consecutive_failures >= 0;
    // 老代理只有 generated_at：同一生成时间即使配上新的发布 seq，也还是旧样本。
    const key = valid ? 'id:' + h.id : !h && Number.isFinite(generated) ? 'at:' + generated : '';
    const at = valid ? now - h.age_ms : Math.min(generated, now);
    sampleFailures.value = valid ? h.consecutive_failures : 0;
    if (!key || !Number.isFinite(at)) { sampleKey = ''; sampleAt.value = null; return false; }
    const changed = key !== sampleKey;
    sampleAt.value = changed || sampleAt.value === null ? at : Math.min(at, sampleAt.value);
    sampleKey = key;
    return changed && !sampleExpired(now);
  }
  /** 本机时钟比服务器快多少毫秒；差 90 秒以内当作没有差 */
  const clockOffset = ref(0);
  let lastSeq = 0;
  let lastInstance = '';
  let statusEpoch = 0;
  let statusAbort: AbortController | null = null;

  fleet.onAuthRequired((message) => {
    needsToken.value = true;
    ui.openTokenModal(message);
  });

  /** 现在算哪种连接状态。随时间变（15 秒没回应算过期），所以跟着每秒的时刻重算 */
  const connNow = computed<ConnState>(() => {
    void ui.now;
    return connState(conn.value, needsToken.value, Date.now());
  });

  /** 右上角那枚「更新于…」、告警条、整页发灰怎么画（旧的 renderConn） */
  const connView = computed(() => {
    // 「几秒前」每秒都在变，连接状态没变时也要重算
    void ui.now;
    const cs = connNow.value;
    const c = conn.value;
    const st = lastStatus.value;
    let text = '连接中…', stampCls = '', dotCls = '', tip = '';
    const expired = !!st && sampleExpired(Date.now());
    const sampleOnly = expired && cs === 'ok';
    if (sampleOnly) {
      text = sampleFailures.value ? '采集失败' : '采样过期';
      stampCls = 'stale';
      dotCls = 'warn';
      tip = '代理在线，但没有新的成功采样；服务状态未知。' + (sampleFailures.value ? '连续失败 ' + sampleFailures.value + ' 次。' : '');
    } else if (cs === 'ok') {
      text = '更新于 ' + fmtClock(sampleAt.value ?? c.lastOkAt);
      dotCls = 'ok';
      tip = '状态有变化会立刻推过来；没变化时每 25 秒核对一次。';
      if (st && typeof st.elapsed_ms === 'number') tip += `\n代理这次采集用了 ${st.elapsed_ms} 毫秒。`;
    } else if (cs === 'stale') {
      text = fmtAgo(Date.now() - c.lastOkAt);
      stampCls = 'stale';
      dotCls = 'warn';
      tip = `${fmtClock(c.lastOkAt)} 之后没再收到回应，下面的数可能是旧的。`;
    } else if (cs === 'error') {
      text = '拿不到状态';
      stampCls = 'error';
      dotCls = 'bad';
      tip = c.lastErr || '';
    } else if (cs === 'token') {
      text = '需要令牌';
      stampCls = 'error';
      dotCls = 'bad';
    }
    const alertOn = cs === 'error' || cs === 'token' || sampleOnly;
    const why = cs === 'token' ? '这台服务器要访问令牌' : (c.lastErr || '连不上');
    const tail = st && sampleAt.value !== null ? `下面是 ${fmtClock(sampleAt.value)} 的数据。` : '';
    return {
      cs, text, stampCls, dotCls, tip, alertOn,
      alertText: sampleOnly ? tip + tail : alertOn ? `拿不到状态：${why}。${tail}` : '',
      alertBtn: cs === 'token' ? '输入令牌…' : '重试',
      /** 状态过期：整页的数字发灰 */
      wrapStale: cs === 'stale' || sampleOnly,
      /** 拿不到状态、但页面上还留着上一份：整页标成「这是旧数据」 */
      wrapError: (cs === 'error' || cs === 'token') && !!st
    };
  });

  // =========================================================================
  // 近 15 分钟的历史：每 5 秒一个采样点，存在 sessionStorage 里（刷新页面曲线不断），每台服务器、每个站点各存各的
  // =========================================================================
  const hist = shallowRef<HistPoint[]>([]);
  /** 两次采样之间每个服务出现过的最差状态：短暂的异常不会因为没赶上采样而漏掉 */
  let histWorst: Record<string, string> = {};
  let histLastAt = 0;
  let histSavedAt = 0;
  const histStoreKey = (): string => histKey(HIST_KEY_PREFIX, fleet.activeBase, fleet.curSite);
  function histLoad(): void {
    histWorst = {};
    histLastAt = 0;
    let raw: string | null = null;
    // 存储被禁用时读不到，当作没有历史
    try { raw = sessionStorage.getItem(histStoreKey()); } catch (_) { raw = null; }
    const list: HistPoint[] = histParse(raw, Date.now());
    hist.value = list;
    if (list.length) histLastAt = list[list.length - 1].t;
  }
  function histSave(): void {
    histSavedAt = Date.now();
    // 存不进去（满了或被禁用）不影响页面，只是刷新以后曲线从头画
    try { sessionStorage.setItem(histStoreKey(), JSON.stringify({ v: 1, samples: hist.value })); } catch (_) { return; }
  }
  /** 采一个点。连接正常、距上一个点满 5 秒才采；每秒的定时和每次收到状态都会来问一次 */
  function histSample(): void {
    const st = lastStatus.value, now = Date.now(), at = sampleAt.value;
    if (!st || at === null || sampleExpired(now) || connState(conn.value, needsToken.value, now) !== 'ok' || at - histLastAt < HIST_STEP - 250) return;
    const next = hist.value.concat([histPoint(st, histWorst, at) as HistPoint]);
    histWorst = {};
    histLastAt = at;
    while (next.length && next[0].t < now - HIST_WIN) next.shift();
    hist.value = next;
    if (now - histSavedAt > 30000) histSave();
  }

  // =========================================================================
  // 判定：问题清单与整体结论
  // =========================================================================
  /** 每个服务从什么时候起是现在这个状态（算「等了多久」用） */
  let stateSince: Record<string, { state: string; at: number }> = {};
  const waitingMsOf = (s: ApiData): number => waitingMs(stateSince, s, Date.now());

  /** 画页面要用的那份上下文。还没拿到过状态时是 null。等待时长、连接状态都随时间变，所以跟着每秒的时刻重算 */
  const ctx = computed<StatusCtx | null>(() => {
    void ui.now;
    const st = lastStatus.value;
    if (!st) return null;
    const cs = connNow.value;
    const disconnected = cs === 'error' || cs === 'token';
    const expired = sampleExpired(Date.now());
    const down = disconnected || expired;
    const trend: DiskTrend | null = diskTrend(hist.value);
    const problems = down ? [] : deriveProblems(st, trend, true, {
      agentInfo: fleet.agentInfo, waitingMs: waitingMsOf, doctorFinding: useJobsStore().doctorFinding
    }) as unknown as Problem[];
    const o: Overall = disconnected
      ? { key: cs, word: cs === 'token' ? '需要访问令牌' : '拿不到状态', icon: cs === 'token' ? 'key' : 'x', tone: cs === 'token' ? 'warn' : 'bad', count: '' }
      : expired ? { key: 'stale', word: '状态未知', icon: 'alert', tone: 'warn', count: '' } : deriveOverall(st, problems);
    const job = activeJob(st);
    const extLock = !job && st.lock && st.lock.held ? st.lock : null;
    const busyTip = job ? `正在跑：${jobLabel(job)}`
      : extLock ? `另一个 ${extLock.command || '命令'} 在跑（进程号 ${extLock.pid || '—'}${extLock.since ? '，起于 ' + fmtDateTime(extLock.since) : ''}）` : '';
    const wd = hasWatchdogCap(fleet.agentInfo) && st.watchdog ? st.watchdog : null;
    return { cs, down, o, problems, trend, job, extLock, busyTip, busy: !!(job || extLock), wd, bh: st.backend || null };
  });

  /** 当前站点好不好（和结论栏同一个判定）。拿不到状态、或还没读到时是 null，侧栏改用巡检探测到的 */
  const activeSiteInfo = computed<SiteHealth | null>(() => {
    const c = ctx.value, st = lastStatus.value;
    if (c?.o.key === 'stale' && st) return { ...siteInfo(c.o, st), health: 'warn' };
    return c && st && !c.down ? siteInfo(c.o, st) : null;
  });
  // 分享框里本页这台（和正看着的那台）叫什么，和侧栏一个口径
  fleet.bindActiveSiteInfo(() => activeSiteInfo.value);

  // =========================================================================
  // 通知（GET /v1/notices）：代理那头发生的事（自动重启、拒单……），新来的用消息条说一声，最近的留着给「通知」标签看
  // =========================================================================
  const recentNotices = shallowRef<ApiData[]>([]);
  let lastNoticeSeq = 0;
  let noticeReady = false;
  let noticeFetching = false;
  async function fetchNotices(silentSeed: boolean): Promise<void> {
    if (noticeFetching) return;
    noticeFetching = true;
    try {
      // 读不到就保持原样：下一份状态来了还会再问
      await guarded(async () => {
        const res = await api(`/v1/notices?after=${lastNoticeSeq}&max=50`, { silentAuth: true });
        if (!res || res.schema !== 1 || !Array.isArray(res.notices)) return;
        const list = res.reset ? [] : recentNotices.value.slice();
        for (const n of res.notices) {
          if (!list.some((x) => x.n === n.n)) list.push(n);
          if (list.length > 100) list.shift();
          if (!silentSeed) {
            const k = n.kind === 'success' ? 'ok' : n.kind === 'error' ? 'bad' : n.kind === 'warning' ? 'warn' : 'info';
            const txt = (n.title || '') + (n.message ? '：' + n.message : '');
            if (txt) ui.toast(txt, k);
          }
        }
        recentNotices.value = list;
        if (typeof res.next === 'number' && res.next > lastNoticeSeq) lastNoticeSeq = res.next;
      }, keepAsIs);
    } finally {
      noticeFetching = false;
    }
  }

  // 接收一份服务状态；消息、任务等长轮询联动独立处理。
  function acceptSnapshot(st: ApiData): void {
    lastStatus.value = st;
    const g: number = parseTs(st.generated_at);
    if (!isNaN(g)) {
      const off = Date.now() - g;
      clockOffset.value = Math.abs(off) > 90000 ? off : 0;
    }
    if (noteSample(st, g, Date.now())) {
      noteStateSince(stateSince, st, Date.now(), clockOffset.value);
      histNote(st, histWorst);
      histSample();
    }

  }

  function ingestStatus(st: ApiData): void {
    acceptSnapshot(st);
    const nSeq = typeof st.notice_seq === 'number' ? st.notice_seq : 0;
    if (!noticeReady) {
      noticeReady = true;
      // 第一次：已有的通知只收进列表，不逐条弹消息
      if (nSeq > 0) void fetchNotices(true);
    } else if (nSeq > lastNoticeSeq) {
      void fetchNotices(false);
    }

    // 任务盯守：最近做完的任务换了一个，就是有任务刚做完
    useJobsStore().noteLastJob(st.last_job);
    // 房间页：和它有关的几样变了才动（该自动重读就读）
    useRoomsStore().syncRoomsView();
    // 升级弹窗开着：这个服务的运行状态变了就重画（回滚刚做完那一拍服务可能还没起来）
    useUpgradeStore().syncUpgradeModalRunState();
    // rs-server 就绪时自动拉取 /forward 测试人员清单
    useRsForwardStore().syncFromStatus(st);
  }

  // =========================================================================
  // 状态轮询：长轮询 + instance 变更检测 + schema=1 校验。一轮答复回来才发下一轮，不会重叠（S5）
  // =========================================================================
  function restartStatusPoll(): void {
    statusEpoch++;
    if (statusAbort) statusAbort.abort();
    void pollStatus(statusEpoch);
  }

  async function pollStatus(round: number): Promise<void> {
    while (round === statusEpoch) {
      if (needsToken.value) return;
      const ctl = new AbortController();
      statusAbort = ctl;
      let timedOut = false;
      const timer = setTimeout(() => { timedOut = true; ctl.abort(); }, STATUS_TIMEOUT);
      try {
        const path = lastSeq > 0 ? `/v1/status?since=${lastSeq}` : '/v1/status';
        const res = await api(path, { signal: ctl.signal });
        clearTimeout(timer);
        if (round !== statusEpoch) return;
        if (!res.notModified && (res.schema !== 1 || !Array.isArray(res.services))) {
          const err: ApiError = new Error('代理返回的内容或协议版本不兼容（需要 schema = 1）');
          err.unknownShape = true;
          throw err;
        }
        conn.value = { ...conn.value, lastOkAt: Date.now(), fails: 0, lastErr: '' };
        // 304 只证明 HTTP 连接正常，不能刷新采样时间，也不能添趋势点。
        if (!res.notModified) {
          if (res.instance && lastInstance && res.instance !== lastInstance) {
            // 代理重启过：序号都从头来，通知和日志重新取
            clearSample();
            lastSeq = 0;
            lastNoticeSeq = 0;
            noticeReady = false;
            recentNotices.value = [];
            const log = useLogStore();
            log.resetLogs();
            log.renderLogs();
            void fleet.loadAgentInfo();
            ui.toast('代理已重启，正在重新同步状态与日志', 'info');
          }
          if (res.instance) lastInstance = res.instance;
          lastSeq = res.seq || 0;
          ingestStatus(res);
        }
      } catch (e) {
        clearTimeout(timer);
        // 目标已经换了，或者这一轮已经被新的一轮顶掉：到此为止，新的一轮自己会跑
        if (isStale(e) || round !== statusEpoch) return;
        const err = e as ApiError;
        // 没登录：apiClient 已经记下「需要登录」并弹了登录框，轮询停在这里，登录后重起
        if (err && err.status === 401) return;
        // 正看着的站点没了：回到默认站点（那一步会重起轮询，这一轮到此为止）
        if (siteGone(err, fleet.curSite)) { fleet.leaveLostSite(siteGoneWhy(err)); return; }
        const fails = conn.value.fails + 1;
        conn.value = { ...conn.value, fails, lastErr: connErrText(err, timedOut, fleet.activeBase, fleet.pageHost) };
        await sleep(Math.min(8000, 1500 + fails * 1000));
        continue;
      }
      await sleep(document.hidden ? 3000 : 400);
    }
  }

  /** 每秒一次（标签页在前台时）：顺手采样 */
  function tick(): void {
    histSample();
  }

  /** 让代理马上重新检查一遍（POST /v1/refresh）。发不出去或被拒绝都不提示：轮询那边会说 */
  async function refreshNow(): Promise<void> {
    await guarded(() => api('/v1/refresh', { method: 'POST', body: '{}', silentAuth: true }), keepAsIs);
  }

  /** 告警条上的按钮：要登录就弹登录框，否则马上重试 */
  function retryNow(): void {
    if (needsToken.value) { ui.openTokenModal(''); return; }
    restartStatusPoll();
  }

  /** 登录成功以后：从头同步 */
  function resetAfterLogin(): void {
    lastSeq = 0;
    lastInstance = '';
    lastNoticeSeq = 0;
    noticeReady = false;
    needsToken.value = false;
    clearSample();
    conn.value = newConn();
    useRsForwardStore().resetLoadState();
  }

  // =========================================================================
  // 动作
  // =========================================================================
  const errText = (what: string, e: unknown): string => actErrText(what, e, fleet.activeBase, fleet.pageHost);
  /** 发一个写请求：没做成用消息条说明。401 不在这里说：apiClient 已经弹出登录框。返回答复，没做成或目标换了返回 undefined */
  function act(what: string, run: () => Promise<ApiData>): Promise<ApiData | undefined> {
    return guarded(run, (e) => {
      const err = e as ApiError;
      if (!(err && err.status === 401)) ui.toast(errText(what, err), 'bad');
      return undefined;
    });
  }

  /** 增量同步开关：暂停或恢复后端队列出队 */
  async function toggleQueue(): Promise<void> {
    const bh = lastStatus.value && lastStatus.value.backend;
    if (!bh) return;
    const pausing = !bh.queue_paused;
    const res = await act(pausing ? '暂停增量同步' : '恢复增量同步', () => api(pausing ? '/v1/queue/pause' : '/v1/queue/resume', { method: 'POST', body: '{}' }));
    if (res === undefined) return;
    if (res && res.pending) ui.toast(pausing ? '已经请求暂停增量同步，后端应答后生效' : '已经请求恢复增量同步，后端应答后生效', 'info');
    void refreshNow();
  }

  /** 服务守护的开关（规范 045） */
  async function toggleWatchdog(): Promise<void> {
    const wd = lastStatus.value && lastStatus.value.watchdog;
    if (!wd || !hasWatchdogCap(fleet.agentInfo)) return;
    const on = !wd.enabled;
    const res = await act(on ? '打开自动重启' : '关掉自动重启', () => api('/v1/watchdog', { method: 'PUT', body: JSON.stringify({ enabled: on }) }));
    if (res === undefined) return;
    void refreshNow();
  }

  /** 守护把某个服务暂停了：恢复替它自动重启 */
  async function resumeWatchdog(svc: string): Promise<void> {
    const { label } = svcLabel(svc, lastStatus.value);
    const res = await act(`恢复${label}的自动重启`, () => api('/v1/watchdog/resume', { method: 'POST', body: JSON.stringify({ service: svc }) }));
    if (res === undefined) return;
    ui.toast(`${label} 恢复自动重启了：进程不在时接着替它起`, 'ok');
    void refreshNow();
  }

  /** 新标签只能在点击的这一拍里开，等任务做完再开会被浏览器当弹窗拦掉，所以先开一张等待页 */
  function openPlantUiWaitingTab(): Window | null {
    const tab = window.open('', '_blank');
    if (!tab) return null;
    // 写不进去（浏览器不让碰那一页）就留一张空白页，不影响后面导过去
    try {
      tab.document.body.style.cssText = 'font:15px/1.7 system-ui,sans-serif;margin:3em;color:#444';
      tab.document.body.textContent = 'rs-server 正在启动，起好后这页会自动打开 plant-ui……';
    } catch (_) {
      return tab;
    }
    return tab;
  }

  async function memoryApproval(st: ApiData, doctorLow = false, supported = resourceCap(fleet.agentInfo)) {
    const threshold = st?.guard?.min_commit_free_gb;
    const free = st?.host?.commit_free_gb;
    const missing = st?.services?.some((s: ApiData) => s.enabled !== false && s.state !== 'disabled' && s.state !== 'ok');
    if (!supported || (!doctorLow && !(missing && threshold > 0 && Number.isFinite(free) && free >= 0 && free < threshold)))
      return { args: {}, confirm: false };
    const ok = await ui.askConfirm({
      title: '可提交内存低于启动线',
      body: (threshold > 0 && Number.isFinite(free) ? '当前可提交 ' + free.toFixed(1) + ' GiB，启动线 ' + threshold + ' GiB。' : '') +
        '内存不足可能导致任务积压或服务退出。仅本次允许低于启动线，其他检查和运行中保护仍生效。',
      okLabel: '仅本次继续启动', danger: true
    });
    return ok ? { args: { allow_low_memory_once: true }, confirm: true } : null;
  }

  /** 一键启动整套服务（新代理下先确保数据库就绪并完成 storage_version:current 预检）。 */
  async function startStack(doctorLow = false): Promise<void> {
    const jobs = useJobsStore();
    const ep = fleet.epoch;
    let snapshot = lastStatus.value;
    if (resourceCap(fleet.agentInfo) && !doctorLow) {
      try { snapshot = await api('/v1/status'); }
      catch (e) { if (isStale(e)) return; }
    }
    if (fleet.epoch !== ep) return;
    const approval = await memoryApproval(snapshot, doctorLow);
    if (ep !== fleet.epoch || approval == null) return;
    const gate = useStorageVersionGateStore();
    if (!gate.isSupported()) {
      await jobs.runJob('up', approval.args, approval.confirm);
      return;
    }
    const ok = await gate.ensureBackendStorageVersionReady({ triggerLabel: '一键启动', ensureDatabaseFirst: true });
    if (!ok) return;
    if (ep === fleet.epoch) await jobs.runJob('up', approval.args, approval.confirm);
  }

  /** 启动一个服务。单击「启动 rs-server」：起好后替人打开 plant-ui（全部启动、重启照旧只在提示里给按钮） */
  async function startSingleService(svc: string): Promise<void> {
    const jobs = useJobsStore();
    if (svc === 'backend') {
      const gate = useStorageVersionGateStore();
      if (gate.isSupported()) {
        const ok = await gate.ensureBackendStorageVersionReady({ triggerLabel: '启动后端', ensureDatabaseFirst: false });
        if (!ok) return;
      }
    }
    const blocker: string | null = svc === 'rs_server' ? plantUiAutoOpenBlocker(location.hostname, fleet.activeBase) : null;
    const tab = blocker === '' ? openPlantUiWaitingTab() : null;
    const id = jobIdOf(await jobs.runJob('start', { service: svc }, false));
    if (id == null) {
      if (tab) tab.close();
    } else if (tab || blocker) {
      jobs.plantUiPending.set(String(id), { tab, blocker });
    }
  }

  async function stopSingleService(svc: string): Promise<void> {
    if (!canStopSingleService(fleet.agentInfo)) {
      ui.toast(singleStopDisabledTip(fleet.agentInfo), 'bad');
      return;
    }
    const { label } = svcLabel(svc, lastStatus.value);
    const ok = await ui.askConfirm({
      title: `停止 ${label}？`,
      body: '停着的时候它的端口打不开，依赖它的上层服务也会一起停。',
      okLabel: '停止',
      danger: true
    });
    if (!ok) return;
    await useJobsStore().runJob('stop', { service: svc, force: false }, true);
  }

  /** 好好跑着的服务重启前问一句；已经坏了或停着的直接重启，不问 */
  async function restartSingleService(svc: string): Promise<void> {
    const { s, label } = svcLabel(svc, lastStatus.value);
    const running = !!s && hasProc(s);
    if (running && !canStopSingleService(fleet.agentInfo)) {
      ui.toast(singleStopDisabledTip(fleet.agentInfo), 'bad');
      return;
    }
    const healthy = !!s && (s.state === 'ok' || s.state === 'waiting');
    if (healthy) {
      const ok = await ui.askConfirm({ title: `重启 ${label}？`, body: '重启期间这个服务会短暂中断。', okLabel: '重启' });
      if (!ok) return;
    }
    if (svc === 'backend') {
      const gate = useStorageVersionGateStore();
      if (gate.isSupported()) {
        const ok = await gate.ensureBackendStorageVersionReady({ triggerLabel: '重启后端', ensureDatabaseFirst: false });
        if (!ok) return;
      }
    }
    const confirm = s ? hasProc(s) : true;
    await useJobsStore().runJob('restart', { service: svc }, confirm);
  }

  async function confirmRebuildRooms(): Promise<void> {
    const ok = await ui.askConfirm({
      title: '重新初始化房间模型？',
      body: '会删掉全部房间数据和房间缓存（含已经生成过模型的库），再从设计文件全部重新生成：重新读取每个库的房间数据、重新生成面板、预热网格、逐库重算房间关系。\n不再读缓存，比以前慢；进行期间不能生成模型，做完才能继续。清理之后如果失败或被中断，房间数据是缺的，要再执行一次（后端重启时也会自动补齐）。',
      okLabel: '重新初始化',
      danger: true
    });
    if (!ok) return;
    await useJobsStore().runJob('rebuild_rooms', {}, true);
  }

  async function confirmDown(): Promise<void> {
    const st = lastStatus.value;
    const running: string[] = st ? enabledSvcs(st).filter(hasProc).map((s: ApiData) => s.title || s.name) : [];
    const nJobs = st && st.jobs_summary ? (st.jobs_summary.running || 0) : 0;
    const ok = await ui.askConfirm({
      title: '全部停止？',
      body: (running.length ? `会停掉 ${running.join('、')}。` : '会停掉所有服务。') + '停着的时候网页和接口都打不开。'
        + (nJobs > 0 ? `\n后端还有 ${nJobs} 个任务在跑，会被打断。` : ''),
      okLabel: '全部停止',
      danger: true
    });
    if (!ok) return;
    await useJobsStore().runJob('down', { force: false }, true);
  }

  /** 右上角「打开网页」：打开前端 */
  function openFrontend(): void {
    const st = lastStatus.value;
    const fe = ((st && st.services) || []).find((s: ApiData) => s.name === 'frontend');
    const url: string = serviceWebUrl(fe || { name: 'frontend', port: 3100 }, st, fleet.activeBase, fleet.origin);
    if (!url) {
      ui.toast('前端链接无效或不安全', 'bad');
      return;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
  }

  /** 打开某个服务自己的网页（rs-server 的 rs-plant、前端、后端）。switchLog：顺手把日志换成这个服务的 */
  function openServiceWeb(svc: string, switchLog = false): void {
    const st = lastStatus.value;
    const s = ((st && st.services) || []).find((x: ApiData) => x.name === svc);
    if (switchLog) useLogStore().setLogSource(svc);
    if (!s || s.enabled === false || s.state === 'disabled') {
      ui.toast(`${(s && s.title) || svc} 未启用`, 'info');
      return;
    }
    if (s.state !== 'ok') {
      const why = svc === 'rs_server' ? rsServerDownReason(s) : `${s.title || svc} 还没起好`;
      ui.toast(`${why}，起好后才能打开`, 'warn');
      return;
    }
    const rawUrl: string = serviceWebUrl(s, st, fleet.activeBase, fleet.origin);
    const url: string = svc === 'rs_server' ? useRsForwardStore().resolveRsUrl(rawUrl) : rawUrl;
    if (!url) {
      ui.toast('页面地址无效或不安全', 'bad');
      return;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
  }

  /** 去设置页看某个服务的设置。定位到那个服务的分组在 M3 的设置页里接上 */
  function openServiceConfig(svc?: string): void {
    ui.openServiceConfig(svc || '');
  }

  /** 执行一个问题后面带的动作（首屏的修复按钮、问题清单里的按钮、消息条上的按钮） */
  function runAct(a?: ProblemAct | null): void {
    if (!a) return;
    if (a.href) {
      const u: string = safeUrl(a.href, fleet.origin);
      if (u) window.open(u, '_blank', 'noopener,noreferrer');
      else ui.toast('链接地址不安全或无效', 'bad');
      return;
    }
    if (a.kind === 'restart-service') void restartSingleService(a.svc || '');
    else if (a.kind === 'focus-log') useLogStore().focusLog(a.svc || '');
    else if (a.kind === 'service-config') openServiceConfig(a.svc);
    else if (a.kind === 'rebuild-rooms') void confirmRebuildRooms();
    else if (a.kind === 'view') ui.switchView(a.view || '');
    else if (a.kind === 'show-job') useJobsStore().showJob(a.job == null ? '' : a.job);
  }

  /** 切换目标时（S4）：先把旧目标的历史存好，清掉旧目标的状态，再为新目标读回历史、重起轮询并让代理马上检查一遍 */
  const targetHooks: TargetHooks = {
    beforeSwitch() {
      histSave();
    },
    resetForTarget() {
      lastSeq = 0;
      lastInstance = '';
      lastNoticeSeq = 0;
      noticeReady = false;
      recentNotices.value = [];
      lastStatus.value = null;
      clearSample();
      needsToken.value = false;
      conn.value = newConn();
      stateSince = {};
      histLoad();
    },
    afterSwitch() {
      restartStatusPoll();
      void refreshNow();
    }
  };

  return {
    conn, needsToken, lastStatus, clockOffset, connNow, connView, activeSiteInfo,
    hist, histLoad, histSave, histSample, ctx, waitingMsOf, recentNotices, lastNoticeSeq: () => lastNoticeSeq,
    acceptSnapshot, restartStatusPoll, tick, refreshNow, retryNow, resetAfterLogin,
    toggleQueue, toggleWatchdog, resumeWatchdog, memoryApproval, startStack, startSingleService, stopSingleService, restartSingleService,
    confirmRebuildRooms, confirmDown, openFrontend, openServiceWeb, openServiceConfig, runAct,
    targetHooks
  };
});
