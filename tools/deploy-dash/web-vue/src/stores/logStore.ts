// 日志：轮询、缓冲（页面里只留最近 800 行）、来源、级别、关键字、增量游标、跟随滚动。接替旧分片 c3-actions.js 的日志部分。
// 支持 all（合并 7 个来源）、stack 和单个服务；代理说日志重置过（reset）时保留当次返回的行。
//
// 旧实现的 renderLogs(incremental) 既算「显示哪些行」又直接改页面。现在这里只算：rows（要显示的行）、empty（没有行时的那句话）、
// 行数、跟不跟随、有几行没看；画和滚动由 LogCard.vue 做。搜索框的值在每次算的时候向 LogCard 现问（契约 C10：以页面上的为准）。
import { defineStore } from 'pinia';
import { ref, shallowRef } from 'vue';
import { sleep } from '../domain/core.js';
import { LOG_ALL_SOURCES, LOG_KEEP, LOG_LV_WORD, LOG_SRC_NAME, LOG_TAIL, logLv, logText } from '../domain/status.js';
import { api, isStale, type ApiError } from '../services/apiClient';
import { copyText } from '../services/clipboard';
import { useFleetStore } from './fleetStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

/** 一行日志。gap 有值时不是日志，是「中间有 N 行没取」的占位 */
export interface LogLine {
  /** 页面里的序号，只增不减，用来认「哪些行是新来的」 */
  i: number;
  gap?: number;
  /** 来源（只在看「全部」时有） */
  src?: string;
  t?: string;
  level?: string;
  text?: string;
}

/** LogCard 挂载后登记：搜索框现在的值 */
export interface LogViewHooks {
  query: () => string;
}

const nameOf = (src: string): string => (LOG_SRC_NAME as Record<string, string>)[src] || src;

export const useLogStore = defineStore('log', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  const logSource = ref('backend');
  const logLevel = ref('all');
  const logPaused = ref(false);
  /** 缓冲里的行（按到达次序；看「全部」时按时刻排）。整体替换，不做深层代理（S6） */
  let logLines: LogLine[] = [];
  let logAfter = -1;
  let allLogCursors: Record<string, number> = {};
  let logEpoch = 0;
  let logUid = 0;
  let logAbort: AbortController | null = null;
  let logLoaded = false;
  let logErr = '';
  let logFile = '';
  let logCleared = false;
  /** 跟随：有新行就滚到底。人往上翻以后停掉，回到底部或整段重画以后恢复 */
  const logFollow = ref(true);
  /** 不跟随的时候新来了几行 */
  const logUnseen = ref(0);

  // ── 算出来给 LogCard 画的 ──
  /** 要显示的行 */
  const rows = shallowRef<LogLine[]>([]);
  /** 没有行时显示的那句话；bad 是读不到日志。有行时是 null */
  const empty = shallowRef<{ msg: string; bad: boolean } | null>({ msg: '正在读取后端日志…', bad: false });
  /** 这次显示用的搜索词（小写），标命中用 */
  const shownQuery = ref('');
  const countText = ref('');
  const countTip = ref('');
  /** 每算一次加一：LogCard 据此在页面更新后滚到底（跟随时） */
  const renderSeq = ref(0);
  /** 要求 LogCard 把日志卡片滚进视野（点了「看日志」） */
  const focusSeq = ref(0);
  /** 要求 LogCard 马上滚到底（点了「回到最新」，或切回概览页）；true 时顺手把焦点放到日志区 */
  const bottomAsk = ref({ seq: 0, focus: false });
  let logDom = { key: '', upto: 0, rows: false };
  let view: LogViewHooks | null = null;
  function bindView(hooks: LogViewHooks | null): void {
    view = hooks;
  }

  /** 「回到最新」按钮：不跟随、又有行显示着的时候出现 */
  const jumpShow = ref(false);
  /** 按钮上的字。null：还没出现过，里面是空的。藏起来以后字不动（和旧实现一样，只在出现的时候改字） */
  const jumpLabel = ref<string | null>(null);
  function renderLogJump(): void {
    const show = !logFollow.value && logDom.rows;
    jumpShow.value = show;
    if (show) jumpLabel.value = logUnseen.value > 0 ? `回到最新 · 新 ${logUnseen.value} 行` : '回到最新';
  }

  const logPush = (entry: Omit<LogLine, 'i'>): void => {
    logLines.push(Object.assign(entry, { i: ++logUid }) as LogLine);
  };

  /**
   * 重新算一遍要显示什么（旧的 renderLogs）。incremental 为真：只是来了新行，筛选条件没变，就在现有的后面接上新的，
   * 不动人翻到的位置；否则整段重画，滚动回到跟随。
   */
  function renderLogs(incremental?: boolean): void {
    const q = ((view && view.query()) || '').trim().toLowerCase();
    const key = `${logEpoch}|${logSource.value}|${logLevel.value}|${q}`;
    const total = logLines.reduce((n, ln) => n + (ln.gap ? 0 : 1), 0);
    const show = (ln: LogLine): boolean => {
      if (ln.gap) return !q && logLevel.value === 'all';
      const lv = logLv(ln);
      if (logLevel.value === 'warn' && lv === 'info') return false;
      if (logLevel.value === 'err' && lv !== 'err') return false;
      if (!q) return true;
      const srcLabel = ln.src ? nameOf(ln.src) : '';
      return String(ln.text || '').toLowerCase().includes(q) || srcLabel.toLowerCase().includes(q);
    };
    let appended = 0, done = false;
    if (incremental === true && logDom.rows && logDom.key === key && logLines.length) {
      const fresh = logLines.filter((ln) => ln.i > logDom.upto && show(ln));
      const minI = logLines[0].i;
      const next = rows.value.filter((r) => r.i >= minI).concat(fresh);
      if (fresh.length || next.length !== rows.value.length) rows.value = next;
      appended = fresh.reduce((n, ln) => n + (ln.gap ? 0 : 1), 0);
      logDom.upto = logUid;
      done = next.length > 0;
    }
    if (!done) {
      const list = logLines.filter(show);
      if (!list.length) {
        const name = nameOf(logSource.value);
        let msg: string, bad = false;
        if (logLines.length) msg = `没有符合条件的行（这里一共 ${total} 行）`;
        else if (logErr) { msg = `读不到${name}日志：${logErr}`; bad = true; }
        else if (!logLoaded) msg = `正在读取${name}日志…`;
        // 代理自己的日志只有一份，记在默认站点上（规范 042）：别的站点这个来源永远是空的，说明去哪看
        else if (logSource.value === 'agent' && fleet.curSite) msg = `${name}日志只有一份，记在默认站点上。切到默认站点看。`;
        else if (logCleared) msg = '已清空。有新日志会接着出现。';
        else msg = logSource.value === 'job' ? '还没有任务输出。' : `${name}还没有日志。`;
        rows.value = [];
        empty.value = { msg, bad };
        logDom = { key, upto: logUid, rows: false };
      } else {
        rows.value = list;
        empty.value = null;
        logDom = { key, upto: logUid, rows: true };
        logFollow.value = true;
      }
    }
    shownQuery.value = q;
    const shown = logDom.rows ? rows.value.reduce((n, ln) => n + (ln.gap ? 0 : 1), 0) : 0;
    countText.value = !total ? '' : shown === total ? `${total} 行` : `${shown} / ${total} 行`;
    countTip.value = total ? `页面里只留最近 ${LOG_KEEP} 行。` + (logFile && logSource.value !== 'all' ? `\n完整日志在服务器上：${logFile}` : '') : '';
    if (logDom.rows) {
      if (logFollow.value) logUnseen.value = 0;
      else logUnseen.value += appended;
    }
    renderSeq.value++;
    renderLogJump();
  }

  /** 日志区滚动了：atBottom 是离底部不到 24 像素。翻上去就不再跟随，回到底部接着跟随 */
  function onScroll(atBottom: boolean): void {
    if (atBottom === logFollow.value) return;
    logFollow.value = atBottom;
    if (atBottom) logUnseen.value = 0;
    renderLogJump();
  }

  /** 点「回到最新」 */
  function jumpBottom(): void {
    logFollow.value = true;
    logUnseen.value = 0;
    bottomAsk.value = { seq: bottomAsk.value.seq + 1, focus: true };
    renderLogJump();
  }

  /** 切回概览页：还在跟随就滚到底（页面藏着的时候滚不动，切回来补一次） */
  function onEnterOverview(): void {
    if (logFollow.value) bottomAsk.value = { seq: bottomAsk.value.seq + 1, focus: false };
  }

  // =========================================================================
  // 轮询：一直转的一个循环。换来源、换目标、代理重启时把 logEpoch 加一，路上的答复就作废
  // =========================================================================
  async function pollAllLogSources(epoch: number, signal: AbortSignal): Promise<{ aborted: boolean; more?: boolean }> {
    const st = useStatusStore().lastStatus;
    const heads: Record<string, number> = (st && st.log_heads) || {};
    const initPass = Object.keys(allLogCursors).length === 0;
    let anyMore = false, anyNew = false, resetOccurred = false;
    // 有水位的来源只在水位涨了的时候去取
    const targets = (LOG_ALL_SOURCES as string[]).filter((src) => {
      const cur = allLogCursors[src];
      if (cur === undefined || cur < 0) return true;
      if (typeof heads[src] === 'number') return heads[src] > cur;
      return !initPass;
    });
    for (const src of targets) {
      if (epoch !== logEpoch) return { aborted: true };
      let after = allLogCursors[src];
      const q = `/v1/logs?source=${encodeURIComponent(src)}`;
      if (after === undefined || after < 0) {
        const probe = await api(`${q}&after=0&max=1&wait=0`, { signal });
        if (epoch !== logEpoch) return { aborted: true };
        after = Math.max(0, (probe.newest || 0) - 120);
      }
      const res = await api(`${q}&after=${after}&max=200&wait=0`, { signal });
      if (epoch !== logEpoch) return { aborted: true };
      const newest = res.newest || 0;
      const lines = res.lines || [];
      let next = typeof res.next === 'number' ? res.next : after;
      if (res.reset) {
        logLines = logLines.filter((ln) => ln.src !== src);
        resetOccurred = true;
      }
      if (lines.length) anyNew = true;
      for (const ln of lines) logPush(Object.assign({ src }, ln));
      if (newest - next > LOG_KEEP) next = newest - 120;
      allLogCursors[src] = next;
      if (res.more) anyMore = true;
    }
    if (anyNew || resetOccurred) {
      logLines.sort((a, b) => String(a.t || '').localeCompare(String(b.t || '')) || (a.i - b.i));
      if (logLines.length > LOG_KEEP) logLines.splice(0, logLines.length - LOG_KEEP);
      if (anyNew) logCleared = false;
    }
    const first = !logLoaded, hadErr = !!logErr;
    logLoaded = true;
    logErr = '';
    // 合并以后行的次序会变，所以看「全部」时每次都整段重画
    if (first || hadErr || resetOccurred || anyNew) renderLogs(false);
    return { aborted: false, more: anyMore };
  }

  let polling = false;
  let stopAsked = false;
  async function pollLogs(): Promise<void> {
    while (!stopAsked) {
      if (logPaused.value || useStatusStore().needsToken) { await sleep(400); continue; }
      if (document.hidden && logLoaded) { await sleep(2000); continue; }
      const epoch = logEpoch;
      const ctl = new AbortController();
      logAbort = ctl;
      const timer = setTimeout(() => ctl.abort(), 15000);
      let more = false;
      try {
        if (logSource.value === 'all') {
          const r = await pollAllLogSources(epoch, ctl.signal);
          if (r.aborted) continue;
          more = !!r.more;
        } else {
          const q = `/v1/logs?source=${encodeURIComponent(logSource.value)}`;
          if (logAfter < 0) {
            const probe = await api(`${q}&after=0&max=1&wait=0`, { signal: ctl.signal });
            if (epoch !== logEpoch) continue;
            logAfter = Math.max(0, (probe.newest || 0) - LOG_TAIL);
          }
          const waitSec = (!logLoaded || document.hidden) ? 0 : 2;
          const res = await api(`${q}&after=${logAfter}&max=200&wait=${waitSec}`, { signal: ctl.signal });
          if (epoch !== logEpoch) continue;
          const newest = res.newest || 0;
          logFile = res.file || '';
          const lines = res.lines || [];
          let next = typeof res.next === 'number' ? res.next : logAfter;
          const before = logUid;
          const wasReset = !!res.reset;
          if (wasReset) {
            // 保留本次已取回的行，不再丢弃重拉
            logLines = [];
            if (res.dropped > 0) logPush({ gap: res.dropped });
          } else if (res.dropped > 0 && logLines.length) {
            logPush({ gap: res.dropped });
          }
          for (const ln of lines) logPush(ln);
          if (newest - next > LOG_KEEP) {
            logPush({ gap: newest - LOG_TAIL - next });
            next = newest - LOG_TAIL;
          }
          logAfter = next;
          more = !!res.more;
          const first = !logLoaded, hadErr = !!logErr;
          logLoaded = true;
          logErr = '';
          if (lines.length) logCleared = false;
          if (logLines.length > LOG_KEEP) logLines.splice(0, logLines.length - LOG_KEEP);
          if (wasReset || first || hadErr) renderLogs(false);
          else if (logUid !== before) renderLogs(true);
        }
      } catch (e) {
        // 目标换了、来源换了：这次不算，马上按新的来
        if (isStale(e) || epoch !== logEpoch) continue;
        const err = e as ApiError;
        if (!(err && err.status === 401)) {
          logErr = err && err.status ? (/^HTTP \d+$/.test(err.message) ? '服务器返回 ' + err.message : err.message) : '连不上';
          if (!logLines.length) renderLogs(false);
        }
        await sleep(3000);
        continue;
      } finally {
        clearTimeout(timer);
      }
      if (!more) await sleep(logSource.value === 'all' ? 1200 : 250);
    }
    polling = false;
  }
  /** 起轮询（整页只起一次） */
  function startPolling(): void {
    if (polling) return;
    polling = true;
    stopAsked = false;
    void pollLogs();
  }
  /** 停轮询（页面上用不到，测试之间要用） */
  function stopPolling(): void {
    stopAsked = true;
    if (logAbort) logAbort.abort();
  }

  /** 丢掉缓冲和游标，路上的请求作废。不重画：调用处按需要再调 renderLogs */
  function resetLogs(): void {
    logAfter = -1;
    allLogCursors = {};
    logLines = [];
    logEpoch++;
    logLoaded = false;
    logErr = '';
    logFile = '';
    logCleared = false;
    logFollow.value = true;
    logUnseen.value = 0;
    if (logAbort) logAbort.abort();
  }

  function setLogSource(src: string): void {
    if (!src || (src === logSource.value && (logLoaded || !logErr))) return;
    logSource.value = src;
    resetLogs();
    if (logPaused.value) togglePauseLog();
    renderLogs(false);
  }

  /** 去看某个来源的日志：切到概览页，换来源，把日志卡片滚进视野 */
  function focusLog(src: string): void {
    if (ui.curView !== 'overview') ui.switchView('overview');
    setLogSource(src);
    focusSeq.value++;
  }

  function setLogLevel(lv: string): void {
    logLevel.value = lv;
    renderLogs(false);
  }

  function togglePauseLog(): void {
    logPaused.value = !logPaused.value;
  }

  function clearLogs(): void {
    logLines = [];
    logUnseen.value = 0;
    logCleared = true;
    renderLogs(false);
  }

  /** 复制当前筛选/搜索后可见的日志行 */
  async function copyLogs(): Promise<void> {
    const visible = rows.value.filter((ln) => !ln.gap);
    if (!visible.length) {
      ui.toast('当前没有可复制的日志', 'warn');
      return;
    }
    const text = visible
      .map((ln) => {
        const lv = logLv(ln);
        return [
          ln.t || '',
          logSource.value === 'all' ? nameOf(ln.src || '') : '',
          (LOG_LV_WORD as Record<string, string>)[lv],
          logText(ln, lv)
        ].filter(Boolean).join(' ');
      })
      .join('\n');
    const ok = await copyText(text);
    if (ok) ui.toast(`已复制 ${visible.length} 行日志`, 'ok');
    else ui.toast('复制不了：浏览器不让写剪贴板，请手动选中复制', 'warn');
  }

  /** 切换目标时：旧目标的日志全部丢掉，页面回到「正在读取」 */
  function resetForTarget(): void {
    resetLogs();
    renderLogs(false);
  }

  return {
    logSource, logLevel, logPaused, logFollow, logUnseen,
    rows, empty, shownQuery, countText, countTip, renderSeq, focusSeq, bottomAsk, jumpShow, jumpLabel,
    bindView, renderLogs, onScroll, jumpBottom, onEnterOverview,
    startPolling, stopPolling, resetLogs, setLogSource, focusLog, setLogLevel, togglePauseLog, clearLogs, copyLogs,
    resetForTarget
  };
});
