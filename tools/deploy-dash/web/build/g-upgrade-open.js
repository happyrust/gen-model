function syncUpgradeTabs() {
  document.querySelectorAll('#up-svc-tabs .seg-btn').forEach(b => {
    const on = b.dataset.svc === upgradeModalSvc;
    b.classList.toggle('active', on);
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
  });
}

function openUpgradeModal(svc) {
  upgradeModalSvc = svc || 'backend';
  byId('up-key-input').value = upgradeKeys[activeBase || ''] || '';
  showModal('svc-upgrade-modal');
  renderUpgradeModal();
  syncUpgradeTabs();
  loadUpgradeInventory();
  loadUpgradeHistory();
  loadServiceVersions(true);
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
  syncUpgradeTabs();
  const isRel = svc === 'release';
  const feBtn = byId('btn-pick-fedir');
  const pickBtn = byId('btn-pick-file');
  const relBtn = byId('btn-pick-reldir');
  setHidden('btn-pick-reldir', !isRel);
  setHidden('btn-clear-stage', isRel);
  setHidden('up-server-path-row', isRel);
  setHidden('up-release-extra', !isRel);

  if (isRel) {
    feBtn.classList.add('hidden');
    pickBtn.classList.add('hidden');
    if (relBtn) relBtn.classList.remove('hidden');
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
      banner.textContent = '当前服务器根目录下没有 release.json：暂不支持整包会话升级，请切回单服务页签推送。';
    } else if (sel) {
      banner.className = 'cmp-diff-banner upgrade';
      banner.textContent = `准备从 ${rel ? rel.version : '当前版本'} 升级到 ${sel.release.version}`;
    } else {
      banner.className = 'cmp-diff-banner';
      banner.textContent = '整包升级与历史回滚（对齐桌面端 /v1/upgrade/* 事务状态机）';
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
  setText('up-source-title', '新版本从哪来：从本机选文件上传，或填服务器上的路径');
  if (svc === 'frontend') {
    feBtn.classList.remove('hidden');
    pickBtn.textContent = '选择 frontend zip 包';
  } else {
    feBtn.classList.add('hidden');
    pickBtn.textContent = '选择新 ' + (SVC_DEFAULT_FILE[svc] || '文件');
  }

  const vEntry = svcVersions[svc];
  const inst = vEntry && vEntry.installed ? vEntry.installed : null;
  byId('up-cur-ver').textContent = (inst && inst.version) || '--';
  byId('up-cur-build').textContent = (inst && inst.build_id) || '--';
  byId('up-cur-path').textContent = (inst && inst.path) || '--';
  byId('up-cur-bytes').textContent = inst ? fmtBytesMB(inst.bytes) : '--';
  byId('up-cur-time').textContent = (inst && inst.modified_at) || '--';
  byId('up-cur-sha').textContent = (inst && inst.sha256) || '--';
  const curRunSvc = lastStatus && Array.isArray(lastStatus.services) ? lastStatus.services.find(x => x.name === svc) : null;
  byId('up-cur-tag').textContent = curRunSvc ? (curRunSvc.state === 'ok' ? '运行中 PID ' + (curRunSvc.pid || '--') : stateWord(curRunSvc.state)) : '已安装';

  const localCmp = localComparisons[svc];
  const pathCmp = svcCompareMap[svc];
  const staged = vEntry && vEntry.staged ? vEntry.staged : null;
  const cand = localCmp ? localCmp.artifact : (pathCmp ? pathCmp.artifact : staged);
  const diff = localCmp ? localCmp.diff : (pathCmp ? pathCmp.diff : (staged && vEntry ? vEntry.diff : null));
  const noteEl = byId('up-local-pick-note');

  if (localCmp) {
    byId('up-new-tag').textContent = '待推送 (本地已选)';
    noteEl.textContent = `已选择本地文件: ${cand.path} (${fmtBytesMB(cand.bytes)})`;
  } else if (pathCmp) {
    byId('up-new-tag').textContent = '路径对比 (未暂存)';
    noteEl.textContent = `仅对比了服务器路径（尚未暂存）。若要升级该版本，请点击「从服务器路径暂存」或选择本地文件。`
      + (staged ? `（服务器暂存区另有一份已暂存版本：${staged.path || staged.version || '--'}）` : '');
  } else if (staged) {
    byId('up-new-tag').textContent = '已暂存到服务器';
    noteEl.textContent = '服务器已存在该服务的待升级暂存包，可直接点击升级或重新选择文件覆盖。';
  } else {
    byId('up-new-tag').textContent = '未选择';
    noteEl.textContent = '尚未选择新版本，请先选择本地文件 / 前端 www 目录，或在下方输入服务端路径进行对比。';
  }

  byId('up-new-ver').textContent = (cand && cand.version) || '--';
  byId('up-new-build').textContent = (cand && cand.build_id) || '--';
  byId('up-new-path').textContent = (cand && cand.path) || '--';
  byId('up-new-bytes').textContent = cand ? fmtBytesMB(cand.bytes) : '--';
  byId('up-new-time').textContent = (cand && cand.modified_at) || '--';
  byId('up-new-sha').textContent = (cand && cand.sha256) || '--';

  const banner = byId('up-diff-banner');
  const dm = diffUiMeta(diff);
  banner.className = ('cmp-diff-banner ' + dm.cssCls).trim();
  banner.textContent = diff ? `${dm.label} — ${dm.summary}` : '请选择待升级文件或输入服务器本地路径进行版本对比';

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
