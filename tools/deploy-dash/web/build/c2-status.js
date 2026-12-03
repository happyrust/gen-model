// =========================================================================
// 连接状态：新鲜 / 过期 / 拿不到（页级横幅全屏只此一处）
// =========================================================================
const STATUS_TIMEOUT = 40000;   // 长轮询最长挂 25 秒，再宽限 15 秒
const STALE_MS = 15000;         // 超过 15 秒没收到回应进入「状态过期」态
function newConn() { return { since: Date.now(), lastOkAt: 0, fails: 0, lastErr: '' }; }
let conn = newConn();
function connState() {
  if (needsToken) return 'token';
  const now = Date.now();
  if (!conn.lastOkAt) return (conn.fails >= 2 || now - conn.since > 30000) ? 'error' : 'loading';
  if (conn.fails >= 2 || (conn.fails >= 1 && now - conn.lastOkAt > 30000)) return 'error';
  if (now - conn.lastOkAt > STALE_MS) return 'stale';
  return 'ok';
}
function connErrText(e, timedOut) {
  if (timedOut) return `${Math.round(STATUS_TIMEOUT / 1000)} 秒没有回应`;
  if (e && e.status) return e.message && !/^HTTP \d+$/.test(e.message) ? e.message : `服务器返回 HTTP ${e.status}`;
  if (e && e.unknownShape) return e.message;
  return '连不上 ' + (activeBase ? hostOf(activeBase) : location.host);
}
function renderConn() {
  const cs = connState(), now = Date.now();
  const stamp = byId('live-stamp'), dot = byId('conn-dot');
  let text = '连接中…', cls = 'live-stamp', dotCls = 'dot', tip = '';
  if (cs === 'ok') {
    text = '更新于 ' + fmtClock(conn.lastOkAt); dotCls = 'dot ok';
    tip = '状态有变化会立刻推过来；没变化时每 25 秒核对一次。';
    if (lastStatus && typeof lastStatus.elapsed_ms === 'number') tip += `\n代理这次采集用了 ${lastStatus.elapsed_ms} 毫秒。`;
  } else if (cs === 'stale') {
    text = fmtAgo(now - conn.lastOkAt); cls += ' stale'; dotCls = 'dot warn';
    tip = `${fmtClock(conn.lastOkAt)} 之后没再收到回应，下面的数可能是旧的。`;
  } else if (cs === 'error') {
    text = '拿不到状态'; cls += ' error'; dotCls = 'dot bad'; tip = conn.lastErr || '';
  } else if (cs === 'token') {
    text = '需要令牌'; cls += ' error'; dotCls = 'dot bad';
  }
  if (stamp.className !== cls) stamp.className = cls;
  if (dot.className !== dotCls) dot.className = dotCls;
  setText('conn-text', text);
  setTip(stamp, tip);
  const wrap = byId('wrap');
  wrap.classList.toggle('is-stale', cs === 'stale');
  wrap.classList.toggle('is-error', (cs === 'error' || cs === 'token') && !!lastStatus);
  const alertOn = cs === 'error' || cs === 'token';
  setHidden('page-alert', !alertOn);
  if (alertOn) {
    const why = cs === 'token' ? '这台服务器要访问令牌' : (conn.lastErr || '连不上');
    const tail = lastStatus && conn.lastOkAt ? `下面是 ${fmtClock(conn.lastOkAt)} 的数据。` : '';
    setText('page-alert-text', `拿不到状态：${why}。${tail}`);
    setText('page-alert-btn', cs === 'token' ? '输入令牌…' : '重试');
  }
  return cs;
}
function retryNow() {
  if (needsToken) { openTokenModal(''); return; }
  restartStatusPoll();
}

// =========================================================================
// 近 15 分钟的历史
// =========================================================================
const HIST_WIN = 15 * 60 * 1000, HIST_STEP = 5000, TICKS = 30, TICK_MS = 30000;
const SEV = { ok: 1, off: 2, busy: 3, warn: 4, bad: 5 };
let hist = [];
let histWorst = {};
let histLastAt = 0, histSavedAt = 0;
function tickCode(s, job) {
  if (s.enabled === false || s.state === 'disabled') return '';
  if (svcActing(s, job)) return 'busy';
  return s.state === 'ok' ? 'ok' : s.state === 'bad' ? 'bad' : s.state === 'waiting' ? 'warn' : s.state === 'stopped' ? 'off' : '';
}
// 默认站点的键和以前一样；别的站点各存各的（站点名不分大小写）
function histKey() {
  return HIST_KEY_PREFIX + (activeBase || 'local') + (curSite ? '|' + curSite.toLowerCase() : '');
}
function histLoad() {
  hist = []; histWorst = {}; histLastAt = 0;
  try {
    const o = JSON.parse(sessionStorage.getItem(histKey()) || 'null');
    const now = Date.now();
    if (o && Array.isArray(o.samples)) hist = o.samples.filter(p => p && typeof p.t === 'number' && p.t >= now - HIST_WIN && p.t <= now + 1000 && p.s && p.c && p.m);
  } catch (_) { hist = []; }
  if (hist.length) histLastAt = hist[hist.length - 1].t;
}
function histSave() {
  try { sessionStorage.setItem(histKey(), JSON.stringify({ v: 1, samples: hist })); } catch (_) {}
  histSavedAt = Date.now();
}
function histNote(st) {
  const job = activeJob(st);
  for (const s of st.services || []) {
    const c = tickCode(s, job);
    if (c && (!histWorst[s.name] || SEV[c] > SEV[histWorst[s.name]])) histWorst[s.name] = c;
  }
}
function histSample() {
  const st = lastStatus, now = Date.now();
  if (!st || connState() !== 'ok' || now - histLastAt < HIST_STEP - 250) return;
  const p = { t: now, s: {}, c: {}, m: {} };
  const job = activeJob(st);
  for (const s of st.services || []) {
    const cur = tickCode(s, job), w = histWorst[s.name];
    const c = w && (!cur || SEV[w] > SEV[cur]) ? w : cur;
    if (c) p.s[s.name] = c;
    if (s.pid > 0 && typeof s.cpu_pct === 'number') p.c[s.name] = Math.round(s.cpu_pct * 10) / 10;
    if (s.pid > 0 && typeof s.mem_gb === 'number') p.m[s.name] = Math.round(s.mem_gb * 1000) / 1000;
  }
  const root = rootDisk(st);
  if (root && typeof root.free_gb === 'number') p.d = root.free_gb;
  if (st.host && typeof st.host.commit_free_gb === 'number') p.cf = Math.round(st.host.commit_free_gb * 100) / 100;
  if (st.jobs_summary) p.q = (st.jobs_summary.running || 0) + (st.jobs_summary.queued || 0);
  hist.push(p);
  histWorst = {};
  histLastAt = now;
  while (hist.length && hist[0].t < now - HIST_WIN) hist.shift();
  if (now - histSavedAt > 30000) histSave();
}
window.addEventListener('pagehide', histSave);

function tickCells(pick) {
  const now = Date.now();
  const cells = new Array(TICKS).fill('');
  for (const p of hist) {
    const i = TICKS - 1 - Math.floor(Math.max(0, now - p.t) / TICK_MS);
    if (i < 0 || i >= TICKS) continue;
    const c = pick(p);
    if (c && (!cells[i] || SEV[c] > SEV[cells[i]])) cells[i] = c;
  }
  return cells;
}
function ticksHtml(cells) { return cells.map(c => `<i class="tick${c ? ' ' + c : ''}"></i>`).join(''); }
const TICK_TIP = '每格 30 秒，取这一格里最差的状态。\n绿：正常　琥珀：在等　红：异常　灰：停着　蓝：正在起停\n空格：那段时间这个页面没开着，没有数据。';

function sparkSvg(points, opts) {
  opts = opts || {};
  const W = 100, H = 24;
  const end = Math.floor(Date.now() / HIST_STEP) * HIST_STEP + HIST_STEP, start = end - HIST_WIN;
  const pts = points.filter(p => typeof p.v === 'number' && p.t >= start);
  const refs = (opts.refs || []).filter(r => typeof r.v === 'number' && r.v > 0);
  let max = Math.max(opts.floor || 0, ...pts.map(p => p.v), ...refs.map(r => r.v));
  if (!(max > 0)) max = 1;
  max *= 1.12;
  const x = t => ((t - start) / HIST_WIN) * W;
  const y = v => H - 1 - (Math.max(0, v) / max) * (H - 2);
  let d = '', prevT = 0;
  for (const p of pts) {
    const gap = prevT && p.t - prevT > HIST_STEP * 3.5;
    d += (d && !gap ? 'L' : 'M') + x(p.t).toFixed(1) + ' ' + y(p.v).toFixed(1);
    prevT = p.t;
  }
  const refLines = refs.map(r => `<path class="ref ${r.cls}" d="M0 ${y(r.v).toFixed(1)}H${W}"/>`).join('');
  const line = pts.length >= 2 ? `<path class="line" d="${d}"/>` : '';
  return `<svg class="spark" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" aria-hidden="true">${refLines}${line}</svg>`;
}

// =========================================================================
// 判定：问题清单、能力约束与整体状态
// =========================================================================
const SVC_ORDER = ['database', 'backend', 'rs_server', 'frontend'];
function rootDisk(st) {
  const ds = (st.host && st.host.disks) || [];
  return ds.find(d => String(d.role || '').includes('root')) || ds[0] || null;
}
function systemDisk(st) {
  const ds = (st.host && st.host.disks) || [], r = rootDisk(st);
  return ds.find(d => d !== r && String(d.role || '').includes('system')) || null;
}
function driveLetter(d) { return String((d && d.drive) || '').replace(/[:\\/]+$/, ''); }
function enabledSvcs(st) { return (st.services || []).filter(s => s.enabled !== false && s.state !== 'disabled'); }
function hasProc(s) { return s.pid > 0 || s.state === 'ok' || s.state === 'waiting'; }
function canStopSingleService() {
  if (!agentInfo) return true;
  if (agentInfo.mock) return true;
  const caps = Array.isArray(agentInfo.caps) ? agentInfo.caps : [];
  return caps.includes('service.stop') || caps.includes('single_stop');
}
function singleStopDisabledTip() {
  const name = (agentInfo && agentInfo.backend) ? agentInfo.backend : '真实 stack';
  return `当前后端（${name}）不支持单独停止或重启运行中的服务，请使用「全部停止…」`;
}
function activeJob(st) {
  const j = st && st.job;
  return j && (j.state === 'running' || j.state === 'queued') ? j : null;
}
function svcActing(s, job) { return !!svcBusyWord(s, job); }
function reasonPhrase(s) {
  switch (s.reason_code) {
    case 'not_running': return '进程不在';
    case 'health_failed': return '检查没通过';
    case 'port_taken': return '端口被占';
    case 'unreadable': return '核对不了';
    case 'waiting_storage_version': return '等库版本';
    case 'db_disconnected': return '连不上数据库';
  }
  if (s.state === 'bad') return s.pid > 0 ? '检查没通过' : '进程不在';
  return '';
}
// 后端有应答、只是连不上数据库（Spec 043）：代理照常给队列，该写「后端连不上数据库」的地方不写「后端没在跑」。
function backendNoDb(st) {
  const be = st && (st.services || []).find(s => s.name === 'backend');
  return !!(be && be.reason_code === 'db_disconnected');
}
// 后端进程还在、或健康检查明确没通过：别写成「后端没在跑」。连不上数据库另有说法。
function backendUnresponsive(st) {
  const be = st && (st.services || []).find(s => s.name === 'backend');
  return !!(be && !backendNoDb(st) && be.state !== 'ok' && (be.pid > 0 || be.reason_code === 'health_failed'));
}
function stateWord(state) {
  return ({ ok: '正常', stopped: '已停止', waiting: '等待', bad: '异常', disabled: '未启用', unknown: '未知' })[state] || state || '—';
}

let stateSince = {};
function noteStateSince(st) {
  const now = Date.now();
  for (const s of st.services || []) {
    const prev = stateSince[s.name];
    if (prev && prev.state === s.state) continue;
    let at = now;
    if (!prev && s.state === 'waiting') {
      const t = parseTs(s.started_at) + clockOffset;
      if (!isNaN(t) && t <= now) at = t;
    }
    stateSince[s.name] = { state: s.state, at };
  }
}
function waitingMs(s) {
  const x = stateSince[s.name];
  return x && x.state === 'waiting' ? Date.now() - x.at : 0;
}

function diskTrend() {
  const pts = hist.filter(p => typeof p.d === 'number');
  if (pts.length < 2) return null;
  const a = pts[0], b = pts[pts.length - 1];
  const spanMin = (b.t - a.t) / 60000;
  if (spanMin < 1) return null;
  let mono = true;
  for (let i = 1; i < pts.length; i++) if (pts[i].d > pts[i - 1].d + 0.005) { mono = false; break; }
  const delta = b.d - a.d;
  return { spanMin, delta, rate: mono && delta < -1 ? -delta / spanMin : 0 };
}

let doctorFinding = null;
function deriveProblems(st, trend, live) {
  const out = [], g = st.guard || {};
  const svcTitle = s => s.title || s.name;
  const job = activeJob(st);
  for (const s of enabledSvcs(st)) {
    if (s.state !== 'bad' || svcActing(s, job)) continue;
    const canFix = !(hasProc(s) && !canStopSingleService());
    out.push({
      rank: 1, sev: 'bad', key: 'svc:' + s.name, svc: s.name,
      text: `${svcTitle(s)} 异常 · ${reasonPhrase(s)}`,
      sub: s.next || s.reason || '',
      act: canFix
        ? { label: `重启 ${svcTitle(s)}`, run: () => restartSingleService(s.name) }
        : { label: `看 ${svcTitle(s)} 日志`, run: () => focusLog(s.name) }
    });
  }
  const root = rootDisk(st);
  if (root && typeof root.free_gb === 'number') {
    const red = g.min_disk_free_gb > 0 ? g.min_disk_free_gb : 2;
    const eta = trend && trend.rate > 0 ? (root.free_gb - red) / trend.rate : Infinity;
    const dn = driveLetter(root);
    if (root.free_gb < red) out.push({ rank: 2, sev: 'bad', key: 'disk', text: `${dn} 盘只剩 ${fmtGb(root.free_gb)} GB`, sub: `低于红线 ${fmtGb(red)} GB` });
    else if (root.free_gb < 10) out.push({ rank: 2, sev: 'warn', key: 'disk', text: `${dn} 盘只剩 ${fmtGb(root.free_gb)} GB`, sub: `红线 ${fmtGb(red)} GB` });
    else if (eta <= 60) out.push({ rank: 2, sev: 'warn', key: 'disk', text: `${dn} 盘约 ${Math.round(eta)} 分钟到红线`, sub: `现在 ${fmtGb(root.free_gb)} GB，红线 ${fmtGb(red)} GB` });
  }
  const sys = systemDisk(st);
  if (sys && typeof sys.free_gb === 'number') {
    if (sys.free_gb < 1.5) out.push({ rank: 2, sev: 'bad', key: 'sysdisk', text: `系统盘 ${driveLetter(sys)} 只剩 ${fmtGb(sys.free_gb)} GB`, sub: '低于红线 1.5 GB' });
    else if (sys.free_gb < 5) out.push({ rank: 2, sev: 'warn', key: 'sysdisk', text: `系统盘 ${driveLetter(sys)} 只剩 ${fmtGb(sys.free_gb)} GB`, sub: '' });
  }
  const cf = st.host && st.host.commit_free_gb;
  if (typeof cf === 'number') {
    const abortL = g.abort_commit_free_gb > 0 ? g.abort_commit_free_gb : 0, minL = g.min_commit_free_gb > 0 ? g.min_commit_free_gb : 0;
    if (abortL && cf < abortL) out.push({ rank: 3, sev: 'bad', key: 'mem', text: `可提交内存只剩 ${fmtGb(cf)} GB`, sub: `低于收摊线 ${fmtGb(abortL)} GB` });
    else if (minL && cf < minL) out.push({ rank: 3, sev: 'warn', key: 'mem', text: `可提交内存只剩 ${fmtGb(cf)} GB`, sub: `低于开工线 ${fmtGb(minL)} GB` });
    else if (!abortL && !minL && cf < 4) out.push({ rank: 3, sev: 'warn', key: 'mem', text: `可提交内存只剩 ${fmtGb(cf)} GB`, sub: '低于 4 GB（这台没配内存护栏线，这是面板缺省的提醒线）' });
  }
  const be = (st.services || []).find(s => s.name === 'backend');
  if (be && be.pid > 0 && typeof be.mem_gb === 'number' && g.max_backend_gb > 0 && be.mem_gb > g.max_backend_gb) {
    out.push({ rank: 3, sev: 'bad', key: 'bemem', svc: 'backend', text: `后端占用 ${fmtMem(be.mem_gb)}`, sub: `超过上限 ${fmtGb(g.max_backend_gb)} GB` });
  }
  const bh = st.backend;
  // 必备数据（SYST 等）启动入库的结论（ADR-110）：没全部入库，站点不算起好。老后端、老代理不报这一格（空串）：当不知道，不显示也不报红。
  const essFailed = !!(be && be.state === 'ok' && bh && bh.essential_verdict === 'failed');
  if (be && be.state === 'ok' && bh) {
    const secs = bh.degraded_sections || [];
    const closureBad = bh.mdb_closure_status && bh.mdb_closure_status !== 'ok';
    // 降级只是因为必备数据没入库时，不另列一条说不出缘由的「后端降级」：下面那条红的已经说清了。
    const onlyEssential = essFailed && !closureBad && !secs.length;
    if (((bh.status && bh.status !== 'ok') || secs.length) && !onlyEssential) {
      const why = closureBad ? '找不到工程目录' : (secs[0] || bh.status);
      out.push({ rank: 5, sev: 'warn', key: 'degraded', svc: 'backend', why, text: `后端降级 · ${why}`, sub: secs.length ? '降级项：' + secs.join('、') : '',
        act: { label: '看后端设置', run: () => openServiceConfig('backend') } });
    }
  }
  if (essFailed) {
    const c = bh.essential_counts;
    out.push({ rank: 4, sev: 'warn', key: 'essential', svc: 'backend', why: bh.essential_reason || '后端没有给出原因',
      text: `必备数据部分入库失败（已跳过） · ${bh.essential_reason || '后端没有给出原因'}`,
      sub: (c && c.total > 0 ? `${c.total} 个库里到了 ${c.reached} 个。` : '') + '已记录到后端日志（logs/batch-failures-*.jsonl），不影响后续部署。修好原因后到「项目管理」页点重新初始化，或重启后端',
      act: { label: '去项目管理', run: () => switchView('project') } });
  }
  if (be && be.state === 'ok' && bh && bh.room_status === 'blocked') {
    const detail = bh.room_error || (bh.room_problems && bh.room_problems[0]) || '请先重新初始化房间模型';
    out.push({ rank: 4, sev: 'bad', key: 'room-blocked', svc: 'backend', text: `房间模型未通过 · ${detail}`, sub: '生成模型之前要先重新初始化房间模型', act: { label: '重新初始化房间模型', run: () => confirmRebuildRooms() } });
  } else if (be && be.state === 'ok' && bh && bh.room_status === 'degraded') {
    const detail = (bh.room_problems && bh.room_problems[0]) || bh.room_error || (bh.room_owed_dbnums ? `还欠 ${bh.room_owed_dbnums} 个库` : '房间数据有缺口');
    out.push({ rank: 5, sev: 'warn', key: 'room-degraded', svc: 'backend', text: `房间模型有缺口 · ${detail}`, sub: '可以重新初始化，或在生成模型时确认忽略缺口', act: { label: '重新初始化房间模型', run: () => confirmRebuildRooms() } });
  }
  const fails = recentFails(st.jobs_summary);
  const dc = st.jobs_summary && st.jobs_summary.done_24h;
  const failN = Math.max(fails.length, (dc && dc.failed) || 0);
  if (failN > 0) {
    out.push({ rank: 6, sev: 'bad', key: 'fails', text: `后端任务近 24 小时失败 ${failN} 次`, sub: (fails[0] && fails[0].message) || '',
      act: { label: '看增量任务', run: () => switchView('queue') } });
  }
  if (live) {
    for (const s of enabledSvcs(st)) {
      const ms = s.state === 'waiting' && !svcActing(s, job) ? waitingMs(s) : 0;
      if (ms > 180000) out.push({ rank: 7, sev: 'warn', key: 'wait:' + s.name, svc: s.name, text: `${svcTitle(s)} 等了 ${fmtDur(ms)}${reasonPhrase(s) ? ' · ' + reasonPhrase(s) : ''}`, sub: s.next || '' });
    }
    if (doctorFinding) {
      const id = doctorFinding.jobId;
      out.push({ rank: 8, sev: 'warn', key: 'doctor', text: `自检有 ${doctorFinding.n} 项没过`, sub: '按自检的结论，现在不能启动', act: { label: '看自检结果', run: () => showJob(id) } });
    }
  }
  const drift = st.drift || [];
  if (drift.length) {
    out.push({ rank: 9, sev: 'warn', key: 'drift', text: `两边配置不一致 ${drift.length} 项`, sub: drift.map(d => d.key).join('、'), act: { label: '看后端设置', run: () => openServiceConfig('backend') } });
  }
  out.sort((a, b) => (a.sev === b.sev ? a.rank - b.rank : (a.sev === 'bad' ? -1 : 1)));
  return out;
}

function deriveOverall(st, problems) {
  const en = enabledSvcs(st);
  const okN = en.filter(s => s.state === 'ok').length;
  const count = `${okN}/${en.length}`;
  if (st.stack && st.stack.config_valid === false) return { key: 'badconfig', word: '配置不合法', icon: 'x', tone: 'bad', count: '' };
  if (st.stack && st.stack.first_run) return { key: 'unconfigured', word: '未配置', icon: 'dashed', tone: '', count: '' };
  const job = activeJob(st);
  const lockCmd = !job
    ? (st.lock && st.lock.held ? String(st.lock.command || '') : String((st.stack && st.stack.lock_command) || ''))
    : '';
  if ((job && ['up', 'start', 'restart'].includes(job.kind)) || /(^|\W)up(\W|$)/.test(lockCmd)) return { key: 'starting', word: '启动中', icon: '', tone: 'busy', count };
  if ((job && ['down', 'stop'].includes(job.kind)) || /(^|\W)down(\W|$)/.test(lockCmd)) return { key: 'stopping', word: '停止中', icon: '', tone: 'busy', count };
  if (!en.some(hasProc)) return { key: 'stopped', word: '已停止', icon: 'square', tone: 'off', count };
  const red = problems.some(p => p.sev === 'bad');
  const degraded = problems.some(p => p.key === 'degraded' || p.key === 'room-degraded' || p.key === 'essential');
  if (en.length && okN === en.length && !degraded && !red) return { key: 'ok', word: '全部正常', icon: 'check', tone: 'ok', count };
  return { key: 'partial', word: '部分异常', icon: red ? 'x' : 'alert', tone: red ? 'bad' : 'warn', count };
}
// 站点叫什么：站点名就是工程名（Spec 042，和代理给的站点清单一个口径），还没有工程名时才用 [stack] name
function siteNameOf(st) {
  return (st.project && st.project.name) || (st.stack && st.stack.name) || '';
}
function siteInfo(o, st) {
  const health = o.key === 'ok' ? 'ok' : o.key === 'partial' ? (o.tone === 'bad' ? 'bad' : 'warn')
    : o.key === 'badconfig' ? 'bad' : o.key === 'stopped' ? 'stopped' : (o.key === 'starting' || o.key === 'stopping') ? 'busy' : 'idle';
  const word = (o.key === 'ok' || o.key === 'partial') ? o.count : o.word;
  const name = siteNameOf(st);
  return { health, word, full: o.word + (o.count ? ' ' + o.count : ''), name };
}

// =========================================================================
// 画
// =========================================================================
let curProblems = [];
let activeSiteInfo = null;

function svcIcon(name) {
  const paths = {
    database: '<ellipse cx="12" cy="5" rx="8" ry="3"/><path d="M4 5v14c0 1.66 3.58 3 8 3s8-1.34 8-3V5M4 12c0 1.66 3.58 3 8 3s8-1.34 8-3"/>',
    backend: '<rect x="3" y="3" width="18" height="8" rx="2"/><rect x="3" y="13" width="18" height="8" rx="2"/><path d="M7 7h.01M7 17h.01"/>',
    rs_server: '<rect x="9" y="2" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="16" y="16" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3M12 12V8"/>',
    frontend: '<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/>'
  };
  return `<svg class="ico" viewBox="0 0 24 24" aria-hidden="true">${paths[name] || '<rect x="4" y="4" width="16" height="16" rx="2"/>'}</svg>`;
}
function flagHtml(text, tone) {
  return tone ? `<span class="flag ${tone}">${icon(tone === 'bad' ? 'x' : 'alert', 'sm')}${esc(text)}</span>` : esc(text);
}
function kpiTone(id, tone) {
  const c = byId(id), cls = 'kpi-card' + (tone ? ' ' + tone : '');
  if (c.className !== cls) c.className = cls;
}
// why：置灰时停上去看到的原因；给了它，置灰的链接也接鼠标和键盘焦点（点击由 aria-disabled 拦掉）。
function setLink(id, url, why) {
  const a = byId(id);
  const safe = safeUrl(url);
  if (safe) {
    if (a.getAttribute('href') !== safe) a.setAttribute('href', safe);
    a.classList.remove('off', 'why');
    a.removeAttribute('aria-disabled');
    a.removeAttribute('tabindex');
    setTip(a, safe);
  } else {
    a.setAttribute('href', '#');
    a.classList.add('off');
    a.classList.toggle('why', !!why);
    a.setAttribute('aria-disabled', 'true');
    if (why) a.removeAttribute('tabindex'); else a.setAttribute('tabindex', '-1');
    setTip(a, why || '');
  }
}
function rsServerDownReason(rs) {
  if (!rs) return 'rs-server 没在跑';
  return rs.state === 'stopped' ? 'rs-server 没在跑'
    : rs.state === 'bad' ? `rs-server 异常（${reasonPhrase(rs)}）`
    : rs.reason_code === 'waiting_storage_version' ? 'rs-server 在等库版本一致'
    : 'rs-server 还没起好';
}
function hostPortUrl(port) {
  try {
    const base = activeBase || location.origin || `${location.protocol}//${location.hostname}`;
    const u = new URL(base);
    return safeUrl(`${u.protocol}//${u.hostname}:${port}/`);
  } catch (_) {
    return '';
  }
}
function serviceWebUrl(s, st) {
  if (!s) return '';
  const urls = (st && st.urls) || {};
  if (s.name === 'rs_server') return safeUrl(urls.rs_server) || (s.port ? hostPortUrl(s.port) : '');
  if (s.name === 'frontend') return safeUrl(urls.frontend) || hostPortUrl(s.port || 3100);
  if (s.name === 'backend') return safeUrl(urls.backend) || (s.port ? hostPortUrl(s.port) : '');
  return '';
}
// plant-ui 网页版：启用了 rs-server 的站点用它根路径上那份（和它的接口同源，提资能用），它没起好时置灰并说原因；
// 这时后端根路径另列为「后端界面」（后端自带的 plant-ui 和配置向导）。没启用 rs-server 的站点还是后端自带的那份。
function plantUiLinks(st) {
  const urls = (st && st.urls) || {};
  const rs = ((st && st.services) || []).find(s => s.name === 'rs_server');
  if (!rs || rs.enabled === false || rs.state === 'disabled' || !safeUrl(urls.rs_server)) return { plantUi: urls.backend || '', why: '', backend: '' };
  const backend = urls.backend || '';
  if (rs.state === 'ok') return { plantUi: urls.rs_server, why: '', backend };
  return { plantUi: '', why: `${rsServerDownReason(rs)}，起好后才能打开 plant-ui 网页版。后端自带的 plant-ui 在「后端界面」里。`, backend };
}
function fmtShortTime(s) {
  const t = parseTs(s);
  if (isNaN(t)) return '';
  const d = new Date(t), hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  return d.toDateString() === new Date().toDateString() ? hm : `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${hm}`;
}
function runAct(act) {
  if (!act) return;
  if (act.href) {
    const u = safeUrl(act.href);
    if (u) window.open(u, '_blank', 'noopener,noreferrer');
    else toast('链接地址不安全或无效', 'bad');
  } else if (act.run) {
    act.run();
  }
}
function runProblemAct(i) { runAct((curProblems[i] || {}).act); }

function heroSet(o) {
  const ic = byId('hero-icon');
  const cls = 'hero-icon' + (o.tone ? ' ' + o.tone : '');
  const html = o.tone === 'busy' ? '<span class="spin"></span>' : icon(o.icon || 'dashed');
  if (ic.className !== cls) ic.className = cls;
  if (ic._h !== html) { ic.innerHTML = html; ic._h = html; }
  setText('hero-title', o.word);
  setText('hero-count', o.count || '');
}
function heroFix(act, off, tip) {
  const b = byId('hero-fix-btn');
  if (!act) { b.classList.add('hidden'); b.onclick = null; return; }
  const hrefSafe = act.href ? safeUrl(act.href) : '';
  if (act.href && !hrefSafe) { b.classList.add('hidden'); b.onclick = null; return; }
  b.classList.remove('hidden');
  const html = esc(act.label) + (hrefSafe ? icon('ext', 'sm') : '');
  if (b._h !== html) { b.innerHTML = html; b._h = html; }
  b.onclick = () => runAct(act);
  setOff('hero-fix-btn', !!off, tip || '');
}

function renderAll() {
  renderConn();
  renderStatus(lastStatus);
}

function renderStatus(st) {
  const cs = connState();
  if (!st) { renderEmpty(cs); Tip.sync(); Pop.sync(); return; }
  const down = cs === 'error' || cs === 'token';
  const trend = diskTrend();
  const problems = deriveProblems(st, trend, true);
  curProblems = problems;
  const o = down ? { key: cs, word: cs === 'token' ? '需要访问令牌' : '拿不到状态', icon: cs === 'token' ? 'key' : 'x', tone: cs === 'token' ? 'warn' : 'bad', count: '' }
    : deriveOverall(st, problems);
  activeSiteInfo = down ? null : siteInfo(o, st);
  const job = activeJob(st);
  const extLock = !job && st.lock && st.lock.held ? st.lock : null;
  const busyTip = job ? `正在跑：${jobLabel(job)}`
    : extLock ? `另一个 ${extLock.command || '命令'} 在跑（进程号 ${extLock.pid || '—'}${extLock.since ? '，起于 ' + fmtDateTime(extLock.since) : ''}）` : '';
  const wd = hasWatchdogCap() && st.watchdog ? st.watchdog : null;
  const ctx = { cs, down, o, problems, trend, job, extLock, busyTip, busy: !!(job || extLock), wd, bh: st.backend || null };
  document.querySelectorAll('#kpi-grid .skel').forEach(e => e.classList.remove('skel'));
  renderTop(st);
  renderHero(st, ctx);
  renderSubRow(st, ctx);
  renderJobBanner(job);
  renderKpis(st, ctx);
  renderQueue(st, ctx);
  renderServices(st, ctx);
  renderRoom(st);
  syncRoomGate();
  syncRoomsView();
  renderFooter(st);
  renderFleetSidebar();
  Tip.sync();
  Pop.sync();
}

function renderEmpty(cs) {
  const loading = cs === 'loading';
  const o = cs === 'error' ? { word: '拿不到状态', icon: 'x', tone: 'bad' }
    : cs === 'token' ? { word: '需要访问令牌', icon: 'key', tone: 'warn' }
    : { word: '正在读取状态', icon: 'dashed', tone: '' };
  activeSiteInfo = null;
  curProblems = [];
  heroSet(o);
  setHidden('hero-problem', true);
  heroFix(null);
  setHidden('hero-more', true);
  for (const id of ['btn-up', 'btn-down', 'btn-doctor', 'btn-open-web']) setOff(id, true, loading ? '' : '现在拿不到状态');
  byId('btn-up').classList.remove('primary');
  setOff('queue-toggle', true, '');
  byId('queue-switch').classList.remove('on');
  byId('queue-toggle').setAttribute('aria-checked', 'false');
  setText('queue-desc', '—');
  renderWatchdogToggle(watchdogToggleView(agentInfo, null, cs, !!getActiveToken()));
  setHtml('hero-chips', '');
  setLink('link-web', '');
  setLink('link-api', '');
  setLink('link-be', '');
  byId('link-be').classList.add('hidden');
  renderJobBanner(null);
  renderQueue(null, { down: !loading });
  setTip(byId('kpi-job-unit'), '');
  for (const k of ['svc', 'job', 'disk', 'mem']) {
    byId(`kpi-${k}-val`).classList.toggle('skel', loading);
    setText(`kpi-${k}-val`, loading ? '00.0' : '—');
    setText(`kpi-${k}-unit`, '');
    setHtml(`kpi-${k}-f1`, '');
    setHtml(`kpi-${k}-f2`, '');
    kpiTone('kpi-' + k, '');
  }
  for (const id of ['kpi-svc-ticks', 'kpi-job-ticks', 'kpi-disk-bar', 'kpi-mem-bar']) setHtml(id, '');
  for (const id of ['kpi-job-hint', 'kpi-disk-hint', 'kpi-mem-hint']) setText(id, '');
  setText('kpi-disk-label', '磁盘');
  const tbody = byId('services-tbody');
  const html = loading
    ? '<tr><td colspan="8"><span class="skel skel-bar"></span></td></tr>'.repeat(4)
    : '<tr><td colspan="8" class="empty-cell">还没有拿到过这台服务器的状态</td></tr>';
  if (tbody._h !== html) { tbody.innerHTML = html; tbody._h = html; }
  renderRoom(null);
  syncRoomGate();
  syncRoomsView();
  setText('top-host', activeBase ? hostOf(activeBase) : location.host);
  setHidden('top-proj', true);
  setText('foot-left', '运行目录 —');
  setText('foot-right', '');
  renderFleetSidebar();
}

function roomWord(status) {
  return { ready: '已就绪', loading: '初始化中', degraded: '有缺口', blocked: '未通过', unsupported: '不支持', disabled: '已关闭' }[status] || '未知';
}
function roomPhaseWord(phase) {
  return { 'startup-pending': '等待启动', 'spatial-tree': '空间树', clear: '清理旧数据', 'source-snapshot': '读取房间数据', 'panel-generate': '重新生成面板', 'mesh-warm': '预热网格', 'edge-recompute': '重算房间关系' }[phase] || phase || '';
}
// 下面这一组 room* 函数和桌面版 deploy-dash/src/model.rs 里的 room_view 一组是同一套判断、同一套话，改一边要改另一边。
// 后端重启后的补齐正在做：回执还是那一次的结局，补齐那一节开了张、还没有结果。
function roomReinitCompleting(r) {
  return !!r && (r.state === 'interrupted' || r.state === 'failed') && !!r.startup_action && !r.startup_error && r.startup_duration_ms == null;
}
// 房间这边此刻在忙：模型在装载、逐库重算在飞，或一趟重新初始化（含后端重启后的补齐）还没收尾。
// 忙的时候不管 room_status 写的是什么，都按「初始化中」显示、挡住生成模型。
function roomBusy(b) {
  if (!b) return false;
  const r = b.room_reinit;
  return b.room_status === 'loading' || !!b.room_edge_recompute_in_flight || (!!r && (r.state === 'running' || roomReinitCompleting(r)));
}
function roomNum(n) {
  return String(Math.floor(Number(n) || 0)).replace(/\B(?=(\d{3})+$)/g, ',');
}
// 回执里的时刻（2026-11-18T15:01:21.489+08:00）写成「11-18 15:01」：按后端所在机器的钟，不换时区。认不出来就原样。
function roomClock(at) {
  const s = String(at || '');
  const ok = /^[\x00-\x7f]{16}/.test(s) && s[4] === '-' && s[7] === '-' && s[10] === 'T' && s[13] === ':';
  return ok ? `${s.slice(5, 10)} ${s.slice(11, 16)}` : s;
}
// 「2 小时 14 分」「3 分 20 秒」「45 秒」「1 天 3 小时」。
function roomDur(ms) {
  const s = Math.floor((Number(ms) || 0) / 1000);
  if (s >= 86400) return `${Math.floor(s / 86400)} 天 ${Math.floor(s % 86400 / 3600)} 小时`;
  if (s >= 3600) return `${Math.floor(s / 3600)} 小时 ${Math.floor(s % 3600 / 60)} 分`;
  if (s >= 60) return `${Math.floor(s / 60)} 分 ${s % 60} 秒`;
  return `${s} 秒`;
}
function roomTook(prefix, ms) {
  return ms < 1000 ? `${prefix}不到 1 秒` : `${prefix} ${roomDur(ms)}`;
}
// 阶段后面跟的进度：「24 / 29 个库」。这一阶段不报数（或还没有总数）是空串。
function roomProgressText(phase, done, total) {
  const unit = (phase === 'source-snapshot' || phase === 'edge-recompute') ? '个库' : phase === 'panel-generate' ? '块' : phase === 'mesh-warm' ? '个网格' : '';
  return total > 0 && unit ? `${done} / ${total} ${unit}` : '';
}
// 任务结果和卡片里的一句：「215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒」。读不到的那一项不写。
function roomReinitResult(r) {
  const parts = [];
  if (r.rooms != null) parts.push(`${roomNum(r.rooms)} 间房`);
  if (r.panels != null) parts.push(`${roomNum(r.panels)} 块面板`);
  if (r.startup_action === 'finish-only') parts.push('逐库重算在中断前已做完');
  else if (r.libraries != null) parts.push(`重算 ${r.libraries} 个库`);
  if (r.state === 'completed_at_startup' && r.startup_duration_ms != null) parts.push(roomTook('重启后补齐用时', r.startup_duration_ms));
  else if (r.duration_ms != null) parts.push(roomTook('用时', r.duration_ms));
  return parts.join('、');
}
// 回执的标题行。
function roomReinitHeadline(r) {
  const result = roomReinitResult(r);
  const withResult = head => (result ? `${head}，${result}` : head);
  const state = r.state || '';
  if (state === 'running') return `重新初始化进行中（${roomClock(r.started_at)} 开始）`;
  if (state === 'succeeded') return withResult(`上次重新初始化：${roomClock(r.finished_at)} 完成`);
  if (state === 'completed_at_startup') return withResult(`上次重新初始化：中途被中断，后端重启后已补齐（${roomClock(r.finished_at)} 完成）`);
  if (state !== 'failed' && state !== 'interrupted') return `上次重新初始化：${state}`;
  const what = state === 'failed' ? '失败' : '被中断';
  const started = roomClock(r.started_at);
  if (roomReinitCompleting(r)) return `上次重新初始化${what}（${started} 开始），后端重启后正在补齐`;
  // 被中断的那一趟停在哪一步说不准：回执是重启后从库里读回的，库里只记到清理那一笔
  const stage = roomPhaseWord(r.stage || '');
  if (state !== 'failed' || !stage || r.stage === 'done') return `上次重新初始化${what}（${started} 开始）`;
  return `上次重新初始化${what}（${started} 开始，停在「${stage}」）`;
}
// 回执没做完时该怎么办；做完了、还在做、正在补齐都没有要说的（空串）。
function roomReinitHint(r) {
  if ((r.state !== 'failed' && r.state !== 'interrupted') || roomReinitCompleting(r)) return '';
  if (r.startup_error) return `后端重启后的补齐没做成：${r.startup_error}。房间数据还没补齐，请再执行一次「重新初始化房间模型」。`;
  if (!r.cleared) return '这一次在清掉旧数据之前就停了，原有的房间数据没有动。';
  if (r.state === 'failed') return '房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。';
  return '房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。';
}
// 0 间房时的第一行：三个数。
function roomFunnelText(f, rule) {
  const noun = (rule && rule.room_noun) || '';
  const head = noun ? `候选 ${noun} 节点` : '候选节点';
  return `${head} ${roomNum(f.candidates)} 个 → 名称含关键字 ${roomNum(f.keyword_hits)} 个 → 房间号合规 ${roomNum(f.compliant)} 个`;
}
// 0 间房时的第二行：现行规则（节点类型、关键字、命名规则、层级）。
function roomRuleText(r) {
  const parts = [];
  if (r.room_noun) parts.push(`节点类型 ${r.room_noun}`);
  if (r.key_words && r.key_words.length) parts.push(`名称含 ${r.key_words.join(' 或 ')}`);
  if (r.name_rule_text) parts.push(r.name_rule_text);
  if (r.panel_depth > 0) parts.push(`面板取房间节点下第 ${r.panel_depth} 层`);
  return `现行规则：${parts.join('；')}`;
}
// 房间卡片要显示的几行：tone 色调（ok / busy / bad / warn / off）、badge 状态词、headline、counts、
// phase（进行中时的「当前阶段：…」）、error（未通过 / 有缺口 / 不支持 / 已关闭时的原因）、empty（0 间房时的说明：三个数一行、
// 现行规则一行）、receipt（最近一次回执：标题一行，清理 / 重新生成 / 重算各一行，没做成的再加一行原因）、
// hint（回执没做完时该怎么办）、hintBad（提示用红色还是黄色）。
function roomView(b) {
  const status = b.room_status || '';
  const busy = roomBusy(b);
  const rooms = b.room_rooms || 0;
  // 0 间房要说原因（不能只写「就绪 0 间房」）；老后端不报三个数，说不了，照原样显示
  const empty = !busy && rooms === 0 && (status === 'ready' || status === 'degraded') && !!b.room_funnel;
  let tone = 'busy', badge = '初始化中';
  if (!busy && empty && status === 'ready') {
    tone = 'off';
    badge = '无房间';
  } else if (!busy) {
    tone = status === 'ready' ? 'ok' : status === 'blocked' ? 'bad' : (status === 'degraded' || status === 'unsupported') ? 'warn' : 'off';
    badge = roomWord(status);
  }
  const phaseKey = b.room_edge_recompute_in_flight ? 'edge-recompute' : (b.room_phase || '');
  const phaseWord = roomPhaseWord(phaseKey);
  const done = b.room_progress_done || 0, total = b.room_progress_total || 0;
  const progress = roomProgressText(phaseKey, done, total);
  let headline = status === 'ready' ? `就绪 ${rooms} 间房` : roomWord(status);
  if (busy) headline = !phaseWord ? '初始化中' : !progress ? `初始化中 · ${phaseWord}` : `初始化中 · ${phaseWord} ${done} / ${total}`;
  else if (empty) headline = '没有符合规则的房间';
  const phase = (!busy || !phaseWord) ? '' : !progress ? `当前阶段：${phaseWord}` : `当前阶段：${phaseWord}，${progress}`;
  let error = (status === 'blocked' || status === 'degraded' || status === 'unsupported' || status === 'disabled') ? (b.room_error || (b.room_problems && b.room_problems[0]) || '') : '';
  const emptyLines = [];
  if (empty) {
    emptyLines.push(roomFunnelText(b.room_funnel, b.room_rule));
    if (b.room_rule) emptyLines.push(roomRuleText(b.room_rule));
  }
  const receipt = [];
  let hint = '', hintBad = false;
  const r = b.room_reinit;
  if (r) {
    receipt.push(roomReinitHeadline(r));
    if (r.clear) receipt.push(`清理：${r.clear}`);
    if (r.generate) receipt.push(`重新生成：${r.generate}`);
    if (r.recompute) receipt.push(`重算：${r.recompute}`);
    if ((r.state === 'failed' || r.state === 'interrupted') && r.error) {
      // 未通过时的原因往往就是回执那一句的后半截：说的是一回事就只留回执那句
      if (error && r.error.includes(error)) error = '';
      receipt.push(`原因：${r.error}`);
    }
    hint = roomReinitHint(r);
    hintBad = r.state === 'failed';
  }
  const counts = `${rooms} 间房 · ${b.room_panels_ready || 0}/${b.room_panels_total || 0} 块面板`;
  return { tone, badge, headline, counts, phase, error, empty: emptyLines, receipt, hint, hintBad };
}
function setRoomLines(id, lines) {
  setText(id, lines.join('\n'));
  setHidden(id, !lines.length);
}
function renderRoom(st) {
  const b = st && st.backend;
  const status = (b && b.room_status) || '';
  const badge = byId('room-badge');
  const err = byId('room-error');
  const hint = byId('room-hint');
  if (!status) {
    badge.className = 'st-pill off';
    badge.textContent = '未知';
    setText('room-counts', '');
    setText('room-line', st ? '健康接口没有房间模型状态' : '还没有房间模型状态');
    setText('room-phase', '');
    err.textContent = '';
    err.className = 'room-err';
    setRoomLines('room-empty', []);
    setRoomLines('room-receipt', []);
    hint.textContent = '';
    hint.className = 'room-err hidden';
    setOff('btn-room-rebuild', true, st ? '后端没有报告房间模型' : '');
    return;
  }
  const v = roomView(b);
  badge.className = 'st-pill ' + v.tone;
  badge.textContent = v.badge;
  setText('room-counts', v.counts);
  setText('room-line', v.headline);
  setText('room-phase', v.phase);
  err.textContent = v.error;
  err.className = 'room-err' + (status === 'degraded' ? ' warn' : status === 'disabled' ? ' off' : '');
  setRoomLines('room-empty', v.empty);
  setRoomLines('room-receipt', v.receipt);
  hint.textContent = v.hint;
  hint.className = 'room-err' + (v.hintBad ? '' : ' warn') + (v.hint ? '' : ' hidden');
  const up = (st.services || []).some(s => s.name === 'backend' && s.state === 'ok');
  const busy = !!activeJob(st);
  // 别处（另一个面板、命令行）发起的一趟还在做：再点后端也不收
  const running = !!(b.room_reinit && b.room_reinit.state === 'running');
  const never = status === 'disabled' ? '房间已关闭，在「设置 → 后端 → 房间」里可以打开' : status === 'unsupported' ? '这个后端不支持房间计算' : '';
  setOff('btn-room-rebuild', !!never || !up || busy || running, never || (!up ? '后端没在跑' : busy ? '有任务在跑' : running ? '重新初始化正在进行，做完才能再点' : ''));
}
function renderTop(st) {
  const name = curSite || siteNameOf(st);
  const host = byId('top-host');
  setText('top-host', name || (activeBase ? hostOf(activeBase) : location.host));
  setTip(host, `站点 ${name || '—'}\n${activeBase || location.origin}`);
  const p = st.project, pill = byId('top-proj');
  if (p && p.name) {
    pill.classList.remove('hidden');
    setText('top-proj', p.name);
    setTip(pill, [`工程 ${p.name}`, p.code ? `代号 ${p.code}` : '', p.mdb ? `MDB ${p.mdb}` : '', p.e3d_version ? `E3D ${p.e3d_version}` : '', p.e3d_root || ''].filter(Boolean).join('\n'));
  } else {
    pill.classList.add('hidden');
  }
}

function renderHero(st, ctx) {
  const o = ctx.o;
  heroSet(o);
  const top = o.key === 'partial' ? ctx.problems[0] : null;
  const prob = byId('hero-problem');
  const ptext = top ? top.text : '';
  const pcls = 'hero-problem' + (top ? ' ' + top.sev : '') + (ptext ? '' : ' hidden');
  if (prob.className !== pcls) prob.className = pcls;
  if (prob.textContent !== ptext) prob.textContent = ptext;
  setTip(prob, top && top.sub ? top.sub : '');
  const moreN = o.key === 'partial' ? ctx.problems.length - 1 : 0;
  setHidden('hero-more', !(moreN > 0));
  if (moreN > 0) setText('hero-more', `另 ${moreN} 项`);

  let act = null, actOff = false, actTip = '';
  if (o.key === 'unconfigured') act = { label: '开始配置…', run: () => openSiteModal() };
  else if (o.key === 'badconfig') act = { label: '改配置…', run: () => switchView('config') };
  else if (top && top.act) {
    act = top.act;
    if (ctx.busy && !act.href) { actOff = true; actTip = ctx.busyTip; }
  }
  heroFix(act, actOff, actTip);

  const anyProc = enabledSvcs(st).some(hasProc);
  let upOff = false, upTip = '', downOff = false, downTip = '', docOff = false, docTip = '';
  if (ctx.down) { upOff = downOff = docOff = true; upTip = downTip = docTip = '现在拿不到状态'; }
  else if (ctx.busy) {
    upOff = downOff = docOff = true; upTip = downTip = docTip = ctx.busyTip;
    if (o.key === 'starting' && ctx.job) downTip = '启动任务不能中途取消';
  }
  else if (o.key === 'unconfigured') { upOff = downOff = true; upTip = downTip = '先完成配置'; }
  else if (o.key === 'badconfig') { upOff = true; upTip = '配置不合法，先改配置'; downOff = !anyProc; downTip = anyProc ? '' : '已经都停了'; }
  else if (o.key === 'stopped') { downOff = true; downTip = '已经都停了'; }
  else if (o.key === 'ok') { upOff = true; upTip = '都在运行'; }
  else { downOff = !anyProc; downTip = anyProc ? '' : '已经都停了'; }
  setOff('btn-up', upOff, upTip);
  setOff('btn-down', downOff, downTip);
  setOff('btn-doctor', docOff, docTip || '检查配置和运行环境，看现在能不能启动');
  byId('btn-up').classList.toggle('primary', o.key === 'stopped' && !upOff);
  const fe = (st.services || []).find(s => s.name === 'frontend');
  const feOk = !!(fe && fe.state === 'ok') && !ctx.down;
  setOff('btn-open-web', !feOk, feOk ? ((st.urls && safeUrl(st.urls.frontend)) || '') : '前端没在跑');
}

function renderSubRow(st, ctx) {
  const bh = st.backend, tog = byId('queue-toggle'), sw = byId('queue-switch');
  if (!bh || ctx.down) {
    sw.classList.remove('on');
    tog.setAttribute('aria-checked', 'false');
    setOff('queue-toggle', true, ctx.down ? '现在拿不到状态' : backendNoDb(st) ? '后端连不上数据库，现在改不了' : backendUnresponsive(st) ? '后端健康检查未响应，现在改不了' : '后端没在跑，现在改不了');
    setText('queue-desc', '—');
  } else {
    const on = !bh.queue_paused;
    sw.classList.toggle('on', on);
    tog.setAttribute('aria-checked', on ? 'true' : 'false');
    setOff('queue-toggle', false, on ? '开着：队列正常出队。点一下暂停。' : '已暂停：排队的任务先不跑。点一下恢复。');
    setText('queue-desc', on ? '开' : '已暂停');
  }
  const chips = [];
  const drift = st.drift || [];
  if (drift.length) chips.push(`<button type="button" class="chip warn" data-chip="drift" aria-haspopup="true" aria-expanded="false">${icon('alert', 'sm')}配置不一致 ${drift.length}</button>`);
  if (doctorFinding) chips.push(`<button type="button" class="chip warn" data-chip="doctor" data-job="${Number(doctorFinding.jobId)}">${icon('alert', 'sm')}自检 ${doctorFinding.n} 项</button>`);
  if (recentNotices.length) chips.push(`<button type="button" class="chip" data-chip="notices" aria-haspopup="true" aria-expanded="false">${icon('info', 'sm')}通知 ${recentNotices.length}</button>`);
  if (ctx.extLock) chips.push(`<span class="chip" tabindex="0" data-tip="${esc(ctx.busyTip + '\n等它结束后才能启停。')}">${icon('clock', 'sm')}另一个 ${esc(ctx.extLock.command || '命令')} 在跑</span>`);
  setHtml('hero-chips', chips.join(''));
  setLink('link-web', st.urls && st.urls.frontend);
  const pui = plantUiLinks(st);
  setLink('link-api', pui.plantUi, pui.why);
  setLink('link-be', pui.backend);
  byId('link-be').classList.toggle('hidden', !pui.backend);
}
function openDriftList(anchor) {
  const drift = (lastStatus && lastStatus.drift) || [];
  const rows = drift.map(d => `<div class="pop-row warn">${icon('alert', 'sm')}<span class="pop-row-text">${esc(d.key)}<span class="pop-row-sub">应当是 ${esc(d.want)}，现在是 ${esc(d.have)}</span></span></div>`).join('');
  Pop.open(anchor, `<div class="pop-title">面板配置和后端配置有 ${drift.length} 项不一致</div>${rows}<div class="pop-sep"></div><button type="button" class="pop-item" data-pop-act="config" data-svc="backend">${icon('gear')}去后端设置</button>`, {});
}
function openProblemList(anchor) {
  const rows = curProblems.map((p, i) => `<div class="pop-row ${p.sev}">${icon(p.sev === 'bad' ? 'x' : 'alert', 'sm')}`
    + `<span class="pop-row-text">${esc(p.text)}${p.sub ? `<span class="pop-row-sub">${esc(p.sub)}</span>` : ''}</span>`
    + (p.act ? `<button type="button" class="btn-sm" data-pop-close data-pop-act="problem" data-idx="${i}">${esc(p.act.label)}${p.act.href ? icon('ext', 'sm') : ''}</button>` : '')
    + '</div>').join('');
  Pop.open(anchor, `<div class="pop-title">现在有 ${curProblems.length} 个问题</div>${rows}`, {});
}
function openNoticeList(anchor) {
  const rows = recentNotices.slice().reverse().slice(0, 20).map(n => {
    const sev = n.kind === 'error' ? 'bad' : n.kind === 'warning' ? 'warn' : '';
    const ic = n.kind === 'error' ? 'x' : n.kind === 'warning' ? 'alert' : n.kind === 'success' ? 'check' : 'info';
    return `<div class="pop-row ${sev}">${icon(ic, 'sm')}<span class="pop-row-text">${esc(fmtShortTime(n.at))}　${esc(n.title || '')}`
      + (n.message ? `<span class="pop-row-sub">${esc(n.message)}</span>` : '') + '</span></div>';
  }).join('') || '<div class="pop-row"><span class="pop-row-text">暂无通知</span></div>';
  Pop.open(anchor, `<div class="pop-title">最近通知（${recentNotices.length}）</div>${rows}`, {});
}

function renderJobBanner(job) {
  setHidden('job-banner', !job);
  if (!job) return;
  setText('job-title', jobLabel(job));
  const p = job.progress, hasBar = !!(p && p.total > 0);
  let detail = job.state === 'queued' ? '排队中' : cjkSpace(job.message || '');
  if (hasBar) detail = `${p.done}/${p.total}${p.step ? ' · ' + p.step : ''}`;
  setText('job-detail', detail);
  setHidden('job-bar', !hasBar);
  if (hasBar) byId('job-bar-fill').style.width = Math.round(Math.min(1, p.done / p.total) * 100) + '%';
  const t0 = parseTs(job.started_at);
  setText('job-elapsed', isNaN(t0) ? '' : '用时 ' + fmtSpan(srvNow() - t0));
  const who = jobWho(job);
  setTip(byId('job-banner'), who ? `发起：${who}` : '');
}
function cjkSpace(s) {
  return String(s == null ? '' : s).replace(/([\u4e00-\u9fff])([A-Za-z0-9])/g, '$1 $2').replace(/([A-Za-z0-9])([\u4e00-\u9fff])/g, '$1 $2');
}
function jobLabel(j) { return cjkSpace((j && (j.label || JOB_NAME[j.kind] || j.kind)) || ''); }
function jobWho(j) {
  return j && j.by && !/^[（(]/.test(j.by) ? j.by : '';
}

function renderKpis(st, ctx) {
  const o = ctx.o, g = st.guard || {};
  const unconf = o.key === 'unconfigured';
  const en = enabledSvcs(st);
  const okN = en.filter(s => s.state === 'ok').length;

  setText('kpi-svc-val', unconf ? '—' : `${okN} / ${en.length}`);
  setText('kpi-svc-unit', unconf ? '' : '正常');
  const names = new Set(en.map(s => s.name));
  setHtml('kpi-svc-ticks', ticksHtml(tickCells(p => {
    let w = '';
    for (const n in p.s) if (names.has(n) && (!w || SEV[p.s[n]] > SEV[w])) w = p.s[n];
    return w;
  })));
  setTip(byId('kpi-svc-ticks'), TICK_TIP);
  const acting = en.filter(s => svcActing(s, ctx.job));
  const idle = s => !acting.includes(s);
  const badSvc = en.filter(s => s.state === 'bad' && idle(s)), waitSvc = en.filter(s => s.state === 'waiting' && idle(s));
  const ttl = list => list.map(s => s.title || s.name).join('、');
  let f1 = '', f1tone = '';
  if (unconf) f1 = '还没配置';
  else if (badSvc.length) { f1 = ttl(badSvc) + ' 异常'; f1tone = 'bad'; }
  else if (acting.length) {
    const cur = acting.filter(s => svcBusyWord(s, ctx.job) !== '排队');
    const word = cur.length ? svcBusyWord(cur[0], ctx.job) : '启动中';
    f1 = cur.length === 1 ? `${ttl(cur)} ${word}` : word;
  }
  else if (o.key === 'stopped') f1 = '都停着';
  else if (waitSvc.length) f1 = ttl(waitSvc) + ' 在等';
  else if (en.length && okN === en.length) f1 = '全部正常';
  else f1 = ttl(en.filter(s => s.state !== 'ok')) + ' 没在跑';
  setHtml('kpi-svc-f1', flagHtml(f1, f1tone));
  const ups = en.filter(s => s.state === 'ok').map(s => parseTs(s.started_at)).filter(t => !isNaN(t));
  setHtml('kpi-svc-f2', en.length && ups.length === en.length ? '已运行 ' + esc(fmtDur(srvNow() - Math.max(...ups))) : '');
  setTip(byId('kpi-svc-f2'), '整套一起运行了多久：从最晚起来的那个服务算起');
  kpiTone('kpi-svc', badSvc.length ? 'bad' : '');

  const js = st.jobs_summary;
  if (!js || unconf) {
    setText('kpi-job-val', '—');
    setText('kpi-job-unit', '');
    setText('kpi-job-hint', '');
    setTip(byId('kpi-job-hint'), '');
    setTip(byId('kpi-job-unit'), '');
    setHtml('kpi-job-ticks', '');
    setHtml('kpi-job-f1', unconf ? '还没配置' : backendNoDb(st) ? '后端连不上数据库' : backendUnresponsive(st) ? '后端健康检查未响应' : '后端没在跑');
    setHtml('kpi-job-f2', '');
    kpiTone('kpi-job', '');
  } else {
    const fails = recentFails(js);
    const dc = js.done_24h;
    const failN = Math.max(fails.length, (dc && dc.failed) || 0);
    setText('kpi-job-val', String(js.running || 0));
    setText('kpi-job-unit', `在跑 · ${js.queued || 0} 排队` + (js.held > 0 ? ` · ${js.held} 挂起` : ''));
    setTip(byId('kpi-job-unit'), js.held > 0 ? `${js.held} 批挂起：巡检发现的变更，等对应的库来一次真实变更、或者后端空闲时才跑。` : '');
    setText('kpi-job-hint', js.paused ? '已暂停出队' : '');
    setTip(byId('kpi-job-hint'), js.paused ? '增量同步暂停中：只有节点带出的库照样出队' : '');
    const row = (js.rows || []).find(r => r.state === 'running');
    const bars = row ? qMiniBars(row.progress) : '';
    setHtml('kpi-job-ticks', bars || sparkSvg(hist.map(p => ({ t: p.t, v: p.q })), { floor: 3 }));
    setTip(byId('kpi-job-ticks'), bars ? `库 ${row.dbnum} 的解析保存与生成模型进度` : '近 15 分钟在跑加排队的任务数');
    let jf1 = '空闲';
    if (js.upgrade && js.upgrade.total > 0) jf1 = `库升级 ${js.upgrade.done}/${js.upgrade.total}`;
    else if (row) {
      const t0 = parseTs((row.progress && row.progress.started_at) || row.since);
      const phaseFallback = (row.progress && row.progress.stage ? qStageWord(row.progress.stage) : '') || (!isDataPhase(row.phase) ? row.phase : '');
      jf1 = [`库 ${row.dbnum}`, qIntentWord(row.intent), isNaN(t0) ? phaseFallback : '已用 ' + qClock(srvNow() - t0)].filter(Boolean).join(' · ');
    }
    else if ((js.queued || 0) > 0) jf1 = js.paused ? '排着队，暂停中' : '排着队';
    setHtml('kpi-job-f1', esc(jf1));
    setHtml('kpi-job-f2', fails.length
      ? `<button type="button" class="flag bad" data-act="fails" aria-haspopup="true" aria-expanded="false">${icon('x', 'sm')}24 小时失败 ${failN}</button>`
      : failN > 0
        ? `<button type="button" class="flag bad" onclick="switchView('queue')">${icon('x', 'sm')}24 小时失败 ${failN}</button>`
        : '');
    kpiTone('kpi-job', failN ? 'bad' : '');
  }

  const root = rootDisk(st), sys = systemDisk(st);
  const diskP = ctx.problems.filter(p => p.key === 'disk' || p.key === 'sysdisk');
  if (!root || typeof root.free_gb !== 'number') {
    setText('kpi-disk-label', '磁盘');
    setText('kpi-disk-hint', '');
    setText('kpi-disk-val', '—');
    setText('kpi-disk-unit', '');
    setHtml('kpi-disk-bar', '');
    setHtml('kpi-disk-f1', '代理没报磁盘');
    setHtml('kpi-disk-f2', '');
    kpiTone('kpi-disk', '');
  } else {
    const red = g.min_disk_free_gb > 0 ? g.min_disk_free_gb : 2;
    setText('kpi-disk-label', `磁盘 ${root.drive}`);
    setTip(byId('kpi-disk-label'), '运行目录所在的盘' + (sys ? `\n系统盘 ${sys.drive} 还剩 ${fmtGb(sys.free_gb)} GB` : (String(root.role || '').includes('system') ? '，也是系统盘' : '')));
    setText('kpi-disk-hint', `红线 ${fmtGb(red)} GB`);
    setTip(byId('kpi-disk-hint'), g.min_disk_free_gb > 0 ? '这台服务器配的磁盘护栏线：可用空间低于它就是红色' : '这台没配磁盘护栏线，按缺省的 2 GB 算');
    setText('kpi-disk-val', fmtGb(root.free_gb));
    setText('kpi-disk-unit', 'GB 可用');
    setHtml('kpi-disk-bar', sparkSvg(hist.map(p => ({ t: p.t, v: p.d })), { refs: [{ v: red, cls: 'bad' }] }));
    setTip(byId('kpi-disk-bar'), '近 15 分钟的可用空间；红色虚线是红线');
    const tr = ctx.trend;
    let df1 = '', dtone = '';
    if (root.free_gb < red) { df1 = '低于红线'; dtone = 'bad'; }
    else if (tr && tr.rate > 0) {
      const eta = (root.free_gb - red) / tr.rate;
      if (eta <= 360) { df1 = eta <= 90 ? `约 ${Math.round(eta)} 分钟到红线` : `约 ${(eta / 60).toFixed(1)} 小时到红线`; if (eta <= 60) dtone = 'warn'; }
    }
    if (!df1 && tr) {
      const m = Math.max(1, Math.round(tr.spanMin));
      df1 = Math.abs(tr.delta) < 0.05 ? `近 ${m} 分钟没变` : `近 ${m} 分钟 ${tr.delta > 0 ? '+' : '−'}${Math.abs(tr.delta).toFixed(1)} GB`;
    }
    if (!dtone && root.free_gb >= red && root.free_gb < 10) { dtone = 'warn'; if (!df1) df1 = '不到 10 GB'; }
    setHtml('kpi-disk-f1', flagHtml(df1, dtone));
    const sysP = diskP.find(p => p.key === 'sysdisk');
    setHtml('kpi-disk-f2', sysP ? flagHtml(`系统盘 ${sys.drive} 剩 ${fmtGb(sys.free_gb)} GB`, sysP.sev)
      : (root.total_gb > 0 ? `已用 ${Math.round((1 - root.free_gb / root.total_gb) * 100)}%` : ''));
    kpiTone('kpi-disk', diskP.some(p => p.sev === 'bad') ? 'bad' : (diskP.length ? 'warn' : ''));
  }

  const cf = st.host && st.host.commit_free_gb;
  const memP = ctx.problems.filter(p => p.key === 'mem' || p.key === 'bemem');
  const minL = g.min_commit_free_gb > 0 ? g.min_commit_free_gb : 0, abortL = g.abort_commit_free_gb > 0 ? g.abort_commit_free_gb : 0;
  if (typeof cf !== 'number') {
    setText('kpi-mem-val', '—');
    setText('kpi-mem-unit', '');
    setText('kpi-mem-hint', '');
    setHtml('kpi-mem-bar', '');
    setHtml('kpi-mem-f1', '代理没报内存');
    setHtml('kpi-mem-f2', '');
    kpiTone('kpi-mem', '');
  } else {
    setText('kpi-mem-val', fmtGb(cf));
    setText('kpi-mem-unit', 'GB 可提交');
    setTip(byId('kpi-mem-unit'), '可提交余量：系统还能再答应出去多少内存（物理内存加页面文件，减去已经答应的）。后端按它决定开不开工。');
    const hintEl = byId('kpi-mem-hint');
    if (minL || abortL) {
      setText('kpi-mem-hint', minL ? `开工线 ${fmtGb(minL)} GB` : `收摊线 ${fmtGb(abortL)} GB`);
      setTip(hintEl, [minL ? `开工线 ${fmtGb(minL)} GB：余量低于它，新任务先不开工。` : '', abortL ? `收摊线 ${fmtGb(abortL)} GB：余量低于它，在跑的任务会停下来。` : ''].filter(Boolean).join('\n'));
    } else {
      setText('kpi-mem-hint', '提醒线 4 GB');
      setTip(hintEl, '这台没配内存护栏线，这是面板缺省的提醒线。');
    }
    const refs = (minL || abortL) ? [{ v: minL, cls: 'warn' }, { v: abortL, cls: 'bad' }] : [{ v: 4, cls: 'warn' }];
    setHtml('kpi-mem-bar', sparkSvg(hist.map(p => ({ t: p.t, v: p.cf })), { refs }));
    setTip(byId('kpi-mem-bar'), '近 15 分钟的可提交余量；琥珀虚线是开工线，红色虚线是收摊线');
    const be = (st.services || []).find(s => s.name === 'backend');
    const beOver = memP.some(p => p.key === 'bemem');
    const memLow = memP.find(p => p.key === 'mem');
    let mf1;
    if (memLow) mf1 = flagHtml(memLow.sub.replace(/（.*$/, ''), memLow.sev);
    else if (be && be.pid > 0 && typeof be.mem_gb === 'number') mf1 = flagHtml('后端 ' + fmtMem(be.mem_gb) + (beOver ? `，超过上限 ${fmtGb(g.max_backend_gb)} GB` : ''), beOver ? 'bad' : '');
    else mf1 = '后端没在跑';
    setHtml('kpi-mem-f1', mf1);
    setHtml('kpi-mem-f2', st.host.mem_total_gb > 0 ? `全机 ${fmtGb(st.host.mem_total_gb)} GB` : '');
    kpiTone('kpi-mem', memP.some(p => p.sev === 'bad') ? 'bad' : (memP.length ? 'warn' : ''));
  }
}
// 近 24 小时的失败，新的在前（协议定的次序）。仍按时刻排一次，不靠来源的次序；没有时刻的排最后。
function recentFails(js) {
  const fails = (js && js.failures_24h) || [];
  const at = f => { const t = parseTs(f.at); return isNaN(t) ? -Infinity : t; };
  return fails.slice().sort((a, b) => at(b) - at(a));
}
function openFailList(anchor) {
  const st = lastStatus;
  const fails = recentFails(st && st.jobs_summary);
  const rows = fails.map(f => `<div class="pop-row bad">${icon('x', 'sm')}<span class="pop-row-text">${esc(fmtShortTime(f.at))}　库 ${esc(f.dbnum)}<span class="pop-row-sub">${esc(f.message || '')}</span></span></div>`).join('');
  const ops = st && st.urls && safeUrl(st.urls.ops);
  const foot = [];
  if (curView !== 'queue') foot.push(`<button type="button" class="pop-item" onclick="Pop.close();switchView('queue')">${icon('ext')}去增量任务页</button>`);
  if (ops) foot.push(`<button type="button" class="pop-item" onclick="runAct({ href: ${esc(JSON.stringify(ops))} })">${icon('ext')}打开后端运维面板</button>`);
  Pop.open(anchor, `<div class="pop-title">近 24 小时失败 ${fails.length} 次</div>${rows}`
    + (foot.length ? `<div class="pop-sep"></div>${foot.join('')}` : ''), { align: 'end' });
}

// —— 服务表 ——
function svcBusyWord(s, job) {
  if (!job || s.enabled === false || s.state === 'disabled') return '';
  if (job.service) {
    if (job.service !== s.name) return '';
    if (job.kind === 'stop') return s.state === 'stopped' ? '' : '停止中';
    if (job.kind === 'restart') return '重启中';
    if (job.kind === 'start') return s.state === 'ok' ? '' : '启动中';
    return '';
  }
  if (job.kind === 'up') {
    if (s.state === 'ok') return '';
    const step = job.progress && job.progress.step ? String(job.progress.step) : '';
    if (step && !(step.includes(s.title || s.name) || step.includes(s.name))) return '排队';
    return '启动中';
  }
  if (job.kind === 'down') return s.state === 'stopped' ? '' : '停止中';
  return '';
}
// 后端那一格里必备数据（SYST 等）的一行：已入库 / 入库中 / 没入库（ADR-110）。后端没报这一格（老后端、老代理，空串）
// 或这种形态不入库（off）时不写这一行，返回 null。
function essentialLine(bh) {
  const v = bh && bh.essential_verdict;
  if (!v) return null;
  const c = bh.essential_counts, n = !!(c && c.total > 0);
  if (v === 'ready') return { tone: 'ok', text: n ? `必备数据已入库（${c.total} 个库）` : '必备数据已入库' };
  if (v === 'loading') return { tone: 'busy', text: n ? `必备数据入库中 ${c.reached}/${c.total}` : '必备数据入库中' };
  if (v === 'failed') return { tone: 'warn', text: n ? `部分必备数据已跳过（${c.total} 个库里到了 ${c.reached} 个）` : '部分必备数据已跳过' };
  return null;
}
function svcStateCell(s, ctx, busyWord) {
  const tipParts = [];
  if (s.checked) tipParts.push('查的是：' + s.checked);
  if (s.reason) tipParts.push('结果：' + s.reason);
  if (s.next) tipParts.push('下一步：' + s.next);
  let inner;
  const degr = s.name === 'backend' ? ctx.problems.find(p => p.key === 'degraded') : null;
  const essBad = s.name === 'backend' ? ctx.problems.find(p => p.key === 'essential') : null;
  const ess = s.name === 'backend' ? essentialLine(ctx.bh) : null;
  if (busyWord === '排队') inner = '<span class="st-why">排队</span>';
  else if (busyWord) inner = `<span class="spin"></span>${busyWord}`;
  else if (s.enabled === false || s.state === 'disabled') inner = '<span class="st-pill dis">未启用</span>';
  else if (s.state === 'ok' && essBad) {
    // 没全部入库（已跳过）：标黄警告，原因写在旁边（太长只留开头，全文在悬停提示里）。
    const why = String(essBad.why || '');
    inner = `<span class="st-pill warn">${icon('alert')}必备数据部分跳过</span><span class="st-why">${esc(why.length > 36 ? why.slice(0, 36) + '…' : why)}</span>`;
    tipParts.push(essBad.text);
    if (essBad.sub) tipParts.push(essBad.sub);
  }
  else if (s.state === 'ok' && degr) {
    inner = `<span class="st-pill warn">${icon('alert')}降级</span><span class="st-why">${esc(degr.why || '')}</span>`;
    if (degr.sub) tipParts.push(degr.sub);
    if (ess) tipParts.push(ess.text);
  }
  else if (s.state === 'ok' && ess && ess.tone === 'busy') inner = `<span class="spin"></span>${esc(ess.text)}`;
  else if (s.state === 'ok' && ess) inner = `<span class="dot ok"></span>正常<span class="st-why">${esc(ess.text)}</span>`;
  else if (s.state === 'ok') inner = '<span class="dot ok"></span>正常';
  else if (s.state === 'bad') inner = `<span class="st-pill bad">${icon('x')}异常</span><span class="st-why">${esc(reasonPhrase(s))}</span>`;
  else if (s.state === 'waiting') {
    const ms = waitingMs(s);
    inner = ms > 180000
      ? `<span class="st-pill warn">${icon('alert')}等待</span><span class="st-why">${esc(reasonPhrase(s) || fmtDur(ms))}</span>`
      : `${icon('clock')}等待<span class="st-dur">${esc(fmtSpan(ms))}</span>`;
  }
  else if (s.state === 'stopped') inner = `<span class="st-pill off">${icon('square')}已停止</span>`;
  else inner = `<span class="st-pill off">${esc(stateWord(s.state))}</span><span class="st-why">${esc(reasonPhrase(s))}</span>`;
  const tip = tipParts.join('\n');
  return `<span class="st"${tip ? ` tabindex="0" data-tip="${esc(tip)}"` : ''}>${inner}</span>`;
}
function splitCleanServiceVersion(raw) {
  let s = String(raw || '').trim();
  if (!s || s === '—' || s === '--') return { main: '', build: '' };
  s = s
    .replace(/^(?:surrealdb|aios[-_]database|rs[-_]server|plant3d[-_]web)\s*[-:]?\s*/i, '')
    .replace(/\s+(?:for\s+windows\b.*|on\s+x86_64\b.*)$/i, '')
    .replace(/\s*[(（](?:nginx|static)[)）]\s*$/i, '')
    .trim();
  if (!s) return { main: '', build: '' };
  const m = s.match(/^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?)(?:(?:\+|\s+|(?=[（(]))(.+))?$/);
  if (m) {
    const build = (m[2] || '').replace(/^[(（](.+)[)）]$/, '$1').trim();
    return { main: m[1], build };
  }
  return { main: s, build: '' };
}

function compactServiceBuildTag(rawBuild, mainVer) {
  let b = String(rawBuild || '').trim();
  if (!b || b === '—' || b === '--') return '';
  b = b
    .replace(/^(?:surrealdb|aios[-_]database|rs[-_]server|plant3d[-_]web)\s*[-:]?\s*/i, '')
    .replace(/\s*[(（](?:nginx|static)[)）]\s*$/i, '')
    .replace(/^[(（](.+)[)）]$/, '$1')
    .trim();
  const mv = String(mainVer || '').trim();
  if (mv) {
    const lowB = b.toLowerCase(), lowM = mv.toLowerCase();
    if (lowB === lowM || lowB === 'v' + lowM) return '';
    if (lowB.startsWith(lowM)) {
      const rest = b.slice(mv.length);
      if (/^[+\s(（]/.test(rest)) {
        b = rest.replace(/^[+\s]+/, '').replace(/^[(（](.+)[)）]$/, '$1').trim();
      }
    } else if (lowB.startsWith('v' + lowM)) {
      const rest = b.slice(mv.length + 1);
      if (/^[+\s(（]/.test(rest)) {
        b = rest.replace(/^[+\s]+/, '').replace(/^[(（](.+)[)）]$/, '$1').trim();
      }
    }
    if (!b || b.toLowerCase() === lowM) return '';
  }
  const gitEpoch = b.match(/^(g[0-9a-f]{7,40})(?:\.\d{9,12})?(?:[.-](dirty))?$/i)
    || b.match(/^release\.\d{14}\.(g[0-9a-f]{7,40})(?:[.-](dirty))?$/i);
  if (gitEpoch) return gitEpoch[1].slice(0, 8) + (gitEpoch[2] ? '·dirty' : '');
  const hexEpoch = b.match(/^([0-9a-f]{7,40})\.\d{9,12}(?:[.-](dirty))?$/i);
  if (hexEpoch) return hexEpoch[1].slice(0, 8) + (hexEpoch[2] ? '·dirty' : '');
  const pureHex = b.match(/^([0-9a-f]{10,40})(?:[.-](dirty))?$/i);
  if (pureHex) return pureHex[1].slice(0, 8) + (pureHex[2] ? '·dirty' : '');
  return b;
}

// rs-server 运行中只报两段（`rs-server 0.2`），磁盘上的版本标记是完整的三段：纯数字的版本只比两边都有的段。
// 代价是 0.2.0 在跑、磁盘换成 0.2.1 时看不出要重启；精确比则会一直误报「待重启」。
function sameServiceVersion(a, b) {
  const x = String(a || '').trim().toLowerCase();
  const y = String(b || '').trim().toLowerCase();
  if (x === y) return true;
  if (!/^\d+(?:\.\d+)+$/.test(x) || !/^\d+(?:\.\d+)+$/.test(y)) return false;
  const xs = x.split('.'), ys = y.split('.');
  for (let i = 0; i < Math.min(xs.length, ys.length); i++) {
    if (Number(xs[i]) !== Number(ys[i])) return false;
  }
  return true;
}

function normalizeServiceVersionCell(s, vEntry) {
  const svc = s || {};
  const inst = vEntry && vEntry.installed ? vEntry.installed : null;
  const instExists = !inst || inst.exists !== false;
  const rawRun = String(svc.version || '').trim();
  const rawDisk = inst && instExists ? String(inst.version || '').trim() : '';
  const runSplit = splitCleanServiceVersion(rawRun);
  const diskSplit = splitCleanServiceVersion(rawDisk);
  const versionsAgree = !!(runSplit.main && diskSplit.main && sameServiceVersion(runSplit.main, diskSplit.main));
  const main = (versionsAgree && diskSplit.main.length > runSplit.main.length ? diskSplit.main : runSplit.main)
    || diskSplit.main || '—';
  const localRunning = svc.name === 'database' ? svc.pid > 0 : hasProc(svc);
  const restartNeeded = !!(localRunning && runSplit.main && diskSplit.main && !versionsAgree);
  const restartTip = restartNeeded
    ? `运行中 ${runSplit.main} · 磁盘已装 ${diskSplit.main}，重启该服务后生效`
    : '';

  const subParts = [];
  if (!rawRun && inst && inst.exists === false) {
    subParts.push('未安装');
  } else {
    if (restartNeeded) {
      subParts.push('磁盘 ' + diskSplit.main);
    } else {
      const rawBuild = (inst && instExists && inst.build_id) || runSplit.build || diskSplit.build || '';
      const tag = compactServiceBuildTag(rawBuild, main === '—' ? '' : main);
      if (tag) subParts.push(tag);
    }
    if (inst && instExists && inst.short_sha) subParts.push('#' + inst.short_sha);
    if (inst && instExists && inst.bytes) subParts.push((inst.bytes / 1048576).toFixed(1) + ' MB');
  }

  const tipLines = [];
  if (rawRun) tipLines.push('运行版本：' + rawRun);
  if (rawDisk && rawDisk !== rawRun) tipLines.push('磁盘版本：' + rawDisk);
  if (inst && instExists) {
    if (inst.build_id && inst.build_id !== rawRun && inst.build_id !== rawDisk) {
      tipLines.push('构建标识：' + inst.build_id);
    }
    const meta = [];
    if (inst.short_sha) meta.push('#' + inst.short_sha);
    if (inst.bytes) meta.push((inst.bytes / 1048576).toFixed(1) + ' MB');
    if (meta.length) tipLines.push('文件校验：' + meta.join(' · '));
    const when = inst.built_at || inst.modified_at || '';
    if (when) tipLines.push('更新时间：' + fmtDateTime(when));
  } else if (inst && inst.exists === false) {
    tipLines.push('磁盘状态：目标程序尚未部署');
  }
  if (restartTip) tipLines.push(restartTip);

  return {
    main,
    sub: subParts.join(' · '),
    tip: tipLines.join('\n'),
    restartNeeded,
    restartTip
  };
}

function describeCandidateComparison(svcName, curVm, curInst, candArt, candRunSvc, rawDiff, opts) {
  const o = opts || {};
  const badgePrefix = o.badgePrefix || '对比';
  const detailPrefix = o.detailPrefix || badgePrefix;
  if (!candArt) {
    if (!rawDiff) return null;
    const dm = diffUiMeta(rawDiff);
    const isSame = dm.cssCls === 'same';
    const isOlder = /^(?:较旧|低于|downgrade)/i.test(String(rawDiff.status || rawDiff.label || ''));
    const text = isSame ? '一致' : `${badgePrefix}：${dm.label}`;
    return {
      cssCls: dm.cssCls || 'changed',
      needsUpgrade: !isSame && !isOlder,
      badgeText: text,
      transitionText: text,
      cmpLine: '',
      cmpTone: isSame ? 'same' : '',
      summary: dm.summary || text,
      extraTip: dm.summary ? `对比结论：${dm.summary}` : ''
    };
  }
  const candExists = candArt.exists !== false;
  const candVm = normalizeServiceVersionCell(
    candRunSvc || { name: svcName, pid: 0, state: 'stopped', version: '' },
    { installed: candArt }
  );
  const curSynthetic = curInst || { version: curVm.main === '—' ? '' : curVm.main, exists: curVm.main !== '—' };
  const effDiff = rawDiff || (o.reverseDirection
    ? computeClientVersionDiff(candArt, curSynthetic)
    : computeClientVersionDiff(curSynthetic, candArt));
  const dm = diffUiMeta(effDiff);
  const curUninst = !!(curInst && curInst.exists === false && curVm.main === '—');
  const fromMain = o.reverseDirection ? (candExists ? candVm.main : '未安装') : (curUninst ? '未安装' : curVm.main);
  const toMain = o.reverseDirection ? (curUninst ? '未安装' : curVm.main) : (candExists ? candVm.main : '未安装');
  const fromSha = o.reverseDirection ? (candArt.short_sha || '') : ((curInst && curInst.short_sha) || '');
  const toSha = o.reverseDirection ? ((curInst && curInst.short_sha) || '') : (candArt.short_sha || '');

  const cssCls = dm.cssCls || 'changed';
  const semCmp = typeof compareSemverStr === 'function' ? compareSemverStr(fromMain, toMain) : null;
  const isOlderTarget = (semCmp !== null && semCmp < 0)
    || /^(?:较旧|低于|downgrade)/i.test(String((effDiff && (effDiff.status || effDiff.label)) || ''));
  const needsUpgrade = cssCls !== 'same' && toMain !== '未安装' && !isOlderTarget;
  let badgeText = '';
  let transitionText = '';
  if (cssCls === 'same') {
    badgeText = o.isPeer ? `${badgePrefix}一致` : '一致';
    transitionText = `${badgePrefix} ${candVm.main} · 一致`;
  } else if (fromMain !== toMain) {
    badgeText = o.reverseDirection ? `${badgePrefix} ${fromMain}` : `${badgePrefix} → ${toMain}`;
    transitionText = `${badgePrefix}：${fromMain} → ${toMain}`;
  } else {
    const s1 = fromSha ? '#' + fromSha : '旧构建';
    const s2 = toSha ? '#' + toSha : '新构建';
    badgeText = o.reverseDirection ? `${badgePrefix} ${s1}` : `${badgePrefix} → ${s2}`;
    transitionText = `${badgePrefix}：${toMain} (${s1} → ${s2})`;
  }
  const candDetail = !candExists ? '未安装' : (candVm.main + (candVm.sub ? ' · ' + candVm.sub : ''));
  const cmpTone = cssCls === 'same' ? 'same' : (cssCls === 'changed' ? 'warn' : '');
  const cmpLine = `${detailPrefix}: ${candDetail}`;
  const summary = (effDiff && effDiff.summary) ? `${detailPrefix}（${candDetail}）— ${effDiff.summary}` : cmpLine;
  const extraTip = `${detailPrefix}：${candDetail}` + (effDiff && effDiff.summary ? `\n对比结论：${effDiff.summary}` : '');
  return { cssCls, needsUpgrade, badgeText, transitionText, cmpLine, cmpTone, summary, extraTip };
}

function renderServiceVersionCell(s, vEntry, localCmp, pathCmp, ctx, peerCtx) {
  const n = esc(s.name);
  const title = s.title || s.name;
  const vm = normalizeServiceVersionCell(s, vEntry);
  const curInst = vEntry && vEntry.installed ? vEntry.installed : null;
  const stagedArt = vEntry && vEntry.staged ? vEntry.staged : null;
  const stagedDiff = stagedArt ? vEntry.diff : null;
  const upOff = !!(ctx && ctx.down);
  const upOffTip = ctx && ctx.cs === 'token' ? '需要访问令牌' : '现在拿不到状态';
  const upOffAttr = upOff ? ' aria-disabled="true"' : '';

  let cmpMeta = null;
  if (localCmp) {
    cmpMeta = describeCandidateComparison(s.name, vm, curInst, localCmp.artifact || null, null, localCmp.diff, {
      badgePrefix: '本地包',
      detailPrefix: '候选'
    });
  } else if (pathCmp) {
    cmpMeta = describeCandidateComparison(s.name, vm, curInst, pathCmp.artifact || null, null, pathCmp.diff, {
      badgePrefix: '路径',
      detailPrefix: '路径候选'
    });
  } else if (stagedArt || stagedDiff) {
    cmpMeta = describeCandidateComparison(s.name, vm, curInst, stagedArt, null, stagedDiff, {
      badgePrefix: '待推',
      detailPrefix: '已暂存'
    });
  } else if (peerCtx && peerCtx.base !== null && !peerCtx.loading && !peerCtx.err) {
    const peerEntry = peerCtx.services && peerCtx.services[s.name];
    const peerRun = peerCtx.runServices && peerCtx.runServices[s.name];
    if (peerEntry && peerEntry.installed) {
      const isTarget = peerCtx.role === 'target';
      const roleShort = isTarget ? '待升级服' : (peerCtx.role === 'ref' ? '本机' : '对比服');
      cmpMeta = describeCandidateComparison(s.name, vm, curInst, peerEntry.installed, peerRun, null, {
        badgePrefix: roleShort,
        detailPrefix: `${roleShort} ${peerCtx.host || ''}`.trim(),
        reverseDirection: isTarget,
        isPeer: true
      });
    }
  }

  let actions = '';
  if (cmpMeta) {
    const diffTip = upOff ? upOffTip : cmpMeta.summary;
    if (cmpMeta.needsUpgrade) {
      actions = `<button type="button" class="ver-badge ${cmpMeta.cssCls}" data-up="${n}"${upOffAttr} aria-label="${esc('版本与升级（' + title + '）：' + cmpMeta.transitionText)}" data-tip="${esc(diffTip)}">${icon('upgrade', 'sm')}<span>${esc(cmpMeta.badgeText)}</span></button>`;
    } else {
      actions = `<button type="button" class="ver-badge ${cmpMeta.cssCls}" data-up="${n}"${upOffAttr} data-tip="${esc(diffTip)}">${esc(cmpMeta.badgeText)}</button>`;
    }
  } else {
    if (vm.restartNeeded) {
      actions += `<button type="button" class="ver-badge changed" data-up="${n}"${upOffAttr} data-tip="${esc(upOff ? upOffTip : vm.restartTip)}">待重启</button>`;
    } else if (vEntry && vEntry.backup && vEntry.backup.exists) {
      actions += `<button type="button" class="ver-badge" data-up="${n}"${upOffAttr} data-tip="${esc(upOff ? upOffTip : '有一份升级前的备份，可以回滚')}">可回滚</button>`;
    }
    if (curInst && curInst.exists === false && !s.version) {
      const firstDeployTip = `首次部署推送（${title}）`;
      actions += `<button type="button" class="icon-btn sm ver-up-btn" data-up="${n}"${upOffAttr} aria-label="${esc(firstDeployTip)}" data-tip="${esc(upOff ? upOffTip : firstDeployTip)}">${icon('upgrade', 'sm')}</button>`;
    }
  }

  const fullTip = [vm.tip, cmpMeta && cmpMeta.extraTip ? cmpMeta.extraTip : ''].filter(Boolean).join('\n');
  const mainTipAttr = fullTip ? ` tabindex="0" data-tip="${esc(fullTip)}"` : '';
  let subHtml = '';
  if (cmpMeta && cmpMeta.cmpLine) {
    const curBrief = curInst && curInst.exists !== false && curInst.short_sha ? ('#' + esc(curInst.short_sha) + ' · ') : '';
    const toneCls = cmpMeta.cmpTone ? ' ' + cmpMeta.cmpTone : '';
    subHtml = `<div class="ver-sub">${curBrief}<span class="cmp-seg${toneCls}">${esc(cmpMeta.cmpLine)}</span></div>`;
  } else if (vm.sub) {
    subHtml = `<div class="ver-sub">${esc(vm.sub)}</div>`;
  }
  return `<div class="ver"><div class="ver-line"><span class="ver-main"${mainTipAttr}>${esc(vm.main)}</span>${actions}</div>${subHtml}</div>`;
}

// ── 服务守护（规范 045）：「服务」标题旁的「自动重启」开关、每个服务状态下面的一句、菜单里的「恢复自动重启」──
// 代理不报 watchdog.v1 就一样都不出：老代理不自动重启，不能让人以为它会
function hasWatchdogCap() {
  return !!(agentInfo && Array.isArray(agentInfo.caps) && agentInfo.caps.includes('watchdog.v1'));
}
// 开关的样子。cs 是 connState()，hasToken 是手上有没有这台服务器的访问令牌：没有就是只读的，只能看
function watchdogToggleView(info, st, cs, hasToken) {
  if (!(info && Array.isArray(info.caps) && info.caps.includes('watchdog.v1'))) return { show: false, on: false, off: true, tip: '', desc: '' };
  const wd = st && st.watchdog;
  const on = !!(wd && wd.enabled);
  const why = cs === 'token' ? '需要访问令牌'
    : !st ? (cs === 'loading' ? '正在读取状态' : '现在拿不到状态')
    : cs === 'error' ? '现在拿不到状态'
    : !wd ? '状态里没有自动重启的信息'
    : !hasToken ? '没有填访问令牌，现在只能看；要改先填令牌'
    : '';
  const tip = why || (on
    ? '开着：服务被外部关掉（进程没了）时自动起回来，手动停的不起。点一下关掉'
    : '关着：服务被外部关掉也不自动起。点一下打开，暂停了的服务一并恢复');
  return { show: true, on, off: !!why, tip, desc: wd ? (on ? '开' : '关') : '—' };
}
function renderWatchdogToggle(v) {
  setHidden('wd-toggle', !v.show);
  if (!v.show) return;
  byId('wd-switch').classList.toggle('on', v.on);
  byId('wd-toggle').setAttribute('aria-checked', v.on ? 'true' : 'false');
  setOff('wd-toggle', v.off, v.tip);
  setText('wd-desc', v.desc);
}
// 服务状态下面守护的那一句。w 是快照 watchdog.services 里这个服务的一项（没有给 null），enabled 是开关，
// s 是这个服务的状态（看进程在不在、现在好没好）。text 是空串就不出这一句。
// 句子要短、长短稳定：状态列是定宽的，放不下就省略；原因、任务号、进程号、结果原话都在提示里
function watchdogLine(w, enabled, s) {
  const none = { text: '', tone: '', tip: '' };
  if (!enabled) {
    const gone = !!s && s.enabled !== false && s.state === 'bad' && (s.reason_code ? s.reason_code === 'not_running' : !(s.pid > 0));
    return gone ? { text: '自动重启关着', tone: '', tip: '自动重启关着，进程没了也不会自动起。手动启动它，或者打开「服务」旁边的「自动重启」' } : none;
  }
  if (!w) return none;
  const l = w.last;
  const word = !l ? '' : l.result === 'running' ? '进行中' : l.result === 'ok' ? '已起好' : l.result === 'failed' ? '没起来' : '结果不明';
  const full = !l ? '' : l.result_text || (l.result === 'unknown' ? '结果不明（代理中途重启过）' : word);
  const lastTip = l ? `${fmtDateTime(l.at)} ${l.pid ? `进程 ${l.pid} 不在了，` : ''}自动重启（任务 #${l.job_id}）：${full}` : '';
  if (w.paused) {
    return {
      text: '自动重启已暂停',
      tone: 'warn',
      tip: (w.paused_reason || '重启了几次还是不行') + '，不再替它自动重启。在右边的 ⋯ 菜单里点「恢复自动重启」，或者手动把它启动成功，就接着自动重启' + (lastTip ? '。最近一次：' + lastTip : '')
    };
  }
  if (w.state === 'blocked') {
    const head = (w.reason || '').replace(/不自动重启.+$/, '不自动重启');
    return { text: head || '依赖停着，不自动重启', tone: 'warn', tip: (w.reason ? w.reason + '。' : '') + '它依赖的服务是手动停的，不替你起；先把那个服务启动起来' };
  }
  const doing = { suspect: '确认中', waiting: '等待中', restarting: '正在起' }[w.state];
  if (doing) return { text: '自动重启：' + doing, tone: '', tip: w.reason || '' };
  if (!l) return none;
  // 没起来只在服务还没好时标黄；后来手动起好了，这句就只是历史，绿色状态下面再挂黄字像是还有问题
  return { text: `${fmtShortTime(l.at)} 自动重启：${word}`.trim(), tone: l.result === 'failed' && !(s && s.state === 'ok') ? 'warn' : '', tip: lastTip };
}
function watchdogLineHtml(s, wd) {
  if (!wd) return '';
  const v = watchdogLine((wd.services || []).find(x => x.service === s.name) || null, !!wd.enabled, s);
  if (!v.text) return '';
  return `<span class="wd-line${v.tone ? ' ' + v.tone : ''}"${v.tip ? ` data-tip="${esc(v.tip)}"` : ''}>${esc(v.text)}</span>`;
}

function svcRow(s, st, ctx) {
  const n = esc(s.name), title = s.title || s.name;
  const enabled = s.enabled !== false && s.state !== 'disabled';
  const proc = s.pid > 0;
  const g = st.guard || {};
  const busyWord = svcBusyWord(s, ctx.job);
  const dash = '<span class="dash">—</span>';

  const port = s.port ? '端口 ' + s.port : '';
  const pid = enabled ? (proc ? 'PID ' + s.pid : 'PID —') : '';
  const subHtml = esc(port) + (pid ? `<span class="svc-pid">${port ? ' · ' : ''}${esc(pid)}</span>` : '') || '—';
  const subTip = proc && s.ours === false ? '这个进程不是本套起的' : '';
  const rsOpenUrl = s.name === 'rs_server' && enabled && s.state === 'ok' ? serviceWebUrl(s, st) : '';
  const ttlAttr = s.name === 'rs_server'
    ? `data-open-svc="${n}" data-tip="${esc(rsOpenUrl ? `打开 rs-plant（${rsOpenUrl}）` : (enabled ? `${rsServerDownReason(s)}，点击看日志` : `看 ${title} 的日志`))}"`
    : `data-log="${n}" data-tip="看 ${esc(title)} 的日志"`;
  const c0 = `<div class="svc-name"><span class="svc-ico">${svcIcon(s.name)}</span><span class="svc-text">`
    + `<button type="button" class="svc-ttl" ${ttlAttr}>${esc(title)}${rsOpenUrl ? icon('ext', 'sm') : ''}</button>`
    + `<span class="svc-sub"${subTip ? ` data-tip="${subTip}"` : ''}>${subHtml}</span></span></div>`;

  const c1 = svcStateCell(s, ctx, busyWord) + watchdogLineHtml(s, ctx.wd);
  const c2 = enabled ? `<div class="ticks mini" data-tip="${esc(TICK_TIP)}">${ticksHtml(tickCells(p => p.s[s.name] || ''))}</div>` : dash;
  const c3 = proc && typeof s.cpu_pct === 'number'
    ? `<span class="metric">${sparkSvg(hist.map(p => ({ t: p.t, v: p.c[s.name] })), { floor: 10 })}<span class="metric-val">${fmtPct(s.cpu_pct)}</span></span>` : dash;
  const over = s.name === 'backend' && g.max_backend_gb > 0 && s.mem_gb > g.max_backend_gb;
  const c4 = proc && typeof s.mem_gb === 'number'
    ? `<span class="metric"${over ? ` data-tip="超过上限 ${fmtGb(g.max_backend_gb)} GB"` : ''}>${sparkSvg(hist.map(p => ({ t: p.t, v: p.m[s.name] })), { floor: 0.1 })}<span class="metric-val${over ? ' bad' : ''}">${fmtMem(s.mem_gb)}</span></span>` : dash;
  const t0 = parseTs(s.started_at);
  const c5 = proc && !isNaN(t0) ? `<span data-tip="起于 ${esc(fmtDateTime(s.started_at))}">${esc(fmtDur(srvNow() - t0))}</span>` : dash;

  // 默认站点以外的站点（规范 042）：版本对比和升级不对它开放，这一格只写状态里报的运行版本，不画点了去升级的标签
  const c6 = upgradeOffWhy()
    ? renderServiceVersionCell(s, null, null, null, ctx, null)
    : renderServiceVersionCell(s, svcVersions[s.name], localComparisons[s.name], svcCompareMap[s.name], ctx, peerCompare);

  const canStop = canStopSingleService();
  const stopBlocked = hasProc(s) && !canStop;
  const off = ctx.busy || ctx.down;
  const offAttr = off ? ` aria-disabled="true" data-tip="${esc(ctx.down ? '现在拿不到状态' : ctx.busyTip)}"` : '';
  const restartOffAttr = off ? offAttr : (stopBlocked ? ` aria-disabled="true" data-tip="${esc(singleStopDisabledTip())}"` : '');
  let acts = '';
  if (enabled) {
    if (s.state === 'bad' && !busyWord) acts += `<button type="button" class="btn-sm ghost" data-log="${n}">日志</button>`;
    acts += s.state === 'stopped'
      ? `<button type="button" class="btn-sm" data-act="start" data-svc="${n}"${offAttr}>${icon('play', 'sm')}启动</button>`
      : `<button type="button" class="btn-sm" data-act="restart" data-svc="${n}"${restartOffAttr}>${icon('restart', 'sm')}重启</button>`;
  }
  acts += `<button type="button" class="btn-sm ghost icon-only" data-act="menu" data-svc="${n}" aria-haspopup="menu" aria-expanded="false" aria-label="${esc(title)} 的更多操作">${icon('more')}</button>`;
  const c7 = `<div class="row-acts">${acts}</div>`;

  return {
    key: s.name,
    cls: 'svc-row' + (s.name === logSource ? ' selected' : '') + (ctx.o.key === 'unconfigured' ? ' dim' : ''),
    cells: [
      { cls: 'col-svc', html: c0 }, { cls: 'col-state', html: c1 }, { cls: 'col-hist', html: c2 }, { cls: 'col-cpu num', html: c3 },
      { cls: 'col-mem num', html: c4 }, { cls: 'col-up', html: c5 }, { cls: 'col-ver', html: c6 }, { cls: 'col-act', html: c7 }
    ]
  };
}
function patchRows(tbody, rows) {
  const have = tbody.children;
  let same = have.length === rows.length && !!tbody._rows;
  if (same) for (let i = 0; i < rows.length; i++) if (have[i].dataset.svc !== rows[i].key || have[i].children.length !== rows[i].cells.length) { same = false; break; }
  if (!same) {
    tbody.innerHTML = rows.map(r => `<tr class="${r.cls}" data-svc="${esc(r.key)}">${r.cells.map(c => `<td class="${c.cls}">${c.html}</td>`).join('')}</tr>`).join('');
    tbody._rows = rows.map(r => r.cells.map(c => c.html));
    tbody._h = null;
    return;
  }
  rows.forEach((r, i) => {
    const tr = have[i], prev = tbody._rows[i];
    if (tr.className !== r.cls) tr.className = r.cls;
    r.cells.forEach((c, j) => { if (prev[j] !== c.html) { tr.children[j].innerHTML = c.html; prev[j] = c.html; } });
  });
}
function renderServices(st, ctx) {
  renderWatchdogToggle(watchdogToggleView(agentInfo, st, ctx.cs, !!getActiveToken()));
  const idx = s => { const i = SVC_ORDER.indexOf(s.name); return i < 0 ? 99 : i; };
  const svcs = (st.services || []).slice().sort((a, b) => idx(a) - idx(b));
  const tbody = byId('services-tbody');
  if (!svcs.length) {
    const html = '<tr><td colspan="8" class="empty-cell">这套里还没有服务</td></tr>';
    if (tbody._h !== html) { tbody.innerHTML = html; tbody._h = html; tbody._rows = null; }
    return;
  }
  if (tbody._h) tbody._rows = null;
  patchRows(tbody, svcs.map(s => svcRow(s, st, ctx)));
}
function openSvcMenu(name, anchor) {
  const st = lastStatus;
  const s = ((st && st.services) || []).find(x => x.name === name);
  if (!s) return;
  const n = esc(name);
  const cs = connState();
  const busy = !!(activeJob(st) || (st.lock && st.lock.held)) || cs === 'error' || cs === 'token';
  const busyTip = cs === 'token' ? '需要访问令牌' : cs === 'error' ? '现在拿不到状态' : '有任务正在运行';
  const off = busy ? ` aria-disabled="true" data-tip="${esc(busyTip)}"` : '';
  const canStop = canStopSingleService();
  const stopBlocked = hasProc(s) && !canStop;
  const stopOff = busy ? off : (!canStop ? ` aria-disabled="true" data-tip="${esc(singleStopDisabledTip())}"` : '');
  const restartOff = busy ? off : (stopBlocked ? ` aria-disabled="true" data-tip="${esc(singleStopDisabledTip())}"` : '');
  const enabled = s.enabled !== false && s.state !== 'disabled';
  const items = [`<button type="button" class="pop-item" role="menuitem" data-pop-act="log" data-svc="${n}">${icon('file')}看日志</button>`];
  const webUrl = enabled ? serviceWebUrl(s, st) : '';
  if (webUrl) {
    const webOff = s.state !== 'ok' ? ` aria-disabled="true" data-tip="${esc(s.name === 'rs_server' ? rsServerDownReason(s) : '服务还没起好')}"` : '';
    items.push(`<button type="button" class="pop-item" role="menuitem"${webOff} data-pop-act="open-web" data-svc="${n}">${icon('ext')}${s.name === 'rs_server' ? '打开 rs-plant' : '打开网页'}</button>`);
  }
  if (enabled) {
    items.push(s.state === 'stopped'
      ? `<button type="button" class="pop-item" role="menuitem"${off} data-pop-act="start" data-svc="${n}">${icon('play')}启动</button>`
      : `<button type="button" class="pop-item" role="menuitem"${restartOff} data-pop-act="restart" data-svc="${n}">${icon('restart')}重启</button>`);
    if (hasProc(s)) items.push(`<button type="button" class="pop-item danger" role="menuitem"${stopOff} data-pop-act="stop" data-svc="${n}">${icon('square')}停止…</button>`);
  }
  const downOff = (cs === 'error' || cs === 'token') ? ` aria-disabled="true" data-tip="${esc(busyTip)}"` : '';
  // 守护把它暂停了（规范 045）：恢复不是任务，有任务在跑也能点；没有令牌只能看
  const wdSvc = st.watchdog && st.watchdog.enabled && hasWatchdogCap() ? (st.watchdog.services || []).find(x => x.service === name) : null;
  if (wdSvc && wdSvc.paused) {
    const wdOff = downOff || (getActiveToken() ? '' : ` aria-disabled="true" data-tip="${esc('没有填访问令牌，现在只能看；要恢复先填令牌')}"`);
    items.push(`<button type="button" class="pop-item" role="menuitem"${wdOff} data-pop-act="wd-resume" data-svc="${n}">${icon('play')}恢复自动重启</button>`);
  }
  // 看着默认站点以外的站点：置灰，提示说明升级只对默认站点
  const upWhy = upgradeOffWhy();
  const upOff = upWhy ? ` aria-disabled="true" data-tip="${esc(upWhy)}"` : downOff;
  items.push('<div class="pop-sep"></div>');
  items.push(`<button type="button" class="pop-item" role="menuitem" data-pop-act="config" data-svc="${n}">${icon('gear')}设置…</button>`);
  items.push(`<button type="button" class="pop-item" role="menuitem"${upOff} data-pop-act="upgrade" data-svc="${n}">${icon('upgrade')}版本与升级…</button>`);
  Pop.open(anchor, items.join(''), { align: 'end', role: 'menu' });
}

function renderFooter(st) {
  setText('foot-left', '运行目录 ' + ((st.stack && st.stack.root) || '—'));
  const parts = [];
  if (st.stack && st.stack.version) parts.push('stack ' + st.stack.version);
  if (st.agent_version) parts.push('代理 ' + st.agent_version);
  if (agentInfo && agentInfo.backend) parts.push(agentInfo.backend);
  if (st.backend_exe_note) parts.push(st.backend_exe_note);
  setText('foot-right', parts.join(' · '));
}

// =========================================================================
// 代理信息（/v1/info）与通知（/v1/notices）
// =========================================================================
async function loadAgentInfo() {
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api('/v1/info', { silentAuth: true }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && res.schema === 1) {
      agentInfo = res;
      if (lastStatus) renderStatus(lastStatus);
      // 有没有多站点能力要看这份信息，所以站点清单排在它后面读
      loadSites();
    }
  } catch (e) {
    if (base === activeBase && ep === switchEpoch && siteGone(e)) leaveLostSite(siteGoneWhy(e));
  }
}

// 带着站点去问代理信息或状态，得到的是「没有」：这个站点不在了（site_not_found），或者这个地址上现在是不认站点的老代理
// （它不认带站点的路径，回 not_found）。只用在这两个一定存在的端点上，别的端点的 404 另有含义
function siteGone(e) {
  return !!curSite && !!e && e.status === 404 && (e.code === 'site_not_found' || e.code === 'not_found');
}
// 为什么打不开。site_not_found 的那句话是代理自己说的（没有这个站点，或者它的文件夹不在了、该怎么办），照用
function siteGoneWhy(e) {
  return e.code === 'site_not_found' && e.message ? String(e.message) : '这台服务器上的面板服务版本较旧，只有默认站点';
}

async function fetchNotices(base, ep, silentSeed) {
  if (noticeFetching) return;
  noticeFetching = true;
  try {
    const res = await api(`/v1/notices?after=${lastNoticeSeq}&max=50`, { silentAuth: true }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (!res || res.schema !== 1 || !Array.isArray(res.notices)) return;
    if (res.reset) recentNotices = [];
    for (const n of res.notices) {
      if (!recentNotices.some(x => x.n === n.n)) recentNotices.push(n);
      if (recentNotices.length > 100) recentNotices.shift();
      if (!silentSeed) {
        const k = n.kind === 'success' ? 'ok' : n.kind === 'error' ? 'bad' : n.kind === 'warning' ? 'warn' : 'info';
        const txt = (n.title || '') + (n.message ? '：' + n.message : '');
        if (txt) toast(txt, k);
      }
    }
    if (typeof res.next === 'number' && res.next > lastNoticeSeq) lastNoticeSeq = res.next;
    if (lastStatus) renderStatus(lastStatus);
  } catch (_) {
  } finally {
    noticeFetching = false;
  }
}

// =========================================================================
// 状态轮询：长轮询 + instance 变更检测 + schema=1 校验
// =========================================================================
let statusEpoch = 0, statusAbort = null;
function restartStatusPoll() {
  statusEpoch++;
  if (statusAbort) { try { statusAbort.abort(); } catch (_) {} }
  pollStatus(statusEpoch);
}
async function pollStatus(epoch) {
  while (epoch === statusEpoch) {
    if (needsToken) return;
    const base = activeBase, swEp = switchEpoch;
    const ctl = new AbortController();
    statusAbort = ctl;
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; ctl.abort(); }, STATUS_TIMEOUT);
    try {
      const path = lastSeq > 0 ? `/v1/status?since=${lastSeq}` : '/v1/status';
      const res = await api(path, { signal: ctl.signal }, base);
      clearTimeout(timer);
      if (epoch !== statusEpoch || base !== activeBase || swEp !== switchEpoch) return;
      if (!res.notModified && (res.schema !== 1 || !Array.isArray(res.services))) {
        const err = new Error('代理返回的内容或协议版本不兼容（需要 schema = 1）');
        err.unknownShape = true;
        throw err;
      }
      conn.lastOkAt = Date.now(); conn.fails = 0; conn.lastErr = '';
      if (res.notModified) {
        histSample();
        renderAll();
      } else {
        if (res.instance && lastInstance && res.instance !== lastInstance) {
          lastSeq = 0;
          lastNoticeSeq = 0;
          noticeReady = false;
          recentNotices = [];
          resetLogs();
          renderLogs();
          loadAgentInfo();
          toast('代理已重启，正在重新同步状态与日志', 'info');
        }
        if (res.instance) lastInstance = res.instance;
        lastSeq = res.seq || 0;
        ingestStatus(res, base, swEp);
      }
    } catch (e) {
      clearTimeout(timer);
      if (epoch !== statusEpoch || base !== activeBase || swEp !== switchEpoch) return;
      if (e && e.status === 401) { renderAll(); return; }
      // 正看着的站点没了：回到默认站点（那一步会重起轮询，这一轮到此为止）
      if (siteGone(e)) { leaveLostSite(siteGoneWhy(e)); return; }
      conn.fails++;
      conn.lastErr = connErrText(e, timedOut);
      renderAll();
      await sleep(Math.min(8000, 1500 + conn.fails * 1000));
      continue;
    }
    await sleep(document.hidden ? 3000 : 400);
  }
}

const myJobs = new Set();
let jobWatchReady = false, lastJobId = null;
function ingestStatus(st, base, swEp) {
  lastStatus = st;
  const g = parseTs(st.generated_at);
  if (!isNaN(g)) { const off = Date.now() - g; clockOffset = Math.abs(off) > 90000 ? off : 0; }
  noteStateSince(st);
  histNote(st);
  histSample();

  const nSeq = typeof st.notice_seq === 'number' ? st.notice_seq : 0;
  if (!noticeReady) {
    noticeReady = true;
    if (nSeq > 0) fetchNotices(base !== undefined ? base : activeBase, swEp !== undefined ? swEp : switchEpoch, true);
  } else if (nSeq > lastNoticeSeq) {
    fetchNotices(base !== undefined ? base : activeBase, swEp !== undefined ? swEp : switchEpoch, false);
  }

  const lj = st.last_job, id = lj ? String(lj.id) : null;
  if (!jobWatchReady) { jobWatchReady = true; lastJobId = id; seedDoctor(); }
  else if (id && id !== lastJobId) { lastJobId = id; onJobFinished(lj); }
  renderAll();
  if (typeof syncUpgradeModalRunState === 'function') syncUpgradeModalRunState();
}

async function seedDoctor() {
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api('/v1/jobs', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const jobs = (res.jobs || []).slice().sort((a, b) => Number(b.id) - Number(a.id));
    for (const j of jobs) {
      if (j.state !== 'done') continue;
      if (['up', 'start', 'restart'].includes(j.kind) && !j.exit_code) return;
      if (j.kind !== 'doctor') continue;
      const d = j.result && j.result.doctor;
      if (d && d.can_start === false) {
        doctorFinding = { jobId: j.id, n: (d.problems || []).length };
        if (lastStatus) renderStatus(lastStatus);
      }
      return;
    }
  } catch (_) {}
}

async function handleBusyStopJob(j, mine) {
  const base = activeBase, ep = switchEpoch;
  let reasons = [];
  try {
    const full = await api('/v1/jobs/' + encodeURIComponent(j.id), {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    reasons = (full && Array.isArray(full.busy_reasons)) ? full.busy_reasons : [];
  } catch (_) {}
  const isSingle = j.kind === 'stop';
  const svcName = j.service || (j.args && j.args.service) || '';
  const targetLabel = isSingle ? `停止 ${svcLabel(svcName).label}` : '全部停止';
  const reasonText = reasons.length ? ('正在进行：\n' + reasons.map(r => '• ' + r).join('\n') + '\n\n') : '';
  if (mine) {
    const ok = await askConfirm({
      title: '后端正在忙，强行停止？',
      body: `${reasonText}手上的活会停在半截，下次启动需重做；若正在写库版本记录，强制停止可能导致 rs-server 无法启动。`,
      okLabel: '强行停止',
      danger: true
    });
    if (base !== activeBase || ep !== switchEpoch || !ok) return;
    if (isSingle && svcName) await runJob('stop', { service: svcName, force: true }, true);
    else await runJob('down', { force: true }, true);
  } else {
    const summary = reasons.length ? '：' + reasons.join('；') : '';
    toast(`${targetLabel}未执行（后端正在忙${summary}）`, 'bad', { actionLabel: '看输出', onAction: () => showJob(j.id) });
  }
}

function onJobFinished(j) {
  const mine = myJobs.delete(String(j.id));
  const plantUiNote = settlePlantUiOpen(j);
  const label = jobLabel(j), msg = cjkSpace(j.message || '');
  if (curView === 'jobs') {
    loadJobs();
    if (selectedJobId === String(j.id)) viewJobOut(j.id);
  }
  if (['up', 'down', 'start', 'stop', 'restart'].includes(j.kind)) setTimeout(() => loadServiceVersions(true), 1500);
  // 新建站点的任务完了（成没成都一样）：这台服务器上有哪些站点重读一遍
  if (j.kind === 'create_site') loadSites();
  if (j.kind === 'doctor') { reportDoctor(j, mine); return; }
  if ((j.kind === 'down' || j.kind === 'stop') && j.state === 'done' && j.exit_code === 6) {
    handleBusyStopJob(j, mine);
    return;
  }
  if (j.state === 'rejected') {
    // 后端拒单原因同时进 /v1/notices；如无新通知再兜底提示一次
    if (mine && !(lastStatus && lastStatus.notice_seq > lastNoticeSeq)) {
      toast(cjkSpace(`${label}未执行`) + (msg ? '：' + msg : ''), 'warn');
    }
    return;
  }
  if (j.state === 'done' && !j.exit_code) { if (mine) toast(withPlantUiNote(msg || cjkSpace(`${label}完成`), plantUiNote), 'ok', startedPlantUiAct(j)); }
  else if (j.state === 'cancelled') { if (mine) toast(cjkSpace(`${label}已取消`), 'info'); }
  else toast(jobFailText(j, label, msg), 'bad', { actionLabel: '看输出', onAction: () => showJob(j.id) });
}
// 任务没做成时提示里的那句话。重新初始化房间模型的结果句自己就是完整的一句（「重新初始化失败：…」「重新初始化被中断。…」），
// 前面再套「重新初始化房间模型没做成：」就叠了两层，直接用结果句。
function jobFailText(j, label, msg) {
  if (j && j.kind === 'rebuild_rooms' && /^重新初始化/.test(msg || '')) return msg;
  return cjkSpace(`${label}没做成`) + (msg ? '：' + msg : '');
}
// 启动做成之后，提示里带一个「打开 plant-ui」（rs-server 在根路径上提供它）。单击「启动 rs-server」的那一次
// 另外会自动打开（startSingleService）；全部启动、重启只给这个按钮。
function startedPlantUiAct(j) {
  const svc = j.service || (j.args && j.args.service) || '';
  if (j.kind !== 'up' && !(['start', 'restart'].includes(j.kind) && svc === 'rs_server')) return undefined;
  const st = lastStatus;
  const rs = ((st && st.services) || []).find(s => s.name === 'rs_server');
  const href = rs && rs.enabled !== false && rs.state !== 'disabled' ? safeUrl(st.urls && st.urls.rs_server) : '';
  return href ? { actionLabel: '打开 plant-ui', onAction: () => runAct({ href }) } : undefined;
}
// 单击「启动 rs-server」之后自动打开 plant-ui，只在浏览器、面板、服务都在这台机器上时开：rs-server 报的是
// 服务那台机器的本机地址，库账号也只发给本机来源。返回不自动开的原因，'' 表示可以开。
function plantUiAutoOpenBlocker(pageHost, base) {
  if (!isLoopbackHost(pageHost)) return '面板是从别的机器上打开的';
  if (!base) return '';
  try {
    return isLoopbackHost(new URL(base).hostname) ? '' : '当前看的是另一台服务器';
  } catch (_) {
    return '当前看的是另一台服务器';
  }
}
function isLoopbackHost(host) {
  const h = String(host || '').toLowerCase();
  return h === 'localhost' || h === '::1' || h === '[::1]' || /^127\./.test(h);
}
// 启动任务结束时等待页该去哪：做成了导到 rs-server 根路径（plant-ui），没做成写一句为什么。
function plantUiAfterStart(j, st) {
  if (j.state !== 'done' || j.exit_code) {
    const what = j.state === 'cancelled' ? '启动已取消' : j.state === 'rejected' ? '启动没执行' : 'rs-server 没起好';
    return { href: '', why: `${what}，plant-ui 没有打开。回面板看提示和任务输出。` };
  }
  const href = safeUrl(st && st.urls && st.urls.rs_server);
  return href ? { href, why: '' } : { href: '', why: '面板没拿到 rs-server 的地址，plant-ui 没有打开。' };
}
function withPlantUiNote(text, note) {
  return note ? `${text.replace(/[。.]$/, '')}。${note}` : text;
}
// 启动任务 id → { tab: 点击时开好的等待页, blocker: 不自动开的原因 }
const plantUiPending = new Map();
// 新标签只能在点击的这一拍里开，等任务做完再开会被浏览器当弹窗拦掉，所以先开一张等待页。
function openPlantUiWaitingTab() {
  const tab = window.open('', '_blank');
  if (!tab) return null;
  try {
    tab.document.body.style.cssText = 'font:15px/1.7 system-ui,sans-serif;margin:3em;color:#444';
    tab.document.body.textContent = 'rs-server 正在启动，起好后这页会自动打开 plant-ui……';
  } catch (_) {}
  return tab;
}
// 启动任务结束：等待页导过去，或者写上为什么没开。没开等待页的（不在这台机器上）返回一句给提示用的说明。
function settlePlantUiOpen(j) {
  const p = plantUiPending.get(String(j.id));
  if (!p) return '';
  plantUiPending.delete(String(j.id));
  const next = plantUiAfterStart(j, lastStatus);
  if (!p.tab) return next.href && p.blocker ? `没有自动打开 plant-ui：${p.blocker}，它的地址和库账号只对服务那台机器有效。` : '';
  if (p.tab.closed) return '';
  try {
    if (next.href) {
      p.tab.opener = null;
      p.tab.location.replace(next.href);
    } else {
      p.tab.document.body.textContent = next.why;
    }
  } catch (_) {}
  return '';
}
// 换服务器之后原来那台的任务结果不会再送到这里：等待页写上原因，不再等。
function dropPlantUiOpens() {
  for (const p of plantUiPending.values()) {
    if (!p.tab || p.tab.closed) continue;
    try {
      p.tab.document.body.textContent = '面板换到了别的服务器，这页不再等 rs-server 了。';
    } catch (_) {}
  }
  plantUiPending.clear();
}
async function reportDoctor(j, mine) {
  const base = activeBase, ep = switchEpoch;
  const see = { actionLabel: '看结果', onAction: () => showJob(j.id) };
  try {
    const full = await api('/v1/jobs/' + encodeURIComponent(j.id), {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const d = full && full.result && full.result.doctor;
    if (!d) { if (mine) toast(j.message || '自检做完了', j.exit_code ? 'bad' : 'ok', see); return; }
    const n = (d.problems || []).length;
    doctorFinding = d.can_start === false ? { jobId: j.id, n } : null;
    if (mine) {
      if (d.can_start === false) toast(`自检没过：${n} 项要处理，现在不能启动`, 'bad', Object.assign({ sticky: true }, see));
      else if (n > 0) toast(`自检通过，可以启动；另有 ${n} 项要留意`, 'ok', see);
      else toast('自检通过，可以启动', 'ok', see);
    }
    if (lastStatus) renderStatus(lastStatus);
  } catch (_) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (mine) toast('自检做完了，结果没读回来', 'bad', see);
  }
}
function tick() {
  if (document.hidden) return;
  histSample();
  renderAll();
}
