// =========================================================================
// 日志：支持 all（合并 7 源）、stack 与单服务；搜索防抖；reset 保留当次返回行
// =========================================================================
const LOG_KEEP = 800, LOG_TAIL = 300;
const LOG_ALL_SOURCES = ['database', 'backend', 'rs_server', 'frontend', 'job', 'stack', 'agent'];
const LOG_SRC_NAME = { all: '全部', database: '数据库', backend: '后端', rs_server: 'rs-server', frontend: '前端', job: '任务', stack: 'stack', agent: '面板' };
let logEpoch = 0, logLoaded = false, logErr = '';
let logFollow = true, logUnseen = 0, logUid = 0, logAbort = null, logFile = '', logCleared = false;
let logDom = { key: '', upto: 0, rows: false };
let allLogCursors = {};
let logSearchTimer = 0;

function logLv(ln) {
  const l = String(ln.level || '').toLowerCase();
  return /^(err|fatal|panic|crit)/.test(l) ? 'err' : /^warn/.test(l) ? 'warn' : 'info';
}
function logPush(entry) { entry.i = ++logUid; logLines.push(entry); }
function hlText(text, q) {
  text = String(text == null ? '' : text);
  if (!q) return esc(text);
  const low = text.toLowerCase();
  if (low.length !== text.length) return esc(text);
  let out = '', i = 0;
  for (;;) {
    const k = low.indexOf(q, i);
    if (k < 0) break;
    out += esc(text.slice(i, k)) + '<mark>' + esc(text.slice(k, k + q.length)) + '</mark>';
    i = k + q.length;
  }
  return out + esc(text.slice(i));
}
const LOG_LV_WORD = { err: 'ERROR', warn: 'WARN', info: 'INFO' };
const LOG_LV_SAME = { err: /^(?:ERROR|ERR)$/, warn: /^(?:WARN|WARNING)$/, info: /^INFO$/ };
function logText(ln, lv) {
  const text = String(ln.text == null ? '' : ln.text);
  const m = /^\[?([A-Za-z]{3,7})\]?:?[ \t]+/.exec(text);
  return m && LOG_LV_SAME[lv].test(m[1].toUpperCase()) ? text.slice(m[0].length) : text;
}
function logRowHtml(ln, q) {
  if (ln.gap) return `<div class="log-gap" data-i="${ln.i}">… 中间有 ${ln.gap} 行没取 …</div>`;
  const lv = logLv(ln);
  const srcHtml = logSource === 'all' ? `<span class="src">${esc(LOG_SRC_NAME[ln.src] || ln.src || '')}</span>` : '';
  return `<div class="log-line${lv === 'info' ? '' : ' ' + lv}" data-i="${ln.i}"><span class="t">${esc(ln.t || '')} </span>`
    + srcHtml + `<span class="lv">${LOG_LV_WORD[lv]} </span><span class="x">${hlText(logText(ln, lv), q)}</span></div>`;
}
function renderLogJump() {
  const show = !logFollow && logDom.rows;
  setHidden('log-jump', !show);
  if (show) setHtml('log-jump', icon('down', 'sm') + (logUnseen > 0 ? `回到最新 · 新 ${logUnseen} 行` : '回到最新'));
}
function onLogSearchInput() {
  clearTimeout(logSearchTimer);
  const q = (byId('log-search').value || '').trim();
  if (!q) { renderLogs(); return; }
  logSearchTimer = setTimeout(() => renderLogs(), 180);
}
function logMatchesFilter(ln, q) {
  if (ln.gap) return !q && logLevel === 'all';
  const lv = logLv(ln);
  if (logLevel === 'warn' && lv === 'info') return false;
  if (logLevel === 'err' && lv !== 'err') return false;
  if (!q) return true;
  const srcLabel = ln.src ? (LOG_SRC_NAME[ln.src] || ln.src) : '';
  return String(ln.text || '').toLowerCase().includes(q) || srcLabel.toLowerCase().includes(q);
}
function renderLogs(incremental) {
  const view = byId('log-view');
  if (!view) return;
  const q = (byId('log-search').value || '').trim().toLowerCase();
  const key = `${logEpoch}|${logSource}|${logLevel}|${q}`;
  const total = logLines.reduce((n, ln) => n + (ln.gap ? 0 : 1), 0);
  const show = ln => logMatchesFilter(ln, q);
  let appended = 0, done = false;
  if (incremental === true && logDom.rows && logDom.key === key && logLines.length) {
    const fresh = logLines.filter(ln => ln.i > logDom.upto && show(ln));
    if (fresh.length) view.insertAdjacentHTML('beforeend', fresh.map(ln => logRowHtml(ln, q)).join(''));
    const minI = logLines[0].i;
    while (view.firstElementChild && Number(view.firstElementChild.dataset.i) < minI) view.removeChild(view.firstElementChild);
    appended = fresh.reduce((n, ln) => n + (ln.gap ? 0 : 1), 0);
    logDom.upto = logUid;
    done = !!view.firstElementChild;
  }
  if (!done) {
    const rows = logLines.filter(show);
    if (!rows.length) {
      const name = LOG_SRC_NAME[logSource] || logSource;
      let msg, bad = false;
      if (logLines.length) msg = `没有符合条件的行（这里一共 ${total} 行）`;
      else if (logErr) { msg = `读不到${name}日志：${logErr}`; bad = true; }
      else if (!logLoaded) msg = `正在读取${name}日志…`;
      // 代理自己的日志只有一份，记在默认站点上（规范 042）：别的站点这个来源永远是空的，说明去哪看
      else if (logSource === 'agent' && curSite) msg = `${name}日志只有一份，记在默认站点上。切到默认站点看。`;
      else if (logCleared) msg = '已清空。有新日志会接着出现。';
      else msg = logSource === 'job' ? '还没有任务输出。' : `${name}还没有日志。`;
      view.innerHTML = `<div class="log-empty${bad ? ' bad' : ''}">${esc(msg)}</div>`;
      logDom = { key, upto: logUid, rows: false };
    } else {
      view.innerHTML = rows.map(ln => logRowHtml(ln, q)).join('');
      logDom = { key, upto: logUid, rows: true };
      logFollow = true;
    }
  }
  const shown = logDom.rows ? view.querySelectorAll('.log-line').length : 0;
  setText('log-count', !total ? '' : shown === total ? `${total} 行` : `${shown} / ${total} 行`);
  setTip(byId('log-count'), total ? `页面里只留最近 ${LOG_KEEP} 行。` + (logFile && logSource !== 'all' ? `\n完整日志在服务器上：${logFile}` : '') : '');
  if (logDom.rows) {
    if (logFollow) { view.scrollTop = view.scrollHeight; logUnseen = 0; }
    else logUnseen += appended;
  }
  renderLogJump();
}
function onLogScroll() {
  const v = byId('log-view');
  if (!v.clientHeight) return;
  const atBottom = v.scrollHeight - v.scrollTop - v.clientHeight < 24;
  if (atBottom === logFollow) return;
  logFollow = atBottom;
  if (atBottom) logUnseen = 0;
  renderLogJump();
}
function jumpLogBottom() {
  const v = byId('log-view');
  logFollow = true; logUnseen = 0;
  v.scrollTop = v.scrollHeight;
  renderLogJump();
  v.focus({ preventScroll: true });
}

async function pollAllLogSources(epoch, base, swEp, signal) {
  const heads = (lastStatus && lastStatus.log_heads) || {};
  const initPass = Object.keys(allLogCursors).length === 0;
  let anyMore = false, anyNew = false, resetOccurred = false;
  const targets = LOG_ALL_SOURCES.filter(src => {
    const cur = allLogCursors[src];
    if (cur === undefined || cur < 0) return true;
    if (typeof heads[src] === 'number') return heads[src] > cur;
    return !initPass;
  });
  for (const src of targets) {
    if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) return { aborted: true };
    let after = allLogCursors[src];
    const q = `/v1/logs?source=${encodeURIComponent(src)}`;
    if (after === undefined || after < 0) {
      const probe = await api(`${q}&after=0&max=1&wait=0`, { signal }, base);
      if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) return { aborted: true };
      after = Math.max(0, (probe.newest || 0) - 120);
    }
    const res = await api(`${q}&after=${after}&max=200&wait=0`, { signal }, base);
    if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) return { aborted: true };
    const newest = res.newest || 0;
    const lines = res.lines || [];
    let next = typeof res.next === 'number' ? res.next : after;
    if (res.reset) {
      logLines = logLines.filter(ln => ln.src !== src);
      resetOccurred = true;
    }
    if (lines.length) anyNew = true;
    for (const ln of lines) {
      const entry = Object.assign({ src }, ln);
      logPush(entry);
    }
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
  logLoaded = true; logErr = '';
  if (first || hadErr || resetOccurred) renderLogs(false);
  else if (anyNew) renderLogs(false);
  return { aborted: false, more: anyMore };
}

async function pollLogs() {
  for (;;) {
    if (logPaused || needsToken) { await sleep(400); continue; }
    if (document.hidden && logLoaded) { await sleep(2000); continue; }
    const epoch = logEpoch, base = activeBase, swEp = switchEpoch;
    const ctl = new AbortController();
    logAbort = ctl;
    const timer = setTimeout(() => ctl.abort(), 15000);
    let more = false;
    try {
      if (logSource === 'all') {
        const r = await pollAllLogSources(epoch, base, swEp, ctl.signal);
        if (r.aborted) continue;
        more = !!r.more;
      } else {
        const q = `/v1/logs?source=${encodeURIComponent(logSource)}`;
        if (logAfter < 0) {
          const probe = await api(`${q}&after=0&max=1&wait=0`, { signal: ctl.signal }, base);
          if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) continue;
          logAfter = Math.max(0, (probe.newest || 0) - LOG_TAIL);
        }
        const waitSec = (!logLoaded || document.hidden) ? 0 : 2;
        const res = await api(`${q}&after=${logAfter}&max=200&wait=${waitSec}`, { signal: ctl.signal }, base);
        if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) continue;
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
        logLoaded = true; logErr = '';
        if (lines.length) logCleared = false;
        if (logLines.length > LOG_KEEP) logLines.splice(0, logLines.length - LOG_KEEP);
        if (wasReset || first || hadErr) renderLogs(false);
        else if (logUid !== before) renderLogs(true);
      }
    } catch (e) {
      if (epoch !== logEpoch || base !== activeBase || swEp !== switchEpoch) continue;
      if (!(e && e.status === 401)) {
        logErr = e && e.status ? (/^HTTP \d+$/.test(e.message) ? '服务器返回 ' + e.message : e.message) : '连不上';
        if (!logLines.length) renderLogs(false);
      }
      await sleep(3000);
      continue;
    } finally {
      clearTimeout(timer);
    }
    if (!more) await sleep(logSource === 'all' ? 1200 : 250);
  }
}

function setPillState(groupSel, attr, val) {
  document.querySelectorAll(groupSel + ' .pill-btn').forEach(b => {
    const on = b.dataset[attr] === val;
    b.classList.toggle('active', on);
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
  });
}
function resetLogs() {
  logAfter = -1; allLogCursors = {}; logLines = []; logEpoch++; logLoaded = false; logErr = ''; logFile = ''; logCleared = false;
  logFollow = true; logUnseen = 0;
  if (logAbort) { try { logAbort.abort(); } catch (_) {} }
}
function setLogSource(src) {
  if (!src || (src === logSource && (logLoaded || !logErr))) return;
  logSource = src;
  setPillState('#log-sources', 'src', src);
  resetLogs();
  if (logPaused) togglePauseLog();
  renderLogs(false);
  if (lastStatus) renderStatus(lastStatus);
}
function focusLog(src) {
  if (curView !== 'overview') switchView('overview');
  setLogSource(src);
  const calm = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  byId('log-card').scrollIntoView({ block: 'nearest', behavior: calm ? 'auto' : 'smooth' });
}
function setLogLevel(lv) {
  logLevel = lv;
  setPillState('#log-levels', 'lv', lv);
  renderLogs(false);
}
function togglePauseLog() {
  logPaused = !logPaused;
  const b = byId('btn-log-pause');
  b.textContent = logPaused ? '继续' : '暂停';
  b.setAttribute('aria-pressed', logPaused ? 'true' : 'false');
  setTip(b, logPaused ? '已暂停：新日志先不取。点一下接着取。' : '');
}
function clearLogs() {
  logLines = []; logUnseen = 0; logCleared = true;
  renderLogs(false);
}
async function copyLogs() {
  const searchEl = byId('log-search');
  const q = ((searchEl && searchEl.value) || '').trim().toLowerCase();
  const rows = logLines.filter(ln => !ln.gap && logMatchesFilter(ln, q));
  if (!rows.length) { toast('没有可复制的日志行', 'info'); return; }
  const text = rows.map(ln => {
    const lv = LOG_LV_WORD[logLv(ln)];
    const src = logSource === 'all' && ln.src ? `[${LOG_SRC_NAME[ln.src] || ln.src}] ` : '';
    return `${ln.t ? ln.t + ' ' : ''}${src}${lv} ${logText(ln, logLv(ln))}`;
  }).join('\n');
  let ok = false;
  if (navigator.clipboard && navigator.clipboard.writeText) {
    try { await navigator.clipboard.writeText(text); ok = true; } catch (_) {}
  }
  if (!ok) {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try { ok = !!document.execCommand('copy'); } catch (_) {}
    document.body.removeChild(ta);
  }
  toast(ok ? `已复制 ${rows.length} 行日志` : '复制失败，请手动选中复制', ok ? 'ok' : 'bad');
}

// =========================================================================
// 操作
// =========================================================================
const JOB_NAME = { up: '一键启动', down: '全部停止', start: '启动', stop: '停止', restart: '重启', init: '生成模型', doctor: '自检',
  configure: '保存配置', preview_update: '更新预览', incremental_update: '增量更新', upgrade: '升级', rollback: '回到上一版', upgrade_agent: '升级代理', rebuild_rooms: '重新初始化房间模型', reinit_meta: '重新初始化必备数据' };
function errWhy(e) {
  if (e && e.status) return /^HTTP \d+$/.test(e.message) ? '服务器返回 ' + e.message : e.message;
  return '连不上 ' + (activeBase ? hostOf(activeBase) : location.host);
}
function actErrText(what, e) { return cjkSpace(`${what}没做成`) + `：${errWhy(e)}`; }
function jobIdOf(res) {
  if (!res) return null;
  return res.job_id != null ? res.job_id : (res.job && res.job.id != null ? res.job.id : res.id);
}
async function runJob(kind, args, confirmReq) {
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api('/v1/jobs', { method: 'POST', body: JSON.stringify({ kind, args: args || {}, confirm: !!confirmReq, note: 'web-dashboard' }) }, base);
    if (base !== activeBase || ep !== switchEpoch) return null;
    const id = jobIdOf(res);
    if (id != null) myJobs.add(String(id));
    return res;
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return null;
    // 401 也要说（2026-11-18）：免令牌模式（--no-auth）只放行只读 GET，写操作一律被拒。
    // 此前 401 被静默吞掉，用户点「重新初始化房间模型」看到的就是「点了没反应」。
    // 带了令牌还是 401，是令牌不对（过期、轮换过），不能说成没带令牌。
    const svc = args && args.service ? ' ' + svcLabel(args.service).label : '';
    const what = (JOB_NAME[kind] || kind) + svc;
    if (e && e.status === 401) {
      toast(`${what}没做成：` + (e.hadToken
        ? '令牌无效或已过期，请重新输入令牌'
        : '没有填令牌，写操作要带令牌（run\\gui\\agent.token，页面地址里带 #token= 即可）'), 'bad');
    } else {
      toast(actErrText(what, e), 'bad');
    }
    return null;
  }
}
async function confirmRebuildRooms() {
  const ok = await askConfirm({
    title: '重新初始化房间模型？',
    body: '会删掉全部房间数据和房间缓存（含已经生成过模型的库），再从设计文件全部重新生成：重新读取每个库的房间数据、重新生成面板、预热网格、逐库重算房间关系。\n不再读缓存，比以前慢；进行期间不能生成模型，做完才能继续。清理之后如果失败或被中断，房间数据是缺的，要再执行一次（后端重启时也会自动补齐）。',
    okLabel: '重新初始化',
    danger: true
  });
  if (!ok) return;
  await runJob('rebuild_rooms', {}, true);
}
async function confirmDown() {
  const st = lastStatus;
  const running = st ? enabledSvcs(st).filter(hasProc).map(s => s.title || s.name) : [];
  const nJobs = st && st.jobs_summary ? (st.jobs_summary.running || 0) : 0;
  const ok = await askConfirm({
    title: '全部停止？',
    body: (running.length ? `会停掉 ${running.join('、')}。` : '会停掉所有服务。') + '停着的时候网页和接口都打不开。'
      + (nJobs > 0 ? `\n后端还有 ${nJobs} 个任务在跑，会被打断。` : ''),
    okLabel: '全部停止',
    danger: true
  });
  if (!ok) return;
  await runJob('down', { force: false }, true);
}
async function refreshNow(overrideBase = null) {
  try {
    await api('/v1/refresh', { method: 'POST', body: '{}', silentAuth: true }, overrideBase !== null ? overrideBase : activeBase);
  } catch (_) {}
}
async function toggleQueue() {
  const bh = lastStatus && lastStatus.backend;
  if (!bh) return;
  const pausing = !bh.queue_paused;
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api(pausing ? '/v1/queue/pause' : '/v1/queue/resume', { method: 'POST', body: '{}' }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && res.pending) toast(pausing ? '已经请求暂停增量同步，后端应答后生效' : '已经请求恢复增量同步，后端应答后生效', 'info');
    refreshNow(base);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (!(e && e.status === 401)) toast(actErrText(pausing ? '暂停增量同步' : '恢复增量同步', e), 'bad');
  }
}
// 服务守护的开关和恢复（规范 045）。401 不在这里说：api() 已经弹出填令牌的框
async function toggleWatchdog() {
  const wd = lastStatus && lastStatus.watchdog;
  if (!wd || !hasWatchdogCap()) return;
  const on = !wd.enabled;
  const base = activeBase, ep = switchEpoch;
  try {
    await api('/v1/watchdog', { method: 'PUT', body: JSON.stringify({ enabled: on }) }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    refreshNow(base);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (!(e && e.status === 401)) toast(actErrText(on ? '打开自动重启' : '关掉自动重启', e), 'bad');
  }
}
async function resumeWatchdog(svc) {
  const { label } = svcLabel(svc);
  const base = activeBase, ep = switchEpoch;
  try {
    await api('/v1/watchdog/resume', { method: 'POST', body: JSON.stringify({ service: svc }) }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    toast(`${label} 恢复自动重启了：进程不在时接着替它起`, 'ok');
    refreshNow(base);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (!(e && e.status === 401)) toast(actErrText(`恢复${label}的自动重启`, e), 'bad');
  }
}
function openFrontend() {
  const st = lastStatus;
  const fe = ((st && st.services) || []).find(s => s.name === 'frontend');
  const url = serviceWebUrl(fe || { name: 'frontend', port: 3100 }, st);
  if (!url) {
    toast('前端链接无效或不安全', 'bad');
    return;
  }
  window.open(url, '_blank', 'noopener,noreferrer');
}
function openServiceWeb(svc, switchLog = false) {
  const st = lastStatus;
  const s = ((st && st.services) || []).find(x => x.name === svc);
  if (switchLog) setLogSource(svc);
  if (!s || s.enabled === false || s.state === 'disabled') {
    toast(`${(s && s.title) || svc} 未启用`, 'info');
    return;
  }
  if (s.state !== 'ok') {
    const why = svc === 'rs_server' ? rsServerDownReason(s) : `${s.title || svc} 还没起好`;
    toast(`${why}，起好后才能打开`, 'warn');
    return;
  }
  const url = serviceWebUrl(s, st);
  if (!url) {
    toast('页面地址无效或不安全', 'bad');
    return;
  }
  window.open(url, '_blank', 'noopener,noreferrer');
}

const VIEWS = ['overview', 'queue', 'dbnums', 'rooms', 'collab', 'config', 'jobs'];
function switchView(name) {
  if (!VIEWS.includes(name)) name = 'overview';
  curView = name;
  for (const v of VIEWS) setHidden('view-' + v, v !== name);
  document.querySelectorAll('#view-tabs .seg-btn').forEach(b => {
    const on = b.dataset.view === name;
    b.classList.toggle('active', on);
    if (on) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
  });
  if (name === 'dbnums') loadDbnums();
  if (name === 'rooms') enterRooms();
  if (name === 'collab') enterCollab();
  if (name === 'config') loadConfig();
  if (name === 'jobs') loadJobs();
  if (name === 'overview' && logFollow) { const v = byId('log-view'); v.scrollTop = v.scrollHeight; }
}
function goDbnums() { switchView('dbnums'); }
