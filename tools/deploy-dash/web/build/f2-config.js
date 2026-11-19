// =========================================================================
// 设置（按服务分组）、端口校验与保存/重新部署
// =========================================================================
let lastConfigGuard = null;
// 读到的房间配置（GET /v1/config 的 rooms）；老代理不报是 null，设置页那一块藏起来、请求体里不带
let lastConfigRooms = null;

// 设置页的分组：general 是对整套生效的通用项，其余与服务名一一对应
const CFG_GROUPS = ['general', 'database', 'backend', 'rs_server', 'frontend'];
let cfgFlashTimer = 0;
let cfgSpyLockUntil = 0;
// 正在进行的那次读取（loadConfig 记下、读完清掉）；没有在读就是 null
let cfgLoading = null;
let cfgSaving = false;

function isLocalServiceRunning(s) {
  return !!(s && (s.pid > 0 || (s.name !== 'database' && s.state === 'ok')));
}

function setCfgNavActive(grp) {
  document.querySelectorAll('#cfg-nav [data-cfg-goto]').forEach(b => {
    const on = b.dataset.cfgGoto === grp;
    b.classList.toggle('active', on);
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
  });
}

// 分组按钮条吸在哪、跳转落在哪，样式里靠两个值算（.cfg-nav-bar 的 top、.cfg-group 的 scroll-margin-top）：
// --cfg-top：窄屏时顶栏吸在窗口顶上、整页一起滚，要让开它的高度；宽屏时顶栏在滚动区外面，写 0。
// --cfg-bar：按钮条自己的高度（屏幕很窄时按钮会折行）；设置页没显示时量不到，保留上一次的值
function syncCfgOffsets() {
  const view = byId('view-config'), topbar = document.querySelector('.topbar'), bar = byId('cfg-nav-bar');
  if (!view) return;
  const stuck = !!topbar && getComputedStyle(topbar).position === 'sticky';
  view.style.setProperty('--cfg-top', (stuck ? topbar.getBoundingClientRect().height : 0) + 'px');
  const h = bar ? bar.getBoundingClientRect().height : 0;
  if (h > 0) view.style.setProperty('--cfg-bar', h + 'px');
}

// 滚动时分组按钮跟着亮：亮的是顶边已经到了按钮条下沿的最后一组（跳转的落点在按钮条下沿往下 8px，判断线放在 12px）
function spyConfigGroups() {
  if (curView !== 'config' || Date.now() < cfgSpyLockUntil) return;
  const bar = byId('cfg-nav-bar');
  if (!bar) return;
  const line = bar.getBoundingClientRect().bottom + 12;
  let cur = CFG_GROUPS[0];
  for (const g of CFG_GROUPS) {
    const el = byId('cfg-grp-' + g);
    if (el && el.getBoundingClientRect().top <= line) cur = g;
  }
  setCfgNavActive(cur);
}

function initConfigGroups() {
  document.querySelectorAll('#view-config [data-cfg-ico]').forEach(el => { el.innerHTML = svcIcon(el.dataset.cfgIco); });
  syncCfgOffsets();
  let queued = false;
  const onScroll = () => {
    if (queued || curView !== 'config') return;
    queued = true;
    requestAnimationFrame(() => { queued = false; spyConfigGroups(); });
  };
  // 宽屏时滚的是主栏，窄屏时滚的是整页
  byId('main-col').addEventListener('scroll', onScroll, { passive: true });
  window.addEventListener('scroll', onScroll, { passive: true });
  window.addEventListener('resize', () => { syncCfgOffsets(); onScroll(); });
}

function renderConfigGroupStates(cfgServices) {
  const enabledOf = {};
  for (const s of (cfgServices || [])) enabledOf[s.name] = s.enabled !== false;
  const live = {};
  for (const s of ((lastStatus && lastStatus.services) || [])) live[s.name] = s;
  for (const name of CFG_GROUPS.slice(1)) {
    const el = byId('cfg-state-' + name);
    if (!el) continue;
    const s = live[name];
    let html = '';
    if (enabledOf[name] === false || (s && (s.enabled === false || s.state === 'disabled'))) html = '<span class="st-pill dis">未启用</span>';
    else if (s && s.state === 'ok') html = `<span class="st-pill ok">${icon('check')}运行中</span>`;
    else if (s && s.state === 'stopped') html = `<span class="st-pill off">${icon('square')}已停止</span>`;
    else if (s && s.state === 'bad') html = `<span class="st-pill bad">${icon('x')}异常</span>`;
    else if (s && s.state) html = `<span class="st-pill off">${esc(stateWord(s.state))}</span>`;
    if (el._h !== html) { el.innerHTML = html; el._h = html; }
  }
}

// 跳到设置页的某一组（服务名或 general）。设置还在读的话等它读完再滚（最多等 1.5 秒）：
// 读完以后「有服务在运行」的提示、护栏和不一致表才摆出来，先滚的话落点会被它们顶偏
function gotoConfigGroup(grp) {
  let done = false;
  const go = () => { if (!done) { done = true; scrollToConfigGroup(grp); } };
  const wait = () => {
    const pending = cfgLoading;
    if (!pending) go(); else pending.then(wait);
  };
  wait();
  if (!done) setTimeout(go, 1500);
}

// 滚到某一组，高亮一下并把焦点放到组里第一个输入框
function scrollToConfigGroup(grp) {
  if (!CFG_GROUPS.includes(grp)) grp = 'general';
  const el = byId('cfg-grp-' + grp);
  if (!el) return;
  setCfgNavActive(grp);
  cfgSpyLockUntil = Date.now() + 900;
  const reduce = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  el.scrollIntoView({ behavior: reduce ? 'auto' : 'smooth', block: 'start' });
  document.querySelectorAll('#view-config .cfg-group.flash').forEach(g => g.classList.remove('flash'));
  el.classList.add('flash');
  clearTimeout(cfgFlashTimer);
  cfgFlashTimer = setTimeout(() => el.classList.remove('flash'), 1600);
  const first = el.querySelector('input:not([type=hidden]), select');
  if (first) first.focus({ preventScroll: true });
}

// 服务菜单里的「设置…」入口
function openServiceConfig(svc) {
  if (curView !== 'config') switchView('config');
  requestAnimationFrame(() => gotoConfigGroup(svc));
}

function setSelectValueWithFallback(id, val, defVal) {
  const sel = byId(id);
  if (!sel) return;
  const v = String(val || defVal || '');
  if (v && ![...sel.options].some(o => o.value === v)) {
    const opt = document.createElement('option');
    opt.value = v;
    opt.textContent = v;
    sel.appendChild(opt);
  }
  sel.value = v;
}

function renderConfigExtras(cfg) {
  const bc = (cfg && cfg.backend_config) || {};
  const generated = !!(bc.generated || (lastStatus && lastStatus.backend_config_generated));
  const anyRun = !!(lastStatus && (lastStatus.services || []).some(isLocalServiceRunning));
  setHidden('cfg-lock-banner', !generated && !anyRun);
  if (generated || anyRun) {
    const parts = [];
    if (generated) {
      parts.push('后端配置（DbOption.toml）已生成：保存设置时会同步更新端口、工程参数与数据库连接项；若需使运行中服务生效，请点「保存并重新部署」。');
    }
    if (anyRun) {
      parts.push('当前有本机服务在运行：「只保存」会被代理拒绝，请先「全部停止」或直接使用「保存并重新部署」。');
    }
    setText('cfg-lock-text', parts.join(' '));
  }

  const drift = (Array.isArray(bc.drift) && bc.drift.length) ? bc.drift : ((lastStatus && lastStatus.drift) || []);
  setHidden('cfg-drift-box', !drift.length);
  if (drift.length) {
    setHtml('cfg-drift-body', drift.map(d =>
      `<tr><td class="cell-mono">${esc(d.key)}</td><td class="cell-mono">${esc(d.want)}</td><td class="cell-mono">${esc(d.have)}</td></tr>`
    ).join(''));
  }

  const g = (cfg && cfg.guard) || (lastStatus && lastStatus.guard) || null;
  setHidden('cfg-guard-box', !g);
  if (g) {
    const items = [
      ['开工内存线', g.min_commit_free_gb > 0 ? `${fmtGb(g.min_commit_free_gb)} GB` : '未配'],
      ['收摊内存线', g.abort_commit_free_gb > 0 ? `${fmtGb(g.abort_commit_free_gb)} GB` : '未配'],
      ['后端上限', g.max_backend_gb > 0 ? `${fmtGb(g.max_backend_gb)} GB` : '未配'],
      ['磁盘红线', `${fmtGb(g.min_disk_free_gb > 0 ? g.min_disk_free_gb : 2)} GB`],
      ['保护端口', Array.isArray(g.protect_ports) && g.protect_ports.length ? g.protect_ports.join(', ') : '无']
    ];
    setHtml('cfg-guard-grid', items.map(([k, v]) =>
      `<div class="cfg-guard-item"><span class="k">${esc(k)}</span><span class="v">${esc(v)}</span></div>`
    ).join(''));
  }
}

// 房间名称关键字：逗号、分号、空白都算分隔，去掉空的、去重，先后不变。
function roomKeywordsParse(text) {
  const out = [];
  for (const w of String(text == null ? '' : text).split(/[,，;；\s]+/)) {
    if (w && !out.includes(w)) out.push(w);
  }
  return out;
}
// 和代理那边同一套规矩：至少一个、最多 16 个、每个最多 32 个字符、不许引号反斜杠控制字符。对的话是空串。
function roomKeywordsError(words) {
  if (!words.length) return '房间名称关键字至少要填一个（如 -RM）';
  if (words.length > 16) return '房间名称关键字最多 16 个';
  for (const w of words) {
    if ([...w].length > 32) return `房间名称关键字「${w}」太长（最多 32 个字符）`;
    if (/["\\\x00-\x1f\x7f]/.test(w)) return `房间名称关键字「${w}」不能含引号、反斜杠或控制字符`;
  }
  return '';
}
// 要并进 PUT /v1/config/services 的房间那几项。开关每次都写：站点的选择记在 stack.toml 里，重建工作目录也不丢。
// 关键字改了才写，不把模板的缺省值钉进站点配置；空着的时候，房间关着、或本来就不知道关键字，就不写也不算错。
// loaded 是读到的 { enabled, key_words }。返回 { body, err, changed }：changed 是和读到的比有没有改。
function roomsUpdate(loaded, on, words) {
  const old = Array.isArray(loaded.key_words) ? loaded.key_words : [];
  const skip = !words.length && (!on || !old.length);
  const err = skip ? '' : roomKeywordsError(words);
  if (err) return { body: {}, err, changed: false };
  const body = { room_enabled: on };
  if (!skip && words.join('\n') !== old.join('\n')) body.room_key_words = words;
  return { body, err: '', changed: on !== (loaded.enabled !== false) || !!body.room_key_words };
}
// 房间一块下面那一行：关着时说关了会怎样；开着时列出这里改不了的其余规则。rule 是后端报的现行规则（status.backend.room_rule）。
function roomsConfigNote(on, rule) {
  if (!on) return '关掉后后端不建房间模型、不算房间归属，房间清单为空；后端重启后生效。';
  const parts = [];
  if (rule && rule.room_noun) parts.push(`节点类型 ${rule.room_noun}`);
  if (rule && rule.name_rule_text) parts.push(rule.name_rule_text);
  if (rule && rule.panel_depth > 0) parts.push(`面板取房间节点下第 ${rule.panel_depth} 层`);
  const fixed = parts.length ? `其余规则由后端内置、这里不改：${parts.join('；')}。` : '其余规则由后端内置、这里不改（后端运行后显示）。';
  return `${fixed}改动在后端重启后生效。`;
}
function renderRoomsConfig(rooms) {
  lastConfigRooms = rooms || null;
  setHidden('cfg-rooms', !rooms);
  if (!rooms) return;
  byId('cfg-room-enabled').checked = rooms.enabled !== false;
  byId('cfg-room-keywords').value = (rooms.key_words || []).join(', ');
  syncRoomsConfig();
}
function syncRoomsConfig() {
  const on = byId('cfg-room-enabled').checked;
  byId('cfg-room-keywords').disabled = !on;
  setText('cfg-room-note', roomsConfigNote(on, lastStatus && lastStatus.backend && lastStatus.backend.room_rule));
}
function readRoomsForm() {
  if (!lastConfigRooms) return { body: {}, err: '', changed: false };
  return roomsUpdate(lastConfigRooms, byId('cfg-room-enabled').checked, roomKeywordsParse(byId('cfg-room-keywords').value));
}

// 工程名锁没锁（GET …/config 的 project_name_locked，规范 042）：站点的名字就是工程名，建好以后不能改。
// 锁着：输入框只读，下面说明原因。没锁、或者老版本的面板服务不报这一项：和以前一样随时能改
function renderConfigNameLock(locked) {
  byId('cfg-name').readOnly = locked;
  byId('cfg-name-msg').textContent = locked ? '站点的名字就是工程名，建好以后不能改。要用别的工程，请新建一个站点。' : '';
}

// keepMsg 为 true：保存成功后紧接着的那次重新读取，读成功也留着按钮旁的提示（不然「已保存」刚显示就被清掉）
async function loadConfig(keepMsg) {
  const base = activeBase, ep = switchEpoch;
  const msg = byId('cfg-msg');
  // 进设置页时：按钮条这时才量得到高度；切页不会把滚动位置归零，分组按钮先按当前位置亮一次
  syncCfgOffsets();
  spyConfigGroups();
  // 记下这次读取：gotoConfigGroup 要等它读完、把提示框摆好再滚
  let loaded;
  const mine = new Promise(resolve => { loaded = resolve; });
  cfgLoading = mine;
  try {
    const res = await api('/v1/config', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const p = res.project || {};
    byId('cfg-e3d-root').value = p.e3d_root || '';
    byId('cfg-name').value = p.name || '';
    byId('cfg-dir').value = p.dir || '';
    byId('cfg-code').value = p.code || '';
    setSelectValueWithFallback('cfg-version', p.e3d_version, 'e3d31');
    byId('cfg-mdb').value = p.mdb || 'ALL';
    const svcs = {};
    for (const s of (res.services || [])) svcs[s.name] = s.port;
    const db = res.database || {};
    byId('cfg-db-host').value = db.host || '127.0.0.1';
    byId('cfg-db-user').value = db.user || '';
    const passEl = byId('cfg-db-pass');
    passEl.value = '';
    passEl.placeholder = db.password_set ? '已设置（留空保留原密码）' : '输入数据库密码（如 root）';
    byId('cfg-port-db').value = svcs.database || 8009;
    byId('cfg-port-be').value = svcs.backend || 8022;
    byId('cfg-port-rs').value = svcs.rs_server || 9098;
    byId('cfg-port-fe').value = svcs.frontend || 3100;
    byId('cfg-loopback').value = String(!!(res.listen && res.listen.loopback_only));
    lastConfigGuard = res.guard || null;
    renderConfigNameLock(res.project_name_locked === true);
    renderConfigExtras(res);
    renderConfigGroupStates(res.services);
    renderRoomsConfig(res.rooms);
    if (keepMsg !== true) msg.textContent = '';
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    if (e && e.status === 401) return;
    msg.className = 'form-msg field-msg err';
    msg.textContent = '读取失败: ' + errWhy(e);
  } finally {
    if (cfgLoading === mine) cfgLoading = null;
    loaded();
  }
}

function readConfigForm() {
  return {
    e3d_root: byId('cfg-e3d-root').value.trim(),
    name: byId('cfg-name').value.trim(),
    dir: byId('cfg-dir').value.trim(),
    code: byId('cfg-code').value.trim(),
    e3d_version: (byId('cfg-version').value || '').trim() || 'e3d31',
    mdb: byId('cfg-mdb').value.trim() || 'ALL'
  };
}

function readServicesForm() {
  const dbHost = byId('cfg-db-host').value.trim() || '127.0.0.1';
  const dbUser = byId('cfg-db-user').value.trim();
  const dbPass = byId('cfg-db-pass').value;
  const out = {
    database: Number(byId('cfg-port-db').value),
    backend: Number(byId('cfg-port-be').value),
    rs_server: Number(byId('cfg-port-rs').value),
    frontend: Number(byId('cfg-port-fe').value),
    loopback_only: byId('cfg-loopback').value === 'true',
    database_host: dbHost,
    database_user: dbUser
  };
  if (dbPass) out.database_password = dbPass;
  return out;
}

// 服务的名字写进句子里：拉丁字母的名字（rs-server）和汉字之间空一格，和表单上的标签（「rs-server 端口」）一样；
// 汉字的名字（数据库、后端、前端）照旧贴着写。lead 为真是句首的写法（只在后面空一格），不然两边都空。
// 面板服务拒绝时说的话也是这样写的
function svcWord(label, lead) {
  if (/[^\x20-\x7e]/.test(label)) return label;
  return lead ? `${label} ` : ` ${label} `;
}

function validateProjectAndPorts(proj, svcs, requireProject, guardObj) {
  if (requireProject) {
    if (!proj.e3d_root || !proj.name || !proj.code) {
      return '请填写 E3D 根目录、工程名称与工程代号';
    }
  }
  const fields = [
    ['E3D 根目录', proj.e3d_root],
    ['工程名称', proj.name],
    ['工程子目录', proj.dir],
    ['工程代号', proj.code],
    ['MDB 名称', proj.mdb],
    ['E3D 版本', proj.e3d_version]
  ];
  if (svcs && svcs.stack_name) fields.push(['站点名称', svcs.stack_name]);
  for (const [label, val] of fields) {
    const v = String(val || '');
    if (v.length > 260) return `${label} 不能超过 260 个字符`;
    if (/["\x00-\x1f\x7f]/.test(v)) return `${label} 不能包含双引号或控制字符`;
  }
  if (proj.dir) {
    if (/[\\/:]/.test(proj.dir) || proj.dir === '.' || proj.dir === '..') {
      return '工程子目录只能是一段文件夹名称，不能含斜杠、冒号或 . / ..';
    }
  }
  if (proj.code && !/^\d+$/.test(proj.code)) {
    return '工程代号必须是整数';
  }
  for (const [label, val] of [['工程名称', proj.name], ['MDB 名称', proj.mdb], ['E3D 版本', proj.e3d_version]]) {
    if (/[\\/]/.test(String(val || ''))) return `${label} 不能包含斜杠`;
  }
  if (svcs && svcs.database_host != null) {
    const host = String(svcs.database_host).trim();
    if (!host) return '数据库 IP 不能为空（默认本机 127.0.0.1）';
    if (host.length > 253) return '数据库 IP 不能超过 253 个字符';
    if (/[\s"\\/\x00-\x1f\x7f]/.test(host)) return '数据库 IP 不能包含空白、引号、斜杠或控制字符';
    if ((host.match(/:/g) || []).length === 1) return '数据库 IP 请只填地址或主机名，端口请在「数据库端口」里填';
  }
  for (const [label, val] of [['数据库用户名', svcs && svcs.database_user], ['数据库密码', svcs && svcs.database_password]]) {
    if (val == null || val === '') continue;
    const s = String(val);
    if (s.length > 260) return `${label} 不能超过 260 个字符`;
    if (/[\x00-\x1f\x7f]/.test(s)) return `${label} 不能包含控制字符`;
  }
  const ports = [
    ['数据库', svcs.database],
    ['后端', svcs.backend],
    ['rs-server', svcs.rs_server],
    ['前端', svcs.frontend]
  ];
  const seen = new Map();
  const prot = new Set((guardObj && Array.isArray(guardObj.protect_ports)) ? guardObj.protect_ports : []);
  for (const [label, p] of ports) {
    if (!Number.isInteger(p) || p < 1 || p > 65535) {
      return `${svcWord(label, true)}端口必须是 1 到 65535 之间的整数`;
    }
    if (seen.has(p)) {
      return `${svcWord(seen.get(p), true)}端口与${svcWord(label, false)}端口不能重复（${p}）`;
    }
    seen.set(p, label);
    if (prot.has(p)) {
      return `${svcWord(label, true)}端口 ${p} 在保护名单 protect_ports 中，不能使用`;
    }
  }
  return '';
}

// site：任务记在哪个站点的任务表里（'' 是默认站点）；不给就和别的请求一样，发往当前服务器时按当前站点。
async function waitJobDone(jobId, timeoutMs = 120000, overrideBase = null, overrideToken = null, expectedEp = null, site = null) {
  if (!jobId) throw new Error('服务器未返回任务编号');
  const end = Date.now() + timeoutMs;
  const apiOpts = overrideToken !== null ? { silentAuth: true } : {};
  if (site !== null) apiOpts.site = site;
  while (Date.now() < end) {
    if (expectedEp !== null && expectedEp !== switchEpoch) {
      throw new Error('已切换服务器，等待任务已中止');
    }
    const res = await api('/v1/jobs/' + encodeURIComponent(jobId), apiOpts, overrideBase, overrideToken);
    const j = res.job || res;
    if (j && j.state && j.state !== 'running' && j.state !== 'queued') {
      if (j.state !== 'done') {
        throw new Error(j.message || `任务 #${jobId} 状态异常: ${j.state}`);
      }
      if (j.exit_code !== 0) {
        let extra = '';
        if (Array.isArray(j.busy_reasons) && j.busy_reasons.length) {
          extra = '：' + j.busy_reasons.join('；');
        } else if (j.result && j.result.doctor && Array.isArray(j.result.doctor.problems) && j.result.doctor.problems.length) {
          extra = '：' + j.result.doctor.problems.map(p => p.what + (p.result ? `(${p.result})` : '')).join('；');
        } else {
          try {
            const out = await api(`/v1/jobs/${encodeURIComponent(jobId)}/output?after=0&max=20`, apiOpts, overrideBase, overrideToken);
            const tail = (out.lines || []).slice(-3).map(x => typeof x === 'string' ? x : (x && x.text) || '').filter(Boolean);
            if (tail.length) extra = '：' + tail.join(' | ');
          } catch (_) {}
        }
        const err = new Error((j.message || `任务 #${jobId} 失败（退出码 ${j.exit_code}）`) + extra);
        err.job = j;
        throw err;
      }
      return j;
    }
    await sleep(1000);
  }
  throw new Error('等待后台任务超时');
}

// 这四个端口有没有撞上这台服务器上别的站点的服务端口（规范 042）。rows 是站点清单（GET /v1/sites 的 sites），
// mine 是正在改的站点（'' = 默认站点），它自己的不算。撞了返回一句话（和那台服务器拒绝时说的一样），没撞返回空串。
// 每个服务最多报一条。文件夹不在了的站点没有端口，不算；正在新建、还没进清单的站点要的端口，只有那台服务器知道
function portsClashWithSites(svcs, rows, mine) {
  const svcList = [['database', '数据库'], ['backend', '后端'], ['rs_server', 'rs-server'], ['frontend', '前端']];
  const me = String(mine || '').toLowerCase();
  const others = (Array.isArray(rows) ? rows : []).filter(r => r && r.ports && siteKey(r).toLowerCase() !== me);
  const hits = [];
  for (const [key, label] of svcList) {
    const port = svcs[key];
    for (const row of others) {
      const used = svcList.find(([k]) => Number(row.ports[k]) === port);
      if (!used) continue;
      const who = row.name ? `站点「${row.name}」` : (row.is_default ? '默认站点（还没配置）' : '一个还没有名字的站点');
      hits.push(`${svcWord(label, true)}端口 ${port} 已经是${who}的${svcWord(used[1], false)}端口`);
      break;
    }
  }
  return hits.length ? `端口和别的站点冲突：${hits.join('；')}。换别的端口再保存` : '';
}

// 保存前先对照这台服务器上别的站点：现读一次站点清单，新端口撞了别的站点的服务端口就返回那句话，调用方不往下做。
// 先在这里拦一下，是因为服务在运行时那台服务器不收端口设置（要先全部停止），撞没撞要等停了以后才知道。
// 只有这台服务器上不止一个站点时才问；只有一个站点、或者面板服务不认多站点，什么都不发，和以前一样。
// 读不到清单就不拦：写入时那台服务器还会对照一遍，以它为准
async function sitePortsClashNow(svcs, base) {
  if (!hasSitesCap() || !Array.isArray(siteRows) || siteRows.length < 2) return '';
  const mine = curSite;
  try {
    const res = await api('/v1/sites', { silentAuth: true }, base);
    if (!res || res.schema !== 1 || !Array.isArray(res.sites)) return '';
    return portsClashWithSites(svcs, res.sites, mine);
  } catch (_) {
    return '';
  }
}

// 保存被别的站点挡住时（规范 042：端口撞了、工程代号或名字重了、工程名锁着），接在那台服务器的原话后面的一句：
// 这次保存做到了哪一步、服务是不是已经被这次操作停了。别的失败不接话，和以前一样
function saveClashNote(e, portsSaved, stopped) {
  const codes = ['site_port_conflict', 'site_code_taken', 'site_exists', 'site_name_readonly'];
  if (!e || !codes.includes(e.code)) return '';
  const wrote = portsSaved ? '服务端口与数据库设置已经保存，工程参数没有改' : '设置没有改动';
  const now = stopped ? '；服务这次已经先停了：改好后再点「保存并重新部署」，或者先点「一键启动」把服务起回来' : '';
  return `。${wrote}${now}。`;
}

async function saveConfigOnly() {
  if (cfgSaving) return;
  const msg = byId('cfg-msg');
  const proj = readConfigForm();
  const svcs = readServicesForm();
  const rooms = readRoomsForm();
  Object.assign(svcs, rooms.body);
  const vErr = validateProjectAndPorts(proj, svcs, true, lastConfigGuard) || rooms.err;
  if (vErr) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = vErr;
    return;
  }
  const ok = await askConfirm({
    title: '保存全部设置？',
    body: '会把各服务分组里的设置一起写入 stack.toml 并运行自检（要求本机服务当前已停止）。',
    okLabel: '保存设置'
  });
  if (!ok || cfgSaving) return;

  const base = activeBase, ep = switchEpoch;
  const redeployBtn = byId('btn-save-redeploy');
  cfgSaving = true;
  if (redeployBtn) redeployBtn.disabled = true;
  let portsSaved = false;
  try {
    const clash = await sitePortsClashNow(svcs, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (clash) {
      msg.className = 'form-msg field-msg err';
      msg.textContent = clash;
      return;
    }
    msg.className = 'form-msg';
    msg.textContent = '1/2 正在保存服务端口与数据库设置…';
    await api('/v1/config/services', {
      method: 'PUT',
      body: JSON.stringify(svcs)
    }, base);
    portsSaved = true;
    if (base !== activeBase || ep !== switchEpoch) return;

    msg.textContent = '2/2 正在保存工程参数并自检…';
    const res = await api('/v1/config/project', {
      method: 'PUT',
      body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'web-dashboard' }))
    }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const jid = res.job_id != null ? res.job_id : (res.job && res.job.id != null ? res.job.id : res.id);
    if (jid) await waitJobDone(jid, 60000, base, null, ep);
    if (base !== activeBase || ep !== switchEpoch) return;

    msg.className = 'form-msg field-msg ok';
    msg.textContent = rooms.changed ? '设置已保存并同步到底层配置；房间设置在后端下次启动时生效' : '设置已保存并同步到底层配置';
    refreshNow(base);
    loadConfig(true);
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    msg.className = 'form-msg field-msg err';
    msg.textContent = '保存失败: ' + e.message + saveClashNote(e, portsSaved, false);
  } finally {
    cfgSaving = false;
    if (redeployBtn) redeployBtn.disabled = false;
  }
}

async function saveAndRedeploy() {
  if (cfgSaving) return;
  const msg = byId('cfg-msg');
  const btn = byId('btn-save-redeploy');
  const proj = readConfigForm();
  const svcs = readServicesForm();
  const rooms = readRoomsForm();
  Object.assign(svcs, rooms.body);
  const vErr = validateProjectAndPorts(proj, svcs, true, lastConfigGuard) || rooms.err;
  if (vErr) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = vErr;
    return;
  }
  const ok = await askConfirm({
    title: '保存并重新部署？',
    body: '会先停止所有在运行的本机服务，写入端口和工程配置并自检，然后重新启动全套服务。',
    okLabel: '保存并重新部署',
    danger: true
  });
  if (!ok || cfgSaving) return;

  const base = activeBase, ep = switchEpoch;
  cfgSaving = true;
  if (btn) btn.disabled = true;
  let stopped = false, portsSaved = false;
  try {
    const clash = await sitePortsClashNow(svcs, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (clash) {
      msg.className = 'form-msg field-msg err';
      msg.textContent = clash;
      return;
    }
    const st = await api('/v1/status', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const anyUp = (st.services || []).some(isLocalServiceRunning);
    if (anyUp) {
      msg.className = 'form-msg';
      msg.textContent = '1/4 正在停止运行中的服务…';
      const dj = await api('/v1/jobs', {
        method: 'POST',
        body: JSON.stringify({ kind: 'down', args: { force: false }, confirm: true, note: 'web-redeploy' })
      }, base);
      if (base !== activeBase || ep !== switchEpoch) return;
      await waitJobDone(dj.job_id != null ? dj.job_id : (dj.job && dj.job.id != null ? dj.job.id : dj.id), 90000, base, null, ep);
      stopped = true;
      if (base !== activeBase || ep !== switchEpoch) return;
    }
    msg.className = 'form-msg';
    msg.textContent = '2/4 正在保存服务端口并同步底层配置…';
    await api('/v1/config/services', {
      method: 'PUT',
      body: JSON.stringify(svcs)
    }, base);
    portsSaved = true;
    if (base !== activeBase || ep !== switchEpoch) return;

    msg.textContent = '3/4 正在保存工程参数并自检…';
    const cj = await api('/v1/config/project', {
      method: 'PUT',
      body: JSON.stringify(Object.assign({}, proj, { confirm: true, note: 'web-redeploy' }))
    }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    await waitJobDone(cj.job_id != null ? cj.job_id : (cj.job && cj.job.id != null ? cj.job.id : cj.id), 90000, base, null, ep);
    if (base !== activeBase || ep !== switchEpoch) return;

    msg.textContent = '4/4 正在重新启动全栈服务…';
    const uj = await api('/v1/jobs', {
      method: 'POST',
      body: JSON.stringify({ kind: 'up', args: {}, confirm: false, note: 'web-redeploy' })
    }, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    const uid = uj.job_id != null ? uj.job_id : (uj.job && uj.job.id != null ? uj.job.id : uj.id);
    if (uid != null) myJobs.add(String(uid));
    msg.className = 'form-msg field-msg ok';
    msg.textContent = '已触发重新部署启动，请查看概览状态';
    switchView('overview');
  } catch (e) {
    if (base !== activeBase || ep !== switchEpoch) return;
    msg.className = 'form-msg field-msg err';
    msg.textContent = '重新部署失败: ' + e.message + saveClashNote(e, portsSaved, stopped);
  } finally {
    cfgSaving = false;
    if (btn) btn.disabled = false;
  }
}
