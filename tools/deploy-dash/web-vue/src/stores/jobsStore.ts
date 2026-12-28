// 任务：下任务、盯着任务做完（提示、自检结论、后端正忙时要不要强行停止、起好后打开 plant-ui）、任务记录、任务输出。
// 接替旧分片 c3-actions.js 的 runJob，c2-status.js 的 seedDoctor / handleBusyStopJob / onJobFinished / startedPlantUiAct / reportDoctor，和 e-jobs.js。
import { defineStore } from 'pinia';
import type { Acceptance } from './dbMigrationStore';
import { ref, shallowRef } from 'vue';
import { fmtDateTime, fmtSpan, parseTs, safeUrl, sleep, srvNow } from '../domain/core.js';
import {
  JOB_NAME, actErrText, cjkSpace, dropPlantUiOpens, errWhy, fmtShortTime, jobFailText, jobIdOf, jobLabel, jobWho, settlePlantUiOpen, svcLabel,
  withPlantUiNote
} from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError, type ApiOptions, type ApiTarget } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { guarded, keepAsIs } from './guarded';
import { useRsForwardStore } from './rsForwardStore';
import { useStatusStore } from './statusStore';
import { useUiStore, type ToastOptions } from './uiStore';
import { useUpgradeStore } from './upgradeStore';

/** 最近一次自检说「现在不能启动」：首屏和标签上提醒，直到有一次启动成功或新的自检通过 */
export interface DoctorFinding {
  jobId: string | number;
  /** 几项没过 */
  n: number;
}

/** 任务记录页列表里的一行 */
export interface JobRow {
  id: string;
  job: ApiData;
  label: string;
  /** 开始（没开始的是排队）的时刻，短写法；没有就是「—」 */
  when: string;
  whenTip: string;
  dur: string;
  msg: string;
}

/** 任务记录页下半截：点中的那条任务的结果和输出 */
export interface JobOut {
  /** none：还没点过任务；loading：正在读；ready：读到了；error：读不到 */
  phase: 'none' | 'loading' | 'ready' | 'error';
  id: string;
  /** 标题：「输出」「任务 12」「任务 12 · 自检」 */
  title: string;
  job: ApiData | null;
  /** 状态后面那一行：几点开始、用时、谁发起的、输出文件 */
  bits: string;
  msg: string;
  /** 没收下的原因（已经拼成一句） */
  reasons: string;
  /** 更新预览的结果（排好版的 JSON 文本） */
  preview: string;
  /** 输出的各行接成一段 */
  lines: string;
  /** 什么输出都没有时的那句话 */
  none: string;
  err: string;
}

const NO_OUT: JobOut = { phase: 'none', id: '', title: '输出', job: null, bits: '', msg: '', reasons: '', preview: '', lines: '', none: '', err: '' };

export const useJobsStore = defineStore('jobs', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  /** 这个页面自己下的任务的编号：任务结束时只给自己下的任务弹结果 */
  const myJobs = new Set<string>();

  /**
   * 旧的 waitJobDone（f2-config.js）：等一个任务做完，每秒问一次。做成了返回任务；没做成抛出一句话（带上忙的原因、自检没过的项或输出的最后几行），
   * err.job 是那个任务；到时没做完抛「等待后台任务超时」。site：任务记在哪个站点的任务表里（'' 是默认站点），不给就按当前站点。
   * 等的时候换了服务器或站点：绑定在旧纪元上的请求抛 StaleResponse（旧实现抛「已切换服务器，等待任务已中止」，调用处也是不声不响地停）
   */
  async function waitJobDone(jobId: unknown, timeoutMs = 120000, site: string | null = null, target: ApiTarget = {}): Promise<ApiData> {
    if (!jobId) throw new Error('服务器未返回任务编号');
    const end = Date.now() + timeoutMs;
    const opts: ApiOptions = target.token != null ? { silentAuth: true } : {};
    if (site !== null) opts.site = site;
    const id = encodeURIComponent(String(jobId));
    while (Date.now() < end) {
      const res = await api('/v1/jobs/' + id, opts, target);
      const j = res.job || res;
      if (j && j.state && j.state !== 'running' && j.state !== 'queued') {
        if (j.state !== 'done') throw new Error(j.message || `任务 #${jobId} 状态异常: ${j.state}`);
        if (j.exit_code !== 0) {
          let extra = '';
          if (Array.isArray(j.busy_reasons) && j.busy_reasons.length) {
            extra = '：' + j.busy_reasons.join('；');
          } else if (j.result && j.result.doctor && Array.isArray(j.result.doctor.problems) && j.result.doctor.problems.length) {
            extra = '：' + j.result.doctor.problems.map((p: ApiData) => p.what + (p.result ? `(${p.result})` : '')).join('；');
          } else {
            try {
              const out = await api(`/v1/jobs/${id}/output?after=0&max=20`, opts, target);
              const tail = (out.lines || []).slice(-3).map((x: ApiData) => (typeof x === 'string' ? x : (x && x.text) || '')).filter(Boolean);
              if (tail.length) extra = '：' + tail.join(' | ');
            } catch (e) {
              if (isStale(e)) throw e;
            }
          }
          const err = new Error((j.message || `任务 #${jobId} 失败（退出码 ${j.exit_code}）`) + extra) as Error & { job?: ApiData };
          err.job = j;
          throw err;
        }
        return j;
      }
      await sleep(1000);
    }
    throw new Error('等待后台任务超时');
  }

  /**
   * 下一个任务（POST /v1/jobs）。成功返回代理的答复；没做成返回 null，原因用消息条说明。
   * 等答复的时候换了服务器或站点：返回 null，什么都不说。
   */
  async function runJob(kind: string, args?: Record<string, unknown>, confirmReq?: boolean, current?: () => boolean): Promise<ApiData | null> {
    try {
      const body = JSON.stringify({ kind, args: args || {}, confirm: !!confirmReq, note: 'web-dashboard' });
      const options: ApiOptions = { method: 'POST', body };
      if (kind === 'init' && confirmReq && fleet.agentInfo?.caps?.includes('jobs.model_pair') && !fleet.agentInfo.mock) {
        const epoch = fleet.epoch;
        const target = () => JSON.stringify([fleet.activeBase, fleet.curSite, status.lastStatus?.stack?.root, status.lastStatus?.project]);
        const before = target();
        const unchanged = () => epoch === fleet.epoch && target() === before && !status.ctx?.busy && (!current || current());
        const pair = await api('/v1/rs-server/model-pair', { ...options, redirect: 'error' });
        if (!unchanged()) return null;
        if (!/^[a-zA-Z0-9]{12}$/.test(pair.code) || !/^[a-f0-9]{64}$/.test(pair.approval)) {
          ui.toast('配对信息无效，请核对本站数据服务版本。', 'bad');
          return null;
        }
        const ok = await ui.askConfirm({
          title: '在本人普华网页确认配对',
          body: '工程 ' + pair.project + ' · MDB ' + pair.mdb + '\n本次库号 ' + (args?.dbnums as number[]).join('、') +
            '\n配对码 ' + pair.code + '（3 分钟内有效）\n请在本站普华网页的账号菜单输入上方配对码。仅确认自己发起的操作。',
          okLabel: '已配对，提交本次生成'
        });
        if (!ok || !unchanged()) return null;
        options.headers = { 'X-Plant-Pair': pair.approval };
        options.redirect = 'error';
      }
      const res = await api('/v1/jobs', options);
      const id = jobIdOf(res);
      if (id != null) myJobs.add(String(id));
      return res;
    } catch (e) {
      if (isStale(e)) return null;
      const err = e as ApiError;
      // 401 也要说：免令牌模式（--no-auth）只放行只读 GET，写操作一律被拒。不说的话，点了按钮看到的就是「点了没反应」。
      // 带了令牌还是 401，是令牌不对（过期、轮换过），不能说成没带令牌。
      const svc = args && args.service ? ' ' + svcLabel(args.service, status.lastStatus).label : '';
      const what = ((JOB_NAME as Record<string, string>)[kind] || kind) + svc;
      if (err && err.status === 401) {
        ui.toast(`${what}没做成：` + (err.hadToken
          ? '令牌无效或已过期，请重新输入令牌'
          : '没有填令牌，写操作要带令牌（run\\gui\\agent.token，页面地址里带 #token= 即可）'), 'bad');
      } else {
        ui.toast(actErrText(what, err, fleet.activeBase, fleet.pageHost), 'bad');
      }
      return null;
    }
  }

  // =========================================================================
  // 任务盯守：状态里「最近做完的任务」换了一个，就是有任务刚做完
  // =========================================================================
  const doctorFinding = ref<DoctorFinding | null>(null);
  let jobWatchReady = false;
  let lastJobId: string | null = null;
  /** 启动任务 id → { tab: 点击时开好的等待页, blocker: 不自动开的原因 }（单击「启动 rs-server」用） */
  const plantUiPending = new Map<string, { tab: Window | null; blocker: string | null }>();

  /** statusStore 每收到一份状态调一次，给的是状态里的 last_job */
  function noteLastJob(lj: ApiData | null | undefined): void {
    const id = lj ? String(lj.id) : null;
    if (!jobWatchReady) {
      // 第一份状态：记下起点，不把以前做完的任务当成刚做完；顺便看看最近一次自检的结论
      jobWatchReady = true;
      lastJobId = id;
      void seedDoctor();
    } else if (id && id !== lastJobId) {
      lastJobId = id;
      onJobFinished(lj as ApiData);
    }
  }

  /** 打开页面时：最近一次自检要是说不能启动、之后又没有启动成功过，接着提醒 */
  async function seedDoctor(): Promise<void> {
    await guarded(async () => {
      const res = await api('/v1/jobs');
      const list: ApiData[] = (res.jobs || []).slice().sort((a: ApiData, b: ApiData) => Number(b.id) - Number(a.id));
      for (const j of list) {
        if (j.state !== 'done') continue;
        if (['up', 'start', 'restart'].includes(j.kind) && !j.exit_code) return;
        if (j.kind !== 'doctor') continue;
        const d = j.result && j.result.doctor;
        if (d && d.can_start === false) doctorFinding.value = { jobId: j.id, n: (d.problems || []).length };
        return;
      }
    }, keepAsIs);
  }

  /** 停止没执行（退出码 6）：后端正忙着。自己下的任务问一句要不要强行停止，别人下的只说一声 */
  async function handleBusyStopJob(j: ApiData, mine: boolean): Promise<void> {
    const ep = fleet.epoch;
    // 读不到详情就不列原因，照样问
    const full = await guarded<ApiData | null>(() => api('/v1/jobs/' + encodeURIComponent(j.id)), () => null);
    if (full === undefined) return;
    const reasons: string[] = full && Array.isArray(full.busy_reasons) ? full.busy_reasons : [];
    const isSingle = j.kind === 'stop';
    const svcName: string = j.service || (j.args && j.args.service) || '';
    const targetLabel = isSingle ? `停止 ${svcLabel(svcName, status.lastStatus).label}` : '全部停止';
    const reasonText = reasons.length ? ('正在进行：\n' + reasons.map((r) => '• ' + r).join('\n') + '\n\n') : '';
    if (mine) {
      const ok = await ui.askConfirm({
        title: '后端正在忙，强行停止？',
        body: `${reasonText}手上的活会停在半截，下次启动需重做；若正在写库版本记录，强制停止可能导致 rs-server 无法启动。`,
        okLabel: '强行停止',
        danger: true
      });
      // 等人回答的时候换了服务器或站点：不再停
      if (fleet.epoch !== ep || !ok) return;
      if (isSingle && svcName) await runJob('stop', { service: svcName, force: true }, true);
      else await runJob('down', { force: true }, true);
    } else {
      const summary = reasons.length ? '：' + reasons.join('；') : '';
      ui.toast(`${targetLabel}未执行（后端正在忙${summary}）`, 'bad', { actionLabel: '看输出', onAction: () => showJob(j.id) });
    }
  }

  /**
   * 启动做成之后，提示里带一个「打开 plant-ui」（rs-server 在根路径上提供它）。单击「启动 rs-server」的那一次
   * 另外会自动打开（statusStore.startSingleService）；全部启动、重启只给这个按钮。
   */
  function startedPlantUiAct(j: ApiData): ToastOptions | undefined {
    const svc = j.service || (j.args && j.args.service) || '';
    if (j.kind !== 'up' && !(['start', 'restart'].includes(j.kind) && svc === 'rs_server')) return undefined;
    const st = status.lastStatus;
    const rs = ((st && st.services) || []).find((s: ApiData) => s.name === 'rs_server');
    const rawHref: string = rs && rs.enabled !== false && rs.state !== 'disabled' ? safeUrl(st.urls && st.urls.rs_server, fleet.origin) : '';
    const href: string = rawHref ? useRsForwardStore().resolveRsUrl(rawHref) : '';
    return href ? { actionLabel: '打开 plant-ui', onAction: () => status.runAct({ label: '打开 plant-ui', href }) } : undefined;
  }

  /** 自检做完：读回结论，记下能不能启动；自己下的再说一声 */
  async function reportDoctor(j: ApiData, mine: boolean): Promise<void> {
    const see: ToastOptions = { actionLabel: '看结果', onAction: () => showJob(j.id) };
    await guarded(async () => {
      const full = await api('/v1/jobs/' + encodeURIComponent(j.id));
      const d = full && full.result && full.result.doctor;
      if (!d) {
        if (mine) ui.toast(j.message || '自检做完了', j.exit_code ? 'bad' : 'ok', see);
        return;
      }
      const n = (d.problems || []).length;
      doctorFinding.value = d.can_start === false ? { jobId: j.id, n } : null;
      if (mine) {
        if (d.can_start === false) ui.toast(`自检没过：${n} 项要处理，现在不能启动`, 'bad', Object.assign({ sticky: true }, see));
        else if (n > 0) ui.toast(`自检通过，可以启动；另有 ${n} 项要留意`, 'ok', see);
        else ui.toast('自检通过，可以启动', 'ok', see);
      }
    }, () => {
      if (mine) ui.toast('自检做完了，结果没读回来', 'bad', see);
    });
  }

  function onJobFinished(j: ApiData): void {
    const mine = myJobs.delete(String(j.id));
    const rawSt = status.lastStatus;
    const rsHref = rawSt && rawSt.urls && rawSt.urls.rs_server
      ? useRsForwardStore().resolveRsUrl(rawSt.urls.rs_server)
      : '';
    const st = rawSt && rawSt.urls && rsHref && rsHref !== rawSt.urls.rs_server
      ? { ...rawSt, urls: { ...rawSt.urls, rs_server: rsHref } }
      : rawSt;
    const plantUiNote: string = settlePlantUiOpen(plantUiPending, j, st, fleet.origin);
    const label: string = jobLabel(j), msg: string = cjkSpace(j.message || '');
    if (ui.curView === 'jobs') {
      void loadJobs();
      if (selectedJobId.value === String(j.id)) void viewJobOut(j.id);
    }
    // 启停之后版本可能变了（换过程序、起来的是新版），稍等一下重读
    if (['up', 'down', 'start', 'stop', 'restart'].includes(j.kind)) setTimeout(() => { void useUpgradeStore().loadServiceVersions(true); }, 1500);
    // 新建站点的任务完了（成没成都一样）：这台服务器上有哪些站点重读一遍
    if (j.kind === 'create_site') void fleet.loadSites();
    if (j.kind === 'doctor') { void reportDoctor(j, mine); return; }
    if ((j.kind === 'down' || j.kind === 'stop') && j.state === 'done' && j.exit_code === 6) {
      void handleBusyStopJob(j, mine);
      return;
    }
    if (j.state === 'rejected') {
      // 后端拒单原因同时进 /v1/notices；如无新通知再兜底提示一次
      if (mine && !(st && st.notice_seq > status.lastNoticeSeq())) {
        ui.toast(cjkSpace(`${label}未执行`) + (msg ? '：' + msg : ''), 'warn');
      }
      return;
    }
    if (j.kind === 'db_migration' && j.state === 'done' && j.exit_code === 0) {
      if (mine) ui.toast('数据已写入，请检查迁移表和孔洞接口', 'warn', { actionLabel: '去验收', onAction: () => showJob(j.id) });
    } else if (j.state === 'done' && !j.exit_code) {
      if (mine) ui.toast(withPlantUiNote(msg || cjkSpace(`${label}完成`), plantUiNote), 'ok', startedPlantUiAct(j));
    } else if (j.kind === 'db_migration' && j.state === 'done' && j.exit_code === 7) {
      ui.toast(msg || '数据迁移部分完成', 'warn', { actionLabel: '看逐表结果', onAction: () => showJob(j.id) });
    } else if (j.kind === 'init' && j.state === 'done' && j.exit_code === 7) {
      ui.toast(msg || '一键初始化部分完成（已跳过异常库）', 'warn', {
        actionLabel: ui.curView === 'dbnums' ? '看输出' : '看进度与错误',
        onAction: () => {
          if (ui.curView === 'dbnums') showJob(j.id);
          else ui.switchView('dbnums');
        }
      });
    } else if (j.state === 'cancelled') {
      if (mine) ui.toast(cjkSpace(`${label}已取消`), 'info');
    } else {
      ui.toast(jobFailText(j, label, msg), 'bad', { actionLabel: '看输出', onAction: () => showJob(j.id) });
    }
  }

  // =========================================================================
  // 任务记录页
  // =========================================================================
  /** 任务列表，编号大的在前。null：还没读到过。每行要显示的内容在读到的那一刻算好（在跑的任务的用时不随时间跳，刷新列表才变） */
  const jobs = shallowRef<JobRow[] | null>(null);
  /** 读不到列表时的原因；读到了是空串 */
  const jobsErr = ref('');
  const selectedJobId = ref<string | null>(null);
  const jobOut = shallowRef<JobOut>(NO_OUT);
  let outSeq = 0;

  function updateMigration(id: number, check?: Acceptance) {
    const out = jobOut.value;
    if (out.job?.id === id) jobOut.value = { ...out, job: { ...out.job, migration_acceptance: check } };
    if (jobs.value) jobs.value = jobs.value.map(r => r.job.id === id
      ? { ...r, job: { ...r.job, migration_acceptance: check } } : r);
  }
  async function loadJobs(): Promise<void> {
    await guarded(async () => {
      const res = await api('/v1/jobs');
      const list: ApiData[] = (res.jobs || []).slice().sort((a: ApiData, b: ApiData) => Number(b.id) - Number(a.id));
      const now: number = srvNow(status.clockOffset);
      jobs.value = list.map((j) => {
        const t0: number = parseTs(j.started_at), t1: number = parseTs(j.finished_at);
        const when = j.started_at || j.queued_at;
        const msg = j.message || (j.result && (j.result.message || (j.result.upgrade && j.result.upgrade.message))) || '';
        return {
          id: String(j.id),
          job: j,
          label: jobLabel(j) as string,
          when: (fmtShortTime(when) as string) || '—',
          whenTip: when ? (fmtDateTime(when) as string) : '',
          dur: isNaN(t0) ? '—' : !isNaN(t1) ? (fmtSpan(t1 - t0) as string) : j.state === 'running' ? (fmtSpan(now - t0) as string) : '—',
          msg: cjkSpace(msg) as string
        };
      });
      jobsErr.value = '';
    }, (e) => {
      const err = e as ApiError;
      // 没登录：已经弹了登录框，列表保持原样
      if (err && err.status === 401) return;
      jobsErr.value = errWhy(err, fleet.activeBase, fleet.pageHost);
    });
  }

  /** 看一条任务的结果和输出。输出分页读，每页 500 行，最多 40 页 */
  async function viewJobOut(idIn: string | number): Promise<void> {
    const id = String(idIn);
    selectedJobId.value = id;
    // 又点了别的任务：前一条还在路上的答复作废
    const seq = ++outSeq;
    jobOut.value = { ...NO_OUT, phase: 'loading', id, title: `任务 ${id}` };
    await guarded(async () => {
      const job = await api('/v1/jobs/' + encodeURIComponent(id));
      if (seq !== outSeq) return;
      const lines: string[] = [];
      let after = 0, more = true, guard = 0;
      while (more && guard++ < 40) {
        const page = await api(`/v1/jobs/${encodeURIComponent(id)}/output?after=${after}&max=500`);
        if (seq !== outSeq) return;
        for (const ln of page.lines || []) {
          lines.push(typeof ln === 'string' ? ln : (ln && ln.text != null ? (ln.t ? ln.t + ' ' : '') + ln.text : JSON.stringify(ln)));
        }
        const next = typeof page.next === 'number' ? page.next : after;
        more = !!page.more && next > after;
        after = next;
      }
      const t0: number = parseTs(job.started_at), t1: number = parseTs(job.finished_at);
      const bits: string[] = [];
      if (!isNaN(t0)) bits.push(fmtDateTime(job.started_at) + ' 开始');
      if (!isNaN(t0) && !isNaN(t1)) bits.push('用时 ' + fmtSpan(t1 - t0));
      const who: string = jobWho(job);
      if (who) bits.push('来自 ' + who);
      if (job.output_file) bits.push('输出文件 ' + job.output_file);
      const r = job.result || {};
      const msg = job.message || r.message;
      const reasons: string[] = (job.busy_reasons || []).map((x: unknown) => (typeof x === 'string' ? x : JSON.stringify(x)));
      jobOut.value = {
        phase: 'ready', id, title: `任务 ${id} · ${jobLabel(job)}`, job,
        bits: bits.join(' · '),
        msg: msg ? cjkSpace(msg) : '',
        reasons: reasons.length ? '没收下的原因：' + reasons.join('；') : '',
        preview: r.preview ? JSON.stringify(r.preview, null, 2) : '',
        lines: lines.join('\n'),
        none: lines.length || r.doctor || r.upgrade || r.preview || job.migration || job.legacy_export ? '' : (job.state === 'running' || job.state === 'queued' ? '还没有输出。' : '这个任务没有输出。'),
        err: ''
      };
    }, (e) => {
      const err = e as ApiError;
      if (seq !== outSeq || (err && err.status === 401)) return;
      jobOut.value = { ...NO_OUT, phase: 'error', id, title: `任务 ${id}`, err: errWhy(err, fleet.activeBase, fleet.pageHost) };
    });
  }

  /** 到任务记录页看某一条任务 */
  function showJob(id: string | number): void {
    selectedJobId.value = String(id);
    ui.switchView('jobs');
    void viewJobOut(id);
  }

  /** 取消正在运行的任务（POST /v1/jobs/<id>/cancel） */
  async function cancelJob(id: string | number): Promise<boolean> {
    try {
      await api(`/v1/jobs/${encodeURIComponent(String(id))}/cancel`, { method: 'POST', body: '{}' });
      ui.toast('已请求取消剩余任务（已入队或已完成的不受影响）', 'info');
      return true;
    } catch (e) {
      if (isStale(e)) return false;
      ui.toast(actErrText('取消任务', e as ApiError, fleet.activeBase, fleet.pageHost), 'bad');
      return false;
    }
  }

  /** 跳过一键初始化中正在等待的单库（POST /v1/jobs/<id>/skip） */
  async function skipInitDbnum(id: string | number, dbnum?: number): Promise<boolean> {
    try {
      const body = dbnum != null ? JSON.stringify({ dbnum }) : '{}';
      await api(`/v1/jobs/${encodeURIComponent(String(id))}/skip`, { method: 'POST', body });
      ui.toast(dbnum != null ? `已请求跳过库 ${dbnum}，继续处理后续设计库` : '已请求跳过当前库', 'info');
      return true;
    } catch (e) {
      if (isStale(e)) return false;
      ui.toast(actErrText('跳过当前库', e as ApiError, fleet.activeBase, fleet.pageHost), 'bad');
      return false;
    }
  }

  /** 切换目标时：旧目标上下的任务不再跟，等着的 plant-ui 等待页写上原因 */
  function resetForTarget(): void {
    ++outSeq;
    jobs.value = selectedJobId.value = null;
    jobOut.value = NO_OUT;
    myJobs.clear();
    dropPlantUiOpens(plantUiPending);
    jobWatchReady = false;
    lastJobId = null;
    doctorFinding.value = null;
  }
  /** 切换目标以后：正看着任务记录页就重读列表 */
  function afterSwitch(): void {
    if (ui.curView === 'jobs') void loadJobs();
  }

  return {
    myJobs, runJob, cancelJob, skipInitDbnum, waitJobDone,
    doctorFinding, plantUiPending, noteLastJob, startedPlantUiAct,
    jobs, jobsErr, selectedJobId, jobOut, loadJobs, viewJobOut, showJob, updateMigration,
    resetForTarget, afterSwitch
  };
});
