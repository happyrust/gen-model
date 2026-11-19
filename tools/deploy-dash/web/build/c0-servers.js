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

const B64URL_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

function utf8ToBase64Url(str) {
  const bytes = new TextEncoder().encode(String(str || ''));
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
    const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
    out += B64URL_CHARS[b0 >> 2];
    out += B64URL_CHARS[((b0 & 3) << 4) | (b1 >> 4)];
    if (i + 1 < bytes.length) out += B64URL_CHARS[((b1 & 15) << 2) | (b2 >> 6)];
    if (i + 2 < bytes.length) out += B64URL_CHARS[b2 & 63];
  }
  return out;
}

function base64UrlToUtf8(raw) {
  const clean = String(raw || '').trim().replace(/\s+/g, '').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  if (!clean || clean.length % 4 === 1) throw new Error('编码长度无效');
  const out = [];
  let buf = 0, bits = 0;
  for (let i = 0; i < clean.length; i++) {
    const val = B64URL_CHARS.indexOf(clean[i]);
    if (val < 0) throw new Error('包含非法编码字符');
    buf = (buf << 6) | val;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out.push((buf >> bits) & 0xff);
    }
  }
  return new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array(out));
}

function isLoopbackOriginOrHost(raw) {
  const s = String(raw || '').trim();
  if (!s) return false;
  let h = s;
  try {
    const u = new URL(/^https?:\/\//i.test(s) ? s : ('http://' + s));
    h = u.hostname || '';
  } catch (_) {}
  h = h.replace(/^\[|\]$/g, '').toLowerCase();
  return h === 'localhost' || h === '::1' || h === '0:0:0:0:0:0:0:1' || h === '0.0.0.0' || /^127(?:\.\d{1,3}){3}$/.test(h);
}

function maskTokenPreview(tok) {
  const t = String(tok || '').trim();
  if (!t) return '不含令牌';
  if (t.length <= 8) return '已含令牌（••••）';
  return '已含令牌（••••' + t.slice(-4) + '）';
}

function sanitizeStrictShareOrigin(raw) {
  const s = String(raw || '').trim();
  if (!s || s.startsWith('//') || s.includes('\\')) return '';
  if (/^[a-z][a-z0-9+.-]*:/i.test(s) && !/^https?:\/\//i.test(s)) return '';
  return normalizeServerBase(s);
}

function encodeSiteSharePayload(sites, opts) {
  const o = opts || {};
  const withToken = o.withToken !== false;
  const clientOrigin = sanitizeStrictShareOrigin(o.clientOrigin || 'http://127.0.0.1:8600') || 'http://127.0.0.1:8600';
  const seen = new Set();
  const cleanSites = [];
  for (const item of (Array.isArray(sites) ? sites : [])) {
    if (!item) continue;
    const base = sanitizeStrictShareOrigin(item.base);
    if (!base || seen.has(base)) continue;
    seen.add(base);
    const rec = { base };
    const name = String(item.name || '').trim().slice(0, 64);
    const note = String(item.note || '').trim().slice(0, 120);
    const tok = withToken ? String(item.token || '').trim() : '';
    if (name) rec.name = name;
    if (note) rec.note = note;
    if (tok) rec.token = tok;
    cleanSites.push(rec);
    if (cleanSites.length >= 50) break;
  }
  if (!cleanSites.length) return { ok: false, error: '至少需要选择 1 台有效的服务器站点' };
  const payload = { v: 1, sites: cleanSites };
  const act = sanitizeStrictShareOrigin(o.active || '');
  if (act && seen.has(act)) payload.active = act;
  const b64 = utf8ToBase64Url(JSON.stringify(payload));
  return {
    ok: true,
    payload,
    b64,
    code: 'aios-site://' + b64,
    link: clientOrigin + '/#import=' + b64
  };
}

function normalizeParsedShareObject(obj) {
  const rawList = Array.isArray(obj) ? obj : (obj && Array.isArray(obj.sites) ? obj.sites : null);
  if (!rawList) return { ok: false, error: '分享配置缺少 sites 列表' };
  if (obj && !Array.isArray(obj) && obj.v != null && obj.v !== 1) {
    return { ok: false, error: `不支持的分享协议版本（v=${obj.v}，当前支持 1）` };
  }
  const seen = new Set();
  const sites = [];
  for (const it of rawList) {
    if (!it || typeof it !== 'object') continue;
    const base = sanitizeStrictShareOrigin(it.base || it.url || it.host || '');
    if (!base) return { ok: false, error: `包含无效或不安全的服务器地址：${String((it && (it.base || it.url || it.host)) || '').slice(0, 48)}` };
    if (seen.has(base)) continue;
    seen.add(base);
    sites.push({
      base,
      name: String(it.name || '').trim().slice(0, 64),
      note: String(it.note || '').trim().slice(0, 120),
      token: typeof it.token === 'string' ? it.token.trim() : ''
    });
    if (sites.length >= 50) break;
  }
  if (!sites.length) return { ok: false, error: '未解析到任何有效服务器站点' };
  const act = obj && !Array.isArray(obj) && obj.active ? sanitizeStrictShareOrigin(obj.active) : '';
  return { ok: true, sites, active: (act && seen.has(act)) ? act : sites[0].base };
}

function parseSiteShareInput(raw) {
  const text = String(raw || '').trim();
  if (!text) return { ok: false, error: '请先粘贴分享链接、口令或服务器地址' };
  if (text.length > 65536) return { ok: false, error: '粘贴内容过长（上限 64 KB）' };

  if (/^aios-site:\/\//i.test(text)) {
    const b64 = text.replace(/^aios-site:\/\/(?:import\/?)?/i, '').trim();
    try {
      return normalizeParsedShareObject(JSON.parse(base64UrlToUtf8(b64)));
    } catch (e) {
      return { ok: false, error: '分享口令损坏或无法解析：' + (e && e.message ? e.message : '格式错误') };
    }
  }

  if (!text.includes('\n') && text.includes('#')) {
    const hashIdx = text.indexOf('#');
    const beforeHash = text.slice(0, hashIdx).trim();
    const hashBody = text.slice(hashIdx + 1).trim();
    const hp = new URLSearchParams(hashBody);
    const imp = (hp.get('import') || '').trim();
    if (imp) {
      try {
        return normalizeParsedShareObject(JSON.parse(base64UrlToUtf8(imp)));
      } catch (e) {
        return { ok: false, error: '分享链接中的 #import 参数损坏：' + (e && e.message ? e.message : '格式错误') };
      }
    }
    const singleTok = (hp.get('token') || '').trim();
    if (singleTok) {
      const base = sanitizeStrictShareOrigin(beforeHash);
      if (!base) return { ok: false, error: '带令牌链接中的服务器地址无效' };
      const name = (hp.get('name') || '').trim().slice(0, 64);
      return { ok: true, sites: [{ base, name, note: '', token: singleTok }], active: base };
    }
  }

  if (text.startsWith('{') || text.startsWith('[')) {
    try {
      return normalizeParsedShareObject(JSON.parse(text));
    } catch (e) {
      return { ok: false, error: 'JSON 解析失败：' + (e && e.message ? e.message : '语法错误') };
    }
  }

  const lines = text.split(/\r?\n/).map(l => l.trim()).filter(l => l && !l.startsWith('#'));
  const seen = new Set();
  const sites = [];
  for (const line of lines) {
    const parts = line.split(/\s+/);
    const base = sanitizeStrictShareOrigin(parts[0]);
    if (!base) return { ok: false, error: `无法识别的链接或服务器地址：${parts[0].slice(0, 48)}` };
    if (seen.has(base)) continue;
    seen.add(base);
    const tok = parts[1] ? parts[1].trim() : '';
    const name = parts.length > 2 ? parts.slice(2).join(' ').slice(0, 64) : '';
    sites.push({ base, name, note: '', token: tok });
    if (sites.length >= 50) break;
  }
  if (!sites.length) return { ok: false, error: '未解析到有效的服务器站点' };
  return { ok: true, sites, active: sites[0].base };
}

function planSiteShareMerge(incomingSites, savedList, currentOrigin, currentToken) {
  const curOrig = sanitizeStrictShareOrigin(currentOrigin || '');
  const savedMap = new Map();
  for (const s of (Array.isArray(savedList) ? savedList : [])) {
    if (s && s.base) savedMap.set(s.base, s);
  }
  return (Array.isArray(incomingSites) ? incomingSites : []).map(it => {
    const base = it.base;
    const tok = String(it.token || '').trim();
    const name = String(it.name || '').trim().slice(0, 64);
    const note = String(it.note || '').trim().slice(0, 120);
    if (curOrig && base === curOrig) {
      const hasNewTok = !!tok && tok !== String(currentToken || '');
      return {
        base, name, note, token: tok,
        effectiveToken: tok || String(currentToken || ''),
        keptLocalToken: !tok && !!currentToken,
        action: hasNewTok ? 'self-token' : 'self-same',
        actionLabel: hasNewTok ? '当前本机面板（更新令牌）' : '当前本机面板（无需添加）',
        pillCls: hasNewTok ? 'busy' : '',
        defaultChecked: hasNewTok
      };
    }
    const prev = savedMap.get(base);
    if (!prev) {
      return {
        base, name, note, token: tok,
        effectiveToken: tok,
        keptLocalToken: false,
        action: 'add',
        actionLabel: '新增站点',
        pillCls: 'ok',
        defaultChecked: true
      };
    }
    const keptLocalToken = !tok && !!prev.token;
    const effectiveToken = tok || prev.token || '';
    const effectiveName = name || prev.name || '';
    const effectiveNote = note || prev.note || '';
    const changed = effectiveToken !== (prev.token || '') || effectiveName !== (prev.name || '') || effectiveNote !== (prev.note || '');
    return {
      base,
      name: effectiveName,
      note: effectiveNote,
      token: tok,
      effectiveToken,
      keptLocalToken,
      action: changed ? 'update' : 'same',
      actionLabel: changed ? (keptLocalToken ? '更新备注（保留原令牌）' : '更新已有站点') : '已在列表中（一致）',
      pillCls: changed ? 'busy' : '',
      defaultChecked: changed
    };
  });
}

function consumeUrlHashImport(locObj, histObj) {
  const loc = locObj || (typeof location !== 'undefined' ? location : null);
  const hist = histObj || (typeof window !== 'undefined' ? window.history : null);
  try {
    const rawHash = String((loc && loc.hash) || '');
    if (!rawHash || rawHash.length <= 1) return null;
    const params = new URLSearchParams(rawHash.slice(1));
    if (!params.has('import')) return null;
    const rawImport = (params.get('import') || '').trim();
    params.delete('import');
    const rest = params.toString();
    const clean = String(loc.pathname || '/') + String(loc.search || '') + (rest ? '#' + rest : '');
    if (hist && typeof hist.replaceState === 'function') {
      hist.replaceState(null, '', clean);
    }
    if (!rawImport) return { ok: false, error: '分享链接中的 #import 参数为空' };
    return parseSiteShareInput('aios-site://' + rawImport);
  } catch (e) {
    return { ok: false, error: '解析地址栏分享参数失败：' + (e && e.message ? e.message : '') };
  }
}

let token = consumeUrlHashToken() || localStorage.getItem(TOKEN_KEY) || '';
let pendingBootImport = consumeUrlHashImport();
let activeBase = normalizeServerBase(localStorage.getItem(ACTIVE_SERVER_KEY) || '');
if (activeBase === location.origin) activeBase = '';
// 当前站点的名字（Spec 042）。空 = 默认站点（装在安装目录里的那一个）：请求的路径不带站点，老版本的代理也认。
let curSite = '';
let switchEpoch = 0;
let probingSites = false;
let editingServerBase = '';
let shareModalSelected = new Set();
let shareLastEncoded = null;
let importPlannedItems = [];
let importSelectedIdx = new Set();
let importProbeSeq = 0;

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
      out.push({
        base: b,
        token: typeof item.token === 'string' ? item.token : '',
        name: typeof item.name === 'string' ? item.name.trim().slice(0, 64) : '',
        note: typeof item.note === 'string' ? item.note.trim().slice(0, 120) : ''
      });
    }
    return out;
  } catch (_) {
    return [];
  }
}

function saveServerEntry(base, tok, meta) {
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
  const prev = idx >= 0 ? list[idx] : { base: b, token: '', name: '', note: '' };
  const m = meta || {};
  const entry = {
    base: b,
    token: tok !== undefined ? tok : prev.token,
    name: m.name !== undefined ? String(m.name || '').trim().slice(0, 64) : (prev.name || ''),
    note: m.note !== undefined ? String(m.note || '').trim().slice(0, 120) : (prev.note || '')
  };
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
  const saved = loadSavedServers().filter(x => x.base && x.base !== location.origin);
  const nameMap = new Map(saved.map(x => [x.base, x.name || '']));
  const bases = saved.map(x => x.base);
  if (activeBase && activeBase !== location.origin && !bases.includes(activeBase)) bases.push(activeBase);
  let html = `<option value="">当前面板 (${esc(location.host)})</option>`;
  for (const b of bases) {
    const alias = nameMap.get(b);
    const label = alias ? `${alias} (${hostOf(b)})` : hostOf(b);
    html += `<option value="${esc(b)}">${esc(label)}</option>`;
  }
  html += '<option value="__add__">+ 指定服务器 IP…</option>';
  html += '<option value="__import__">+ 粘贴分享链接导入…</option>';
  for (const id of ['target-server-select', 'up-target-srv-select']) {
    const sel = byId(id);
    if (!sel) continue;
    sel.innerHTML = html;
    sel.value = activeBase || '';
    setTip(sel.parentElement, '现在管的是 ' + (activeBase ? hostOf(activeBase) : '当前面板 ' + location.host));
  }
  const lbl = byId('cfg-target-label');
  if (lbl) lbl.textContent = activeBase ? hostOf(activeBase) : '当前面板 (' + location.host + ')';
  if (typeof renderCompareServerSelects === 'function') renderCompareServerSelects();
  renderFleetSidebar();
}

function onModalTargetServerChange(val) {
  if (upgradeBusy) {
    renderServerSelect();
    toast('正在传输或升级，完成后再切换目标服务器', 'info');
    return;
  }
  if (val === '__add__') {
    renderServerSelect();
    promptAddServer();
    return;
  }
  if (val === '__import__') {
    renderServerSelect();
    openImportSitesModal();
    return;
  }
  const keepSvc = upgradeModalSvc;
  switchTargetServer(val);
  upgradeModalSvc = keepSvc;
  if (!byId('svc-upgrade-modal').classList.contains('hidden')) {
    byId('up-key-input').value = upgradeKeys[activeBase || ''] || '';
    renderUpgradeModal();
    syncUpgradeTabs();
    loadUpgradeInventory();
    loadUpgradeHistory();
  }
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
  return [{ base: '', isCurrent: true, name: '', note: '' }].concat(
    loadSavedServers().filter(x => x.base && x.base !== location.origin).map(x => ({
      base: x.base,
      isCurrent: false,
      name: x.name || '',
      note: x.note || ''
    }))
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
    const title = item.name || info.name || (item.isCurrent ? '当前站点' : addr);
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
      + (item.isCurrent
        ? `<button type="button" class="site-share only" data-share="" aria-label="分享当前站点" data-tip="分享此站点链接">${icon('share', 'sm')}</button>`
        : `<button type="button" class="site-share" data-share="${b}" aria-label="分享 ${esc(addr)}" data-tip="分享此站点链接">${icon('share', 'sm')}</button>`
          + `<button type="button" class="site-edit" data-edit="${b}" aria-label="编辑 ${esc(addr)}" data-tip="编辑服务器">${icon('edit', 'sm')}</button>`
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
  if (cmpServerPref === base) {
    cmpServerPref = '';
    localStorage.removeItem(CMP_SERVER_KEY);
  }
  if (activeBase === base) switchTargetServer('');
  else {
    renderServerSelect();
    if (typeof loadPeerServerVersions === 'function') loadPeerServerVersions(true);
  }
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
  pkgCmpArts = null;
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
  resetRooms();
  histLoad();
  renderServerSelect();
  renderAll();
  renderLogs();
  restartStatusPoll();
  refreshNow();
  loadAgentInfo();
  loadConfig();
  loadServiceVersions(true);
  if (typeof loadPeerServerVersions === 'function') loadPeerServerVersions(true);
  if (curView === 'dbnums') loadDbnums();
  if (curView === 'rooms') loadRooms(false);
  if (curView === 'jobs') loadJobs();
}

function onServerSelectChange(val) {
  if (val === '__add__') {
    renderServerSelect();
    promptAddServer();
    return;
  }
  if (val === '__import__') {
    renderServerSelect();
    openImportSitesModal();
    return;
  }
  switchTargetServer(val);
}

function promptAddServer() {
  addingForCompare = false;
  editingServerBase = '';
  setText('server-modal-title', '连到另一台服务器');
  setText('btn-server-submit', '连接');
  setHidden('btn-server-to-import', false);
  byId('server-host').value = activeBase ? hostOf(activeBase) : '';
  byId('server-name').value = '';
  byId('server-token').value = '';
  byId('server-err').textContent = '';
  const tm = byId('server-test-msg');
  tm.textContent = '';
  tm.className = 'field-msg';
  showModal('server-modal', '#server-host');
}

function promptAddCompareServer() {
  addingForCompare = true;
  editingServerBase = '';
  setText('server-modal-title', '添加待升级/对比服务器');
  setText('btn-server-submit', '保存并对比');
  setHidden('btn-server-to-import', false);
  byId('server-host').value = '';
  byId('server-name').value = '';
  byId('server-token').value = '';
  byId('server-err').textContent = '';
  const tm = byId('server-test-msg');
  tm.textContent = '保存后留在当前页面，直接拉取该服务器四个服务的版本号做实时对比。';
  tm.className = 'field-msg';
  showModal('server-modal', '#server-host');
}

function openEditServerModal(base) {
  const b = normalizeServerBase(base);
  if (!b || b === location.origin) return;
  const saved = loadSavedServers().find(x => x.base === b);
  addingForCompare = false;
  editingServerBase = b;
  setText('server-modal-title', '编辑服务器');
  setText('btn-server-submit', '保存');
  setHidden('btn-server-to-import', true);
  byId('server-host').value = hostOf(b);
  byId('server-name').value = (saved && saved.name) || '';
  byId('server-token').value = '';
  byId('server-err').textContent = '';
  const tm = byId('server-test-msg');
  tm.textContent = '令牌已隐藏保存；留空表示保持原令牌不变。';
  tm.className = 'field-msg';
  showModal('server-modal', '#server-host');
}

function closeServerModal() {
  addingForCompare = false;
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
  const alias = byId('server-name').value.trim().slice(0, 64);
  const prevEdit = editingServerBase;
  const wasCompare = addingForCompare;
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

  if (wasCompare && !prevEdit) {
    saveServerEntry(b, tok || undefined, { name: alias });
    cmpServerPref = b;
    localStorage.setItem(CMP_SERVER_KEY, b);
    renderServerSelect();
    probeAllSites();
    if (typeof loadPeerServerVersions === 'function') loadPeerServerVersions(false);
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
    saveServerEntry(b, finalTok, { name: alias });
    if (activeBase === prevEdit || activeBase === b) {
      switchTargetServer(b, finalTok);
    } else {
      renderServerSelect();
      probeAllSites();
    }
    return;
  }

  const known = loadSavedServers().find(x => x.base === b);
  saveServerEntry(b, tok || (known ? undefined : ''), { name: alias || (known ? known.name : '') });
  switchTargetServer(b);
}

// =========================================================================
// 站点配置分享链接生成与客户机快速导入同步（Spec 040）
// =========================================================================
async function copyTextWithFallback(text) {
  const val = String(text || '');
  if (!val) return false;
  if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    try {
      await navigator.clipboard.writeText(val);
      return true;
    } catch (_) {}
  }
  try {
    const ta = document.createElement('textarea');
    ta.value = val;
    ta.setAttribute('readonly', 'readonly');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    ta.style.left = '-9999px';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    return !!ok;
  } catch (_) {
    return false;
  }
}

function collectShareSiteCandidates() {
  const selfInfo = (!activeBase ? activeSiteInfo : null) || fleetCache[''] || {};
  const selfName = selfInfo.name || (agentInfo && !activeBase ? agentInfo.name : '') || '当前面板站点';
  const selfTok = localStorage.getItem(TOKEN_KEY) || token || '';
  const list = [{
    key: '__self__',
    isSelf: true,
    base: location.origin,
    name: selfName,
    note: '',
    token: selfTok
  }];
  for (const s of loadSavedServers()) {
    const fInfo = (activeBase === s.base ? activeSiteInfo : null) || fleetCache[s.base] || {};
    list.push({
      key: s.base,
      isSelf: false,
      base: s.base,
      name: s.name || fInfo.name || '',
      note: s.note || '',
      token: s.token || ''
    });
  }
  return list;
}

function getLocalAgentLanIps() {
  if (agentInfo && !activeBase && Array.isArray(agentInfo.lan_ips)) return agentInfo.lan_ips;
  return [];
}

async function ensureLocalAgentLanIps() {
  try {
    const headers = { 'X-Client': 'web-dashboard' };
    const localTok = localStorage.getItem(TOKEN_KEY) || token || '';
    if (localTok) headers['Authorization'] = 'Bearer ' + localTok;
    const resp = await fetch('/v1/info', { headers, signal: timeoutSignal(3000) });
    if (!resp.ok) return null;
    const info = await resp.json();
    return info && info.schema === 1 ? info : null;
  } catch (_) {
    return null;
  }
}

function renderShareLoopbackHelper(localInfo) {
  const needSelf = shareModalSelected.has('__self__') && isLoopbackOriginOrHost(location.hostname);
  setHidden('share-loopback-box', !needSelf);
  if (!needSelf) return;
  const port = location.port || '8600';
  const info = localInfo || (!activeBase ? agentInfo : null);
  const ips = (info && Array.isArray(info.lan_ips)) ? info.lan_ips : [];
  const inp = byId('share-self-host');
  if (!inp.value.trim() && ips.length) {
    inp.value = `${ips[0]}:${port}`;
  }
  const chipsEl = byId('share-lan-chips');
  if (ips.length) {
    chipsEl.innerHTML = '<span>检测到的本机局域网地址：</span>' + ips.map(ip => {
      const hp = `${ip}:${port}`;
      return `<button type="button" class="chip" data-lan-host="${esc(hp)}">${esc(hp)}</button>`;
    }).join('');
  } else {
    chipsEl.innerHTML = '<span>请填入客户机可访问本机的局域网 IP（如 <code>192.168.x.x:' + esc(port) + '</code>）</span>';
  }
  const listenStr = (info && info.listen) || '';
  const warnEl = byId('share-listen-warn');
  if (listenStr && isLoopbackOriginOrHost(listenStr)) {
    warnEl.textContent = `提醒：当前本机代理仅监听 ${listenStr}（回环模式），其他客户机连过来前请确保服务端以 --listen 0.0.0.0:${port} 启动并放行防火墙。`;
    warnEl.classList.remove('hidden');
  } else {
    warnEl.textContent = '';
    warnEl.classList.add('hidden');
  }
}

function renderShareSiteChecklist() {
  const cands = collectShareSiteCandidates();
  const box = byId('share-site-list');
  box.innerHTML = cands.map(c => {
    const checked = shareModalSelected.has(c.key) ? ' checked' : '';
    const title = c.name || hostOf(c.base);
    const selfBadge = c.isSelf ? '<span class="st-pill">本机当前面板</span>' : '';
    return `<label class="share-row">`
      + `<input type="checkbox" data-share-key="${esc(c.key)}"${checked}>`
      + `<span class="share-row-main">`
      + `<span class="share-row-title"><span>${esc(title)}</span>${selfBadge}<span class="share-tok-tag">${esc(maskTokenPreview(c.token))}</span></span>`
      + `<span class="share-row-sub">${esc(c.base)}</span>`
      + `</span></label>`;
  }).join('');
}

function refreshShareOutput() {
  const withToken = byId('share-with-token').checked;
  const secEl = byId('share-sec-note');
  if (withToken) {
    secEl.className = 'cfg-alert';
    secEl.innerHTML = `<svg class="ico sm" aria-hidden="true"><use href="#i-alert"/></svg><span>链接内含服务器管理权限访问令牌，请仅通过可信渠道发给团队成员；取消勾选则仅分享地址与名称（64 位升级签名密钥永不导出）。</span>`;
  } else {
    secEl.className = 'field-msg';
    secEl.textContent = '当前未包含访问令牌：客户机导入后可看到站点地址与名称，执行操作前需单独填入令牌。';
  }

  renderShareLoopbackHelper();
  const cands = collectShareSiteCandidates();
  const msgEl = byId('share-msg');
  const outEl = byId('share-link-out');
  const btnLink = byId('btn-copy-share-link');
  const btnCode = byId('btn-copy-share-code');
  msgEl.className = 'field-msg';
  msgEl.textContent = '';

  const chosen = [];
  for (const c of cands) {
    if (!shareModalSelected.has(c.key)) continue;
    let effBase = c.base;
    if (c.isSelf && isLoopbackOriginOrHost(location.hostname)) {
      const overrideRaw = byId('share-self-host').value.trim();
      const overrideBase = sanitizeStrictShareOrigin(overrideRaw);
      if (!overrideBase || isLoopbackOriginOrHost(overrideBase)) {
        shareLastEncoded = null;
        outEl.value = '';
        btnLink.disabled = true;
        btnCode.disabled = true;
        msgEl.className = 'field-msg warn';
        msgEl.textContent = '请先在上方填写客户机可访问本机的真实局域网 IP（不能用 127.0.0.1 / localhost，否则客户机会连回它自己）。';
        return;
      }
      effBase = overrideBase;
    }
    chosen.push({ base: effBase, name: c.name, note: c.note, token: c.token });
  }

  const clientOrigRaw = byId('share-client-origin').value.trim() || 'http://127.0.0.1:8600';
  const enc = encodeSiteSharePayload(chosen, {
    withToken,
    clientOrigin: clientOrigRaw,
    active: activeBase || (chosen[0] && chosen[0].base) || ''
  });
  if (!enc.ok) {
    shareLastEncoded = null;
    outEl.value = '';
    btnLink.disabled = true;
    btnCode.disabled = true;
    msgEl.className = 'field-msg warn';
    msgEl.textContent = enc.error;
    return;
  }
  shareLastEncoded = enc;
  outEl.value = enc.link;
  btnLink.disabled = false;
  btnCode.disabled = false;
  msgEl.textContent = `已就绪：共 ${enc.payload.sites.length} 台站点（${withToken ? '含访问令牌' : '不含令牌'}）。客户机点开链接或在「连接 / 导入站点」中粘贴即可同步。`;
}

async function openShareSitesModal(onlyKey) {
  const cands = collectShareSiteCandidates();
  shareModalSelected.clear();
  if (onlyKey !== undefined) {
    shareModalSelected.add(onlyKey === '' ? '__self__' : onlyKey);
  } else {
    const remotes = cands.filter(c => !c.isSelf);
    if (remotes.length) remotes.forEach(c => shareModalSelected.add(c.key));
    else shareModalSelected.add('__self__');
  }
  renderShareSiteChecklist();
  refreshShareOutput();
  showModal('site-share-modal');
  if (isLoopbackOriginOrHost(location.hostname)) {
    const localInfo = await ensureLocalAgentLanIps();
    if (localInfo && !byId('site-share-modal').classList.contains('hidden')) {
      renderShareLoopbackHelper(localInfo);
      refreshShareOutput();
    }
  }
}

function closeShareSitesModal() {
  hideModal('site-share-modal');
}

function toggleAllShareSites(on) {
  shareModalSelected.clear();
  if (on) collectShareSiteCandidates().forEach(c => shareModalSelected.add(c.key));
  renderShareSiteChecklist();
  refreshShareOutput();
}

function onShareSelfHostInput() {
  refreshShareOutput();
}

async function copyShareOutput(kind) {
  if (!shareLastEncoded) return;
  const text = kind === 'code' ? shareLastEncoded.code : shareLastEncoded.link;
  const ok = await copyTextWithFallback(text);
  const label = kind === 'code' ? '通用分享口令' : '客户机导入链接';
  if (ok) {
    toast(`已复制${label}（共 ${shareLastEncoded.payload.sites.length} 台站点）`, 'ok');
  } else {
    const inp = byId('share-link-out');
    inp.value = text;
    inp.focus();
    inp.select();
    toast('浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制', 'info');
  }
}

function switchManualToImportModal() {
  closeServerModal();
  openImportSitesModal();
}

function switchImportToManualAdd() {
  closeImportSitesModal();
  promptAddServer();
}

function syncImportConfirmButton() {
  const n = importSelectedIdx.size;
  const btn = byId('btn-site-import-confirm');
  btn.disabled = n === 0;
  btn.textContent = n > 0 ? `导入选中站点（${n} 台）` : '导入选中站点';
}

function renderImportPreviewList() {
  const box = byId('site-import-preview');
  if (!importPlannedItems.length) {
    box.innerHTML = '';
    box.classList.add('hidden');
    setHidden('btn-import-reprobe', true);
    syncImportConfirmButton();
    return;
  }
  box.classList.remove('hidden');
  setHidden('btn-import-reprobe', false);
  box.innerHTML = importPlannedItems.map((it, idx) => {
    const checked = importSelectedIdx.has(idx) ? ' checked' : '';
    const title = it.name || hostOf(it.base);
    const pillCls = it.pillCls ? ' ' + it.pillCls : '';
    const probeText = it.probeText || '正在检测连通…';
    const probeCls = it.probeTone ? ' ' + it.probeTone : '';
    return `<label class="share-row">`
      + `<input type="checkbox" data-imp-idx="${idx}"${checked}>`
      + `<span class="share-row-main">`
      + `<span class="share-row-title"><span>${esc(title)}</span><span class="st-pill${pillCls}">${esc(it.actionLabel)}</span><span class="share-tok-tag">${esc(maskTokenPreview(it.token))}</span></span>`
      + `<span class="share-row-sub">${esc(it.base)}${it.note ? ' · ' + esc(it.note) : ''}</span>`
      + `<span class="share-row-tags"><span id="imp-probe-${idx}" class="share-probe${probeCls}">${esc(probeText)}</span></span>`
      + `</span></label>`;
  }).join('');
  syncImportConfirmButton();
}

async function probeImportCandidates() {
  const seq = ++importProbeSeq;
  if (!importPlannedItems.length) return;
  importPlannedItems.forEach((it, idx) => {
    it.probeText = '正在检测连通…';
    it.probeTone = '';
    const el = byId('imp-probe-' + idx);
    if (el) { el.className = 'share-probe'; el.textContent = it.probeText; }
  });
  await Promise.all(importPlannedItems.map(async (it, idx) => {
    try {
      const targetUrl = (it.base === location.origin ? '' : it.base);
      const pr = await fetch(targetUrl + '/v1/ping', {
        headers: { 'X-Client': 'web-dashboard' },
        signal: timeoutSignal(3500)
      });
      if (seq !== importProbeSeq) return;
      if (!pr.ok) throw new Error('HTTP ' + pr.status);
      const ping = await pr.json();
      if (!ping || ping.agent !== 'deploy-dash-agent') throw new Error('非面板代理端口');
      const headers = { 'X-Client': 'web-dashboard' };
      if (it.effectiveToken) headers['Authorization'] = 'Bearer ' + it.effectiveToken;
      const ir = await fetch(targetUrl + '/v1/info', { headers, signal: timeoutSignal(3500) });
      if (seq !== importProbeSeq) return;
      if (ir.status === 401) {
        it.probeTone = 'warn';
        it.probeText = `代理在线（v${ping.agent_version || '—'}）· 需访问令牌`;
      } else if (ir.ok) {
        const info = await ir.json();
        if (!it.name && info && info.name) it.discoveredName = String(info.name).trim().slice(0, 64);
        it.probeTone = 'ok';
        it.probeText = `✓ 在线 · 站点 ${info && info.name ? info.name : '未命名'} · 代理 v${(info && info.agent_version) || ping.agent_version || '—'}`;
      } else {
        it.probeTone = 'warn';
        it.probeText = `代理在线 · /v1/info HTTP ${ir.status}`;
      }
    } catch (e) {
      if (seq !== importProbeSeq) return;
      it.probeTone = 'bad';
      it.probeText = '✕ 暂不可达（' + (e && e.message ? e.message : '连接超时或离线') + '，仍可先导入保存）';
    }
    const el = byId('imp-probe-' + idx);
    if (el) {
      el.className = 'share-probe' + (it.probeTone ? ' ' + it.probeTone : '');
      el.textContent = it.probeText;
    }
  }));
}

function applyParsedImportResult(res) {
  const msgEl = byId('site-import-msg');
  importSelectedIdx.clear();
  if (!res || !res.ok) {
    importPlannedItems = [];
    msgEl.className = 'field-msg err';
    msgEl.textContent = (res && res.error) ? ('✕ ' + res.error) : '';
    renderImportPreviewList();
    return;
  }
  const saved = loadSavedServers();
  const curTok = localStorage.getItem(TOKEN_KEY) || token || '';
  importPlannedItems = planSiteShareMerge(res.sites, saved, location.origin, curTok);
  importPlannedItems.activeHint = res.active || '';
  importPlannedItems.forEach((it, idx) => {
    if (it.defaultChecked) importSelectedIdx.add(idx);
  });
  if (importSelectedIdx.size === 0 && importPlannedItems.length === 1 && importPlannedItems[0].action === 'same') {
    importSelectedIdx.add(0);
  }
  msgEl.className = 'field-msg ok';
  msgEl.textContent = `已解析出 ${importPlannedItems.length} 台服务器站点，请核对勾选后确认导入：`;
  renderImportPreviewList();
  probeImportCandidates();
}

function onImportInputChanged() {
  const raw = byId('site-import-input').value.trim();
  if (!raw) {
    importPlannedItems = [];
    importSelectedIdx.clear();
    const msgEl = byId('site-import-msg');
    msgEl.className = 'field-msg';
    msgEl.textContent = '';
    renderImportPreviewList();
    return;
  }
  applyParsedImportResult(parseSiteShareInput(raw));
}

function openImportSitesModal(prefillRaw, preParsed) {
  importProbeSeq++;
  const inp = byId('site-import-input');
  inp.value = prefillRaw || '';
  const msgEl = byId('site-import-msg');
  msgEl.className = 'field-msg';
  msgEl.textContent = '';
  importPlannedItems = [];
  importSelectedIdx.clear();
  renderImportPreviewList();
  showModal('site-import-modal', preParsed ? '#btn-site-import-confirm' : '#site-import-input');
  if (preParsed) {
    if (!preParsed.ok) {
      msgEl.className = 'field-msg err';
      msgEl.textContent = '✕ 分享链接解析失败：' + (preParsed.error || '格式无效');
    } else {
      inp.value = `（来自打开的分享链接，共 ${preParsed.sites.length} 台站点，地址栏密文已自动擦除）`;
      inp.select();
      applyParsedImportResult(preParsed);
    }
  } else if (prefillRaw) {
    onImportInputChanged();
  }
}

function closeImportSitesModal() {
  importProbeSeq++;
  hideModal('site-import-modal');
}

function confirmImportSites() {
  if (!importSelectedIdx.size) return;
  let added = 0, updated = 0, selfUpdated = false;
  let firstRemoteBase = '';
  const activeHint = importPlannedItems.activeHint || '';
  let switchCandidate = '';

  for (let i = 0; i < importPlannedItems.length; i++) {
    if (!importSelectedIdx.has(i)) continue;
    const it = importPlannedItems[i];
    if (it.base === location.origin) {
      if (it.token) {
        token = it.token;
        localStorage.setItem(TOKEN_KEY, it.token);
        selfUpdated = true;
      }
      continue;
    }
    const finalName = it.name || it.discoveredName || '';
    const tokArg = it.token ? it.token : undefined;
    saveServerEntry(it.base, tokArg, { name: finalName, note: it.note || undefined });
    if (it.action === 'add') added++;
    else updated++;
    if (!firstRemoteBase) firstRemoteBase = it.base;
    if (activeHint && it.base === activeHint) switchCandidate = it.base;
  }

  const doSwitch = byId('site-import-switch').checked;
  const targetSwitch = switchCandidate || firstRemoteBase;
  closeImportSitesModal();
  renderServerSelect();
  probeAllSites();
  if (typeof loadPeerServerVersions === 'function') loadPeerServerVersions(false);

  if (doSwitch && targetSwitch && targetSwitch !== location.origin) {
    switchTargetServer(targetSwitch);
  } else if (selfUpdated && !activeBase) {
    needsToken = false;
    refreshNow();
    loadAgentInfo();
    loadConfig();
    loadServiceVersions(true);
  }

  const parts = [];
  if (added) parts.push(`新增 ${added} 台`);
  if (updated) parts.push(`更新 ${updated} 台`);
  if (selfUpdated) parts.push('已更新当前面板令牌');
  toast('站点同步完成：' + (parts.join('，') || '配置已就绪'), 'ok');
}

function checkPendingHashImport() {
  const boot = pendingBootImport;
  pendingBootImport = null;
  const res = boot || consumeUrlHashImport();
  if (!res) return;
  openImportSitesModal('', res);
}
