// =========================================================================
// 升级密钥本地核对、版本探测与对比/暂存/清理
// =========================================================================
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
    const res = await api('/v1/upgrade/inventory?files=0', { silentAuth: true }, base);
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
    const res = await api('/v1/upgrade/history?limit=10', { silentAuth: true }, base);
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

async function loadServiceVersions(silent = true) {
  const base = activeBase, ep = switchEpoch;
  try {
    const res = await api('/v1/services/versions', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && Array.isArray(res.services)) {
      const next = {};
      for (const s of res.services) next[s.service] = s;
      svcVersions = next;
      if (lastStatus) renderStatus(lastStatus);
      if (!byId('svc-upgrade-modal').classList.contains('hidden')) {
        renderUpgradeModal();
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
    let foundCount = 0, diffCount = 0;
    for (const svc of ['database', 'backend', 'rs_server']) {
      if (!bySvc[svc]) continue;
      foundCount++;
      const art = await analyzeLocalSingleFile(svc, bySvc[svc], pkgReleaseMeta);
      if (base !== activeBase || ep !== switchEpoch) return;
      const inst = svcVersions[svc] ? svcVersions[svc].installed : null;
      const diff = computeClientVersionDiff(inst, art);
      if (diff && diff.status !== 'up_to_date') diffCount++;
      delete svcCompareMap[svc];
      localComparisons[svc] = { kind: 'single', file: bySvc[svc], artifact: art, diff };
    }
    if (bySvc.frontendItems.length) {
      foundCount++;
      const art = await analyzeFrontendDirFiles(bySvc.frontendItems);
      if (base !== activeBase || ep !== switchEpoch) return;
      const inst = svcVersions.frontend ? svcVersions.frontend.installed : null;
      const diff = computeClientVersionDiff(inst, art);
      if (diff && diff.status !== 'up_to_date') diffCount++;
      delete svcCompareMap.frontend;
      localComparisons.frontend = { kind: 'dir', files: bySvc.frontendItems, artifact: art, diff };
    }
    sumEl.textContent = foundCount
      ? `已识别 ${foundCount} 个服务：${diffCount} 个有版本变化（点击服务行标签或“版本推送”即可推送）`
      : '未在所选目录中识别出 surreal.exe / aios-database.exe / rs-server.exe / www/';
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
    appendUpLog(`[清理] 已清空 ${svc} 暂存`);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    toast('清空暂存失败: ' + e.message, 'bad');
  }
  renderUpgradeModal();
  if (lastStatus) renderStatus(lastStatus);
}
