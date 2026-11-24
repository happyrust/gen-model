// 状态轮询与连接状态，接替旧分片 c2-status.js 里的 conn / connState / pollStatus / ingestStatus，和 c3-actions.js 的 refreshNow。
// M1 先做外壳要用的部分：长轮询、连接状态、最近一份状态、当前站点好不好。
// 15 分钟历史、首屏结论、通知、任务盯守、服务动作、服务守护在 M2 接进来（tasks.md 的 M2 一节）。
import { defineStore } from 'pinia';
import { computed, ref, shallowRef } from 'vue';
import { fmtAgo, fmtClock, parseTs, sleep } from '../domain/core.js';
import {
  STATUS_TIMEOUT, connErrText, connState, deriveOverall, deriveProblems, newConn, siteGone, siteGoneWhy, siteInfo
} from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore, type SiteHealth, type TargetHooks } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useUiStore } from './uiStore';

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

export const useStatusStore = defineStore('status', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();

  /** 连接状态：新鲜 / 过期 / 拿不到 */
  const conn = ref<Conn>(newConn());
  /** 当前服务器要先登录（请求被 401 拒绝过）。为真时轮询停着，登录或切换目标后再起 */
  const needsToken = ref(false);
  /** 最近一份状态（GET /v1/status 的答复）。整体替换，不做深层代理（S6） */
  const lastStatus = shallowRef<ApiData | null>(null);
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
    if (cs === 'ok') {
      text = '更新于 ' + fmtClock(c.lastOkAt);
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
    const alertOn = cs === 'error' || cs === 'token';
    const why = cs === 'token' ? '这台服务器要访问令牌' : (c.lastErr || '连不上');
    const tail = st && c.lastOkAt ? `下面是 ${fmtClock(c.lastOkAt)} 的数据。` : '';
    return {
      cs, text, stampCls, dotCls, tip, alertOn,
      alertText: alertOn ? `拿不到状态：${why}。${tail}` : '',
      alertBtn: cs === 'token' ? '输入令牌…' : '重试',
      /** 状态过期：整页的数字发灰 */
      wrapStale: cs === 'stale',
      /** 拿不到状态、但页面上还留着上一份：整页标成「这是旧数据」 */
      wrapError: alertOn && !!st
    };
  });

  /** 当前站点好不好（和结论栏同一个判定）。拿不到状态、或还没读到时是 null，侧栏改用巡检探测到的 */
  const activeSiteInfo = computed<SiteHealth | null>(() => {
    const st = lastStatus.value;
    if (!st) return null;
    const cs = connNow.value;
    if (cs === 'error' || cs === 'token') return null;
    const problems = deriveProblems(st, null, true, { agentInfo: fleet.agentInfo });
    return siteInfo(deriveOverall(st, problems), st);
  });

  function ingestStatus(st: ApiData): void {
    lastStatus.value = st;
    const g: number = parseTs(st.generated_at);
    if (!isNaN(g)) {
      const off = Date.now() - g;
      clockOffset.value = Math.abs(off) > 90000 ? off : 0;
    }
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
        if (!res.notModified) {
          if (res.instance && lastInstance && res.instance !== lastInstance) {
            lastSeq = 0;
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
    needsToken.value = false;
    conn.value = newConn();
  }

  /** 切换目标时（S4）：清掉旧目标的状态，再为新目标重起轮询并让代理马上检查一遍 */
  const targetHooks: TargetHooks = {
    resetForTarget() {
      lastSeq = 0;
      lastInstance = '';
      lastStatus.value = null;
      needsToken.value = false;
      conn.value = newConn();
    },
    afterSwitch() {
      restartStatusPoll();
      void refreshNow();
    }
  };

  return {
    conn, needsToken, lastStatus, clockOffset, connNow, connView, activeSiteInfo,
    restartStatusPoll, refreshNow, retryNow, resetAfterLogin, targetHooks
  };
});
