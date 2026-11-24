// =========================================================================
// 升级密钥本地核对、版本探测与对比/暂存/清理
// =========================================================================
// 版本对比和升级这一组（/v1/upgrade/*、/v1/services/*，以及升级、回滚这几种任务）只对默认站点开放（规范 042）：
// 这里和 g3 里的请求一律写明 site: ''，不跟着当前站点改写路径——签名签的也是不带站点的那条路径。
// 看着别的站点时这些入口是置灰的（upgradeOffWhy），弹窗打不开；弹窗开着时换服务器，落在那台的默认站点上（switchTargetServer）。
const SVC_DEFAULT_FILE = {
  database: 'surreal.exe',
  backend: 'aios-database.exe',
  rs_server: 'rs-server.exe',
  frontend: 'www/'
};

function onUpgradeKeyInput() {
  const key = activeBase || '';
  upgradeKeys[key] = (byId('up-key-input').value || '').trim();
  renderUpgradeKeyStatus();
}

function renderUpgradeKeyStatus() {
  const el = byId('up-key-status');
  if (!el) return;
  const key = activeBase || '';
  const inv = upgradeInventory[key];
  const raw = (upgradeKeys[key] || '').trim();
  if (!inv) {
    el.className = 'field-msg';
    el.textContent = '正在检查服务端升级状态…';
    return;
  }
  if (inv._err) {
    el.className = 'field-msg err';
    el.textContent = '读取服务端升级状态失败：' + inv._err;
    return;
  }
  if (inv.managed !== false && !inv.enabled) {
    el.className = 'field-msg warn';
    el.textContent = '服务端要求升级密钥（[upgrade] require_key = true），但没有 upgrade.key：先在服务器运行 upgrade-key。';
    return;
  }
  const srvId = (inv.key_id || '').toLowerCase();
  // 免密钥是缺省：服务端没密钥时留空即可直推
  if (!srvId) {
    el.className = 'field-msg ok';
    el.textContent = raw
      ? '服务端未设密钥（免密钥模式）：填的密钥不会用于验签，留空即可。'
      : '✓ 服务端未设密钥（免密钥模式）：可以直接推送，不用填密钥。';
    return;
  }
  if (!raw) {
    el.className = 'field-msg';
    el.textContent = `服务端已设密钥（指纹 ${srvId}），要推送需填入 64 位十六进制密钥（仅存当前内存）。`;
    return;
  }
  const bytes = parseHexKeyBytes(raw);
  if (!bytes) {
    el.className = 'field-msg err';
    el.textContent = `密钥格式不对：需要 64 位十六进制字符（当前 ${raw.length} 位）；服务端指纹 ${srvId}`;
    return;
  }
  const localId = sha256Hex(bytes).slice(0, 8);
  if (localId !== srvId) {
    el.className = 'field-msg err';
    el.textContent = `✕ 指纹不一致：本机输入密钥指纹 ${localId}，服务端为 ${srvId}`;
  } else {
    el.className = 'field-msg ok';
    el.textContent = `✓ 升级密钥已就绪（指纹 ${localId}，与服务端一致，仅保存在当前内存）`;
  }
}

async function loadUpgradeInventory() {
  const base = activeBase, ep = switchEpoch;
  const key = base || '';
  try {
    const res = await api('/v1/upgrade/inventory?files=0', { silentAuth: true, site: '' }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    upgradeInventory[key] = res;
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    upgradeInventory[key] = { _err: errWhy(e) };
  }
  renderUpgradeKeyStatus();
  if (upgradeModalSvc === 'release' && !byId('svc-upgrade-modal').classList.contains('hidden')) {
    renderUpgradeModal();
  }
}

async function loadUpgradeHistory() {
  const base = activeBase, ep = switchEpoch;
  const key = base || '';
  try {
    const res = await api('/v1/upgrade/history?limit=10', { silentAuth: true, site: '' }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    upgradeHistory[key] = (res && Array.isArray(res.items)) ? res.items : [];
  } catch (_) {
    if (base !== activeBase || ep !== switchEpoch) return;
    upgradeHistory[key] = [];
  }
  if (upgradeModalSvc === 'release' && !byId('svc-upgrade-modal').classList.contains('hidden')) {
    renderUpgradeModal();
  }
}

async function onPickReleaseDir(fileList) {
  const arr = Array.from(fileList || []);
  const inp = byId('up-file-release-dir');
  if (!arr.length) return;
  try {
    const relOf = f => {
      const rp = String(f.webkitRelativePath || f.name || '').replace(/\\/g, '/');
      const slash = rp.indexOf('/');
      return slash >= 0 ? rp.slice(slash + 1) : rp;
    };
    const firstRp = String(arr[0].webkitRelativePath || '').replace(/\\/g, '/');
    const dirName = firstRp.includes('/') ? firstRp.split('/')[0] : '本地发布目录';
    const byRel = new Map();
    const byShaHint = new Map();
    for (const f of arr) {
      const r = relOf(f);
      if (r) byRel.set(r, f);
    }
    const rjFile = byRel.get('release.json');
    if (!rjFile) {
      toast('所选目录根下没有找到 release.json（请选择由 New-StackRelease 生成的解压目录）', 'bad');
      return;
    }
    const rjBytes = new Uint8Array(await rjFile.arrayBuffer());
    const rjText = new TextDecoder('utf-8').decode(rjBytes).replace(/^\uFEFF/, '');
    const doc = JSON.parse(rjText);
    if (!doc || !doc.version || !Array.isArray(doc.files) || !doc.files.length) {
      toast('release.json 缺少 version 或 files 清单', 'bad');
      return;
    }
    const rjSha = sha256Hex(rjBytes);
    let totalBytes = rjBytes.length;
    const filesOut = [];
    for (const f of doc.files) {
      if (!f || !f.path || !f.sha256) continue;
      const diskF = byRel.get(f.path);
      if (!diskF) {
        toast(`发布目录缺少清单声明的文件：${f.path}`, 'bad');
        return;
      }
      const bLen = Number(f.bytes || diskF.size || 0);
      totalBytes += bLen;
      filesOut.push({ path: String(f.path), bytes: bLen, sha256: String(f.sha256).toLowerCase() });
      byShaHint.set(String(f.sha256).toLowerCase(), diskF);
    }
    let agentObj = null;
    if (doc.agent && doc.agent.sha256) {
      const agSha = String(doc.agent.sha256).toLowerCase();
      agentObj = {
        kind: String(doc.agent.kind || 'headless'),
        version: String(doc.agent.version || ''),
        sha256: agSha,
        bytes: Number(doc.agent.bytes || 0)
      };
      if (!byShaHint.has(agSha)) {
        const agPath = (doc.deploy_tools && doc.deploy_tools.deploy_agent && doc.deploy_tools.deploy_agent.path) || 'deploy-dash-agent.exe';
        const agFile = byRel.get(agPath);
        if (agFile) byShaHint.set(agSha, agFile);
      }
    }
    releaseSelection = {
      dirName,
      release: {
        name: String(doc.name || dirName),
        version: String(doc.version),
        channel: String(doc.channel || ''),
        created_at: String(doc.created_at || '')
      },
      components: Array.isArray(doc.components) ? doc.components.map(c => ({
        id: String(c.id || ''),
        title: String(c.title || ''),
        version: String(c.version || ''),
        path: String(c.path || ''),
        sha256: String(c.sha256 || '').toLowerCase(),
        dirty: !!c.dirty,
        bytes: Number(c.bytes || 0)
      })) : [],
      files: filesOut,
      agent: agentObj,
      releaseJsonBytes: rjBytes,
      releaseJsonSha: rjSha,
      totalBytes,
      byShaHint
    };
    renderUpgradeModal();
  } catch (e) {
    toast('解析整包目录失败: ' + e.message, 'bad');
  } finally {
    if (inp) inp.value = '';
  }
}

function resolveEffectivePeerServer(activeBaseVal, prefVal, savedList, locOrigin) {
  const act = activeBaseVal || '';
  const pref = prefVal || '';
  const origin = locOrigin || (typeof location !== 'undefined' ? location.origin : '');
  const saved = Array.isArray(savedList)
    ? savedList.map(x => (typeof x === 'string' ? x : (x && x.base) || '')).filter(b => b && b !== origin)
    : [];
  if (pref === '__none__') return null;
  if (act) {
    if (!pref || pref === '__local__' || pref === origin) {
      return { base: '', selectVal: '__local__', role: 'ref', host: hostOf(origin) };
    }
    if (pref !== act && saved.includes(pref)) {
      return { base: pref, selectVal: pref, role: 'peer', host: hostOf(pref) };
    }
    return { base: '', selectVal: '__local__', role: 'ref', host: hostOf(origin) };
  }
  if (pref && pref !== '__local__' && saved.includes(pref)) {
    return { base: pref, selectVal: pref, role: 'target', host: hostOf(pref) };
  }
  if (!pref && saved.length === 1) {
    return { base: saved[0], selectVal: saved[0], role: 'target', host: hostOf(saved[0]) };
  }
  return null;
}

function renderCompareServerSelects() {
  const saved = loadSavedServers().map(x => x.base).filter(b => b && b !== location.origin);
  const eff = resolveEffectivePeerServer(activeBase, cmpServerPref, saved, location.origin);
  let html = '';
  if (activeBase) {
    html += `<option value="__local__">对比本机 (${esc(location.host)})</option>`;
    for (const b of saved) {
      if (b !== activeBase) html += `<option value="${esc(b)}">对比服务器 ${esc(hostOf(b))}</option>`;
    }
    html += '<option value="__none__">不对比其他服务器</option>';
    html += '<option value="__add__">+ 添加待升级/对比服务器…</option>';
  } else {
    html += `<option value="__none__">${saved.length ? '不对比其他服务器' : '对比服务器：未选'}</option>`;
    for (const b of saved) {
      html += `<option value="${esc(b)}">对比待升级服 ${esc(hostOf(b))}</option>`;
    }
    html += '<option value="__add__">+ 添加待升级服务器…</option>';
  }
  const curVal = eff ? eff.selectVal : '__none__';
  const tipText = eff
    ? (eff.role === 'target' ? `正在对比待升级服务器 ${eff.host} 的四个服务版本` : `正在与参考服务器 ${eff.host} 对比四个服务版本`)
    : '选择或添加一台服务器，实时对比双方四个服务的版本号与哈希';
  // 看着默认站点以外的站点：「服务」卡片上那个下拉框停用（对比的是装在默认站点的版本），提示换成原因；弹窗里那个不动
  const why = upgradeOffWhy();
  for (const id of ['cmp-server-select', 'up-peer-select']) {
    const sel = byId(id);
    if (!sel) continue;
    if (sel._h !== html) { sel.innerHTML = html; sel._h = html; }
    sel.value = curVal;
    const off = id === 'cmp-server-select' && !!why;
    if (!!sel.disabled !== off) sel.disabled = off;
    setTip(sel.parentElement, off ? why : tipText);
  }
}

function onCompareServerChange(val) {
  if (val === '__add__') {
    renderCompareServerSelects();
    promptAddCompareServer();
    return;
  }
  cmpServerPref = val || '__none__';
  localStorage.setItem(CMP_SERVER_KEY, cmpServerPref);
  renderCompareServerSelects();
  loadPeerServerVersions(false);
}

// 「对比本地包」那行摘要每次拿包里的候选和此刻线上的版本重新比：升级、回滚后跟着变。
// 有变化的服务若已经没有本地候选（推送时用掉了）也没有暂存，就不再说「即可推送」。
function updatePkgCompareSummary() {
  if (!pkgCmpArts) return;
  const names = Object.keys(pkgCmpArts);
  const changed = names.filter(svc => {
    const diff = computeClientVersionDiff(svcVersions[svc] ? svcVersions[svc].installed : null, pkgCmpArts[svc]);
    return diff && diff.status !== 'up_to_date';
  });
  const ready = changed.every(svc => localComparisons[svc] || (svcVersions[svc] && svcVersions[svc].staged));
  setText('pkg-cmp-summary', !changed.length
    ? `已识别 ${names.length} 个服务：都和线上一致`
    : `已识别 ${names.length} 个服务：${changed.length} 个有版本变化`
      + (ready ? '（点击服务行标签或“版本推送”即可推送）' : '（要推送请重新「对比本地包」）'));
}

function updatePeerCompareSummary() {
  if (pkgCmpArts || Object.keys(localComparisons).length > 0) return;
  const sumEl = byId('pkg-cmp-summary');
  if (!sumEl) return;
  if (peerCompare.loading) {
    sumEl.textContent = `正在读取对比服务器 ${peerCompare.host} 的版本号…`;
    return;
  }
  if (peerCompare.err) {
    sumEl.textContent = `对比服务器 ${peerCompare.host} 版本未读到：${peerCompare.err}`;
    return;
  }
  if (peerCompare.base === null) {
    if (/对比.*服务器|已对比/.test(sumEl.textContent || '')) sumEl.textContent = '';
    return;
  }
  let compared = 0, diffCount = 0;
  for (const svc of ['database', 'backend', 'rs_server', 'frontend']) {
    const cur = svcVersions[svc] && svcVersions[svc].installed;
    const peer = peerCompare.services[svc] && peerCompare.services[svc].installed;
    if (!cur && !peer) continue;
    compared++;
    const sameSha = cur && peer && cur.exists !== false && peer.exists !== false
      && cur.sha256 && peer.sha256 && cur.sha256.toLowerCase() === peer.sha256.toLowerCase();
    if (!sameSha) diffCount++;
  }
  if (!compared) {
    sumEl.textContent = '';
    return;
  }
  const roleWord = peerCompare.role === 'target' ? '待升级服' : '参考服';
  sumEl.textContent = diffCount
    ? `已对比${roleWord} ${peerCompare.host}：${diffCount} 个服务有版本差异`
    : `已对比${roleWord} ${peerCompare.host}：${compared} 个服务版本与哈希一致`;
}

async function loadPeerServerVersions(silent = true) {
  renderCompareServerSelects();
  const saved = loadSavedServers();
  // 看着默认站点以外的站点时不对比（没有这个站点的版本可比），和选了「不对比」一样，不发请求
  const target = upgradeOffWhy() ? null : resolveEffectivePeerServer(activeBase, cmpServerPref, saved, location.origin);
  if (!target) {
    peerCompare = { base: null, host: '', role: '', loading: false, err: '', services: {}, runServices: {} };
    updatePeerCompareSummary();
    if (lastStatus) renderStatus(lastStatus);
    if (!byId('svc-upgrade-modal').classList.contains('hidden')) renderUpgradeModal();
    return;
  }
  const ep = switchEpoch;
  peerCompare = { base: target.base, host: target.host, role: target.role, loading: true, err: '', services: {}, runServices: {} };
  updatePeerCompareSummary();
  try {
    // 比的是对方的默认站点：版本和状态都不带站点
    const [verRes, stRes] = await Promise.all([
      api('/v1/services/versions', { silentAuth: true, site: '' }, target.base),
      api('/v1/status?summary=1', { silentAuth: true, site: '' }, target.base).catch(() => null)
    ]);
    const nowEff = resolveEffectivePeerServer(activeBase, cmpServerPref, loadSavedServers(), location.origin);
    if (ep !== switchEpoch || !nowEff || nowEff.base !== target.base) return;
    const svcMap = {};
    if (verRes && Array.isArray(verRes.services)) {
      for (const s of verRes.services) svcMap[s.service] = s;
    }
    const runMap = {};
    if (stRes && Array.isArray(stRes.services)) {
      for (const s of stRes.services) runMap[s.name] = s;
    }
    peerCompare = { base: target.base, host: target.host, role: target.role, loading: false, err: '', services: svcMap, runServices: runMap };
    updatePeerCompareSummary();
    if (lastStatus) renderStatus(lastStatus);
    if (!byId('svc-upgrade-modal').classList.contains('hidden')) renderUpgradeModal();
  } catch (e) {
    const nowEff = resolveEffectivePeerServer(activeBase, cmpServerPref, loadSavedServers(), location.origin);
    if (ep !== switchEpoch || !nowEff || nowEff.base !== target.base) return;
    const msg = e && e.status === 401 ? '需要该服务器访问令牌（点左侧站点编辑填入）' : (e && e.message ? e.message : String(e));
    peerCompare = { base: target.base, host: target.host, role: target.role, loading: false, err: msg, services: {}, runServices: {} };
    updatePeerCompareSummary();
    if (!silent) toast(`读取对比服务器 ${target.host} 版本失败：${msg}`, 'warn');
    if (lastStatus) renderStatus(lastStatus);
    if (!byId('svc-upgrade-modal').classList.contains('hidden')) renderUpgradeModal();
  }
}

function refreshVersionsAndPeer() {
  loadServiceVersions(false);
  loadPeerServerVersions(false);
}

function switchToPeerServerUpgrade() {
  if (!peerCompare || !peerCompare.base) return;
  const targetBase = peerCompare.base;
  const keepSvc = upgradeModalSvc;
  cmpServerPref = '__local__';
  localStorage.setItem(CMP_SERVER_KEY, '__local__');
  switchTargetServer(targetBase);
  upgradeModalSvc = keepSvc;
  renderUpgradeModal();
  syncUpgradeTabs();
  toast(`已切换到待升级服务器 ${hostOf(targetBase)}（自动对比本机版本）`, 'info');
}

async function loadServiceVersions(silent = true) {
  // 默认站点以外的站点读不到这一项（代理回 501）：不发请求，版本那一格只显示状态里报的运行版本
  if (upgradeOffWhy()) return;
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api('/v1/services/versions', { site: '' }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && Array.isArray(res.services)) {
      const next = {};
      for (const s of res.services) next[s.service] = s;
      svcVersions = next;
      updatePkgCompareSummary();
      updatePeerCompareSummary();
      if (lastStatus) renderStatus(lastStatus);
      if (!byId('svc-upgrade-modal').classList.contains('hidden')) {
        renderUpgradeModal();
        syncUpgradeTabs();
      }
    }
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (!silent && !(e && e.status === 401)) toast('读取服务端版本失败: ' + e.message, 'bad');
  }
}

async function onPickSingleUpgradeFile(files) {
  if (!files || !files.length) return;
  const f = files[0];
  const svc = upgradeModalSvc;
  const base = activeBase, ep = switchEpoch;
  byId('up-local-pick-note').textContent = `正在计算 ${f.name} 哈希与版本信息…`;
  try {
    const art = await analyzeLocalSingleFile(svc, f);
    if (base !== activeBase || ep !== switchEpoch) return;
    const inst = svcVersions[svc] ? svcVersions[svc].installed : null;
    delete svcCompareMap[svc];
    localComparisons[svc] = { kind: 'single', file: f, artifact: art, diff: computeClientVersionDiff(inst, art) };
    renderUpgradeModal();
    if (lastStatus) renderStatus(lastStatus);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    toast('解析文件失败: ' + e.message, 'bad');
  } finally {
    byId('up-file-single').value = '';
  }
}

async function onPickFrontendDir(fileList) {
  if (!fileList || !fileList.length) return;
  const items = normalizeFrontendDirItems(fileList);
  if (!items.length) {
    toast('所选目录中没有有效的前端文件', 'bad');
    return;
  }
  const base = activeBase, ep = switchEpoch;
  byId('up-local-pick-note').textContent = `正在扫描前端目录 (${items.length} 个文件)…`;
  try {
    const art = await analyzeFrontendDirFiles(items);
    if (base !== activeBase || ep !== switchEpoch) return;
    const inst = svcVersions.frontend ? svcVersions.frontend.installed : null;
    delete svcCompareMap.frontend;
    localComparisons.frontend = { kind: 'dir', files: items, artifact: art, diff: computeClientVersionDiff(inst, art) };
    upgradeModalSvc = 'frontend';
    renderUpgradeModal();
    if (lastStatus) renderStatus(lastStatus);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    toast('扫描前端目录失败: ' + e.message, 'bad');
  } finally {
    byId('up-file-dir').value = '';
  }
}

async function handleComparePackageDir(fileList) {
  if (!fileList || !fileList.length) return;
  const sumEl = byId('pkg-cmp-summary');
  const base = activeBase, ep = switchEpoch;
  pkgCmpArts = null;
  sumEl.textContent = '正在扫描本地发布包与计算版本差异…';
  try {
    const files = Array.from(fileList);
    let pkgReleaseMeta = null;
    for (const f of files) {
      const rel = (f.webkitRelativePath || f.name).replace(/\\/g, '/').toLowerCase();
      if (rel.endsWith('/release.json') || rel === 'release.json') {
        try { pkgReleaseMeta = JSON.parse(await f.text()); } catch (_) {}
        break;
      }
    }
    const bySvc = { database: null, backend: null, rs_server: null, frontendItems: [] };
    for (const f of files) {
      const rel = (f.webkitRelativePath || f.name).replace(/\\/g, '/');
      const lower = rel.toLowerCase();
      const fname = lower.split('/').pop();
      if (fname === 'surreal.exe') bySvc.database = f;
      else if (fname === 'aios-database.exe') bySvc.backend = f;
      else if (fname === 'rs-server.exe') bySvc.rs_server = f;
      else if (lower.includes('/www/') && !fname.endsWith('.bak')) {
        const idx = lower.indexOf('/www/');
        const sub = rel.slice(idx + 5);
        if (sub) bySvc.frontendItems.push({ relPath: sub, file: f });
      }
    }
    const arts = {};
    for (const svc of ['database', 'backend', 'rs_server']) {
      if (!bySvc[svc]) continue;
      const art = await analyzeLocalSingleFile(svc, bySvc[svc], pkgReleaseMeta);
      if (base !== activeBase || ep !== switchEpoch) return;
      const inst = svcVersions[svc] ? svcVersions[svc].installed : null;
      delete svcCompareMap[svc];
      localComparisons[svc] = { kind: 'single', file: bySvc[svc], artifact: art, diff: computeClientVersionDiff(inst, art) };
      arts[svc] = art;
    }
    if (bySvc.frontendItems.length) {
      const art = await analyzeFrontendDirFiles(bySvc.frontendItems);
      if (base !== activeBase || ep !== switchEpoch) return;
      const inst = svcVersions.frontend ? svcVersions.frontend.installed : null;
      delete svcCompareMap.frontend;
      localComparisons.frontend = { kind: 'dir', files: bySvc.frontendItems, artifact: art, diff: computeClientVersionDiff(inst, art) };
      arts.frontend = art;
    }
    if (Object.keys(arts).length) {
      pkgCmpArts = arts;
      updatePkgCompareSummary();
    } else {
      sumEl.textContent = '未在所选目录中识别出 surreal.exe / aios-database.exe / rs-server.exe / www/';
    }
    if (lastStatus) renderStatus(lastStatus);
    if (!byId('svc-upgrade-modal').classList.contains('hidden')) renderUpgradeModal();
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    sumEl.textContent = '扫描本地发布包失败：' + (e && e.message ? e.message : String(e));
    toast('扫描本地发布包失败: ' + (e && e.message ? e.message : String(e)), 'bad');
  } finally {
    byId('pkg-compare-dir').value = '';
  }
}

async function compareServerPath(stageAlso) {
  const pathVal = byId('up-server-path').value.trim();
  if (!pathVal) { toast('请先输入服务器可访问的路径', 'bad'); return; }
  const base = activeBase, ep = switchEpoch, svc = upgradeModalSvc;
  setUpgradeBusy(true, stageAlso ? '正在对比并暂存服务端路径…' : '正在对比服务端路径…');
  try {
    const res = await postSvcSigned('/v1/services/compare-path', {
      service: svc,
      path: pathVal,
      stage: !!stageAlso
    }, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && Array.isArray(res.services)) {
      for (const s of res.services) {
        if (stageAlso) {
          svcVersions[s.service] = s;
          delete localComparisons[s.service];
          delete svcCompareMap[s.service];
        } else {
          const prev = svcVersions[s.service] || {};
          svcVersions[s.service] = Object.assign({}, prev, {
            service: s.service,
            title: s.title || prev.title,
            installed: s.installed || prev.installed,
            backup: s.backup || prev.backup
          });
          if (s.candidate) {
            svcCompareMap[s.service] = {
              artifact: s.candidate,
              diff: s.diff || computeClientVersionDiff(s.installed || prev.installed, s.candidate)
            };
            delete localComparisons[s.service];
          }
        }
      }
      appendUpLog((stageAlso ? '[暂存] ' : '[对比] ') + pathVal + ' 完成');
      renderUpgradeModal();
      if (lastStatus) renderStatus(lastStatus);
    }
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[错误] ' + e.message);
    toast('路径对比失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function clearServiceStage() {
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  delete localComparisons[svc];
  delete svcCompareMap[svc];
  try {
    await postSvcSigned('/v1/services/stage-clear', { service: svc }, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    await loadServiceVersions(true);
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog(`[清理] 已清空 ${upSvcName(svc)} 暂存`);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    toast('清空暂存失败: ' + e.message, 'bad');
  }
  renderUpgradeModal();
  if (lastStatus) renderStatus(lastStatus);
}
