// =========================================================================
// 带 HMAC-SHA256 ("svc_push") 签名的分块上传、推送升级与回滚
// =========================================================================
// 推包签名的「用途」：svc_push:<METHOD> <路径>[?k=v&k=v]。
// 查询参数先解码、按键排序，再按 RFC 3986 重新编码（只留 A-Z a-z 0-9 - _ . ~，其余写成大写 %XX）。
// 代理那头用同一条规则从它收到的请求重拼，所以签名换不了路由，也换不了 service / rel_path / offset 这些参数。
function svcPushUse(method, urlPath) {
  const s = String(urlPath || '');
  const qi = s.indexOf('?');
  let path = (qi < 0 ? s : s.slice(0, qi)).replace(/\/+$/, '');
  if (!path) path = '/';
  const enc = (v) => {
    const bytes = new TextEncoder().encode(String(v));
    let out = '';
    for (const b of bytes) {
      const unreserved = (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b === 45 || b === 95 || b === 46 || b === 126;
      out += unreserved ? String.fromCharCode(b) : '%' + (b < 16 ? '0' : '') + b.toString(16).toUpperCase();
    }
    return out;
  };
  const pairs = qi < 0 ? [] : Array.from(new URLSearchParams(s.slice(qi + 1)).entries());
  pairs.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : (a[1] < b[1] ? -1 : a[1] > b[1] ? 1 : 0)));
  let use = 'svc_push:' + String(method || '').toUpperCase() + ' ' + path;
  pairs.forEach((kv, i) => { use += (i === 0 ? '?' : '&') + enc(kv[0]) + '=' + enc(kv[1]); });
  return use;
}

async function buildSvcPushHeaders(bodyBytes, base, ep, method, urlPath) {
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，操作已中止');
  }
  const keySlot = base || '';
  const rawKey = (upgradeKeys[keySlot] || (byId('up-key-input') ? byId('up-key-input').value : '') || '').trim();
  if (rawKey) upgradeKeys[keySlot] = rawKey;
  const inv = upgradeInventory[keySlot];
  const invKnown = inv && !inv._err;
  const srvId = invKnown ? String(inv.key_id || '').toLowerCase() : '';
  // 免密钥是缺省：服务端没设密钥、也没填密钥时，不签名、不领 nonce
  if (!rawKey && invKnown && !srvId && inv.enabled) {
    return {};
  }
  if (!rawKey) {
    const inp = byId('up-key-input');
    if (inp && !byId('svc-upgrade-modal').classList.contains('hidden')) inp.focus();
    throw new Error(srvId ? '这台要求升级密钥：请填入 64 位十六进制密钥' : '请先填入 64 位十六进制升级密钥');
  }
  const keyBytes = parseHexKeyBytes(rawKey);
  if (!keyBytes) {
    const inp = byId('up-key-input');
    if (inp && !byId('svc-upgrade-modal').classList.contains('hidden')) inp.focus();
    throw new Error('升级密钥格式错误：需要 64 位十六进制字符');
  }
  const keyId = sha256Hex(keyBytes).slice(0, 8);
  if (invKnown) {
    if (!inv.enabled) {
      throw new Error('服务端要求升级密钥（[upgrade] require_key = true）但没有 upgrade.key');
    }
    if (srvId && keyId !== srvId) {
      const inp = byId('up-key-input');
      if (inp && !byId('svc-upgrade-modal').classList.contains('hidden')) inp.focus();
      throw new Error(`升级密钥指纹不匹配（输入 ${localKeyIdSafe(keyId)} ≠ 服务端 ${inv.key_id}）`);
    }
  }
  const nonceRes = await api('/v1/upgrade/nonce', { method: 'POST', body: '{}' }, base);
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，操作已中止');
  }
  if (!nonceRes || !nonceRes.nonce) {
    throw new Error('服务器未返回升级一次性随机数');
  }
  const bodySha = sha256Hex(bodyBytes);
  const signPayload = `aios-upgrade-v1\n${svcPushUse(method, urlPath)}\n${nonceRes.nonce}\n${bodySha}`;
  const sig = hmacSha256(keyBytes, signPayload);
  return {
    'X-Upgrade-Key-Id': keyId,
    'X-Upgrade-Nonce': nonceRes.nonce,
    'X-Upgrade-Signature': sig
  };
}

function localKeyIdSafe(id) {
  return String(id || '').slice(0, 8);
}

async function postSvcSigned(path, payloadObj, base, ep) {
  const bodyStr = JSON.stringify(payloadObj || {});
  const bodyBytes = new TextEncoder().encode(bodyStr);
  const sigHeaders = await buildSvcPushHeaders(bodyBytes, base, ep, 'POST', path);
  return await api(path, { method: 'POST', body: bodyStr, headers: sigHeaders }, base);
}

async function uploadChunkRaw(urlPath, u8, base, ep) {
  const sigHeaders = await buildSvcPushHeaders(u8, base, ep, 'PUT', urlPath);
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，上传已中止');
  }
  const headers = Object.assign({
    'Content-Type': 'application/octet-stream',
    'X-Client': 'web-dashboard'
  }, sigHeaders);
  const tok = getTokenForBase(base);
  if (tok) headers['Authorization'] = 'Bearer ' + tok;
  const resp = await fetch((base || '') + urlPath, { method: 'PUT', headers, body: u8 });
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，上传已中止');
  }
  if (resp.status === 401) {
    if (base === activeBase) {
      needsToken = true;
      renderConn();
      openTokenModal('令牌无效或已过期，请重新输入');
    }
    const err = new Error('需要目标服务器访问令牌 (401)');
    err.status = 401;
    throw err;
  }
  const text = await resp.text();
  let data = {};
  try { data = text ? JSON.parse(text) : {}; } catch (_) { data = { raw: text }; }
  if (!resp.ok) {
    const err = new Error(data.message || data.error || ('HTTP ' + resp.status));
    err.status = resp.status;
    err.code = data.error || '';
    throw err;
  }
  return data;
}

async function uploadLocalSelectionToStage(svc, base, ep) {
  const localCmp = localComparisons[svc];
  if (!localCmp) return null;
  const CHUNK = 2 * 1024 * 1024;
  let lastRes = null;

  if (localCmp.kind === 'single') {
    const file = localCmp.file;
    const total = file.size;
    let off = 0;
    let first = true;
    while (off < total || first) {
      if (base !== activeBase || ep !== switchEpoch) throw new Error('已切换服务器，上传已中止');
      const end = Math.min(off + CHUNK, total);
      const u8 = total === 0 ? new Uint8Array(0) : new Uint8Array(await file.slice(off, end).arrayBuffer());
      const fin = end >= total ? 1 : 0;
      const rst = first ? 1 : 0;
      const qs = `service=${encodeURIComponent(svc)}&rel_path=${encodeURIComponent(file.name)}&offset=${off}&total=${total}&reset=${rst}&finalize=${fin}`;
      setUploadProgress(total ? (end * 100 / total) : 100, `正在推送 ${file.name} (${fmtBytesMB(end)} / ${fmtBytesMB(total)})`);
      lastRes = await uploadChunkRaw('/v1/services/upload?' + qs, u8, base, ep);
      first = false;
      off = end;
      if (total === 0) break;
    }
  } else {
    const items = localCmp.files;
    const totalAll = items.reduce((acc, it) => acc + it.file.size, 0) || 1;
    let sentAll = 0;
    for (let idx = 0; idx < items.length; idx++) {
      const it = items[idx];
      const f = it.file;
      const total = f.size;
      let off = 0;
      let firstChunkOfFile = true;
      while (off < total || firstChunkOfFile) {
        if (base !== activeBase || ep !== switchEpoch) throw new Error('已切换服务器，上传已中止');
        const end = Math.min(off + CHUNK, total);
        const u8 = total === 0 ? new Uint8Array(0) : new Uint8Array(await f.slice(off, end).arrayBuffer());
        const isVeryFirst = (idx === 0 && firstChunkOfFile);
        const isVeryLast = (idx === items.length - 1 && end >= total);
        const qs = `service=${encodeURIComponent(svc)}&rel_path=${encodeURIComponent(it.relPath)}&offset=${off}&total=${total}&reset=${isVeryFirst ? 1 : 0}&finalize=${isVeryLast ? 1 : 0}`;
        setUploadProgress(((sentAll + (end - off)) * 100) / totalAll, `正在推送 ${it.relPath} (${idx + 1}/${items.length})`);
        lastRes = await uploadChunkRaw('/v1/services/upload?' + qs, u8, base, ep);
        sentAll += (end - off);
        firstChunkOfFile = false;
        off = end;
        if (total === 0) break;
      }
    }
  }

  if (base !== activeBase || ep !== switchEpoch) throw new Error('已切换服务器，上传已中止');
  if (lastRes && lastRes.entry) {
    svcVersions[svc] = lastRes.entry;
    delete localComparisons[svc];
    delete svcCompareMap[svc];
  }
  return lastRes;
}

async function pushSelectedToStage() {
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  if (!localComparisons[svc]) return;
  setUpgradeBusy(true, '正在推送到服务端暂存区…');
  try {
    appendUpLog(`开始推送 ${svc} 到服务器暂存区…`);
    await uploadLocalSelectionToStage(svc, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog(`${svc} 推送暂存完成，服务端已校验 SHA-256。`);
    await loadServiceVersions(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[失败] ' + e.message);
    toast('推送暂存失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function pushAndUpgradeSelected() {
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  const force = byId('up-force-stop').checked;
  const autoStart = byId('up-auto-start').checked;
  const hasLocal = !!localComparisons[svc];
  const hasStaged = !!(svcVersions[svc] && svcVersions[svc].staged);
  if (!hasLocal && !hasStaged) {
    toast('请先选择本地文件或先将服务端路径暂存后再升级', 'bad');
    return;
  }
  const ok = await askConfirm({
    title: `推送并升级 ${svc}？`,
    body: '流程：推送新版本 → 停止服务 → 备份当前版本 → 原子替换 → 启动并健康检查。\n启动失败会自动回滚。',
    okLabel: '推送并升级'
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, '准备升级 ' + svc + '…');
  try {
    if (hasLocal) {
      appendUpLog(`步骤 1/2：推送本地新版本到服务器暂存区 (${svc})…`);
      await uploadLocalSelectionToStage(svc, base, ep);
      if (base !== activeBase || ep !== switchEpoch) return;
    }
    setUploadProgress(100, `正在服务端应用升级 (${svc})：停服 → 备份 → 替换 → 启动校验…`);
    appendUpLog(`步骤 2/2：执行服务端升级 ${svc} (force=${force}, auto_start=${autoStart})…`);
    const res = await postSvcSigned('/v1/services/upgrade', { service: svc, force, auto_start: autoStart }, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && Array.isArray(res.logs)) {
      for (const line of res.logs) appendUpLog(line);
    }
    if (res && res.entry) {
      svcVersions[svc] = res.entry;
      delete svcCompareMap[svc];
    }
    appendUpLog(`升级完成: ${svc}`);
    await refreshNow(base);
    await loadServiceVersions(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[升级异常] ' + e.message);
    await loadServiceVersions(true);
    toast('升级失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function rollbackServiceVersion() {
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  const autoStart = byId('up-auto-start').checked;
  const ok = await askConfirm({
    title: `回滚 ${svc}？`,
    body: '会换回最近一次升级前的备份。',
    okLabel: '回滚',
    danger: true
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, `正在回滚 ${svc}…`);
  setUploadProgress(50, `正在停止并恢复 ${svc} 备份…`);
  try {
    appendUpLog(`开始回滚 ${svc}…`);
    const res = await postSvcSigned('/v1/services/rollback', { service: svc, auto_start: autoStart }, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && Array.isArray(res.logs)) {
      for (const line of res.logs) appendUpLog(line);
    }
    if (res && res.entry) {
      svcVersions[svc] = res.entry;
      delete svcCompareMap[svc];
    }
    setUploadProgress(100, `${svc} 回滚完成`);
    await refreshNow(base);
    await loadServiceVersions(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[回滚失败] ' + e.message);
    toast('回滚失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}
