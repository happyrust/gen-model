// =========================================================================
// 服务器管理、持久化与站点侧栏
// =========================================================================
const TOKEN_KEY = 'aios_agent_token';
const THEME_KEY = 'aios_dash_theme';
const SERVERS_KEY = 'aios_dash_servers';
const ACTIVE_SERVER_KEY = 'aios_dash_active_server';
const SIDEBAR_KEY = 'aios_dash_sidebar_collapsed';
const HIST_KEY_PREFIX = 'aios_dash_hist:';

function normalizeServerBase(raw) {
  const s = String(raw || '').trim().replace(/\/+$/, '');
  if (!s || s === 'local' || s === 'current') return '';
  if (/^[a-z][a-z0-9+.-]*:/i.test(s) && !/^https?:/i.test(s)) return '';
  const hasScheme = /^https?:\/\//i.test(s);
  const full = hasScheme ? s : ('http://' + s);
  try {
    const u = new URL(full);
    if ((u.protocol !== 'http:' && u.protocol !== 'https:') || !u.hostname) return '';
    const auth = full.replace(/^https?:\/\//i, '').split(/[/?#]/)[0];
    const hasExplicitPort = /^\[[^\]]+\]:\d+$/.test(auth) || /^[^:\[\]]+:\d+$/.test(auth);
    if (!hasScheme && !hasExplicitPort) {
      u.port = '8600';
    }
    return u.origin;
  } catch (_) {
    return '';
  }
}

function consumeUrlHashToken(locObj, histObj, storeObj) {
  const loc = locObj || (typeof location !== 'undefined' ? location : null);
  const hist = histObj || (typeof window !== 'undefined' ? window.history : null);
  const store = storeObj || (typeof localStorage !== 'undefined' ? localStorage : null);
  try {
    const rawHash = String((loc && loc.hash) || '');
    if (!rawHash || rawHash.length <= 1) return '';
    const params = new URLSearchParams(rawHash.slice(1));
    const fromHash = (params.get('token') || '').trim();
    if (!fromHash) return '';
    params.delete('token');
    const rest = params.toString();
    const clean = String(loc.pathname || '/') + String(loc.search || '') + (rest ? '#' + rest : '');
    if (hist && typeof hist.replaceState === 'function') {
      hist.replaceState(null, '', clean);
    }
    if (store) store.setItem(TOKEN_KEY, fromHash);
    return fromHash;
  } catch (_) {
    return '';
  }
}

let token = consumeUrlHashToken() || localStorage.getItem(TOKEN_KEY) || '';
let activeBase = normalizeServerBase(localStorage.getItem(ACTIVE_SERVER_KEY) || '');
if (activeBase === location.origin) activeBase = '';
let switchEpoch = 0;
let probingSites = false;
let editingServerBase = '';

function loadSavedServers() {
  try {
    const arr = JSON.parse(localStorage.getItem(SERVERS_KEY) || '[]');
    if (!Array.isArray(arr)) return [];
    const seen = new Set();
    const out = [];
    for (const item of arr) {
      if (!item || typeof item.base !== 'string') continue;
      const b = normalizeServerBase(item.base);
      if (!b || b === location.origin || seen.has(b)) continue;
      seen.add(b);
      out.push({ base: b, token: typeof item.token === 'string' ? item.token : '' });
    }
    return out;
  } catch (_) {
    return [];
  }
}

function saveServerEntry(base, tok) {
  const b = normalizeServerBase(base);
  if (!b || b === location.origin) {
    if (tok !== undefined) {
      token = tok;
      localStorage.setItem(TOKEN_KEY, tok);
    }
    return '';
  }
  const list = loadSavedServers();
  const idx = list.findIndex(x => x.base === b);
  const entry = { base: b, token: tok !== undefined ? tok : (idx >= 0 ? list[idx].token : '') };
  if (idx >= 0) list[idx] = entry; else list.push(entry);
  localStorage.setItem(SERVERS_KEY, JSON.stringify(list));
  return b;
}

function getTokenForBase(base) {
  if (!base || base === location.origin) return token;
  const hit = loadSavedServers().find(x => x.base === base);
  return (hit && hit.token) || '';
}

function getActiveToken() {
  return getTokenForBase(activeBase);
}

function renderServerSelect() {
  const sel = byId('target-server-select');
  if (sel) {
    const bases = loadSavedServers().map(x => x.base).filter(b => b && b !== location.origin);
    if (activeBase && activeBase !== location.origin && !bases.includes(activeBase)) bases.push(activeBase);
    let html = `<option value="">当前面板 (${esc(location.host)})</option>`;
    for (const b of bases) html += `<option value="${esc(b)}">${esc(hostOf(b))}</option>`;
    html += '<option value="__add__">+ 指定服务器 IP…</option>';
    sel.innerHTML = html;
    sel.value = activeBase || '';
    setTip(sel.parentElement, '现在管的是 ' + (activeBase ? hostOf(activeBase) : '当前面板 ' + location.host));
  }
  const lbl = byId('cfg-target-label');
  if (lbl) lbl.textContent = activeBase ? hostOf(activeBase) : '当前面板 (' + location.host + ')';
  renderFleetSidebar();
}

function applySidebarState(collapsed) {
  const sb = byId('fleet-sidebar');
  if (!sb) return;
  sb.classList.toggle('collapsed', collapsed);
  const b = byId('btn-sidebar-toggle');
  b.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
  setTip(b, (collapsed ? '展开站点列表' : '收起站点列表') + '（Ctrl+B）');
}

function toggleSidebar() {
  const sb = byId('fleet-sidebar');
  if (!sb) return;
  const collapsed = !sb.classList.contains('collapsed');
  applySidebarState(collapsed);
  localStorage.setItem(SIDEBAR_KEY, collapsed ? '1' : '0');
}

document.addEventListener('keydown', e => {
  if ((e.ctrlKey || e.metaKey) && String(e.key || '').toLowerCase() === 'b' && !/INPUT|TEXTAREA|SELECT/.test((document.activeElement || {}).tagName)) {
    e.preventDefault();
    toggleSidebar();
  }
});

// 一台站点好不好：和结论栏用同一个判定函数，侧栏和结论栏不会各说各的
function summarizeSiteHealth(st) {
  return siteInfo(deriveOverall(st, deriveProblems(st, null, false)), st);
}

function siteList() {
  return [{ base: '', isCurrent: true }].concat(
    loadSavedServers().filter(x => x.base && x.base !== location.origin).map(x => ({ base: x.base, isCurrent: false }))
  );
}

function renderFleetSidebar() {
  const box = byId('fleet-rows');
  if (!box) return;
  const html = siteList().map(item => {
    const isSel = (activeBase || '') === item.base;
    let info = fleetCache[item.base];
    if (isSel && activeSiteInfo) info = activeSiteInfo;
    info = info || {};
    const h = info.health || 'connecting';
    const word = info.word || '连接中';
    const addr = item.isCurrent ? location.host : hostOf(item.base);
    const title = info.name || (item.isCurrent ? '当前站点' : addr);
    const mark = h === 'ok' ? '<span class="dot ok"></span>' : h === 'bad' ? icon('x', 'sm') : h === 'warn' ? icon('alert', 'sm')
      : h === 'stopped' ? icon('square', 'sm') : h === 'busy' ? '<span class="spin"></span>' : icon('dashed', 'sm');
    const tone = h === 'ok' ? ' ok' : h === 'bad' ? ' bad' : h === 'warn' ? ' warn' : '';
    const wcls = h === 'bad' ? ' w-bad' : h === 'warn' ? ' w-warn' : '';
    const b = esc(item.base);
    const tip = esc(`${title}\n${addr}\n${info.full || word}`);
    return `<div class="site-row${isSel ? ' active' : ''}">`
      + `<button type="button" class="site-main" data-base="${b}"${isSel ? ' aria-current="true"' : ''} data-tip="${tip}">`
      + `<span class="site-mark${tone}">${mark}</span>`
      + `<span class="site-text"><span class="site-line"><span class="site-name">${esc(title)}</span><span class="site-word${wcls}">${esc(word)}</span></span>`
      + `<span class="site-sub">${esc(addr)}</span></span></button>`
      + (item.isCurrent ? '' : `<button type="button" class="site-edit" data-edit="${b}" aria-label="编辑 ${esc(addr)}" data-tip="编辑服务器">${icon('edit', 'sm')}</button>`
        + `<button type="button" class="site-del" data-del="${b}" aria-label="从列表移除 ${esc(addr)}" data-tip="从列表移除">${icon('x', 'sm')}</button>`)
      + '</div>';
  }).join('');
  if (box._h !== html) { box.innerHTML = html; box._h = html; }
}

async function removeSavedServer(base) {
  const ok = await askConfirm({
    title: `从列表移除 ${hostOf(base)}？`,
    body: '只是不再在这里显示，那台服务器不受影响。保存在这个浏览器里的令牌会一起删掉。',
    okLabel: '移除'
  });
  if (!ok) return;
  const list = loadSavedServers().filter(x => x.base !== base);
  localStorage.setItem(SERVERS_KEY, JSON.stringify(list));
  delete fleetCache[base];
  delete upgradeKeys[base];
  delete upgradeInventory[base];
  delete upgradeHistory[base];
  if (activeBase === base) switchTargetServer('');
  else renderServerSelect();
}

async function probeAllSites() {
  if (probingSites) return;
  probingSites = true;
  try {
    const targets = [{ base: '', tok: localStorage.getItem(TOKEN_KEY) || '' }].concat(
      loadSavedServers().filter(x => x.base && x.base !== location.origin).map(x => ({ base: x.base, tok: x.token || '' }))
    );
    await Promise.all(targets.map(async t => {
      const keep = (fleetCache[t.base] || {}).name || '';
      try {
        const headers = { 'X-Client': 'web-dashboard' };
        if (t.tok) headers['Authorization'] = 'Bearer ' + t.tok;
        const resp = await fetch((t.base || '') + '/v1/status?summary=1', { headers, signal: timeoutSignal(4000) });
        if (!resp.ok) {
          const word = resp.status === 401 ? '未授权' : 'HTTP ' + resp.status;
          fleetCache[t.base] = { name: keep, health: 'bad', word, full: word };
          return;
        }
        const res = await resp.json();
        if (!res || res.schema !== 1 || !Array.isArray(res.services)) {
          const word = res && typeof res.schema === 'number' && res.schema !== 1 ? '版本不符' : '内容异常';
          fleetCache[t.base] = { name: keep, health: 'bad', word, full: '代理协议或响应格式不兼容' };
          return;
        }
        fleetCache[t.base] = summarizeSiteHealth(res);
      } catch (_) {
        fleetCache[t.base] = { name: keep, health: 'bad', word: '离线', full: '连不上' };
      }
    }));
    renderFleetSidebar();
  } finally {
    probingSites = false;
  }
}

// 换一台服务器：旧的那台在路上的请求全部作废，界面回到「正在读取」
function switchTargetServer(base, tok) {
  histSave();
  let nextBase = normalizeServerBase(base);
  if (nextBase === location.origin) nextBase = '';
  switchEpoch++;
  activeBase = nextBase;
  if (tok !== undefined) saveServerEntry(activeBase, tok);
  localStorage.setItem(ACTIVE_SERVER_KEY, activeBase);
  lastSeq = 0;
  lastInstance = '';
  lastNoticeSeq = 0;
  noticeReady = false;
  recentNotices = [];
  lastStatus = null;
  agentInfo = null;
  resetLogs();
  svcVersions = {};
  svcCompareMap = {};
  localComparisons = {};
  releaseSelection = null;
  setText('pkg-cmp-summary', '');
  needsToken = false;
  conn = newConn();
  myJobs.clear();
  dropPlantUiOpens();
  jobWatchReady = false;
  lastJobId = null;
  doctorFinding = null;
  stateSince = {};
  selectedDbnums = new Set();
  dbnumsList = [];
  histLoad();
  renderServerSelect();
  renderAll();
  renderLogs();
  restartStatusPoll();
  refreshNow();
  loadAgentInfo();
  loadConfig();
  loadServiceVersions(true);
  if (curView === 'dbnums') loadDbnums();
  if (curView === 'jobs') loadJobs();
}

function onServerSelectChange(val) {
  if (val === '__add__') {
    renderServerSelect();
    promptAddServer();
    return;
  }
  switchTargetServer(val);
}

function promptAddServer() {
  editingServerBase = '';
  setText('server-modal-title', '连到另一台服务器');
  setText('btn-server-submit', '连接');
  byId('server-host').value = activeBase ? hostOf(activeBase) : '';
  byId('server-token').value = '';
  byId('server-err').textContent = '';
  const tm = byId('server-test-msg');
  tm.textContent = '';
  tm.className = 'field-msg';
  showModal('server-modal', '#server-host');
}

function openEditServerModal(base) {
  const b = normalizeServerBase(base);
  if (!b || b === location.origin) return;
  editingServerBase = b;
  setText('server-modal-title', '编辑服务器');
  setText('btn-server-submit', '保存');
  byId('server-host').value = hostOf(b);
  byId('server-token').value = '';
  byId('server-err').textContent = '';
  const tm = byId('server-test-msg');
  tm.textContent = '令牌已隐藏保存；留空表示保持原令牌不变。';
  tm.className = 'field-msg';
  showModal('server-modal', '#server-host');
}

function closeServerModal() {
  editingServerBase = '';
  hideModal('server-modal');
}

async function testServerModalConnection() {
  const errEl = byId('server-err');
  const msgEl = byId('server-test-msg');
  const btn = byId('btn-server-test');
  errEl.textContent = '';
  const raw = byId('server-host').value.trim();
  if (!raw) {
    errEl.textContent = '先填地址';
    byId('server-host').focus();
    return;
  }
  const b = normalizeServerBase(raw);
  if (!b && raw !== 'local' && raw !== 'current') {
    errEl.textContent = '地址格式不对（请填 IP 或 http(s):// 地址）';
    byId('server-host').focus();
    return;
  }
  const targetBase = b === location.origin ? '' : b;
  const tokInput = byId('server-token').value.trim();
  const tok = tokInput || getTokenForBase(targetBase || editingServerBase);
  btn.disabled = true;
  msgEl.className = 'field-msg';
  msgEl.textContent = '正在测试连接（/v1/ping + /v1/info）…';
  try {
    const t0 = performance.now();
    const pr = await fetch((targetBase || '') + '/v1/ping', {
      headers: { 'X-Client': 'web-dashboard' },
      signal: timeoutSignal(4000)
    });
    if (!pr.ok) throw new Error('/v1/ping 返回 HTTP ' + pr.status);
    const ping = await pr.json();
    if (!ping || ping.agent !== 'deploy-dash-agent') {
      throw new Error('端口上的程序不是 deploy-dash-agent');
    }
    if (ping.schema !== 1) {
      throw new Error(ping.schema < 1
        ? `代理协议过旧（schema ${ping.schema}，需要 1），请整包更新服务器代理`
        : `代理协议过新（schema ${ping.schema}，面板仅支持 1），请更新面板`);
    }
    const headers = { 'X-Client': 'web-dashboard' };
    if (tok) headers['Authorization'] = 'Bearer ' + tok;
    const ir = await fetch((targetBase || '') + '/v1/info', { headers, signal: timeoutSignal(4000) });
    if (ir.status === 401) {
      throw new Error(`代理在线（v${ping.agent_version || '—'}），但访问令牌无效或未填写 (401)`);
    }
    if (!ir.ok) throw new Error('/v1/info 返回 HTTP ' + ir.status);
    const info = await ir.json();
    if (!info || info.schema !== 1) throw new Error('/v1/info 协议版本不兼容');
    let writeModeNote = '';
    try {
      const wr = await fetch((targetBase || '') + '/v1/refresh', {
        method: 'POST',
        headers: Object.assign({ 'Content-Type': 'application/json' }, headers),
        body: '{}',
        signal: timeoutSignal(4000)
      });
      if (wr.status === 401) {
        if (tok) {
          throw new Error(`代理在线（v${ping.agent_version || '—'}），但所填访问令牌无效 (401)`);
        }
        writeModeNote = ' · 免令牌只读（执行操作需填令牌）';
      }
    } catch (we) {
      if (we && /401/.test(we.message)) throw we;
    }
    const rtt = Math.max(1, Math.round(performance.now() - t0));
    msgEl.className = 'field-msg ok';
    msgEl.textContent = `✓ 连接成功 · 代理 ${info.agent_version || ping.agent_version || '—'} · 站点 ${info.name || '未命名'} · stack ${info.stack_version || '—'} · ${info.backend || ''}${writeModeNote} · ${rtt} ms`;
  } catch (e) {
    msgEl.className = 'field-msg err';
    msgEl.textContent = '✕ ' + (e && e.message ? e.message : '连不上');
  } finally {
    btn.disabled = false;
  }
}

function submitServerModal() {
  const errEl = byId('server-err');
  errEl.textContent = '';
  const raw = byId('server-host').value.trim();
  if (!raw) {
    errEl.textContent = '先填地址';
    byId('server-host').focus();
    return;
  }
  const b = normalizeServerBase(raw);
  if (!b && raw !== 'local' && raw !== 'current') {
    errEl.textContent = '地址格式不对（请填 IP 或 http(s):// 地址）';
    byId('server-host').focus();
    return;
  }
  const tok = byId('server-token').value.trim();
  const prevEdit = editingServerBase;
  closeServerModal();

  if (!b || b === location.origin) {
    if (prevEdit && prevEdit !== location.origin) {
      const cleaned = loadSavedServers().filter(x => x.base !== prevEdit);
      localStorage.setItem(SERVERS_KEY, JSON.stringify(cleaned));
      delete fleetCache[prevEdit];
    }
    if (b === location.origin) toast('输入的是当前面板地址，已切换回当前面板', 'info');
    if (tok) switchTargetServer('', tok);
    else switchTargetServer('');
    return;
  }

  if (prevEdit) {
    const oldTok = getTokenForBase(prevEdit);
    const finalTok = tok || oldTok;
    if (prevEdit !== b) {
      const list = loadSavedServers().filter(x => x.base !== prevEdit);
      localStorage.setItem(SERVERS_KEY, JSON.stringify(list));
      delete fleetCache[prevEdit];
      if (upgradeKeys[prevEdit] && !upgradeKeys[b]) upgradeKeys[b] = upgradeKeys[prevEdit];
      delete upgradeKeys[prevEdit];
    }
    saveServerEntry(b, finalTok);
    if (activeBase === prevEdit || activeBase === b) {
      switchTargetServer(b, finalTok);
    } else {
      renderServerSelect();
      probeAllSites();
    }
    return;
  }

  const known = loadSavedServers().find(x => x.base === b);
  if (tok || !known) switchTargetServer(b, tok);
  else switchTargetServer(b);
}
