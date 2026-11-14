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
  renderUpgradeModal();
  syncUpgradeTabs();
}

function renderUpgradeModal() {
  const svc = upgradeModalSvc;
  syncUpgradeTabs();
  const feBtn = byId('btn-pick-fedir');
  const pickBtn = byId('btn-pick-file');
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
