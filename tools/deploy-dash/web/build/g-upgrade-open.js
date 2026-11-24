const UP_TAB_TITLES = {
  database: '数据库',
  backend: '后端',
  rs_server: 'rs-server',
  frontend: '前端',
  release: '整包与历史'
};

function hasSvcUpgradeDiff(k) {
  const vEntry = svcVersions[k];
  const curInst = vEntry && vEntry.installed;
  const cand = (localComparisons[k] && localComparisons[k].artifact)
    || (svcCompareMap[k] && svcCompareMap[k].artifact)
    || (vEntry && vEntry.staged)
    || (peerCompare && peerCompare.base !== null && !peerCompare.loading && !peerCompare.err && peerCompare.services[k] && peerCompare.services[k].installed);
  if (!cand || !curInst) return false;
  if (curInst.exists === false || cand.exists === false) return curInst.exists !== cand.exists;
  if (curInst.sha256 && cand.sha256) return curInst.sha256.toLowerCase() !== cand.sha256.toLowerCase();
  return curInst.version !== cand.version;
}

function setCmpFieldTone(id, tone) {
  const el = byId(id);
  if (!el) return;
  el.className = 'v' + (tone ? ' ' + tone : '');
}

function artifactBuildText(a) {
  return (a && (a.build_id || a.commit)) || '--';
}

function artifactTimeText(a) {
  const when = a ? (a.built_at || a.modified_at) : '';
  return when ? fmtDateTime(when) : '--';
}

// 线上版本一格的运行状态取自状态轮询。回滚 / 升级刚做完那一拍拿到的状态里服务可能还没起来，
// 弹窗只在打开、换服务、版本刷新时重画的话，就会一直停在「已停止」。
let upgradeRunSig = '';
function runStateSig(s) {
  return s ? `${s.state}|${s.pid || ''}|${s.version || ''}` : '';
}
function syncUpgradeModalRunState() {
  if (upgradeModalSvc === 'release' || byId('svc-upgrade-modal').classList.contains('hidden')) return;
  const cur = lastStatus && Array.isArray(lastStatus.services) ? lastStatus.services.find(x => x.name === upgradeModalSvc) : null;
  if (runStateSig(cur) !== upgradeRunSig) renderUpgradeModal();
}

function fmtBytesWithDelta(bytes, baseBytes) {
  const main = fmtBytesMB(bytes);
  if (typeof bytes !== 'number' || typeof baseBytes !== 'number' || !baseBytes) return main;
  const diff = bytes - baseBytes;
  if (diff === 0) return main + '（大小一致）';
  const sign = diff > 0 ? '+' : '-';
  const abs = Math.abs(diff);
  const deltaStr = abs >= 1048576 ? (abs / 1048576).toFixed(2) + ' MB' : abs >= 1024 ? (abs / 1024).toFixed(1) + ' KB' : abs + ' B';
  return `${main}（${sign}${deltaStr}）`;
}

function syncUpgradeTabs() {
  document.querySelectorAll('#up-svc-tabs .seg-btn').forEach(b => {
    const k = b.dataset.svc;
    const on = k === upgradeModalSvc;
    b.classList.toggle('active', on);
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
    const baseTitle = UP_TAB_TITLES[k] || k;
    if (k && k !== 'release' && typeof normalizeServiceVersionCell === 'function') {
      const runSvc = lastStatus && Array.isArray(lastStatus.services) ? lastStatus.services.find(x => x.name === k) : null;
      const vm = normalizeServiceVersionCell(runSvc, svcVersions[k]);
      const diff = hasSvcUpgradeDiff(k);
      const html = esc(baseTitle) + (diff ? '<span class="seg-dot" aria-hidden="true"></span>' : '');
      if (b._h !== html) { b.innerHTML = html; b._h = html; }
      setTip(b, vm.main && vm.main !== '—' ? `${baseTitle} · 当前版本 ${vm.main}${diff ? '（有对比差异）' : ''}` : baseTitle);
    }
  });
}

// 弹窗里「这次换的是谁的程序」那一行（规范 042）：这台服务器上有两个以上站点时才写，只有一个站点时是空串、不显示
function upgradeSiteNoteText() {
  if (shownSites().length < 2) return '';
  const d = siteRows.find(r => r.is_default);
  const name = d ? String(d.name || '') : '';
  return `升级换的是默认站点${name ? '「' + name + '」' : ''}的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。`;
}
function renderUpgradeSiteNote() {
  const note = upgradeSiteNoteText();
  setText('up-site-note', note);
  setHidden('up-site-note', !note);
}

function openUpgradeModal(svc) {
  // 只对默认站点：入口已经置灰，这里再挡一道，免得看着一个站点却去换另一个站点的程序
  const why = upgradeOffWhy();
  if (why) { toast(why, 'info'); return; }
  upgradeModalSvc = svc || 'backend';
  byId('up-key-input').value = upgradeKeys[activeBase || ''] || '';
  if (typeof renderServerSelect === 'function') renderServerSelect();
  if (typeof renderCompareServerSelects === 'function') renderCompareServerSelects();
  showModal('svc-upgrade-modal');
  renderUpgradeModal();
  syncUpgradeTabs();
  loadUpgradeInventory();
  loadUpgradeHistory();
  loadServiceVersions(true);
  if (typeof loadPeerServerVersions === 'function') loadPeerServerVersions(true);
}

async function closeUpgradeModal() {
  if (upgradeBusy) {
    const ok = await askConfirm({
      title: '还在传输或升级，要关掉这个窗口吗？',
      body: '已经发给服务器的升级请求会在后台继续做完。',
      okLabel: '关掉窗口',
      cancelLabel: '留在这里'
    });
    if (!ok) return;
  }
  hideModal('svc-upgrade-modal');
}

function switchUpgradeSvc(svc) {
  if (svc === upgradeModalSvc) return;
  if (upgradeBusy) { toast('正在传输或升级，做完再换服务', 'info'); return; }
  upgradeModalSvc = svc;
  setHidden('up-progress-wrap', true);
  if (svc === 'release') {
    loadUpgradeInventory();
    loadUpgradeHistory();
  }
  renderUpgradeModal();
  syncUpgradeTabs();
}

function renderReleaseHistoryHtml(items) {
  if (!Array.isArray(items) || !items.length) return '暂无整包升级与回滚记录';
  return items.slice(0, 6).map(it => {
    const outcome = it.outcome === 'ok' ? '✓ 成功' : it.outcome === 'rolled_back' ? '↺ 已换回' : it.outcome === 'nothing_to_do' ? '· 无需变更' : '✕ 失败';
    const ver = (it.from && it.from.version ? it.from.version : '—') + ' → ' + (it.to && it.to.version ? it.to.version : '—');
    const when = fmtDateTime(it.finished_at || it.started_at || '');
    return `<div><span class="cell-mono">${esc(when)}</span> · <strong>${esc(outcome)}</strong> · ${esc(ver)} · ${esc(it.message || '')}</div>`;
  }).join('');
}

function renderUpgradeModal() {
  const svc = upgradeModalSvc;
  renderUpgradeSiteNote();
  syncUpgradeTabs();
  if (typeof renderCompareServerSelects === 'function') renderCompareServerSelects();
  const curHost = activeBase ? hostOf(activeBase) : location.host;
  const isRel = svc === 'release';
  const feBtn = byId('btn-pick-fedir');
  const pickBtn = byId('btn-pick-file');
  const relBtn = byId('btn-pick-reldir');
  setHidden('btn-pick-reldir', !isRel);
  setHidden('up-peer-wrap', isRel);
  setHidden('btn-clear-stage', isRel);
  setHidden('up-server-path-row', isRel);
  setHidden('up-release-extra', !isRel);

  for (const id of ['up-new-ver', 'up-new-build', 'up-new-bytes', 'up-new-sha']) setCmpFieldTone(id, '');
  if (isRel) {
    feBtn.classList.add('hidden');
    pickBtn.classList.add('hidden');
    if (relBtn) relBtn.classList.remove('hidden');
    setText('up-cur-title', `当前服务器 (${curHost}) 托管整包`);
    setText('up-new-title', '要推送的新整包');
    setText('up-source-title', '选择本机解开的整包发布目录（含 release.json）：按内容去重上传并支持代理自更新');
    const keySlot = activeBase || '';
    const inv = upgradeInventory[keySlot];
    const rel = inv && inv.release ? inv.release : null;
    const ag = inv && inv.agent_exe ? inv.agent_exe : null;
    byId('up-cur-tag').textContent = inv && inv.managed ? '已托管整包' : '未托管';
    byId('up-cur-ver').textContent = rel ? `${rel.version || '--'}${rel.channel ? ' (' + rel.channel + ')' : ''}` : '--';
    byId('up-cur-build').textContent = (rel && rel.name) || '--';
    byId('up-cur-path').textContent = ag ? `代理 ${ag.kind || ''} v${ag.version || '--'}` : '--';
    byId('up-cur-bytes').textContent = inv && Array.isArray(inv.components) ? `${inv.components.length} 个部件` : '--';
    byId('up-cur-time').textContent = (rel && rel.created_at) || '--';
    byId('up-cur-sha').textContent = (inv && (inv.release_json_sha256 || inv.digest)) || '--';

    const sel = releaseSelection;
    byId('up-new-tag').textContent = sel ? '待整包升级' : '未选择';
    byId('up-new-ver').textContent = sel ? `${sel.release.version}${sel.release.channel ? ' (' + sel.release.channel + ')' : ''}` : '--';
    byId('up-new-build').textContent = sel ? (sel.release.name || '--') : '--';
    byId('up-new-path').textContent = sel ? `${sel.dirName} (${sel.files.length} 个文件)` : '--';
    byId('up-new-bytes').textContent = sel ? fmtBytesMB(sel.totalBytes) : '--';
    byId('up-new-time').textContent = sel ? (sel.release.created_at || '--') : '--';
    byId('up-new-sha').textContent = sel ? sel.releaseJsonSha : '--';

    const noteEl = byId('up-local-pick-note');
    noteEl.textContent = sel
      ? `已载入整包目录 ${sel.dirName}：部件 ${(sel.components || []).length} 个，文件 ${sel.files.length} 个${sel.agent ? '，含无界面代理 ' + sel.agent.version : ''}`
      : '请选择包含 release.json 的离线发布包解压目录（或使用下方按钮回滚最近一次整包升级）。';

    const banner = byId('up-diff-banner');
    if (inv && !inv.managed) {
      banner.className = 'cmp-diff-banner changed';
      setHtml('up-diff-banner', esc('当前服务器根目录下没有 release.json：暂不支持整包会话升级，请切回单服务页签推送。'));
    } else if (sel) {
      banner.className = 'cmp-diff-banner upgrade';
      setHtml('up-diff-banner', esc(`准备从 ${rel ? rel.version : '当前版本'} 升级到 ${sel.release.version}`));
    } else {
      banner.className = 'cmp-diff-banner';
      setHtml('up-diff-banner', esc('整包升级与历史回滚（对齐桌面端 /v1/upgrade/* 事务状态机）'));
    }

    const histBox = byId('up-history-box');
    if (histBox) setHtml('up-history-box', renderReleaseHistoryHtml(upgradeHistory[keySlot] || []));

    const canRb = !!(inv && inv.can_rollback);
    const rbBtn = byId('btn-up-rollback');
    rbBtn.classList.toggle('hidden', !canRb);
    rbBtn.disabled = !canRb || upgradeBusy;
    setTip(rbBtn, canRb ? '整包回滚到上一次成功提交的版本备份' : '暂无可回滚的整包备份');

    byId('btn-up-stage-only').classList.add('hidden');
    byId('btn-up-apply').disabled = !sel || !(inv && inv.managed) || upgradeBusy;
    byId('btn-up-apply').textContent = '推送整包并升级…';
    renderUpgradeKeyStatus();
    return;
  }

  pickBtn.classList.remove('hidden');
  byId('btn-up-stage-only').classList.remove('hidden');
  byId('btn-up-apply').textContent = '推送并立即升级…';
  setText('up-source-title', '新版本从哪来：从本机选文件上传、填服务器路径，或选择另一台服务器对比版本');
  if (svc === 'frontend') {
    feBtn.classList.remove('hidden');
    pickBtn.textContent = '选择 frontend zip 包';
  } else {
    feBtn.classList.add('hidden');
    pickBtn.textContent = '选择新 ' + (SVC_DEFAULT_FILE[svc] || '文件');
  }

  setText('up-cur-title', `当前服务器 (${curHost}) 线上版本`);
  const vEntry = svcVersions[svc];
  const inst = vEntry && vEntry.installed ? vEntry.installed : null;
  const curRunSvc = lastStatus && Array.isArray(lastStatus.services) ? lastStatus.services.find(x => x.name === svc) : null;
  const curVm = typeof normalizeServiceVersionCell === 'function'
    ? normalizeServiceVersionCell(curRunSvc, vEntry)
    : { main: (inst && inst.version) || '--' };
  const diskVer = (inst && inst.version) || '';
  const runVer = (curRunSvc && curRunSvc.version) || '';
  byId('up-cur-ver').textContent = (curVm.main && curVm.main !== '—')
    ? (runVer && runVer !== curVm.main && runVer !== diskVer ? `${curVm.main}（${runVer}）` : curVm.main)
    : (diskVer || runVer || '--');
  byId('up-cur-build').textContent = artifactBuildText(inst);
  byId('up-cur-path').textContent = (inst && inst.path) || '--';
  byId('up-cur-bytes').textContent = inst ? fmtBytesMB(inst.bytes) : '--';
  byId('up-cur-time').textContent = artifactTimeText(inst);
  byId('up-cur-sha').textContent = (inst && inst.sha256) || '--';
  byId('up-cur-tag').textContent = curRunSvc ? (curRunSvc.state === 'ok' ? '运行中 PID ' + (curRunSvc.pid || '--') : stateWord(curRunSvc.state)) : '已安装';
  upgradeRunSig = runStateSig(curRunSvc);

  const localCmp = localComparisons[svc];
  const pathCmp = svcCompareMap[svc];
  const staged = vEntry && vEntry.staged ? vEntry.staged : null;
  const cand = localCmp ? localCmp.artifact : (pathCmp ? pathCmp.artifact : staged);
  const diff = localCmp ? localCmp.diff : (pathCmp ? pathCmp.diff : (staged && vEntry ? vEntry.diff : null));
  const hasPeer = !cand && peerCompare && peerCompare.base !== null && !peerCompare.loading && !peerCompare.err;
  const peerEntry = hasPeer && peerCompare.services ? peerCompare.services[svc] : null;
  const peerInst = peerEntry && peerEntry.installed ? peerEntry.installed : null;
  const peerRun = hasPeer && peerCompare.runServices ? peerCompare.runServices[svc] : null;
  const noteEl = byId('up-local-pick-note');

  if (localCmp) {
    setText('up-new-title', '要推送的新版本');
    byId('up-new-tag').textContent = '待推送 (本地已选)';
    noteEl.textContent = `已选择本地文件: ${cand.path} (${fmtBytesMB(cand.bytes)})`;
  } else if (pathCmp) {
    setText('up-new-title', '路径对比候选版本');
    byId('up-new-tag').textContent = '路径对比 (未暂存)';
    noteEl.textContent = `仅对比了服务器路径（尚未暂存）。若要升级该版本，请点击「从服务器路径暂存」或选择本地文件。`
      + (staged ? `（服务器暂存区另有一份已暂存版本：${staged.path || staged.version || '--'}）` : '');
  } else if (staged) {
    setText('up-new-title', '服务器暂存待推版本');
    byId('up-new-tag').textContent = '已暂存到服务器';
    noteEl.textContent = '服务器已存在该服务的待升级暂存包，可直接点击升级或重新选择文件覆盖。';
  } else if (peerInst) {
    const isTarget = peerCompare.role === 'target';
    setText('up-new-title', isTarget ? `待升级服务器 (${peerCompare.host}) 当前版本` : `对比服务器 (${peerCompare.host}) 版本`);
    byId('up-new-tag').textContent = peerRun
      ? (peerRun.state === 'ok' ? '对端运行中 PID ' + (peerRun.pid || '--') : stateWord(peerRun.state))
      : (peerInst.exists === false ? '对端未安装' : '对端已安装');
    noteEl.textContent = isTarget
      ? `上方已展示待升级服务器 ${peerCompare.host} 的线上版本详情。若要升级该服务器，可点击上方横幅按钮切换过去推送文件。`
      : `上方已展示参考服务器 ${peerCompare.host} 的版本详情；要在当前服务器 (${curHost}) 执行升级，请选择本地新文件或输入服务器路径。`;
  } else {
    setText('up-new-title', '要推送的新版本');
    byId('up-new-tag').textContent = '未选择';
    noteEl.textContent = (peerCompare && peerCompare.err)
      ? `对比服务器 ${peerCompare.host} 读取失败（${peerCompare.err}）；可直接选择本地文件或输入服务器路径对比。`
      : '尚未选择新版本：可选择本地文件 / 前端目录、输入服务端路径，或通过右侧下拉框选择要对比的服务器。';
  }

  const showArt = cand || peerInst;
  const showVm = (showArt && typeof normalizeServiceVersionCell === 'function')
    ? normalizeServiceVersionCell(cand ? null : peerRun, { installed: showArt })
    : null;
  const peerRawVer = (peerRun && peerRun.version) || (peerInst && peerInst.version) || '';
  const candDispVer = cand
    ? ((showVm && showVm.main && showVm.main !== '—') ? showVm.main : (cand.version || '--'))
    : (showVm ? (showVm.main !== '—' && peerRawVer && peerRawVer !== showVm.main && peerRawVer !== (peerInst && peerInst.version) ? `${showVm.main}（${peerRawVer}）` : showVm.main) : '--');
  byId('up-new-ver').textContent = candDispVer;
  byId('up-new-build').textContent = artifactBuildText(showArt);
  byId('up-new-path').textContent = showArt ? ((peerInst && !cand ? `${peerCompare.host}: ` : '') + (showArt.path || '--')) : '--';
  byId('up-new-bytes').textContent = showArt && showArt.exists !== false
    ? fmtBytesWithDelta(showArt.bytes, inst && inst.exists !== false ? inst.bytes : null)
    : (peerInst && peerInst.exists === false ? '未安装' : '--');
  byId('up-new-time').textContent = artifactTimeText(showArt);
  const sameSha = !!(showArt && inst && showArt.sha256 && inst.sha256 && showArt.sha256.toLowerCase() === inst.sha256.toLowerCase());
  byId('up-new-sha').textContent = showArt && showArt.sha256 ? (showArt.sha256 + (sameSha ? '（✓ 与当前一致）' : '')) : '--';

  if (showArt && inst && inst.exists !== false && showArt.exists !== false) {
    const verSame = showVm && curVm && showVm.main === curVm.main;
    setCmpFieldTone('up-new-ver', verSame ? (sameSha ? 'is-same' : '') : 'is-diff');
    const newBuild = artifactBuildText(showArt), curBuild = artifactBuildText(inst);
    if (newBuild !== '--' || curBuild !== '--') setCmpFieldTone('up-new-build', newBuild === curBuild ? '' : 'is-diff');
    if (typeof showArt.bytes === 'number' && typeof inst.bytes === 'number' && showArt.bytes !== inst.bytes) {
      setCmpFieldTone('up-new-bytes', 'is-diff');
    }
    if (showArt.sha256 && inst.sha256) {
      setCmpFieldTone('up-new-sha', sameSha ? 'is-same' : 'is-warn');
    }
  }

  const banner = byId('up-diff-banner');
  if (cand && diff) {
    const srcLabel = localCmp ? '本地包' : (pathCmp ? '路径对比' : '待推暂存');
    const cmpMeta = typeof describeCandidateComparison === 'function'
      ? describeCandidateComparison(svc, curVm, inst, cand, null, diff, { badgePrefix: srcLabel, detailPrefix: srcLabel })
      : null;
    const dm = diffUiMeta(diff);
    banner.className = ('cmp-diff-banner ' + (cmpMeta ? cmpMeta.cssCls : dm.cssCls)).trim();
    setHtml('up-diff-banner', esc(cmpMeta ? `${cmpMeta.transitionText} — ${diff.summary || dm.label}` : `${dm.label} — ${dm.summary}`));
  } else if (peerInst && typeof describeCandidateComparison === 'function') {
    const isTarget = peerCompare.role === 'target';
    const roleShort = isTarget ? '待升级服' : '对比参考服';
    const cmpMeta = describeCandidateComparison(svc, curVm, inst, peerInst, peerRun, null, {
      badgePrefix: roleShort,
      detailPrefix: `${roleShort} ${peerCompare.host}`,
      reverseDirection: isTarget,
      isPeer: true
    });
    banner.className = ('cmp-diff-banner ' + cmpMeta.cssCls).trim();
    const switchBtn = isTarget
      ? `<button type="button" class="btn-sm primary" onclick="switchToPeerServerUpgrade()">切到 ${esc(peerCompare.host)} 执行升级 →</button>`
      : '';
    setHtml('up-diff-banner', `<span><strong>${esc(cmpMeta.transitionText)}</strong> — ${esc(cmpMeta.summary)}</span>${switchBtn}`);
  } else {
    banner.className = 'cmp-diff-banner';
    setHtml('up-diff-banner', esc(`当前目标服务器：${curHost} — 请选择待升级文件、服务端路径或右上角对比服务器确认版本差异`));
  }

  const hasBackup = !!(vEntry && vEntry.backup && vEntry.backup.exists);
  const rbBtn = byId('btn-up-rollback');
  rbBtn.classList.toggle('hidden', !hasBackup);
  rbBtn.disabled = !hasBackup || upgradeBusy;
  setTip(rbBtn, hasBackup ? `回滚到备份 (${vEntry.backup.saved_at || ''})` : '当前暂无可回滚备份');

  const canApply = !!(localCmp || staged);
  byId('btn-up-stage-only').disabled = !localCmp || upgradeBusy;
  byId('btn-up-apply').disabled = !canApply || upgradeBusy;

  renderUpgradeKeyStatus();
}
