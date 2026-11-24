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

// 这个向导有两种用法，看目标服务器这一刻的情况：
// - 还没配置过（first_run 是 true）：给它做首次配置，写的是它的默认站点（mode 'first'）。
// - 已经有站点、它的面板服务会管多个站点（能力表里有 sites.v1）：在它上面再新建一个站点（mode 'new'），不碰已有的站点。
// 已经有站点、面板服务却不会管多个站点：从这里提交会把现有站点的配置改写掉，拦下。
// st 是刚从目标服务器取到的状态，info 是它的 /v1/info；读不到或字段不对一律不放行。
function siteCreateGate(st, info) {
  const stack = st && st.stack;
  if (!stack || typeof stack !== 'object') return { ok: false, reason: 'unknown' };
  if (stack.first_run === true) return { ok: true, mode: 'first' };
  if (stack.first_run !== false) return { ok: false, reason: 'unknown' };
  if (info && Array.isArray(info.caps) && info.caps.includes('sites.v1')) return { ok: true, mode: 'new' };
  return { ok: false, reason: 'configured', siteName: siteNameOf(st) };
}

// 打开向导、点「连接并读取」各判一次，记个序号：晚到的旧结果不再改界面。
let siteGateSeq = 0;

// 这次打开向导后已经放行、开始写入的那台服务器（'' 是本页所在的这台），null 是还没有。
// 服务端口一写进去，那台服务器就算「已配置」了；首次配置写到一半失败，要能在同一次打开里接着提交，
// 所以对它不再按「已有站点」拦。关掉向导再打开就清掉，按已有站点处理。
let sitePassedBase = null;

// 向导现在摆的是哪一种表单：'first' 首次配置，'new' 新建站点，'' 还没放行。
// 提交时按那一刻取到的状态再判一次：判出来的和摆着的不是同一种就不写，重新读过再让人核对。
let siteMode = '';

function siteGateNow(st, info, base) {
  const g = siteCreateGate(st, info);
  const configured = g.mode === 'new' || g.reason === 'configured';
  if (configured && sitePassedBase !== null && sitePassedBase === base) return { ok: true, mode: 'first', resumed: true };
  return g;
}

// 读目标服务器这一刻的状态，判一次。已经有站点的再读它的能力表（看它会不会管多个站点）；
// 这次打开里已经放行、写到一半的那台不用读。哪一步没读到都算没能确认。
// 向导的请求一律指明默认站点（site: ''）：面板这时看的可能是这台服务器上的另一个站点，
// 而首次配置写的是默认站点，新建站点的接口和任务也都不带站点。
async function readSiteGate(base, tok, silent) {
  const opts = () => (silent ? { silentAuth: true, site: '' } : { site: '' });
  let st = null, info = null, why = '';
  try {
    st = await api('/v1/status', opts(), base, tok);
    const configured = !!(st && st.stack && st.stack.first_run === false);
    if (configured && sitePassedBase !== base) info = await api('/v1/info', opts(), base, tok);
  } catch (e) {
    st = null;
    why = e.message;
  }
  return { st, why, g: siteGateNow(st, info, base) };
}

// 向导的几种样子：还在判定（g 为 null）、放行（首次配置或新建站点）、拦下（g 是 siteCreateGate 的结果）。
// 不放行时表单各栏不显示、主按钮不可用，只留「目标服务器」那几行，好换一台再读。
// base 是判定的那台服务器（'' 是本页所在的这台），why 是状态没取到时的原因。
function renderSiteGate(g, base, why) {
  const open = !!(g && g.ok);
  const host = base ? hostOf(base) : location.host;
  siteMode = open ? g.mode : '';
  const fresh = siteMode === 'new';
  let title = '', text = '', tip = '';
  if (!g) {
    tip = '正在确认目标服务器的配置状态';
  } else if (g.reason === 'configured') {
    title = '这台服务器已经有站点了';
    text = host + ' 上已经有站点' + (g.siteName ? '「' + g.siteName + '」' : '') + '。'
      + '它上面的面板服务还不能在同一台机器上管几个站点（版本较旧）；从这里提交会改写现有站点，所以不再写入。'
      + '把那台服务器升级到新版本以后，就能从这里再建站点。'
      + (base === activeBase ? '要改现有站点，请到「设置」页。' : '要管理这台服务器，请用「连接 / 导入站点…」把它加进来。')
      + '要给另一台还没配置过的服务器做首次配置，把上面的「目标服务器」换成它，再点「连接并读取」。';
    tip = '目标服务器已经有站点，不能从这里提交';
  } else if (!open) {
    title = '没能确认这台服务器的配置状态';
    text = '没读到 ' + host + ' 的配置状态' + (why ? '（' + why + '）' : '') + '，不能确定它是不是已经有站点，所以不写入。'
      + '请检查地址和令牌，再点「连接并读取」。';
    tip = '没能确认目标服务器的配置状态，不能提交';
  }
  const modal = byId('site-modal');
  modal.classList.toggle('gated', !open);
  modal.classList.toggle('mode-new', fresh);
  setText('site-modal-title', fresh ? '新建站点' : '创建站点');
  setText('site-modal-desc', fresh
    ? '在 ' + host + ' 上再建一个站点：程序从现有安装里拷一份，放进它自己的文件夹；端口、数据和配置都和已有的站点分开，已有的站点不受影响。'
    : '配好并启动一个站点：校验工程目录，写入配置，再把全套服务重新启动。');
  setText('site-name-msg', fresh ? '站点就用这个名字，建好以后不能改。' : '');
  setText('btn-create-site', fresh ? '新建站点并启动' : '创建站点并启动');
  setText('site-gate-title', title);
  setText('site-gate-text', text);
  setHidden('site-gate', open || !g);
  setHidden('site-gate-config', !(g && g.reason === 'configured' && base === activeBase));
  setOff('btn-create-site', !open, tip);
}

// 向导下半截的三种样子：'' 表单，'job' 新建任务的进度，'done' 建好以后要放行的端口。后两种表单收起；
// 建好以后顶上那句「再建一个站点」的说明也收起。
function renderSiteStage(stage) {
  byId('site-modal').classList.toggle('busy', !!stage);
  setHidden('site-modal-desc', stage === 'done');
  setHidden('site-job', stage !== 'job');
  setHidden('site-done', stage !== 'done');
  setHidden('btn-cancel-site-job', stage !== 'job');
  setHidden('btn-create-site', !!stage);
  setHidden('btn-site-done', stage !== 'done');
  setHidden('btn-close-site', stage === 'done');
  setText('btn-close-site', stage === 'job' ? '关闭' : '取消');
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

// 首次配置的表单：照那台服务器默认站点现在的配置填（还没配置过，里面是发布包带的缺省值）。
function fillSiteFormFromConfig(cfg) {
  const p = (cfg && cfg.project) || {};
  const svcs = {};
  for (const s of ((cfg && cfg.services) || [])) svcs[s.name] = s.port;
  byId('site-e3d-root').value = p.e3d_root || '';
  byId('site-name').value = p.name || '';
  byId('site-dir').value = p.dir || '';
  byId('site-code').value = p.code || '';
  setSelectValueWithFallback('site-version', p.e3d_version, 'e3d31');
  byId('site-mdb').value = p.mdb || 'ALL';
  byId('site-loopback').value = String(!!(cfg && cfg.listen && cfg.listen.loopback_only));
  const db = (cfg && cfg.database) || {};
  const defIp = typeof defaultHostIp === 'function' ? defaultHostIp(typeof getSiteTarget === 'function' ? getSiteTarget().base : '') : '127.0.0.1';
  byId('site-db-host').value = db.host || defIp;
  byId('site-db-host').placeholder = `默认本机 IP（如 ${defIp}）`;
  byId('site-db-user').value = db.user || '';
  byId('site-db-user').placeholder = '如 root';
  const passEl = byId('site-db-pass');
  passEl.value = '';
  passEl.placeholder = db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）';
  byId('site-port-db').value = svcs.database || 8009;
  byId('site-port-be').value = svcs.backend || 8022;
  byId('site-port-rs').value = svcs.rs_server || 9098;
  byId('site-port-fe').value = svcs.frontend || 3100;
  setSiteRooms((cfg && cfg.rooms) || null);
}

// 新建站点的表单：只用那台服务器给的缺省值（GET /v1/sites/new-defaults）——一组空闲端口，和发布包里带的缺省设置。
// 工程那几项、数据库的地址和登录信息都留空（后三项留空就是发布包里的缺省），哪个现有站点的值都不带进来。
// d 为空是还没读到：先把上一次留在表单里的值清掉。
function fillSiteFormFromDefaults(d) {
  d = d || {};
  for (const id of ['site-e3d-root', 'site-name', 'site-dir', 'site-code', 'site-db-host', 'site-db-user']) byId(id).value = '';
  setSelectValueWithFallback('site-version', d.e3d_version, 'e3d31');
  byId('site-mdb').value = d.mdb || 'ALL';
  byId('site-loopback').value = String(!!d.loopback_only);
  const defIp = typeof defaultHostIp === 'function' ? defaultHostIp(typeof getSiteTarget === 'function' ? getSiteTarget().base : '') : '127.0.0.1';
  byId('site-db-host').value = defIp !== '127.0.0.1' ? defIp : '';
  byId('site-db-host').placeholder = `留空默认本机 IP（如 ${defIp}）`;
  byId('site-db-user').placeholder = '留空用发布包里的默认';
  const passEl = byId('site-db-pass');
  passEl.value = '';
  passEl.placeholder = '留空用发布包里的默认';
  const ports = d.ports || {};
  byId('site-port-db').value = ports.database || '';
  byId('site-port-be').value = ports.backend || '';
  byId('site-port-rs').value = ports.rs_server || '';
  byId('site-port-fe').value = ports.frontend || '';
  setSiteRooms({ enabled: d.room_enabled !== false });
}

// 新建站点的缺省值里还带着那台服务器现在能不能新建（不是发布包装出来的、磁盘不够、站点登记表读不懂时不能）。
// 不能：把它的话摆出来（它自己没说「不能新建站点」的补上这半句），主按钮不可用。能：说一句新建前要空出多少磁盘
// （disk_needed_bytes 是要拷的那份程序加余量，不是程序的大小，所以不说「程序约占」）。
// d 为空是没读到（why 是原因），表单照样能填能提交。
function renderSiteDefaults(d, why) {
  const msg = byId('site-msg');
  if (!d) {
    msg.className = 'form-msg field-msg warn';
    msg.textContent = '没读到新站点的默认值' + (why ? '（' + why + '）' : '') + '，四个端口请自己填。';
    return;
  }
  if (d.can_create === false) {
    const said = String(d.message || '');
    msg.className = 'form-msg field-msg err';
    msg.textContent = said.startsWith('不能新建站点') ? said : '那台服务器现在不能新建站点' + (said ? '：' + said : '');
    setOff('btn-create-site', true, '那台服务器现在不能新建站点');
    return;
  }
  const bits = [];
  if (d.disk_needed_bytes > 0) {
    bits.push('新站点要拷一份程序，连余量要空出 ' + fmtFileSize(d.disk_needed_bytes) + (d.disk_free_bytes > 0 ? '，磁盘还剩 ' + fmtFileSize(d.disk_free_bytes) : ''));
  }
  if (!d.ports) bits.push('没找到一组空闲端口，四个端口请自己填');
  msg.className = 'form-msg field-msg';
  msg.textContent = bits.length ? bits.join('；') + '。' : '';
}

// 读新建站点的缺省值。读不到不算错（表单照样能填），把原因带回去。
async function readSiteDefaults(base, tok, silent) {
  try {
    return { d: await api('/v1/sites/new-defaults', silent ? { silentAuth: true, site: '' } : { site: '' }, base, tok), why: '' };
  } catch (e) {
    return { d: null, why: e.message };
  }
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
    const ping = await api('/v1/ping', { silentAuth: true, site: '' }, base, tok);
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    if (!ping || ping.schema !== 1) {
      throw new Error(`代理协议版本不兼容（schema=${ping ? ping.schema : '?'}，需要 1）`);
    }
    const info = await api('/v1/info', { silentAuth: true, site: '' }, base, tok);
    const st = await api('/v1/status', { silentAuth: true, site: '' }, base, tok);
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    if (!info || info.schema !== 1 || !st || st.schema !== 1) {
      throw new Error('服务端返回了不兼容的协议版本');
    }
    const g = siteGateNow(st, info, base);
    const fresh = g.ok && g.mode === 'new';
    // 已有站点的配置不读进表单：首次配置才读配置，新建站点只读那台服务器给的缺省值
    const cfg = g.ok && !fresh ? await api('/v1/config', { silentAuth: true, site: '' }, base, tok) : null;
    const defs = fresh ? await readSiteDefaults(base, tok, true) : null;
    if (ep !== switchEpoch || seq !== siteGateSeq) return;
    renderSiteStage('');
    renderSiteGate(g, base);
    if (fresh) {
      fillSiteFormFromDefaults(defs.d);
      renderSiteDefaults(defs.d, defs.why);
      resetSitePicks();
    } else if (g.ok) {
      fillSiteFormFromConfig(cfg);
      loadSiteProjects();
    }
    const rtt = Math.max(1, Math.round(performance.now() - t0));
    msg.className = g.ok ? 'field-msg ok' : 'field-msg';
    msg.textContent = `${g.ok ? '✓ ' : ''}已连接 (${base || location.origin} · agent ${ping.agent_version || ''} · ${info.backend || ''} · ${rtt} ms)，${fresh ? '已读取新站点的默认值' : g.ok ? '已读取配置' : '没有读取配置'}`;
    if (fresh) resumeSiteJob(st, base, tok);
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
  siteRun = null;
  renderSiteStage('');
  // 先按面板手上的状态摆样子，免得闪一下；放不放行以下面刚取到的为准，提交时还要再判一次。
  // 面板看的是这台服务器上别的站点时，手上的状态不是默认站点的，不拿来摆
  const seen = curSite ? { ok: false, reason: 'unknown' } : siteCreateGate(lastStatus, agentInfo);
  renderSiteGate(seen.reason === 'unknown' ? null : seen, base);
  if (seen.mode === 'new') fillSiteFormFromDefaults(null);
  if (seen.reason === 'unknown') byId('site-target-msg').textContent = '正在确认这台服务器的配置状态…';
  showModal('site-modal');
  const { st, why, g } = await readSiteGate(base, undefined, false);
  if (base !== activeBase || ep !== switchEpoch || seq !== siteGateSeq) return;
  byId('site-target-msg').textContent = '';
  renderSiteGate(g, base, why);
  if (!g.ok) return;
  if (g.mode === 'new') {
    fillSiteFormFromDefaults(null);
    const defs = await readSiteDefaults(base, undefined, false);
    if (base !== activeBase || ep !== switchEpoch || seq !== siteGateSeq) return;
    fillSiteFormFromDefaults(defs.d);
    renderSiteDefaults(defs.d, defs.why);
    resumeSiteJob(st, base, getTokenForBase(base));
    return;
  }
  try {
    const cfg = await api('/v1/config', { site: '' }, base);
    if (base !== activeBase || ep !== switchEpoch || seq !== siteGateSeq) return;
    fillSiteFormFromConfig(cfg);
    loadSiteProjects();
  } catch (_) {}
}

// 关掉向导就不再跟新建任务的进度了：任务在那台服务器上接着做，再打开向导会接着跟。
function closeSiteModal() {
  siteRun = null;
  hideModal('site-modal');
}

function applySitePreset(mode) {
  const defIp = typeof defaultHostIp === 'function' ? defaultHostIp(typeof getSiteTarget === 'function' ? getSiteTarget().base : '') : '127.0.0.1';
  if (mode === 'local') {
    byId('site-loopback').value = 'false';
    byId('site-db-host').value = defIp;
    byId('site-port-db').value = 8009;
    byId('site-port-be').value = 8022;
    byId('site-port-rs').value = 9098;
    byId('site-port-fe').value = 3100;
  } else {
    byId('site-loopback').value = 'false';
    if (!byId('site-db-host').value.trim()) byId('site-db-host').value = defIp;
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
    const r = await api('/v1/fs/probe?path=' + encodeURIComponent(p), { silentAuth: true, site: '' }, base, tok);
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
    const r = await api('/v1/e3d/projects?root=' + encodeURIComponent(root), { silentAuth: true, site: '' }, base, tok);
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
  else {
    clearSiteMdbs();
    syncSiteMdbPick();
  }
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
  // 读不了清单的时候（没填全、目标地址不对、下面老代理的 404）这一行没有别的话要说：名称里带斜杠的照样当场说
  if (!root || !folder || (raw && !base && raw !== 'local' && raw !== 'current')) return syncSiteMdbPick();
  const ep = switchEpoch;
  setSiteFieldMsg('site-mdb-msg', '', `正在读 ${folder} 的 MDB …`);
  try {
    const q = '?root=' + encodeURIComponent(root) + '&project=' + encodeURIComponent(folder);
    const r = await api('/v1/e3d/mdbs' + q, { silentAuth: true, site: '' }, base, tok);
    if (seq !== siteMdbSeq || ep !== switchEpoch) return;
    siteMdbs = Array.isArray(r && r.mdbs) ? r.mdbs : [];
    fillSitePick('site-mdb-pick', siteMdbs.map(m => [m, m]), `选 MDB（${siteMdbs.length} 个）`);
    if (siteMdbs.length) syncSiteMdbPick();
    else setSiteFieldMsg('site-mdb-msg', 'warn', `${folder} 的系统库里没有 MDB`);
  } catch (e) {
    if (seq !== siteMdbSeq || ep !== switchEpoch) return;
    if (e && e.status === 404) {
      setSiteFieldMsg('site-mdb-msg', '', '');
      syncSiteMdbPick();
    } else setSiteFieldMsg('site-mdb-msg', 'err', '✕ 读 MDB 失败: ' + e.message);
  }
}

// MDB 名字不分大小写（后端也这么认）。
// 名称里带斜杠的提交时不收（validateProjectAndPorts，代理那边也不收），所以填完当场就说，不等到提交；
// 只多写了前导 / 的（E3D 里习惯写成 /ALL），去掉以后到清单里对，把该写成什么也说出来。
// 带斜杠时下拉框不跟着选中，留在「选 MDB」那一项上：从里面点一下名字就改对了（已经选中的那一项再点一次不触发 change）。
// 清单没读到（没填全、老代理、读失败）时核对不了：这一行只管斜杠这一件事，别的话不动。
function syncSiteMdbPick() {
  const said = '✕ MDB 名称不能包含斜杠';
  const raw = byId('site-mdb').value.trim();
  const slash = /[\\/]/.test(raw);
  const cur = raw.replace(/^\/+/, '');
  const hit = siteMdbs.find(m => m.toUpperCase() === cur.toUpperCase()) || '';
  if (siteMdbs.length) byId('site-mdb-pick').value = slash ? '' : hit;
  if (slash) {
    const want = hit || (siteMdbs.length || /[\\/]/.test(cur) ? '' : cur);
    setSiteFieldMsg('site-mdb-msg', 'err', said + (want ? '，请写成 ' + want : siteMdbs.length ? '，请从右边下拉选' : ''));
    return;
  }
  if (!siteMdbs.length) {
    if (byId('site-mdb-msg').textContent.startsWith(said)) setSiteFieldMsg('site-mdb-msg', '', '');
    return;
  }
  const folder = siteProjectFolder();
  if (hit || !cur) setSiteFieldMsg('site-mdb-msg', 'ok', `✓ ${folder} 里有 ${siteMdbs.length} 个 MDB，可在右边下拉选`);
  else setSiteFieldMsg('site-mdb-msg', 'warn', `${folder} 的系统库里没有叫 ${cur} 的 MDB，请从右边下拉选`);
}

function pickSiteMdb(name) {
  if (!name) return;
  byId('site-mdb').value = name;
  syncSiteMdbPick();
}

// 所填的 MDB 这个工程里有没有（空着按 ALL 算，提交时也是这么补的）。清单读到了、里面没有才算问题：
// 后端按名字找 MDB，找不到时 rs-server 起不来。清单没读到（旧版代理、读失败、还在读）或者是空的，核对不了，不拦。
function siteMdbProblem(mdb) {
  if (!siteMdbs.length) return '';
  const cur = String(mdb || '').trim().replace(/^\/+/, '') || 'ALL';
  if (siteMdbs.some(m => m.toUpperCase() === cur.toUpperCase())) return '';
  return `${siteProjectFolder()} 的系统库里没有叫 ${cur} 的 MDB，请从右边下拉选`;
}

// 表单里的服务设置。首次配置和新建站点要的不一样：首次配置把数据库地址补成本机、把站点名设成工程名；
// 新建站点（fresh）没填的数据库地址、用户名、密码不带，由那台服务器用发布包里的缺省，站点名也由它按工程名定。
function readSiteServices(fresh, name) {
  const dbHost = byId('site-db-host').value.trim();
  const dbUser = byId('site-db-user').value.trim();
  const dbPass = byId('site-db-pass').value;
  const svcs = {
    database: Number(byId('site-port-db').value),
    backend: Number(byId('site-port-be').value),
    rs_server: Number(byId('site-port-rs').value),
    frontend: Number(byId('site-port-fe').value),
    loopback_only: byId('site-loopback').value === 'true'
  };
  if (fresh) {
    if (dbHost) svcs.database_host = dbHost;
    if (dbUser) svcs.database_user = dbUser;
  } else {
    svcs.database_host = dbHost || (typeof defaultHostIp === 'function' ? defaultHostIp(typeof getSiteTarget === 'function' ? getSiteTarget().base : '') : '127.0.0.1');
    svcs.database_user = dbUser;
    svcs.stack_name = name || null;
  }
  svcs.room_enabled = byId('site-room-enabled').checked;
  if (dbPass) svcs.database_password = dbPass;
  return svcs;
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
  const fresh = siteMode === 'new';
  const proj = {
    e3d_root: byId('site-e3d-root').value.trim(),
    name: byId('site-name').value.trim(),
    dir: byId('site-dir').value.trim(),
    code: byId('site-code').value.trim(),
    e3d_version: (byId('site-version').value || '').trim() || 'e3d31',
    mdb: byId('site-mdb').value.trim() || 'ALL'
  };
  const svcs = readSiteServices(fresh, proj.name);
  // 端口保护名单：面板手上那份是当前站点的，只有看着默认站点做首次配置时才用得上；新建站点的端口由那台服务器在提交前核对
  const guard = !fresh && base === activeBase && !curSite ? lastConfigGuard : null;
  const vErr = validateProjectAndPorts(proj, svcs, true, guard);
  if (vErr) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = vErr;
    return;
  }
  const mErr = siteMdbProblem(proj.mdb);
  if (mErr) {
    setSiteFieldMsg('site-mdb-msg', 'err', '✕ ' + mErr);
    msg.className = 'form-msg field-msg err';
    msg.textContent = mErr;
    return;
  }

  const ep = switchEpoch;
  btn.disabled = true;
  try {
    // 放不放行、按哪一种做，只认这一刻从要写入的那台服务器取到的状态，不看面板缓存的，也不看打开向导时判过的
    const { st, why, g } = await readSiteGate(base, tok, true);
    if (ep !== switchEpoch) return;
    if (!g.ok) {
      siteGateSeq++;
      renderSiteGate(g, base, why);
      msg.className = 'form-msg';
      msg.textContent = '';
      return;
    }
    if (g.mode !== siteMode) {
      // 表单是按另一种情况摆的（换了目标没点「连接并读取」，或者那台服务器的情况变了）：不写，按它现在的情况重新读一遍
      await connectSiteTarget();
      if (ep !== switchEpoch) return;
      msg.className = 'form-msg field-msg warn';
      msg.textContent = '目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。';
      return;
    }
    if (g.mode === 'new') {
      await createNewSite({ base, tok }, proj, svcs, ep);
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
        site: '',
        body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'create-site' })
      }, base, tok);
      if (ep !== switchEpoch) return;
      await waitJobDone(dj.job_id != null ? dj.job_id : (dj.job && dj.job.id != null ? dj.job.id : dj.id), 90000, base, tok, ep, '');
      if (ep !== switchEpoch) return;
    }
    msg.className = 'form-msg';
    msg.textContent = '2/4 正在配置目标服务器端口与工作区…';
    await api('/v1/config/services', {
      method: 'PUT',
      silentAuth: true,
      site: '',
      body: JSON.stringify(svcs)
    }, base, tok);
    if (ep !== switchEpoch) return;

    msg.textContent = '3/4 正在写入目标服务器工程参数并自检…';
    const cj = await api('/v1/config/project', {
      method: 'PUT',
      silentAuth: true,
      site: '',
      body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'create-site' }))
    }, base, tok);
    if (ep !== switchEpoch) return;
    await waitJobDone(cj.job_id != null ? cj.job_id : (cj.job && cj.job.id != null ? cj.job.id : cj.id), 90000, base, tok, ep, '');
    if (ep !== switchEpoch) return;

    msg.textContent = '4/4 正在启动目标服务器全栈服务…';
    await api('/v1/jobs', {
      method: 'POST',
      silentAuth: true,
      site: '',
      body: JSON.stringify({ kind: 'up', args: {}, confirm: false, note: 'create-site' })
    }, base, tok);
    if (ep !== switchEpoch) return;

    if (base && base !== location.origin) saveServerEntry(base, tok);
    // 刚配好的是那台服务器的默认站点：切过去就看它，不看以前在那台服务器上记着的别的站点
    switchTargetServer(base, tok, '');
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

// =========================================================================
// 新建站点（Spec 042）：在已经有站点的服务器上再建一个，跟着任务走到结束
// =========================================================================
// 提交前给人看的一段：那台服务器核对后答的文件夹和磁盘，加上表单里的端口和访问范围。
function siteCreateSummary(checked, svcs) {
  const c = checked || {};
  const lines = [];
  if (c.dir) lines.push('文件夹：sites\\' + c.dir);
  if (c.disk_needed_bytes > 0) {
    lines.push('程序从现有安装里拷一份，连余量要空出 ' + fmtFileSize(c.disk_needed_bytes) + (c.disk_free_bytes > 0 ? '，磁盘还剩 ' + fmtFileSize(c.disk_free_bytes) : ''));
  }
  lines.push(`端口：数据库 ${svcs.database} · 后端 ${svcs.backend} · rs-server ${svcs.rs_server} · 前端 ${svcs.frontend}`);
  lines.push('访问范围：' + (svcs.loopback_only ? '只有本机' : '全部网卡（别的机器要访问，还得在防火墙里放行端口，建好后会列出来）'));
  lines.push('建好后启动它的全套服务。已有的站点不受影响。');
  return lines.join('\n');
}

// 先请那台服务器只核对、不新建（check_only）：站点名、文件夹、工程代号、端口（受保护的端口只有它知道）、磁盘。
// 哪一项不过就把它的话摆出来，这时那台机器上什么都没写。核对过了问一次，再真的提交，然后跟着任务走。
async function createNewSite(t, proj, svcs, ep) {
  const msg = byId('site-msg');
  const say = (cls, text) => { msg.className = cls; msg.textContent = text; };
  const post = extra => api('/v1/sites', {
    method: 'POST',
    silentAuth: true,
    site: '',
    body: JSON.stringify(Object.assign({ project: proj, services: svcs, start: true, note: 'create-site' }, extra))
  }, t.base, t.tok);
  let name = proj.name, acc = null;
  try {
    say('form-msg', '正在请目标服务器核对站点名、工程代号、端口和磁盘空间…');
    const checked = await post({ check_only: true });
    if (ep !== switchEpoch) return;
    say('form-msg', '');
    name = String((checked && checked.site) || name);
    const ok = await askConfirm({
      title: `在 ${t.base ? hostOf(t.base) : location.host} 上新建站点「${name}」？`,
      body: siteCreateSummary(checked, svcs),
      okLabel: '新建并启动'
    });
    if (!ok || ep !== switchEpoch) return;
    say('form-msg', '正在提交…');
    acc = await post({});
    if (ep !== switchEpoch) return;
    if (!acc || (acc.job_id == null && !(acc.job && acc.job.id != null))) throw new Error('服务器未返回任务编号');
  } catch (e) {
    if (ep !== switchEpoch) return;
    say('form-msg field-msg err', '没有新建：' + e.message);
    return;
  }
  say('form-msg', '');
  await followSiteJob({
    base: t.base,
    tok: t.tok,
    id: acc.job_id != null ? acc.job_id : acc.job.id,
    site: String(acc.site || name),
    ports: { backend: svcs.backend, rs_server: svcs.rs_server, frontend: svcs.frontend },
    loopback: svcs.loopback_only,
    ep
  }, acc.job);
}

// 正在跟的那个新建站点任务：{ base, tok, id, site, ports, loopback, ep }，null 是没有在跟。
// ports 是建好以后要列出来的那三个端口，接着跟的任务（重新打开向导时它已经在跑）不知道，是 null。
let siteRun = null;

const SITE_JOB_NOTE = '关掉这个窗口不影响新建，任务在那台服务器上接着做；再点「创建站点」可以回来看进度。';

function siteJobActive(j) {
  return !!j && (j.state === 'running' || j.state === 'queued');
}

// 任务的进度：拷好的文件数 / 要拷的文件数，step 是正在做的那一步。只有拷程序的那一段能取消：
// 拷完了（数到头了）就把「取消新建」置灰；到底收不收以那台服务器答的为准。
function renderSiteJob(run, j) {
  const p = j && j.progress, hasBar = !!(p && p.total > 0);
  const what = j && j.state === 'queued' ? '：排队中' : (p && p.step ? '：' + p.step : '…');
  setText('site-job-text', '正在新建站点「' + run.site + '」' + what);
  setText('site-job-count', hasBar ? `${p.done}/${p.total}` : '');
  byId('site-job-fill').style.width = (hasBar ? Math.round(Math.min(1, p.done / p.total) * 100) : 0) + '%';
  if (run.cancelling) return;
  const copied = hasBar && p.done >= p.total;
  setOff('btn-cancel-site-job', copied, copied ? '程序已经拷完，往后的步骤不能取消' : '');
}

// 跟着新建任务走到结束：一秒问一次，进度摆在向导里。任务记在那台服务器默认站点的任务表里，所以请求指明默认站点。
// 连着几次问不到就不跟了（任务不受影响）。run 不再是 siteRun（关了向导）或者面板换了服务器，就悄悄停下。
async function followSiteJob(run, first) {
  siteRun = run;
  renderSiteStage('job');
  const said = byId('site-msg');
  said.className = 'form-msg';
  said.textContent = '';
  setText('site-job-note', SITE_JOB_NOTE);
  renderSiteJob(run, first || null);
  const gone = () => run !== siteRun || run.ep !== switchEpoch;
  let fails = 0;
  for (;;) {
    let j = null;
    try {
      const res = await api('/v1/jobs/' + encodeURIComponent(run.id), { silentAuth: true, site: '' }, run.base, run.tok);
      j = (res && res.job) || res;
      fails = 0;
    } catch (e) {
      if (gone()) return;
      if (++fails >= 5) {
        siteRun = null;
        renderSiteStage('');
        const msg = byId('site-msg');
        msg.className = 'form-msg field-msg warn';
        msg.textContent = `连着几次没问到任务 #${run.id} 的进度（${e.message}）。新建不受影响，还在那台服务器上做；稍后再点「创建站点」回来看。`;
        return;
      }
    }
    if (gone()) return;
    if (j && j.state) {
      renderSiteJob(run, j);
      if (!siteJobActive(j)) {
        await finishSiteJob(run, j);
        return;
      }
    }
    await sleep(1000);
    if (gone()) return;
  }
}

// 那台服务器上正有一个新建站点的任务在跑（比如刚才关掉了向导）：接着摆它的进度，照样能取消。
// 站点名从任务记着的工程参数里取，取不到再从任务的叫法（新建站点「X」）里取。
function resumeSiteJob(st, base, tok) {
  const j = st && st.job;
  if (!siteJobActive(j) || j.kind !== 'create_site') return false;
  const named = (j.args && j.args.project && j.args.project.name) || (/「(.+)」/.exec(j.label || '') || [])[1] || '';
  followSiteJob({ base, tok, id: j.id, site: String(named), ports: null, loopback: false, ep: switchEpoch }, j);
  return true;
}

// 取消新建：只在拷程序的那一段收（别的时候那台服务器回 501）。收下以后它停下来、删掉这次建的文件夹，任务才算结束。
async function cancelSiteCreate() {
  const run = siteRun;
  if (!run || run.cancelling) return;
  run.cancelling = true;
  setOff('btn-cancel-site-job', true, '已经请它停下');
  try {
    await api('/v1/jobs/' + encodeURIComponent(run.id) + '/cancel', { method: 'POST', silentAuth: true, site: '' }, run.base, run.tok);
    if (run !== siteRun) return;
    setText('site-job-note', '已经请它停下：它会把这次建的文件夹删掉，已有的站点不受影响。');
  } catch (e) {
    run.cancelling = false;
    if (run !== siteRun) return;
    setOff('btn-cancel-site-job', false, '');
    setText('site-job-note', e.status === 501 ? '现在这一步不能取消：只有拷程序的那一段可以取消。' : '取消没发出去：' + e.message);
  }
}

// 新建任务结束了。没建成或者被取消：回到表单，把那台服务器给的话摆出来（填的值都还在，改了可以再提交）。
// 建成了：记下这台服务器、切到新站点；只让本机访问的直接收起向导，要让别的机器访问的先把防火墙要放行的端口列出来。
async function finishSiteJob(run, j) {
  if (!(j.state === 'done' && j.exit_code === 0)) {
    siteRun = null;
    renderSiteStage('');
    const cancelled = j.state === 'cancelled';
    const msg = byId('site-msg');
    msg.className = cancelled ? 'form-msg field-msg' : 'form-msg field-msg err';
    msg.textContent = j.message || (cancelled ? `新建站点「${run.site}」已取消` : `新建站点「${run.site}」没建成（任务 #${run.id}）`);
    return;
  }
  let ports = run.ports, loopback = run.loopback;
  if (!ports) {
    // 接着跟的任务：端口和访问范围从新站点自己的配置里读，读不到就不列端口
    try {
      const cfg = await api('/v1/config', { silentAuth: true, site: run.site }, run.base, run.tok);
      const got = {};
      for (const s of ((cfg && cfg.services) || [])) got[s.name] = s.port;
      if (got.backend && got.rs_server && got.frontend) ports = got;
      loopback = !!(cfg && cfg.listen && cfg.listen.loopback_only);
    } catch (_) {}
    if (run !== siteRun || run.ep !== switchEpoch) return;
  }
  siteRun = null;
  if (run.base && run.base !== location.origin) saveServerEntry(run.base, run.tok);
  switchTargetServer(run.base, run.tok, run.site);
  switchView('overview');
  const said = j.message || `站点「${run.site}」建好了`;
  if (!ports || loopback) {
    closeSiteModal();
    toast(said, 'ok');
    return;
  }
  renderSiteDone(run.site, ports, said);
}

// 防火墙规则的名字里带上站点名，以后好认；站点名里有命令行会另作解释的字符（% & ^ 之类）时不带，改写后端端口。
function siteFwRuleName(site, ports) {
  const name = String(site || '');
  return 'AIOS 站点 ' + (/^[\w.\- \u4e00-\u9fff]+$/.test(name) ? name : ports.backend);
}

// 别的机器要访问一个站点，要放行它的后端、rs-server、前端三个端口（数据库只给本机上的后端用，不用放行）。
function siteFwCommand(site, ports) {
  const list = [ports.backend, ports.rs_server, ports.frontend].join(',');
  return `netsh advfirewall firewall add rule name="${siteFwRuleName(site, ports)}" dir=in action=allow protocol=TCP localport=${list}`;
}

// 建好以后的那一页：面板不代办防火墙（要管理员权限），只列出要放行的端口和一条现成的命令。
// said 是那台服务器给的结果（建在哪个文件夹、启动任务提交上没有），当这一页的第一句。
function renderSiteDone(site, ports, said) {
  renderSiteStage('done');
  const msg = byId('site-msg');
  msg.className = 'form-msg';
  msg.textContent = '';
  setText('site-done-title', said);
  setText('site-done-ports', `后端 ${ports.backend} · rs-server ${ports.rs_server} · 前端 ${ports.frontend}`);
  byId('site-done-cmd').value = siteFwCommand(site, ports);
  byId('btn-site-done').focus();
}

async function copySiteFwCommand() {
  const inp = byId('site-done-cmd');
  if (await copyTextWithFallback(inp.value)) {
    toast('已复制放行端口的命令', 'ok');
    return;
  }
  inp.focus();
  inp.select();
  toast('浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制', 'info');
}
