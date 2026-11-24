// =========================================================================
// 带 HMAC-SHA256 ("svc_push") 签名的分块上传、推送升级与回滚
// =========================================================================
// 推包签名的「用途」：svc_push:<METHOD> <路径>[?k=v&k=v]。
// 查询参数先解码、按键排序，再按 RFC 3986 重新编码（只留 A-Z a-z 0-9 - _ . ~，其余写成大写 %XX）。
// 代理那头用同一条规则从它收到的请求重拼，所以签名换不了路由，也换不了 service / rel_path / offset 这些参数。
// 这一组只对默认站点开放（规范 042）：发出去的路径不带站点，签的也是这条不带站点的路径（下面经过 api() 的都写明 site: ''）。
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

async function buildUpgradeUseHeaders(bodyBytes, base, ep, signUse) {
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，操作已中止');
  }
  const keySlot = base || '';
  const rawKey = (upgradeKeys[keySlot] || (byId('up-key-input') ? byId('up-key-input').value : '') || '').trim();
  if (rawKey) upgradeKeys[keySlot] = rawKey;
  let inv = upgradeInventory[keySlot];
  if ((!inv || inv._err) && typeof loadUpgradeInventory === 'function' && base === activeBase) {
    await loadUpgradeInventory();
    if (base !== activeBase || ep !== switchEpoch) {
      throw new Error('已切换服务器，操作已中止');
    }
    inv = upgradeInventory[keySlot];
  }
  const invKnown = inv && !inv._err;
  const srvId = invKnown ? String(inv.key_id || '').toLowerCase() : '';
  const keyDisabledByPolicy = invKnown && inv.managed !== false && !inv.enabled;
  // 免密钥是缺省：服务端没设密钥、也没填密钥时（包括无 release.json 的手工目录），不签名、不领 nonce
  if (!rawKey && invKnown && !srvId && !keyDisabledByPolicy) {
    return {};
  }
  if (!rawKey) {
    if (keyDisabledByPolicy) {
      throw new Error('服务端要求升级密钥（[upgrade] require_key = true）但没有 upgrade.key');
    }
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
    if (keyDisabledByPolicy) {
      throw new Error('服务端要求升级密钥（[upgrade] require_key = true）但没有 upgrade.key');
    }
    if (srvId && keyId !== srvId) {
      const inp = byId('up-key-input');
      if (inp && !byId('svc-upgrade-modal').classList.contains('hidden')) inp.focus();
      throw new Error(`升级密钥指纹不匹配（输入 ${localKeyIdSafe(keyId)} ≠ 服务端 ${inv.key_id}）`);
    }
  }
  const nonceRes = await api('/v1/upgrade/nonce', { method: 'POST', body: '{}', site: '' }, base);
  if (base !== activeBase || ep !== switchEpoch) {
    throw new Error('已切换服务器，操作已中止');
  }
  if (!nonceRes || !nonceRes.nonce) {
    throw new Error('服务器未返回升级一次性随机数');
  }
  const bodySha = sha256Hex(bodyBytes);
  const signPayload = `aios-upgrade-v1\n${signUse}\n${nonceRes.nonce}\n${bodySha}`;
  const sig = hmacSha256(keyBytes, signPayload);
  return {
    'X-Upgrade-Key-Id': keyId,
    'X-Upgrade-Nonce': nonceRes.nonce,
    'X-Upgrade-Signature': sig
  };
}

async function buildSvcPushHeaders(bodyBytes, base, ep, method, urlPath) {
  return await buildUpgradeUseHeaders(bodyBytes, base, ep, svcPushUse(method, urlPath));
}

function localKeyIdSafe(id) {
  return String(id || '').slice(0, 8);
}

async function postSvcSigned(path, payloadObj, base, ep) {
  const bodyStr = JSON.stringify(payloadObj || {});
  const bodyBytes = new TextEncoder().encode(bodyStr);
  const sigHeaders = await buildSvcPushHeaders(bodyBytes, base, ep, 'POST', path);
  return await api(path, { method: 'POST', body: bodyStr, headers: sigHeaders, site: '' }, base);
}

// 单服务升级、回滚的接口做完整个过程才返回（升级后端 40 秒上下）。等的时候跟着代理为它开的任务（note 是
// svc_upgrade / svc_rollback）读输出，步骤一出来就贴进弹窗；列不出任务时照旧贴返回里的 logs，跟到一半的只补后面没贴的。
// 这个任务开在默认站点的任务表里，所以列任务、读输出也固定问默认站点。
async function postSvcFollowingJob(path, payloadObj, note, base, ep) {
  let sinceId = null;
  try {
    const r = await api('/v1/jobs?limit=1', { silentAuth: true, site: '' }, base);
    if (r && Array.isArray(r.jobs)) sinceId = r.jobs.length ? Number(r.jobs[0].id) || 0 : 0;
  } catch (_) {}
  const follow = { id: null, after: 0, shown: 0 };
  const pull = async () => {
    if (sinceId == null) return;
    if (follow.id == null) {
      const r = await api('/v1/jobs?limit=5', { silentAuth: true, site: '' }, base);
      const job = (r.jobs || []).find(j => j.note === note && Number(j.id) > sinceId);
      if (!job) return;
      follow.id = job.id;
    }
    for (let guard = 0; guard < 20; guard++) {
      if (base !== activeBase || ep !== switchEpoch) return;
      const page = await api(`/v1/jobs/${encodeURIComponent(follow.id)}/output?after=${follow.after}&max=200`, { silentAuth: true, site: '' }, base);
      if (base !== activeBase || ep !== switchEpoch) return;
      for (const ln of page.lines || []) {
        const text = ln && ln.text != null ? String(ln.text) : String(ln);
        appendUpLog(text, ln && ln.t);
        noteUpStep(text);
        follow.shown++;
      }
      const next = typeof page.next === 'number' ? page.next : follow.after;
      const more = !!page.more && next > follow.after;
      follow.after = next;
      if (!more) return;
    }
  };
  let settled = false;
  const req = postSvcSigned(path, payloadObj, base, ep);
  req.then(() => { settled = true; }, () => { settled = true; });
  while (!settled) {
    await Promise.race([req.catch(() => {}), sleep(1000)]);
    if (!settled) await pull().catch(() => {});
  }
  await pull().catch(() => {});
  const res = await req;
  if (res && Array.isArray(res.logs)) {
    for (const line of res.logs.slice(follow.shown)) appendUpLog(line);
  }
  return res;
}

// 不经过 api()：路径原样发出去，不带站点，落在默认站点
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
      openTokenModal(authFailText(!!tok));
    }
    const err = new Error('需要目标服务器访问令牌 (401)');
    err.status = 401;
    err.hadToken = !!tok;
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
      const wantSha = (fin && !/\.zip$/i.test(file.name) && localCmp.artifact && localCmp.artifact.sha256)
        ? `&sha256=${encodeURIComponent(localCmp.artifact.sha256)}`
        : '';
      const qs = `service=${encodeURIComponent(svc)}&rel_path=${encodeURIComponent(file.name)}&offset=${off}&total=${total}&reset=${rst}&finalize=${fin}${wantSha}`;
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
    appendUpLog(`开始推送 ${upSvcName(svc)} 到服务器暂存区…`);
    await uploadLocalSelectionToStage(svc, base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog(`${upSvcName(svc)} 推送暂存完成，服务端已校验 SHA-256。`);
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

async function waitUpgradeJobResilient(jobId, base, ep) {
  const end = Date.now() + 600000;
  let transientErrors = 0;
  while (Date.now() < end) {
    if (base !== activeBase || ep !== switchEpoch) throw new Error('已切换服务器，等待已中止');
    try {
      const res = await api('/v1/jobs/' + encodeURIComponent(jobId), { silentAuth: true, site: '' }, base);
      transientErrors = 0;
      const j = res.job || res;
      if (j && j.state && j.state !== 'running' && j.state !== 'queued') {
        if (j.exit_code !== 0) {
          throw new Error(j.message || `升级任务 #${jobId} 未成功（退出码 ${j.exit_code}）`);
        }
        return j;
      }
    } catch (e) {
      if (e && e.status && e.status >= 400 && e.status < 500) throw e;
      transientErrors++;
      if (transientErrors > 25) throw e;
    }
    await sleep(1200);
  }
  throw new Error('等待整包升级任务超时');
}

// 不经过 api()：路径原样发出去，不带站点，落在默认站点
async function uploadReleaseBlob(session, sha, totalBytes, sourceBytesOrFile, base, ep, onSentDelta) {
  const CHUNK = 4 * 1024 * 1024;
  let off = 0;
  while (off < totalBytes || totalBytes === 0) {
    if (base !== activeBase || ep !== switchEpoch) throw new Error('已切换服务器，上传已中止');
    const end = Math.min(off + CHUNK, totalBytes);
    const u8 = sourceBytesOrFile instanceof Uint8Array
      ? sourceBytesOrFile.subarray(off, end)
      : (totalBytes === 0 ? new Uint8Array(0) : new Uint8Array(await sourceBytesOrFile.slice(off, end).arrayBuffer()));
    const headers = { 'Content-Type': 'application/octet-stream', 'X-Client': 'web-dashboard' };
    const tok = getTokenForBase(base);
    if (tok) headers['Authorization'] = 'Bearer ' + tok;
    const resp = await fetch((base || '') + `/v1/upgrade/sessions/${encodeURIComponent(session)}/blobs/${encodeURIComponent(sha)}?offset=${off}`, {
      method: 'PUT',
      headers,
      body: u8
    });
    if (!resp.ok) {
      const txt = await resp.text();
      let d = {};
      try { d = JSON.parse(txt); } catch (_) {}
      throw new Error(d.message || d.error || ('上传分片失败 HTTP ' + resp.status));
    }
    onSentDelta(end - off);
    off = end;
    if (totalBytes === 0) break;
  }
}

async function executeReleaseUpgrade() {
  const base = activeBase, ep = switchEpoch;
  const sel = releaseSelection;
  if (!sel) {
    toast('请先选择包含 release.json 的整包发布目录', 'bad');
    return;
  }
  const incAgent = !!(byId('up-rel-inc-agent') && byId('up-rel-inc-agent').checked);
  const allowStorage = !!(byId('up-rel-allow-storage') && byId('up-rel-allow-storage').checked);
  const overwrite = !!(byId('up-rel-overwrite') && byId('up-rel-overwrite').checked);
  const ignoreUnhealthy = !!(byId('up-rel-ignore-unhealthy') && byId('up-rel-ignore-unhealthy').checked);
  const inv = upgradeInventory[base || ''];
  const srvAgentKind = inv && inv.agent_exe ? inv.agent_exe.kind : 'headless';
  const effectiveAgent = (incAgent && sel.agent && sel.agent.kind === srvAgentKind) ? sel.agent : null;

  const ok = await askConfirm({
    title: `整包升级到 ${sel.release.version}？`,
    body: '会开启升级会话、按内容去重传输缺失分片，并在服务端安全暂停增量队列、替换文件与健康检查（失败自动回滚）。',
    okLabel: '开始整包升级',
    danger: true
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, '正在开启整包升级会话…');
  try {
    appendUpLog(`1/4 开启升级会话 (${sel.release.version})…`);
    const created = await api('/v1/upgrade/sessions', { method: 'POST', body: '{}', site: '' }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const session = created.session;
    const manifestObj = {
      release: sel.release,
      components: sel.components,
      files: sel.files,
      release_json: { bytes: sel.releaseJsonBytes.length, sha256: sel.releaseJsonSha }
    };
    if (effectiveAgent) manifestObj.agent = effectiveAgent;
    const manifestStr = JSON.stringify(manifestObj);
    const manifestBytes = new TextEncoder().encode(manifestStr);
    appendUpLog(`2/4 提交发布清单并计算缺失分片 (${session})…`);
    const mSig = await buildUpgradeUseHeaders(manifestBytes, base, ep, 'manifest:' + session);
    const sessView = await api(`/v1/upgrade/sessions/${encodeURIComponent(session)}/manifest`, {
      method: 'PUT',
      body: manifestStr,
      headers: mSig,
      site: ''
    }, base);
    if (base !== activeBase || ep !== switchEpoch) return;

    const missing = Array.isArray(sessView.missing) ? sessView.missing : [];
    const totalMissingBytes = Number(sessView.missing_bytes || 0);
    let sentBytes = 0;
    appendUpLog(`3/4 需传输缺失内容 ${missing.length} 份（共 ${fmtBytesMB(totalMissingBytes)}）…`);
    for (let i = 0; i < missing.length; i++) {
      const m = missing[i];
      const sha = String(m.sha256 || '').toLowerCase();
      let src = null;
      if (sha === sel.releaseJsonSha) src = sel.releaseJsonBytes;
      else if (sel.byShaHint.has(sha)) src = sel.byShaHint.get(sha);
      if (!src) throw new Error(`本地所选目录找不到缺失内容 sha256=${sha}`);
      setUploadProgress(totalMissingBytes ? (sentBytes * 100 / totalMissingBytes) : 100, `正在传输内容 ${i + 1}/${missing.length}`);
      await uploadReleaseBlob(session, sha, Number(m.bytes || 0), src, base, ep, delta => {
        sentBytes += delta;
        setUploadProgress(totalMissingBytes ? Math.min(99, sentBytes * 100 / totalMissingBytes) : 99, `正在传输 ${fmtBytesMB(sentBytes)} / ${fmtBytesMB(totalMissingBytes)}`);
      });
    }

    const overwriteList = overwrite && sessView.plan && Array.isArray(sessView.plan.conflicts) ? sessView.plan.conflicts : [];
    const jobReq = {
      kind: 'upgrade',
      args: {
        upgrade: {
          session,
          allow_storage_rebuild: allowStorage,
          ignore_unhealthy: ignoreUnhealthy,
          overwrite_modified: overwriteList
        }
      },
      confirm: true,
      note: 'web-release-upgrade'
    };
    const jobStr = JSON.stringify(jobReq);
    const jobSig = await buildUpgradeUseHeaders(new TextEncoder().encode(jobStr), base, ep, 'job');
    setUploadProgress(100, '4/4 正在服务端执行事务替换与服务校验…');
    appendUpLog('4/4 已提交服务端升级任务，等待完成…');
    const acc = await api('/v1/jobs', { method: 'POST', body: jobStr, headers: jobSig, site: '' }, base);
    const jid = acc.job_id != null ? acc.job_id : (acc.job && acc.job.id);
    const done = await waitUpgradeJobResilient(jid, base, ep);
    appendUpLog('✓ ' + (done.message || '整包升级完成'));
    setUploadProgress(100, '整包升级完成');
    releaseSelection = null;
    await refreshNow(base);
    await loadUpgradeInventory();
    await loadUpgradeHistory();
    await loadServiceVersions(true);
    toast('整包升级完成', 'ok');
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[整包升级失败] ' + e.message);
    byId('up-progress-text').textContent = '整包升级失败，详见下方日志';
    await loadUpgradeInventory();
    await loadUpgradeHistory();
    toast('整包升级失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function executeReleaseRollback() {
  const base = activeBase, ep = switchEpoch;
  const ok = await askConfirm({
    title: '回滚最近一次整包升级？',
    body: '会按上一次整包升级日志反向还原全部已替换文件及 release.json，并恢复服务状态。',
    okLabel: '执行整包回滚',
    danger: true
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, '正在执行整包回滚…');
  setUploadProgress(50, '正在停止服务并还原上一版整包备份…');
  try {
    const jobReq = { kind: 'rollback', args: { upgrade: {} }, confirm: true, note: 'web-release-rollback' };
    const jobStr = JSON.stringify(jobReq);
    const jobSig = await buildUpgradeUseHeaders(new TextEncoder().encode(jobStr), base, ep, 'job');
    const acc = await api('/v1/jobs', { method: 'POST', body: jobStr, headers: jobSig, site: '' }, base);
    const jid = acc.job_id != null ? acc.job_id : (acc.job && acc.job.id);
    const done = await waitUpgradeJobResilient(jid, base, ep);
    setUploadProgress(100, '整包回滚完成');
    appendUpLog('✓ ' + (done.message || '整包回滚完成'));
    await refreshNow(base);
    await loadUpgradeInventory();
    await loadUpgradeHistory();
    await loadServiceVersions(true);
    toast('整包回滚完成', 'ok');
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[整包回滚失败] ' + e.message);
    byId('up-progress-text').textContent = '整包回滚失败，详见下方日志';
    await loadUpgradeHistory();
    toast('整包回滚失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function pushAndUpgradeSelected() {
  if (upgradeModalSvc === 'release') {
    await executeReleaseUpgrade();
    return;
  }
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  const force = byId('up-force-stop').checked;
  const autoStart = byId('up-auto-start').checked;
  const hasLocal = !!localComparisons[svc];
  const hasStaged = !!(svcVersions[svc] && svcVersions[svc].staged);
  if (!hasLocal && !hasStaged) {
    toast('请先选择本地文件或先将服务端路径暂存后再升级', 'bad');
    return;
  }
  const name = upSvcName(svc);
  const ok = await askConfirm({
    title: `推送并升级 ${name}？`,
    body: '流程：推送新版本 → 停止服务 → 备份当前版本 → 原子替换 → 启动并健康检查。\n启动失败会自动回滚。',
    okLabel: '推送并升级'
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, '准备升级 ' + name + '…');
  try {
    if (hasLocal) {
      appendUpLog(`步骤 1/2：推送本地新版本到服务器暂存区 (${name})…`);
      await uploadLocalSelectionToStage(svc, base, ep);
      if (base !== activeBase || ep !== switchEpoch) return;
    }
    setUploadProgress(0, `正在服务端应用升级 (${name})：停服 → 备份 → 替换 → 启动校验…`);
    appendUpLog(`步骤 2/2：执行服务端升级 ${name}（替换后启动并校验：${autoStart ? '是' : '否'}，若忙则强制停止：${force ? '是' : '否'}）…`);
    const res = await postSvcFollowingJob('/v1/services/upgrade', { service: svc, force, auto_start: autoStart }, 'svc_upgrade', base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && res.entry) {
      svcVersions[svc] = res.entry;
      delete svcCompareMap[svc];
    }
    appendUpLog(`升级完成：${name}`);
    setUploadProgress(100, `${name} 升级完成`);
    await refreshNow(base);
    await loadServiceVersions(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[升级异常] ' + e.message);
    byId('up-progress-text').textContent = `${name} 升级失败，详见下方日志`;
    await loadServiceVersions(true);
    toast('升级失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}

async function rollbackServiceVersion() {
  if (upgradeModalSvc === 'release') {
    await executeReleaseRollback();
    return;
  }
  const svc = upgradeModalSvc, base = activeBase, ep = switchEpoch;
  const force = byId('up-force-stop').checked;
  const autoStart = byId('up-auto-start').checked;
  const name = upSvcName(svc);
  const ok = await askConfirm({
    title: `回滚 ${name}？`,
    body: '会换回最近一次升级前的备份。',
    okLabel: '回滚',
    danger: true
  });
  if (!ok || base !== activeBase || ep !== switchEpoch) return;

  setUpgradeBusy(true, `正在回滚 ${name}…`);
  setUploadProgress(0, `正在停止并恢复 ${name} 备份…`);
  try {
    appendUpLog(`开始回滚 ${name}…`);
    const res = await postSvcFollowingJob('/v1/services/rollback', { service: svc, force, auto_start: autoStart }, 'svc_rollback', base, ep);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && res.entry) {
      svcVersions[svc] = res.entry;
      delete svcCompareMap[svc];
    }
    setUploadProgress(100, `${name} 回滚完成`);
    await refreshNow(base);
    await loadServiceVersions(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    appendUpLog('[回滚失败] ' + e.message);
    byId('up-progress-text').textContent = `${name} 回滚失败，详见下方日志`;
    toast('回滚失败: ' + e.message, 'bad');
  } finally {
    if (base === activeBase && ep === switchEpoch) setUpgradeBusy(false);
    else upgradeBusy = false;
  }
}
