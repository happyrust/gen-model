// =========================================================================
// 站点创建向导（弹窗）
// =========================================================================
function getSiteTarget() {
  const raw = byId('site-target-host').value.trim();
  let base = raw ? normalizeServerBase(raw) : activeBase;
  if (base === location.origin) base = '';
  const tokVal = byId('site-target-token').value.trim();
  const tok = tokVal || getTokenForBase(base);
  return { base, tok, raw };
}

// rooms 是那台代理报的房间配置：undefined 是还没读到（照常可勾），null 是老代理不报（勾了也设不上，置灰）。
function setSiteRooms(rooms) {
  byId('site-room-enabled').checked = !rooms || rooms.enabled !== false;
  setOff('site-room-wrap', rooms === null, rooms === null ? '那台服务器上的面板服务版本较旧，不能在这里设房间开关' : '');
}

function fillSiteFormFromConfig(cfg, st) {
  const p = (cfg && cfg.project) || {};
  const svcs = {};
  for (const s of ((cfg && cfg.services) || [])) svcs[s.name] = s.port;
  byId('site-stack-name').value = (st && st.stack && st.stack.name) || 'local-site';
  byId('site-e3d-root').value = p.e3d_root || '';
  byId('site-name').value = p.name || '';
  byId('site-dir').value = p.dir || '';
  byId('site-code').value = p.code || '';
  setSelectValueWithFallback('site-version', p.e3d_version, 'e3d31');
  byId('site-mdb').value = p.mdb || 'ALL';
  byId('site-loopback').value = String(!!(cfg && cfg.listen && cfg.listen.loopback_only));
  const db = (cfg && cfg.database) || {};
  byId('site-db-host').value = db.host || '127.0.0.1';
  byId('site-db-user').value = db.user || '';
  const passEl = byId('site-db-pass');
  passEl.value = '';
  passEl.placeholder = db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）';
  byId('site-port-db').value = svcs.database || 8009;
  byId('site-port-be').value = svcs.backend || 8022;
  byId('site-port-rs').value = svcs.rs_server || 9098;
  byId('site-port-fe').value = svcs.frontend || 3100;
  setSiteRooms((cfg && cfg.rooms) || null);
}

async function connectSiteTarget() {
  const msg = byId('site-target-msg');
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    msg.className = 'field-msg err';
    msg.textContent = '✕ 目标服务器地址格式不对';
    return;
  }
  const ep = switchEpoch;
  msg.className = 'field-msg';
  msg.textContent = '正在连接 ' + (base || location.origin) + ' …';
  try {
    const t0 = performance.now();
    const ping = await api('/v1/ping', { silentAuth: true }, base, tok);
    if (ep !== switchEpoch) return;
    if (!ping || ping.schema !== 1) {
      throw new Error(`代理协议版本不兼容（schema=${ping ? ping.schema : '?'}，需要 1）`);
    }
    const info = await api('/v1/info', { silentAuth: true }, base, tok);
    const cfg = await api('/v1/config', { silentAuth: true }, base, tok);
    const st = await api('/v1/status', { silentAuth: true }, base, tok);
    if (ep !== switchEpoch) return;
    if (!info || info.schema !== 1 || !st || st.schema !== 1) {
      throw new Error('服务端返回了不兼容的协议版本');
    }
    fillSiteFormFromConfig(cfg, st);
    const rtt = Math.max(1, Math.round(performance.now() - t0));
    msg.className = 'field-msg ok';
    msg.textContent = `✓ 已连接 (${base || location.origin} · agent ${ping.agent_version || ''} · ${info.backend || ''} · ${rtt} ms)，已读取配置`;
  } catch (e) {
    if (ep !== switchEpoch) return;
    msg.className = 'field-msg err';
    msg.textContent = '✕ 连接失败: ' + e.message;
  }
}

async function openSiteModal() {
  const base = activeBase, ep = switchEpoch;
  byId('site-msg').textContent = '';
  byId('site-msg').className = 'form-msg';
  byId('site-probe-msg').textContent = '';
  byId('site-probe-msg').className = 'field-msg';
  byId('site-target-msg').textContent = '';
  byId('site-target-msg').className = 'field-msg';
  byId('site-target-host').value = activeBase ? hostOf(activeBase) : '';
  byId('site-target-token').value = activeBase ? getActiveToken() : '';
  setSiteRooms(undefined);
  showModal('site-modal');
  try {
    const cfg = await api('/v1/config', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    fillSiteFormFromConfig(cfg, lastStatus);
  } catch (_) {}
}

function closeSiteModal() { hideModal('site-modal'); }

function applySitePreset(mode) {
  if (mode === 'local') {
    byId('site-stack-name').value = 'local-site';
    byId('site-loopback').value = 'true';
    byId('site-db-host').value = '127.0.0.1';
    byId('site-port-db').value = 8009;
    byId('site-port-be').value = 8022;
    byId('site-port-rs').value = 9098;
    byId('site-port-fe').value = 3100;
  } else {
    byId('site-loopback').value = 'false';
  }
}

async function probeSitePath() {
  const el = byId('site-probe-msg');
  const p = byId('site-e3d-root').value.trim();
  if (!p) {
    el.className = 'field-msg err';
    el.textContent = '请先输入 E3D 根目录';
    return;
  }
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    el.className = 'field-msg err';
    el.textContent = '目标服务器地址格式不对';
    return;
  }
  const ep = switchEpoch;
  try {
    const r = await api('/v1/fs/probe?path=' + encodeURIComponent(p), { silentAuth: true }, base, tok);
    if (ep !== switchEpoch) return;
    if (r.exists && r.is_dir && r.readable) {
      el.className = 'field-msg ok';
      el.textContent = '✓ 目标服务器目录存在且可读';
    } else if (r.exists && !r.is_dir) {
      el.className = 'field-msg err';
      el.textContent = '✕ 该路径是文件而不是目录';
    } else {
      el.className = 'field-msg err';
      el.textContent = '✕ 目标服务器目录不存在或不可读';
    }
  } catch (e) {
    if (ep !== switchEpoch) return;
    el.className = 'field-msg err';
    el.textContent = '检测失败: ' + e.message;
  }
}

async function createAndStartSite() {
  const msg = byId('site-msg');
  const btn = byId('btn-create-site');
  const { base, tok, raw } = getSiteTarget();
  if (raw && !base && raw !== 'local' && raw !== 'current') {
    msg.className = 'form-msg field-msg err';
    msg.textContent = '目标服务器地址格式不对';
    return;
  }
  const proj = {
    e3d_root: byId('site-e3d-root').value.trim(),
    name: byId('site-name').value.trim(),
    dir: byId('site-dir').value.trim(),
    code: byId('site-code').value.trim(),
    e3d_version: (byId('site-version').value || '').trim() || 'e3d31',
    mdb: byId('site-mdb').value.trim() || 'ALL'
  };
  const dbHost = byId('site-db-host').value.trim() || '127.0.0.1';
  const dbUser = byId('site-db-user').value.trim();
  const dbPass = byId('site-db-pass').value;
  const svcs = {
    database: Number(byId('site-port-db').value),
    backend: Number(byId('site-port-be').value),
    rs_server: Number(byId('site-port-rs').value),
    frontend: Number(byId('site-port-fe').value),
    loopback_only: byId('site-loopback').value === 'true',
    database_host: dbHost,
    database_user: dbUser,
    stack_name: byId('site-stack-name').value.trim() || null,
    reset_work: byId('site-reset-work').checked,
    room_enabled: byId('site-room-enabled').checked
  };
  if (dbPass) svcs.database_password = dbPass;
  const vErr = validateProjectAndPorts(proj, svcs, true, base === activeBase ? lastConfigGuard : null);
  if (vErr) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = vErr;
    return;
  }

  const ep = switchEpoch;
  btn.disabled = true;
  try {
    const st = await api('/v1/status', { silentAuth: true }, base, tok);
    if (ep !== switchEpoch) return;
    const anyUp = (st.services || []).some(isLocalServiceRunning);
    if (anyUp || svcs.reset_work) {
      const warnParts = [];
      if (anyUp) warnParts.push('会先停止目标服务器上正在运行的服务');
      if (svcs.reset_work) warnParts.push('会删除并重建 work/backend/DbOption.toml 与 work/rs-server/DbOption.toml');
      const ok = await askConfirm({
        title: `确认在 ${base ? hostOf(base) : location.host} 创建站点并启动？`,
        body: warnParts.join('；') + '。',
        okLabel: '继续创建并启动',
        danger: true
      });
      if (!ok || ep !== switchEpoch) return;
    }

    if (anyUp) {
      msg.className = 'form-msg';
      msg.textContent = '1/4 正在停止目标服务器当前服务…';
      const dj = await api('/v1/jobs', {
        method: 'POST',
        silentAuth: true,
        body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'create-site' })
      }, base, tok);
      if (ep !== switchEpoch) return;
      await waitJobDone(dj.job_id != null ? dj.job_id : (dj.job && dj.job.id != null ? dj.job.id : dj.id), 90000, base, tok, ep);
      if (ep !== switchEpoch) return;
    }
    msg.className = 'form-msg';
    msg.textContent = '2/4 正在配置目标服务器端口与工作区…';
    await api('/v1/config/services', {
      method: 'PUT',
      silentAuth: true,
      body: JSON.stringify(svcs)
    }, base, tok);
    if (ep !== switchEpoch) return;

    msg.textContent = '3/4 正在写入目标服务器工程参数并自检…';
    const cj = await api('/v1/config/project', {
      method: 'PUT',
      silentAuth: true,
      body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'create-site' }))
    }, base, tok);
    if (ep !== switchEpoch) return;
    await waitJobDone(cj.job_id != null ? cj.job_id : (cj.job && cj.job.id != null ? cj.job.id : cj.id), 90000, base, tok, ep);
    if (ep !== switchEpoch) return;

    msg.textContent = '4/4 正在启动目标服务器全栈服务…';
    await api('/v1/jobs', {
      method: 'POST',
      silentAuth: true,
      body: JSON.stringify({ kind: 'up', args: {}, confirm: false, note: 'create-site' })
    }, base, tok);
    if (ep !== switchEpoch) return;

    if (base && base !== location.origin) saveServerEntry(base, tok);
    switchTargetServer(base, tok);
    closeSiteModal();
    switchView('overview');
  } catch (e) {
    if (ep !== switchEpoch) return;
    msg.className = 'form-msg field-msg err';
    msg.textContent = '创建站点失败: ' + e.message;
  } finally {
    btn.disabled = false;
  }
}
