// at：代理记下这行的时刻（任务输出的 t，如 20:13:38.547）；不给就用此刻。
function appendUpLog(msg, at) {
  const box = byId('up-logs');
  box.classList.remove('hidden');
  const when = typeof at === 'string' && /^\d\d:\d\d:\d\d/.test(at) ? at.slice(0, 8) : fmtNow();
  box.textContent = (box.textContent ? box.textContent + '\n' : '') + `[${when}] ${msg}`;
  box.scrollTop = box.scrollHeight;
}

// 代理的升级、回滚步骤行形如「[升级 后端] 2/4 备份当前版本...」：进度条走到这一步的起点，文字换成这一行。
function noteUpStep(text) {
  const m = /^\[(?:升级|回滚) [^\]]+\] (\d+)\/(\d+) /.exec(text);
  if (m && Number(m[2]) > 0) setUploadProgress((Number(m[1]) - 1) * 100 / Number(m[2]), text);
}

function setUpgradeBusy(busy, label = '') {
  upgradeBusy = busy;
  if (busy && label) {
    setHidden('up-progress-wrap', false);
    byId('up-progress-text').textContent = label;
  }
  renderUpgradeModal();
}

function setUploadProgress(pct, text) {
  setHidden('up-progress-wrap', false);
  byId('up-progress-pct').textContent = Math.round(pct) + '%';
  byId('up-progress-fill').style.width = Math.min(100, Math.max(0, pct)) + '%';
  if (text) byId('up-progress-text').textContent = text;
}
