// =========================================================================
// 小工具、安全校验、浮层、全局状态与 API 封装
// =========================================================================
function byId(id) { return document.getElementById(id); }
function esc(s) {
  return String(s == null ? '' : s).replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[ch]));
}
function safeUrl(raw) {
  const s = String(raw == null ? '' : raw).trim();
  // 反斜杠一律不收：浏览器把 `/\evil.com` 里的 `\` 当 `/`，等于 `//evil.com`，会跳到别的站。
  if (!s || /[\x00-\x20\x7f\\]/.test(s)) return '';
  if (/^https?:\/\//i.test(s)) {
    try {
      const u = new URL(s);
      return (u.protocol === 'http:' || u.protocol === 'https:') ? s : '';
    } catch (_) {
      return '';
    }
  }
  if (s.startsWith('/') && !s.startsWith('//')) {
    // 相对路径：照浏览器的规则解析一遍，落点必须还在本页这个源上；用解析后的写法，不用原始字符串。
    try {
      const u = new URL(s, location.origin);
      return u.origin === location.origin ? u.pathname + u.search + u.hash : '';
    } catch (_) {
      return '';
    }
  }
  return '';
}
function icon(name, cls) {
  return `<svg class="ico${cls ? ' ' + cls : ''}" aria-hidden="true"><use href="#i-${name}"/></svg>`;
}
function sleep(ms) { return new Promise(r => setTimeout(r, ms)); }
function pad2(n) { return String(n).padStart(2, '0'); }
function fmtClock(ms) { const d = new Date(ms); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`; }
function fmtNow() { return fmtClock(Date.now()); }
function parseTs(s) { if (!s) return NaN; const t = Date.parse(s); return isNaN(t) ? NaN : t; }
function fmtDateTime(s) {
  const t = parseTs(s);
  if (isNaN(t)) return s || '';
  const d = new Date(t);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${fmtClock(t)}`;
}
// 时长按决策需要的精度：2 小时 14 分；轻微负时间差（时钟微偏）钳位为 0 秒
function fmtDur(ms) {
  if (typeof ms !== 'number' || !isFinite(ms)) return '—';
  if (ms < 0) {
    if (ms < -90000) return '—';
    ms = 0;
  }
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} 分钟`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h} 小时 ${m % 60} 分`;
  return `${Math.floor(h / 24)} 天 ${h % 24} 小时`;
}
// 正在走的计时：1 分 20 秒
function fmtSpan(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} 分 ${s % 60} 秒`;
  return `${Math.floor(m / 60)} 小时 ${m % 60} 分`;
}
function fmtAgo(ms) {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s} 秒前`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} 分钟前`;
  return `${Math.floor(m / 60)} 小时前`;
}
function fmtGb(n) { if (typeof n !== 'number' || !isFinite(n)) return '—'; return n >= 100 ? String(Math.round(n)) : n.toFixed(1); }
function fmtMem(gb) { if (typeof gb !== 'number' || !isFinite(gb)) return '—'; return gb < 1 ? `${Math.round(gb * 1024)} MB` : `${gb.toFixed(1)} GB`; }
function fmtPct(p) { if (typeof p !== 'number' || !isFinite(p)) return '—'; return (p < 10 ? p.toFixed(1) : String(Math.round(p))) + '%'; }
function fmtFileSize(b) {
  if (typeof b !== 'number' || !isFinite(b)) return '—';
  if (b >= 1073741824) return (b / 1073741824).toFixed(1) + ' GB';
  if (b >= 1048576) return (b / 1048576).toFixed(1) + ' MB';
  return Math.max(1, Math.round(b / 1024)) + ' KB';
}
function hostOf(base) { return String(base || '').replace(/^https?:\/\//, ''); }
function timeoutSignal(ms) {
  if (typeof AbortSignal !== 'undefined' && AbortSignal.timeout) return AbortSignal.timeout(ms);
  const c = new AbortController();
  setTimeout(() => c.abort(), ms);
  return c.signal;
}

// 只在内容变了的时候写 DOM：每秒重画一遍也不会打断悬停、焦点和打开的菜单
function setText(id, text) { const e = byId(id); if (e && e.textContent !== text) e.textContent = text; }
function setHtml(id, html) { const e = byId(id); if (e && e._h !== html) { e.innerHTML = html; e._h = html; } }
function setTip(e, tip) {
  if (!e) return;
  if (tip) { if (e.getAttribute('data-tip') !== tip) e.setAttribute('data-tip', tip); }
  else if (e.hasAttribute('data-tip')) e.removeAttribute('data-tip');
}
function setHidden(id, hide) { const e = byId(id); if (e) e.classList.toggle('hidden', !!hide); }
// 停用用 aria-disabled 而不是 disabled：停用的按钮也要能停上去看到「为什么现在不能点」
function setOff(id, off, tip) {
  const e = byId(id);
  if (!e) return;
  if (off) { if (e.getAttribute('aria-disabled') !== 'true') e.setAttribute('aria-disabled', 'true'); }
  else if (e.hasAttribute('aria-disabled')) e.removeAttribute('aria-disabled');
  if (tip !== undefined) setTip(e, tip);
}
// 点置灰的按钮不执行，但马上亮出它的提示：按下鼠标时悬停提示已经收起，不补这一下就是「点了没反应」
document.addEventListener('click', e => {
  const t = e.target && e.target.closest ? e.target.closest('[aria-disabled="true"]') : null;
  if (!t) return;
  e.preventDefault(); e.stopPropagation();
  Tip.now(t.closest('[data-tip]'));
}, true);

// =========================================================================
// 提示框：全页只有这一套（data-tip），鼠标停留和键盘焦点都会出
// =========================================================================
const Tip = (() => {
  let cur = null, timer = 0;
  const box = () => byId('tip');
  function place(t) {
    const b = box(), r = t.getBoundingClientRect();
    const w = b.offsetWidth, h = b.offsetHeight;
    let top = r.top - h - 8;
    if (top < 8) top = Math.min(window.innerHeight - h - 8, r.bottom + 8);
    let left = r.left + r.width / 2 - w / 2;
    left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
    b.style.left = Math.round(left) + 'px';
    b.style.top = Math.round(Math.max(8, top)) + 'px';
  }
  function show(t) {
    const text = t.getAttribute('data-tip');
    if (!text) return;
    const b = box();
    b.textContent = text;
    b.classList.remove('hidden');
    place(t);
  }
  function hide() {
    clearTimeout(timer); timer = 0; cur = null;
    const b = box();
    if (b) b.classList.add('hidden');
  }
  function arm(t, delay) {
    hide();
    if (!t) return;
    cur = t;
    timer = setTimeout(() => { if (cur === t && document.contains(t)) show(t); }, delay);
  }
  document.addEventListener('mouseover', e => {
    const t = e.target && e.target.closest ? e.target.closest('[data-tip]') : null;
    if (t !== cur) arm(t, 350);
  });
  document.documentElement.addEventListener('mouseleave', hide);
  document.addEventListener('focusin', e => {
    const t = e.target && e.target.closest ? e.target.closest('[data-tip]') : null;
    let kb = false;
    try { kb = e.target.matches(':focus-visible'); } catch (_) {}
    if (t && kb) arm(t, 0);
  });
  document.addEventListener('focusout', hide);
  document.addEventListener('mousedown', hide, true);
  document.addEventListener('keydown', e => { if (e.key === 'Escape') hide(); }, true);
  window.addEventListener('scroll', e => {
    if (cur && e.target && (e.target === document || (e.target.contains && e.target.contains(cur)))) hide();
  }, true);
  return {
    hide,
    now(t) { hide(); if (t) { cur = t; show(t); } },
    sync() {
      if (!cur) return;
      if (!document.contains(cur)) { hide(); return; }
      const b = box();
      if (b.classList.contains('hidden')) return;
      const text = cur.getAttribute('data-tip');
      if (!text) hide();
      else if (b.textContent !== text) { b.textContent = text; place(cur); }
    }
  };
})();

// =========================================================================
// 弹出层：行菜单、问题列表、失败列表、通知列表都用它
// =========================================================================
const Pop = (() => {
  let anchor = null;
  const box = () => byId('pop');
  function shut() {
    const b = box();
    b.classList.add('hidden');
    b.innerHTML = '';
  }
  function close(refocus) {
    if (!anchor) return;
    const a = anchor;
    anchor = null;
    shut();
    a.setAttribute('aria-expanded', 'false');
    if (refocus && document.contains(a)) a.focus();
  }
  function open(a, html, opts) {
    opts = opts || {};
    if (anchor === a) { close(false); return; }
    close(false);
    Tip.hide();
    const b = box();
    b.innerHTML = html;
    if (opts.role) b.setAttribute('role', opts.role); else b.removeAttribute('role');
    b.classList.remove('hidden');
    anchor = a;
    a.setAttribute('aria-expanded', 'true');
    const r = a.getBoundingClientRect(), w = b.offsetWidth, h = b.offsetHeight;
    let left = opts.align === 'end' ? r.right - w : r.left;
    left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
    let top = r.bottom + 4;
    if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 4);
    b.style.left = Math.round(left) + 'px';
    b.style.top = Math.round(top) + 'px';
    const first = b.querySelector('button, a[href]');
    if (first) first.focus();
  }
  document.addEventListener('mousedown', e => {
    if (anchor && !box().contains(e.target) && !anchor.contains(e.target)) close(false);
  }, true);
  document.addEventListener('keydown', e => {
    if (!anchor) return;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(true); return; }
    if (e.key === 'Tab') { e.preventDefault(); close(true); return; }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const items = [...box().querySelectorAll('button, a[href]')];
      if (!items.length) return;
      e.preventDefault();
      const i = items.indexOf(document.activeElement);
      const n = e.key === 'ArrowDown' ? (i + 1) % items.length : (i - 1 + items.length) % items.length;
      items[n].focus();
    }
  }, true);
  window.addEventListener('scroll', e => {
    if (anchor && e.target && (e.target === document || (e.target.contains && e.target.contains(anchor)))) close(false);
  }, true);
  window.addEventListener('resize', () => close(false));
  document.addEventListener('click', e => {
    if (anchor && box().contains(e.target) && e.target.closest('.pop-item, [data-pop-close]')) close(false);
  });
  return {
    open, close,
    isOpen: () => !!anchor,
    sync() { if (anchor && !document.contains(anchor)) { anchor = null; shut(); } }
  };
})();

// =========================================================================
// 消息条：代替 alert。kind 不给就按文字判断是不是出错
// =========================================================================
function toast(msg, kind, opts) {
  const text = String(msg == null ? '' : msg);
  const k = kind || (/失败|错误|出错|超时|异常|没有|没做成|无法/.test(text) ? 'bad' : 'info');
  const box = byId('toasts');
  if (!box) return null;
  const t = document.createElement('div');
  t.className = 'toast ' + k;
  t.setAttribute('role', k === 'bad' ? 'alert' : 'status');
  const ic = k === 'bad' || k === 'warn' ? 'alert' : k === 'ok' ? 'check' : 'info';
  t.innerHTML = icon(ic) + `<span class="toast-text">${esc(text)}</span>`;
  if (opts && opts.actionLabel) {
    const a = document.createElement('button');
    a.className = 'btn-sm';
    a.textContent = opts.actionLabel;
    a.onclick = () => { t.remove(); if (opts.onAction) opts.onAction(); };
    t.appendChild(a);
  }
  const x = document.createElement('button');
  x.className = 'icon-btn sm';
  x.setAttribute('aria-label', '关闭这条消息');
  x.innerHTML = icon('x', 'sm');
  x.onclick = () => t.remove();
  t.appendChild(x);
  box.appendChild(t);
  while (box.children.length > 4) box.firstElementChild.remove();
  const ttl = opts && opts.sticky ? 0 : (k === 'bad' ? 10000 : 4500);
  if (ttl) setTimeout(() => t.remove(), ttl);
  return t;
}

// =========================================================================
// 弹窗与确认框
// =========================================================================
const modalStack = [];
function focusables(root) {
  return [...root.querySelectorAll('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])')]
    .filter(e => !e.disabled && e.type !== 'hidden' && e.offsetParent !== null);
}
function showModal(id, focusSel) {
  const m = byId(id);
  if (!m) return;
  Tip.hide();
  Pop.close(false);
  if (m.classList.contains('hidden')) {
    m._back = document.activeElement;
    m.classList.remove('hidden');
    modalStack.push(id);
  }
  const target = (focusSel && m.querySelector(focusSel)) || focusables(m.querySelector('.modal-body') || m)[0] || focusables(m)[0];
  if (target) target.focus();
}
function hideModal(id) {
  const m = byId(id);
  if (!m || m.classList.contains('hidden')) return;
  m.classList.add('hidden');
  const i = modalStack.lastIndexOf(id);
  if (i >= 0) modalStack.splice(i, 1);
  const back = m._back;
  m._back = null;
  if (back && document.contains(back) && typeof back.focus === 'function') back.focus();
}
document.addEventListener('keydown', e => {
  if (!modalStack.length) return;
  const m = byId(modalStack[modalStack.length - 1]);
  if (!m) return;
  if (e.key === 'Escape') {
    if (Pop.isOpen()) return;
    e.preventDefault();
    const fn = m.dataset.close;
    if (fn && typeof window[fn] === 'function') window[fn](); else hideModal(m.id);
  } else if (e.key === 'Tab') {
    const f = focusables(m);
    if (!f.length) return;
    const first = f[0], last = f[f.length - 1], a = document.activeElement;
    if (!m.contains(a)) { e.preventDefault(); first.focus(); }
    else if (e.shiftKey && a === first) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && a === last) { e.preventDefault(); first.focus(); }
  }
});

let confirmResolve = null;
function askConfirm(opts) {
  if (typeof opts === 'string') opts = { body: opts };
  opts = opts || {};
  if (confirmResolve) { const r = confirmResolve; confirmResolve = null; r(false); }
  return new Promise(resolve => {
    setText('confirm-title', opts.title || '请确认');
    const body = byId('confirm-body');
    body.textContent = opts.body || '';
    body.classList.toggle('hidden', !opts.body);
    const ok = byId('confirm-ok');
    ok.textContent = opts.okLabel || '确定';
    ok.className = opts.danger ? 'danger-solid' : 'primary';
    byId('confirm-cancel').textContent = opts.cancelLabel || '取消';
    confirmResolve = resolve;
    showModal('confirm-modal', opts.danger ? '#confirm-cancel' : '#confirm-ok');
  });
}
function settleConfirm(v) {
  const r = confirmResolve;
  confirmResolve = null;
  hideModal('confirm-modal');
  if (r) r(!!v);
}
function cancelConfirm() { settleConfirm(false); }

// =========================================================================
// 页面状态
// =========================================================================
let lastSeq = 0;
let lastInstance = '';
let lastNoticeSeq = 0;
let noticeReady = false;
let noticeFetching = false;
let recentNotices = [];
let lastStatus = null;
let agentInfo = null;
let logSource = 'backend';
let logLevel = 'all';
let logAfter = -1;
let logLines = [];
let logPaused = false;
let dbnumsList = [];
let selectedDbnums = new Set();
let svcVersions = {};       // name -> ServiceVersionEntry
let svcCompareMap = {};     // name -> { artifact, diff }（仅路径对比 stage:false 临时态，绝不写进 staged）
let localComparisons = {};  // name -> { artifact, diff, kind, file, files }
let pkgCmpArts = null;      // 上次「对比本地包」认出的 name -> artifact；推送后 localComparisons 会删，摘要靠它和线上重新比
const CMP_SERVER_KEY = 'aios_dash_cmp_server';
let cmpServerPref = localStorage.getItem(CMP_SERVER_KEY) || '';
let addingForCompare = false;
let peerCompare = { base: null, host: '', role: '', loading: false, err: '', services: {}, runServices: {} };
let upgradeInventory = {};  // base -> UpgradeInventory
let upgradeHistory = {};    // base -> UpgradeReport[]
let releaseSelection = null; // { release, components, files, agent, releaseJsonBytes, releaseJsonSha, byRel, dirName }
let upgradeKeys = {};       // base -> 64位十六进制密钥（仅存内存，不写 localStorage）
let upgradeModalSvc = 'backend';
let upgradeBusy = false;
let fleetCache = {};        // base -> { name, health, word, full }
let curView = 'overview';
let needsToken = false;
let clockOffset = 0;
function srvNow() { return Date.now() - clockOffset; }

// =========================================================================
// 深浅色（缺省浅色，选过的记在浏览器里）
// =========================================================================
function syncThemeButton() {
  const dark = document.documentElement.classList.contains('dark');
  const u = byId('theme-ico');
  if (u) u.setAttribute('href', dark ? '#i-sun' : '#i-moon');
  setTip(byId('btn-theme'), dark ? '切到浅色' : '切到深色');
}
function toggleTheme() {
  const isDark = document.documentElement.classList.toggle('dark');
  localStorage.setItem(THEME_KEY, isDark ? 'dark' : 'light');
  syncThemeButton();
}

// =========================================================================
// 账号登录（POST /v1/auth/login -> 会话令牌）
// =========================================================================
async function loginWithPassword(base, username, password) {
  const b = base && base !== location.origin ? normalizeServerBase(base) : '';
  const u = String(username || '').trim() || 'admin';
  const p = String(password || '');
  if (!p) throw new Error('请输入密码（默认 admin）');
  const resp = await fetch((b || '') + '/v1/auth/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Client': 'web-dashboard' },
    body: JSON.stringify({ username: u, password: p }),
    signal: typeof timeoutSignal === 'function' ? timeoutSignal(5000) : undefined
  });
  const text = await resp.text();
  let data = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) {}
  if (!resp.ok) {
    throw new Error(data.message || data.error || (resp.status === 401 ? '账号或密码不对' : '登录失败 HTTP ' + resp.status));
  }
  if (!data.token) throw new Error('代理未返回会话令牌');
  return { token: String(data.token), username: String(data.username || u) };
}

function openTokenModal(msg) {
  const m = byId('token-modal');
  byId('token-err').textContent = msg || '';
  if (!m.classList.contains('hidden')) return;
  const userEl = byId('login-username');
  const passEl = byId('login-password');
  const saved = activeBase && typeof loadSavedServers === 'function'
    ? loadSavedServers().find(x => x.base === activeBase)
    : null;
  if (userEl) userEl.value = (saved && saved.username) || localStorage.getItem('aios_agent_username') || 'admin';
  if (passEl) passEl.value = '';
  showModal('token-modal', '#login-password');
}
function closeTokenModal() { hideModal('token-modal'); }
async function saveToken() {
  const errEl = byId('token-err');
  const userEl = byId('login-username');
  const passEl = byId('login-password');
  const username = (userEl ? userEl.value.trim() : '') || 'admin';
  const password = passEl ? passEl.value : '';
  if (!password) {
    errEl.textContent = '请输入密码（默认 admin）';
    if (passEl) passEl.focus();
    return;
  }
  errEl.textContent = '正在登录…';
  try {
    const res = await loginWithPassword(activeBase, username, password);
    if (activeBase) saveServerEntry(activeBase, res.token, { username: res.username });
    else {
      token = res.token;
      localStorage.setItem(TOKEN_KEY, res.token);
      localStorage.setItem('aios_agent_username', res.username);
    }
    closeTokenModal();
    lastSeq = 0;
    lastInstance = '';
    lastNoticeSeq = 0;
    noticeReady = false;
    resetLogs();
    needsToken = false;
    conn = newConn();
    renderServerSelect();
    probeAllSites();
    startLoops();
  } catch (e) {
    errEl.textContent = e && e.message ? e.message : '登录失败';
  }
}

// =========================================================================
// 站点维度（Spec 042）：一台服务器上可以有几个站点，请求靠路径区分是哪一个
// =========================================================================
// 纯函数，不碰页面和网络。/v1/<其余> → /v1/sites/<站点>/<其余>，查询串原样；site 为空（默认站点）路径原样。
// /v1/ 下的除了没有带站点写法的那两个，一律改写，升级那一组也不例外：它只对默认站点开放，
// 带着别的站点去会被代理拒绝（501）。要固定走默认站点的调用在调用处写明 site: ''，
// 漏写的只会被拒绝，不会在看着一个站点的时候悄悄改到另一个站点上。
function sitePath(path, site) {
  if (!site || !path.startsWith('/v1/')) return path;
  const bare = path.split('?')[0];
  // 这几个没有带站点的写法（带了是 404）：问的是代理自己、这台机器上有哪些站点，或这台机器上的 broker。已经带着站点的路径也走这里，不再套一层
  if (['/v1/ping', '/v1/sites', '/v1/auth', '/v1/broker'].some(p => bare === p || bare.startsWith(p + '/'))) return path;
  return '/v1/sites/' + encodeURIComponent(site) + path.slice(3);
}

// =========================================================================
// HTTP API（统一带 X-Client: web-dashboard）
// =========================================================================
// 401 时弹框怎么说：带了会话令牌还被拒，是登录失效；没带，是还没登录（免令牌模式下的写操作也走到这里）
function authFailText(hadToken) {
  return hadToken ? '登录已失效或凭据无效，请重新登录' : '请先使用账号密码登录（默认 admin / admin）';
}

// opts.site：这次请求指哪个站点（'' 是默认站点）。没写的，发往当前服务器就按当前站点；
// 发往别的服务器（向导、导入、探测）不改写，那边有哪些站点和这边记着的当前站点没有关系。
async function api(path, opts = {}, overrideBase = null, overrideToken = null) {
  let base = overrideBase !== null ? normalizeServerBase(overrideBase) : activeBase;
  if (base === location.origin) base = '';
  const tok = overrideToken !== null ? overrideToken : getTokenForBase(base);
  const site = typeof opts.site === 'string' ? opts.site : (base === activeBase ? curSite : '');
  const headers = Object.assign({ 'Content-Type': 'application/json', 'X-Client': 'web-dashboard' }, opts.headers || {});
  if (tok) headers['Authorization'] = 'Bearer ' + tok;
  const fetchOpts = Object.assign({}, opts, { headers });
  delete fetchOpts.silentAuth;
  delete fetchOpts.site;
  const resp = await fetch((base || '') + sitePath(path, site), fetchOpts);
  if (resp.status === 401) {
    if (!opts.silentAuth && base === activeBase) {
      needsToken = true;
      renderConn();
      openTokenModal(authFailText(!!tok));
    }
    const err = new Error('需要目标服务器访问令牌 (401)');
    err.status = 401;
    err.hadToken = !!tok;
    throw err;
  }
  if (resp.status === 304) return { notModified: true };
  const text = await resp.text();
  let data = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { raw: text }; }
  if (!resp.ok) {
    const err = new Error(data.message || data.error || ('HTTP ' + resp.status));
    err.status = resp.status;
    err.code = data.error || '';
    err.data = data;
    throw err;
  }
  return data;
}
