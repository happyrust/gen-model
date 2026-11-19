// =========================================================================
// 站点创建向导（弹窗）
// =========================================================================
function getSiteTarget() {
  const raw = byId('site-target-host').value.trim();
  let base = raw ? normalizeServerBase(raw) : activeBase;
  if (base === location.origin) base = '';
  const tokVal = byId('site-target-token').value.trim();
  const tok = tokVal || getTokenForBase(base);
  return { base, tok, raw };
}

// 这个向导只管「首次配置」：对已经有站点的服务器提交，会把那个站点的配置改写掉。
// st 是刚从目标服务器取到的状态；只有明确写着「还没配置过」才放行，读不到或字段不对一律不放行。
function siteCreateGate(st) {
  const stack = st && st.stack;
  if (!stack || typeof stack !== 'object') return { ok: false, reason: 'unknown' };
  if (stack.first_run === true) return { ok: true };
  if (stack.first_run === false) return { ok: false, reason: 'configured', stackName: String(stack.name || '') };
  return { ok: false, reason: 'unknown' };
}

// 打开向导、点「连接并读取」各判一次，记个序号：晚到的旧结果不再改界面。
let siteGateSeq = 0;

// 这次打开向导后已经放行、开始写入的那台服务器（'' 是本页所在的这台），null 是还没有。
// 服务端口一写进去，那台服务器就算「已配置」了；首次配置写到一半失败，要能在同一次打开里接着提交，
// 所以对它不再按「已有站点」拦。关掉向导再打开就清掉，按已有站点处理。
let sitePassedBase = null;

function siteGateNow(st, base) {
  const g = siteCreateGate(st);
  if (!g.ok && g.reason === 'configured' && sitePassedBase !== null && sitePassedBase === base) return { ok: true, resumed: true };
  return g;
}

// 向导的三种样子：还在判定（g 为 null）、放行、拦下（g 是 siteCreateGate 的结果）。
// 不放行时表单各栏不显示、主按钮不可用，只留「目标服务器」那几行，好换一台再读。
// base 是判定的那台服务器（'' 是本页所在的这台），why 是状态没取到时的原因。
function renderSiteGate(g, base, why) {
  const open = !!(g && g.ok);
  const host = base ? hostOf(base) : location.host;
  let title = '', text = '', tip = '';
  if (!g) {
    tip = '正在确认目标服务器的配置状态';
  } else if (g.reason === 'configured') {
    title = '这台服务器已经有站点了';
    text = host + ' 上已经有站点' + (g.stackName ? '「' + g.stackName + '」' : '') + '。'
      + '在同一台机器上新建第二个站点的功能还没上线；从这里提交会改写现有站点，所以不再写入。'
      + (base === activeBase ? '要改现有站点，请到「设置」页。' : '要管理这台服务器，请用「连接 / 导入站点…」把它加进来。')
      + '要给另一台还没配置过的服务器做首次配置，把上面的「目标服务器」换成它，再点「连接并读取」。';
    tip = '目标服务器已经有站点，不能从这里提交';
  } else if (!open) {
    title = '没能确认这台服务器的配置状态';
    text = '没读到 ' + host + ' 的配置状态' + (why ? '（' + why + '）' : '') + '，不能确定它是不是已经有站点，所以不写入。'
      + '请检查地址和令牌，再点「连接并读取」。';
    tip = '没能确认目标服务器的配置状态，不能提交';
  }
  byId('site-modal').classList.toggle('gated', !open);
  setText('site-gate-title', title);
  setText('site-gate-text', text);
  setHidden('site-gate', open || !g);
  setHidden('site-gate-config', !(g && g.reason === 'configured' && base === activeBase));
  setOff('btn-create-site', !open, tip);
}

function siteGateGoConfig() {
  closeSiteModal();
  switchView('config');
}

function siteGateGoImport() {
  closeSiteModal();
  openImportSitesModal();
}

// rooms 是那台代理报的房间配置：undefined 是还没读到（照常可勾），null 是老代理不报（勾了也设不上，置灰）。
function setSiteRooms(rooms) {
  byId('site-room-enabled').checked = !rooms || rooms.enabled !== false;
  setOff('site-room-wrap', rooms === null, rooms === null ? '那台服务器上的面板服务版本较旧，不能在这里设房间开关' : '');
}

function fillSiteFormFromConfig(cfg, st) {
  const p = (cfg && cfg.project) || {};
  const svcs = {};
  for (const s of ((cfg && cfg.services) || [])) svcs[s.name] = s.port;
  byId('site-stack-name').value = (st && st.stack && st.stack.name) || 'local-site';
  byId('site-e3d-root').value = p.e3d_root || '';
  byId('site-name').value = p.name || '';
  byId('site-dir').value = p.dir || '';
  byId('site-code').value = p.code || '';
  setSelectValueWithFallback('site-version', p.e3d_version, 'e3d31');
  byId('site-mdb').value = p.mdb || 'ALL';
  byId('site-loopback').value = String(!!(cfg && cfg.listen && cfg.listen.loopback_only));
  const db = (cfg && cfg.database) || {};
  byId('site-db-host').value = db.host || '127.0.0.1';
  byId('site-db-user').value = db.user || '';
  const passEl = byId('site-db-pass');
  passEl.value = '';
  passEl.placeholder = db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）';
  byId('site-port-db').value = svcs.database || 8009;
  byId('site-port-be').value = svcs.backend || 8022;
  byId('site-port-rs').value = svcs.rs_server || 9098;
  byId('site-port-fe').value = svcs.frontend || 3100;
  setSiteRooms((cfg && cfg.rooms) || null);
}

async function connectSiteTarget() {
  const msg = byId('site-target-msg');
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    msg.className = 'field-msg err';
    msg.textContent = '✕ 目标服务器地址格式不对';
    return;
  }
  const ep = switchEpoch, seq = ++siteGateSeq;
  msg.className = 'field-msg';
  msg.textContent = '正在连接 ' + (base || location.origin) + ' …';
  try {
    const t0 = performance.now();
    const ping = await api('/v1/ping', { silentAuth: true }, base, tok);
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    if (!ping || ping.schema !== 1) {
      throw new Error(`代理协议版本不兼容（schema=${ping ? ping.schema : '?'}，需要 1）`);
    }
    const info = await api('/v1/info', { silentAuth: true }, base, tok);
    const st = await api('/v1/status', { silentAuth: true }, base, tok);
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    if (!info || info.schema !== 1 || !st || st.schema !== 1) {
      throw new Error('服务端返回了不兼容的协议版本');
    }
    const g = siteGateNow(st, base);
    // 已有站点的配置不读进表单：填进来再提交就是改写它
    const cfg = g.ok ? await api('/v1/config', { silentAuth: true }, base, tok) : null;
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    if (g.ok) {
      fillSiteFormFromConfig(cfg, st);
      loadSiteProjects();
    }
    renderSiteGate(g, base);
    const rtt = Math.max(1, Math.round(performance.now() - t0));
    msg.className = g.ok ? 'field-msg ok' : 'field-msg';
    msg.textContent = `${g.ok ? '✓ ' : ''}已连接 (${base || location.origin} · agent ${ping.agent_version || ''} · ${info.backend || ''} · ${rtt} ms)，${g.ok ? '已读取配置' : '没有读取配置'}`;
  } catch (e) {
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    renderSiteGate({ ok: false, reason: 'unknown' }, base);
    msg.className = 'field-msg err';
    msg.textContent = '✕ 连接失败: ' + e.message;
  }
}

async function openSiteModal() {
  const base = activeBase, ep = switchEpoch, seq = ++siteGateSeq;
  byId('site-msg').textContent = '';
  byId('site-msg').className = 'form-msg';
  byId('site-probe-msg').textContent = '';
  byId('site-probe-msg').className = 'field-msg';
  byId('site-target-msg').textContent = '';
  byId('site-target-msg').className = 'field-msg';
  byId('site-target-host').value = activeBase ? hostOf(activeBase) : '';
  byId('site-target-token').value = activeBase ? getActiveToken() : '';
  setSiteRooms(undefined);
  resetSitePicks();
  sitePassedBase = null;
  // 先按面板手上的状态摆样子，免得闪一下；放不放行以下面刚取到的为准，提交时还要再判一次
  const seen = siteCreateGate(lastStatus);
  renderSiteGate(seen.reason === 'unknown' ? null : seen, base);
  if (seen.reason === 'unknown') byId('site-target-msg').textContent = '正在确认这台服务器的配置状态…';
  showModal('site-modal');
  let st = null, why = '';
  try { st = await api('/v1/status', {}, base); } catch (e) { why = e.message; }
  if (base !== activeBase || ep !== switchEpoch || seq !== siteGateSeq) return;
  const g = siteCreateGate(st);
  byId('site-target-msg').textContent = '';
  renderSiteGate(g, base, why);
  if (!g.ok) return;
  try {
    const cfg = await api('/v1/config', {}, base);
    if (base !== activeBase || ep !== switchEpoch || seq !== siteGateSeq) return;
    fillSiteFormFromConfig(cfg, st);
    loadSiteProjects();
  } catch (_) {}
}

function closeSiteModal() { hideModal('site-modal'); }

function applySitePreset(mode) {
  if (mode === 'local') {
    byId('site-stack-name').value = 'local-site';
    byId('site-loopback').value = 'true';
    byId('site-db-host').value = '127.0.0.1';
    byId('site-port-db').value = 8009;
    byId('site-port-be').value = 8022;
    byId('site-port-rs').value = 9098;
    byId('site-port-fe').value = 3100;
  } else {
    byId('site-loopback').value = 'false';
  }
}

async function probeSitePath() {
  const el = byId('site-probe-msg');
  const p = byId('site-e3d-root').value.trim();
  if (!p) {
    el.className = 'field-msg err';
    el.textContent = '请先输入 E3D 根目录';
    return;
  }
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    el.className = 'field-msg err';
    el.textContent = '目标服务器地址格式不对';
    return;
  }
  const ep = switchEpoch;
  try {
    const r = await api('/v1/fs/probe?path=' + encodeURIComponent(p), { silentAuth: true }, base, tok);
    if (ep !== switchEpoch) return;
    if (r.exists && r.is_dir && r.readable) {
      el.className = 'field-msg ok';
      el.textContent = '✓ 目标服务器目录存在且可读';
      loadSiteProjects();
    } else if (r.exists && !r.is_dir) {
      el.className = 'field-msg err';
      el.textContent = '✕ 该路径是文件而不是目录';
    } else {
      el.className = 'field-msg err';
      el.textContent = '✕ 目标服务器目录不存在或不可读';
    }
  } catch (e) {
    if (ep !== switchEpoch) return;
    el.className = 'field-msg err';
    el.textContent = '检测失败: ' + e.message;
  }
}

// 「工程名称」「MDB 名称」右边的下拉框：E3D 根目录里认得出的工程、所选工程系统库里的 MDB（GET /v1/e3d/*）。
// 两个输入框照旧能手填；目标代理太老、没有这两个接口（404）时不出下拉框。
let siteProjSeq = 0, siteMdbSeq = 0, siteProjects = [], siteMdbs = [];

function setSiteFieldMsg(id, cls, text) {
  const el = byId(id);
  el.className = cls ? 'field-msg ' + cls : 'field-msg';
  el.textContent = text;
}

function fillSitePick(id, items, head) {
  const sel = byId(id);
  sel.textContent = '';
  for (const [value, label] of [['', head]].concat(items)) {
    const o = document.createElement('option');
    o.value = value;
    o.textContent = label;
    sel.appendChild(o);
  }
  sel.value = '';
  setHidden(id + '-wrap', !items.length);
}

function siteProjectFolder() {
  return byId('site-dir').value.trim() || byId('site-name').value.trim();
}

function clearSiteMdbs() {
  siteMdbSeq++;
  siteMdbs = [];
  fillSitePick('site-mdb-pick', [], '');
  setSiteFieldMsg('site-mdb-msg', '', '');
}

function resetSitePicks() {
  siteProjSeq++;
  siteProjects = [];
  fillSitePick('site-name-pick', [], '');
  clearSiteMdbs();
}

async function loadSiteProjects() {
  const seq = ++siteProjSeq;
  siteProjects = [];
  fillSitePick('site-name-pick', [], '');
  const root = byId('site-e3d-root').value.trim();
  const { base, tok, raw } = getSiteTarget();
  if (!root || (raw && !base && raw !== 'local' && raw !== 'current')) return loadSiteMdbs();
  const ep = switchEpoch;
  // 根目录里一个工程都认不出、或根目录本身不对（4xx）时，所填工程也读不出 MDB，MDB 那行就不再跟着报一遍。
  let readMdbs = true;
  try {
    const r = await api('/v1/e3d/projects?root=' + encodeURIComponent(root), { silentAuth: true }, base, tok);
    if (seq !== siteProjSeq || ep !== switchEpoch) return;
    const list = Array.isArray(r && r.projects) ? r.projects : [];
    siteProjects = list.map(p => p.name);
    fillSitePick('site-name-pick', list.map(p => [p.name, p.code ? `${p.name}（${p.code}）` : p.name]), `选工程（${list.length} 个）`);
    syncSiteProjectPick();
    if (list.length) setSiteFieldMsg('site-probe-msg', 'ok', `✓ 找到 ${list.length} 个 E3D 工程，可在「工程名称」右边下拉选`);
    else {
      readMdbs = false;
      setSiteFieldMsg('site-probe-msg', 'warn', '这个目录下没找到 E3D 工程（工程文件夹里要有 xxx000\\xxxsys）；E3D 根目录要填各工程文件夹的上一级');
    }
  } catch (e) {
    if (seq !== siteProjSeq || ep !== switchEpoch) return;
    if (!(e && e.status === 404)) setSiteFieldMsg('site-probe-msg', 'err', '✕ 列工程失败: ' + e.message);
    readMdbs = !(e && e.status >= 400 && e.status < 500);
  }
  if (readMdbs) loadSiteMdbs();
  else clearSiteMdbs();
}

function syncSiteProjectPick() {
  const folder = siteProjectFolder().toLowerCase();
  byId('site-name-pick').value = siteProjects.find(n => n.toLowerCase() === folder) || '';
}

function onSiteProjectEdited() {
  syncSiteProjectPick();
  loadSiteMdbs();
}

function pickSiteProject(name) {
  if (!name) return;
  byId('site-name').value = name;
  byId('site-dir').value = '';
  loadSiteMdbs();
}

async function loadSiteMdbs() {
  clearSiteMdbs();
  const seq = siteMdbSeq;
  const root = byId('site-e3d-root').value.trim();
  const folder = siteProjectFolder();
  const { base, tok, raw } = getSiteTarget();
  if (!root || !folder || (raw && !base && raw !== 'local' && raw !== 'current')) return;
  const ep = switchEpoch;
  setSiteFieldMsg('site-mdb-msg', '', `正在读 ${folder} 的 MDB …`);
  try {
    const q = '?root=' + encodeURIComponent(root) + '&project=' + encodeURIComponent(folder);
    const r = await api('/v1/e3d/mdbs' + q, { silentAuth: true }, base, tok);
    if (seq !== siteMdbSeq || ep !== switchEpoch) return;
    siteMdbs = Array.isArray(r && r.mdbs) ? r.mdbs : [];
    fillSitePick('site-mdb-pick', siteMdbs.map(m => [m, m]), `选 MDB（${siteMdbs.length} 个）`);
    if (siteMdbs.length) syncSiteMdbPick();
    else setSiteFieldMsg('site-mdb-msg', 'warn', `${folder} 的系统库里没有 MDB`);
  } catch (e) {
    if (seq !== siteMdbSeq || ep !== switchEpoch) return;
    if (e && e.status === 404) setSiteFieldMsg('site-mdb-msg', '', '');
    else setSiteFieldMsg('site-mdb-msg', 'err', '✕ 读 MDB 失败: ' + e.message);
  }
}

// MDB 名字不分大小写（后端也这么认），前导 / 可写可不写。
function syncSiteMdbPick() {
  if (!siteMdbs.length) return;
  const cur = byId('site-mdb').value.trim().replace(/^\/+/, '');
  const hit = siteMdbs.find(m => m.toUpperCase() === cur.toUpperCase()) || '';
  byId('site-mdb-pick').value = hit;
  const folder = siteProjectFolder();
  if (hit || !cur) setSiteFieldMsg('site-mdb-msg', 'ok', `✓ ${folder} 里有 ${siteMdbs.length} 个 MDB，可在右边下拉选`);
  else setSiteFieldMsg('site-mdb-msg', 'warn', `${folder} 的系统库里没有叫 ${cur} 的 MDB，请从右边下拉选`);
}

function pickSiteMdb(name) {
  if (!name) return;
  byId('site-mdb').value = name;
  syncSiteMdbPick();
}

async function createAndStartSite() {
  const msg = byId('site-msg');
  const btn = byId('btn-create-site');
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    msg.className = 'form-msg field-msg err';
    msg.textContent = '目标服务器地址格式不对';
    return;
  }
  const proj = {
    e3d_root: byId('site-e3d-root').value.trim(),
    name: byId('site-name').value.trim(),
    dir: byId('site-dir').value.trim(),
    code: byId('site-code').value.trim(),
    e3d_version: (byId('site-version').value || '').trim() || 'e3d31',
    mdb: byId('site-mdb').value.trim() || 'ALL'
  };
  const dbHost = byId('site-db-host').value.trim() || '127.0.0.1';
  const dbUser = byId('site-db-user').value.trim();
  const dbPass = byId('site-db-pass').value;
  const svcs = {
    database: Number(byId('site-port-db').value),
    backend: Number(byId('site-port-be').value),
    rs_server: Number(byId('site-port-rs').value),
    frontend: Number(byId('site-port-fe').value),
    loopback_only: byId('site-loopback').value === 'true',
    database_host: dbHost,
    database_user: dbUser,
    stack_name: byId('site-stack-name').value.trim() || null,
    room_enabled: byId('site-room-enabled').checked
  };
  if (dbPass) svcs.database_password = dbPass;
  const vErr = validateProjectAndPorts(proj, svcs, true, base === activeBase ? lastConfigGuard : null);
  if (vErr) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = vErr;
    return;
  }

  const ep = switchEpoch;
  btn.disabled = true;
  try {
    // 放不放行只认这一刻从要写入的那台服务器取到的状态，不看面板缓存的，也不看打开向导时判过的
    let st = null, why = '';
    try { st = await api('/v1/status', { silentAuth: true }, base, tok); } catch (e) { why = e.message; }
    if (ep !== switchEpoch) return;
    const g = siteGateNow(st, base);
    if (!g.ok) {
      siteGateSeq++;
      renderSiteGate(g, base, why);
      msg.className = 'form-msg';
      msg.textContent = '';
      return;
    }
    const anyUp = (st.services || []).some(isLocalServiceRunning);
    if (anyUp) {
      const ok = await askConfirm({
        title: `确认在 ${base ? hostOf(base) : location.host} 创建站点并启动？`,
        body: '会先停止目标服务器上正在运行的服务。',
        okLabel: '继续创建并启动',
        danger: true
      });
      if (!ok || ep !== switchEpoch) return;
    }
    sitePassedBase = base;

    if (anyUp) {
      msg.className = 'form-msg';
      msg.textContent = '1/4 正在停止目标服务器当前服务…';
      const dj = await api('/v1/jobs', {
        method: 'POST',
        silentAuth: true,
        body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'create-site' })
      }, base, tok);
      if (ep !== switchEpoch) return;
      await waitJobDone(dj.job_id != null ? dj.job_id : (dj.job && dj.job.id != null ? dj.job.id : dj.id), 90000, base, tok, ep);
      if (ep !== switchEpoch) return;
    }
    msg.className = 'form-msg';
    msg.textContent = '2/4 正在配置目标服务器端口与工作区…';
    await api('/v1/config/services', {
      method: 'PUT',
      silentAuth: true,
      body: JSON.stringify(svcs)
    }, base, tok);
    if (ep !== switchEpoch) return;

    msg.textContent = '3/4 正在写入目标服务器工程参数并自检…';
    const cj = await api('/v1/config/project', {
      method: 'PUT',
      silentAuth: true,
      body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'create-site' }))
    }, base, tok);
    if (ep !== switchEpoch) return;
    await waitJobDone(cj.job_id != null ? cj.job_id : (cj.job && cj.job.id != null ? cj.job.id : cj.id), 90000, base, tok, ep);
    if (ep !== switchEpoch) return;

    msg.textContent = '4/4 正在启动目标服务器全栈服务…';
    await api('/v1/jobs', {
      method: 'POST',
      silentAuth: true,
      body: JSON.stringify({ kind: 'up', args: {}, confirm: false, note: 'create-site' })
    }, base, tok);
    if (ep !== switchEpoch) return;

    if (base && base !== location.origin) saveServerEntry(base, tok);
    switchTargetServer(base, tok);
    closeSiteModal();
    switchView('overview');
  } catch (e) {
    if (ep !== switchEpoch) return;
    msg.className = 'form-msg field-msg err';
    msg.textContent = '创建站点失败: ' + e.message;
  } finally {
    btn.disabled = false;
  }
}
