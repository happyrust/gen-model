// 单个服务的启停（对齐 /v1/info 能力约束；结果与版本刷新由 onJobFinished 统一处理）
function svcLabel(svc) {
  const s = ((lastStatus && lastStatus.services) || []).find(x => x.name === svc);
  return { s, label: (s && s.title) || svc };
}
// 升级、回滚、暂存的确认框和日志也用服务列表里的中文名；状态还没到时用版本列表里的
function upSvcName(svc) {
  const { s } = svcLabel(svc);
  return (s && s.title) || (svcVersions[svc] && svcVersions[svc].title) || svc;
}
// 单击「启动 rs-server」：起好后替人打开 plant-ui（全部启动、重启照旧只在提示里给按钮）。
async function startSingleService(svc) {
  const blocker = svc === 'rs_server' ? plantUiAutoOpenBlocker(location.hostname, activeBase) : null;
  const tab = blocker === '' ? openPlantUiWaitingTab() : null;
  const id = jobIdOf(await runJob('start', { service: svc }, false));
  if (id == null) {
    if (tab) tab.close();
  } else if (tab || blocker) {
    plantUiPending.set(String(id), { tab, blocker });
  }
}
async function stopSingleService(svc) {
  if (!canStopSingleService()) {
    toast(singleStopDisabledTip(), 'bad');
    return;
  }
  const { label } = svcLabel(svc);
  const ok = await askConfirm({
    title: `停止 ${label}？`,
    body: '停着的时候它的端口打不开，依赖它的上层服务也会一起停。',
    okLabel: '停止',
    danger: true
  });
  if (!ok) return;
  await runJob('stop', { service: svc, force: false }, true);
}
// 好好跑着的服务重启前问一句；已经坏了或停着的直接重启，不问
async function restartSingleService(svc) {
  const { s, label } = svcLabel(svc);
  const running = !!s && hasProc(s);
  if (running && !canStopSingleService()) {
    toast(singleStopDisabledTip(), 'bad');
    return;
  }
  const healthy = !!s && (s.state === 'ok' || s.state === 'waiting');
  if (healthy) {
    const ok = await askConfirm({ title: `重启 ${label}？`, body: '重启期间这个服务会短暂中断。', okLabel: '重启' });
    if (!ok) return;
  }
  const confirm = s ? hasProc(s) : true;
  await runJob('restart', { service: svc }, confirm);
}
