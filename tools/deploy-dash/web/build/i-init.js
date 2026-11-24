let loopsStarted = false;
let probeTickCounter = 0;

function startLoops() {
  restartStatusPoll();
  if (!loopsStarted) {
    loopsStarted = true;
    pollLogs();
    setInterval(tick, 1000);
    setInterval(() => {
      if (document.hidden && (++probeTickCounter % 6 !== 0)) return;
      probeAllSites();
    }, 10000);
  }
  loadAgentInfo();
  loadServiceVersions(true);
  loadPeerServerVersions(true);
}

// 列表与浮层里的按钮统一用事件委托：消除内联字符串拼接与重画丢监听
function bindUi() {
  byId('fleet-rows').addEventListener('click', e => {
    const share = e.target.closest('[data-share]');
    if (share) { openShareSitesModal(share.dataset.share); return; }
    const edit = e.target.closest('[data-edit]');
    if (edit) { openEditServerModal(edit.dataset.edit); return; }
    const del = e.target.closest('[data-del]');
    if (del) { removeSavedServer(del.dataset.del); return; }
    const kid = e.target.closest('.site-kid');
    if (kid) {
      if (kid.getAttribute('aria-disabled') !== 'true') switchSite(kid.dataset.site || '');
      return;
    }
    const main = e.target.closest('.site-main');
    if (main && (main.dataset.base || '') !== (activeBase || '')) switchTargetServer(main.dataset.base || '');
  });

  byId('share-site-list').addEventListener('change', e => {
    const cb = e.target.closest('[data-share-key]');
    if (!cb) return;
    if (cb.checked) shareModalSelected.add(cb.dataset.shareKey);
    else shareModalSelected.delete(cb.dataset.shareKey);
    refreshShareOutput();
  });

  byId('share-lan-chips').addEventListener('click', e => {
    const chip = e.target.closest('[data-lan-host]');
    if (!chip) return;
    byId('share-self-host').value = chip.dataset.lanHost;
    refreshShareOutput();
  });

  byId('site-import-preview').addEventListener('change', e => {
    const cb = e.target.closest('[data-imp-idx]');
    if (!cb) return;
    const idx = Number(cb.dataset.impIdx);
    if (cb.checked) importSelectedIdx.add(idx);
    else importSelectedIdx.delete(idx);
    syncImportConfirmButton();
  });

  byId('services-tbody').addEventListener('click', e => {
    const up = e.target.closest('[data-up]');
    if (up) {
      if (up.getAttribute('aria-disabled') === 'true') return;
      openUpgradeModal(up.dataset.up);
      return;
    }
    const act = e.target.closest('[data-act]');
    if (act) {
      const svc = act.dataset.svc, what = act.dataset.act;
      if (what === 'start') startSingleService(svc);
      else if (what === 'restart') restartSingleService(svc);
      else if (what === 'menu') openSvcMenu(svc, act);
      return;
    }
    const openSvc = e.target.closest('[data-open-svc]');
    if (openSvc) { openServiceWeb(openSvc.dataset.openSvc, true); return; }
    const log = e.target.closest('[data-log]');
    if (log) { focusLog(log.dataset.log); return; }
    const tr = e.target.closest('tr.svc-row');
    if (tr && !e.target.closest('button, a, input') && !String(window.getSelection && window.getSelection()).trim()) {
      setLogSource(tr.dataset.svc);
    }
  });

  byId('pop').addEventListener('click', e => {
    const btn = e.target.closest('[data-pop-act]');
    if (!btn || btn.getAttribute('aria-disabled') === 'true') return;
    const act = btn.dataset.popAct;
    const svc = btn.dataset.svc;
    if (act === 'log') focusLog(svc);
    else if (act === 'open-web') openServiceWeb(svc, false);
    else if (act === 'start') startSingleService(svc);
    else if (act === 'restart') restartSingleService(svc);
    else if (act === 'stop') stopSingleService(svc);
    else if (act === 'wd-resume') resumeWatchdog(svc);
    else if (act === 'upgrade') openUpgradeModal(svc);
    else if (act === 'config') openServiceConfig(svc);
    else if (act === 'goto-config') switchView('config');
    else if (act === 'problem') runProblemAct(Number(btn.dataset.idx));
  });

  byId('hero-chips').addEventListener('click', e => {
    const chip = e.target.closest('[data-chip]');
    if (!chip) return;
    const what = chip.dataset.chip;
    if (what === 'drift') openDriftList(chip);
    else if (what === 'doctor') showJob(chip.dataset.job);
    else if (what === 'notices') openNoticeList(chip);
  });

  byId('kpi-job-f2').addEventListener('click', e => {
    const btn = e.target.closest('[data-act="fails"]');
    if (btn) openFailList(btn);
  });

  byId('up-key-input').addEventListener('input', onUpgradeKeyInput);

  byId('cfg-nav').addEventListener('click', e => {
    const btn = e.target.closest('[data-cfg-goto]');
    if (btn) gotoConfigGroup(btn.dataset.cfgGoto);
  });
  initConfigGroups();

  const dbBody = byId('dbnums-body');
  dbBody.addEventListener('click', e => {
    const tr = e.target.closest('tr.pick');
    if (tr && !e.target.closest('input')) toggleDb(tr.dataset.db);
  });
  dbBody.addEventListener('change', e => {
    const tr = e.target.closest('tr.pick');
    if (tr && e.target.matches('input[type="checkbox"]')) toggleDb(tr.dataset.db, e.target.checked);
  });

  byId('jobs-body').addEventListener('click', e => {
    const el = e.target.closest('[data-job]');
    if (el && !String(window.getSelection && window.getSelection()).trim()) viewJobOut(el.dataset.job);
  });

  byId('log-view').addEventListener('scroll', onLogScroll, { passive: true });

  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) {
      tick();
      probeAllSites();
      if (!needsToken) refreshNow();
    }
  });
  window.addEventListener('hashchange', () => {
    const newTok = consumeUrlHashToken();
    if (newTok && !activeBase) {
      token = newTok;
      needsToken = false;
      refreshNow();
    }
    checkPendingHashImport();
  });
}

applySidebarState(localStorage.getItem(SIDEBAR_KEY) === '1');
syncThemeButton();
histLoad();
bindUi();
renderServerSelect();
renderAll();
renderLogs(false);
probeAllSites();
startLoops();
checkPendingHashImport();
