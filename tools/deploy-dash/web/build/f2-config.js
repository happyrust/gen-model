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

// 房间页里的「房间规则设置…」快捷入口：切到设置页并滚到「后端 → 房间」配置栏
function openRoomsConfig() {
  if (curView !== 'config') switchView('config');
  requestAnimationFrame(() => {
    const go = () => {
      const el = byId('cfg-rooms');
      if (el && !el.classList.contains('hidden')) {
        el.scrollIntoView({ behavior: 'smooth', block: 'center' });
        const first = byId('cfg-room-keywords');
        if (first) first.focus({ preventScroll: true });
      } else {
        scrollToConfigGroup('backend');
      }
    };
    const pending = cfgLoading;
    if (pending) pending.then(go); else go();
  });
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
function roomNounError(raw) {
  const s = String(raw == null ? '' : raw).trim().toUpperCase();
  if (!s) return '';
  if (s.length > 16 || !/^[A-Z0-9_]+$/.test(s)) return '房间节点类型须为 1~16 位字母或数字（如 FRMW、SBFR）';
  return '';
}
function roomPanelDepthError(raw) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s) return '';
  const n = Number(s);
  if (!Number.isInteger(n) || n < 1 || n > 8) return '面板搜索层数须为 1 到 8 之间的整数';
  return '';
}
function roomNameRuleError(raw, label) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s) return '';
  const name = label || '房间号命名正则';
  if ([...s].length > 256) return `${name}太长（最多 256 个字符）`;
  if (/[\x00-\x1f\x7f]/.test(s)) return `${name}不能含控制字符`;
  try { new RegExp(s); } catch (e) { return `${name}不合法：${e && e.message ? e.message : s}`; }
  return '';
}
// 要并进 PUT /v1/config/services 的房间那几项。开关每次都写：站点的选择记在 stack.toml 里，重建工作目录也不丢。
// 关键字改了才写，不把模板的缺省值钉进站点配置；空着的时候，房间关着、或本来就不知道关键字，就不写也不算错。
// loaded 是读到的 { enabled, key_words, room_noun?, panel_depth?, extract_rule?, name_rule? }。
// 返回 { body, apiBody, err, changed }：body 给 PUT /v1/config/services，apiBody 给 PUT /v1/config/rooms。
function roomsUpdate(loaded, on, words, ruleOpts) {
  const old = Array.isArray(loaded.key_words) ? loaded.key_words : [];
  const skip = !words.length && (!on || !old.length);
  let err = skip ? '' : roomKeywordsError(words);
  const hasRuleOpts = !!ruleOpts;
  const noun = hasRuleOpts ? String(ruleOpts.room_noun == null ? '' : ruleOpts.room_noun).trim().toUpperCase() : '';
  const depthRaw = hasRuleOpts ? String(ruleOpts.panel_depth == null ? '' : ruleOpts.panel_depth).trim() : '';
  const extractRule = hasRuleOpts ? String(ruleOpts.extract_rule == null ? '' : ruleOpts.extract_rule).trim() : null;
  const nameRule = hasRuleOpts ? String(ruleOpts.name_rule == null ? '' : ruleOpts.name_rule).trim() : null;
  if (!err && hasRuleOpts && on) {
    err = roomNounError(noun)
      || roomPanelDepthError(depthRaw)
      || roomNameRuleError(extractRule, '房间号提取正则')
      || roomNameRuleError(nameRule, '房间号命名正则');
  }
  if (err) return { body: {}, apiBody: {}, err, changed: false };
  const body = { room_enabled: on };
  const apiBody = { enabled: on };
  if (!skip && words.join('\n') !== old.join('\n')) body.room_key_words = words;
  if (!skip) apiBody.key_words = words;
  let ruleChanged = false;
  if (hasRuleOpts) {
    const oldNoun = String(loaded.room_noun || '').trim().toUpperCase();
    const oldDepth = loaded.panel_depth != null && loaded.panel_depth > 0 ? String(loaded.panel_depth) : '';
    const oldExtractRule = loaded.extract_rule == null ? null : String(loaded.extract_rule).trim();
    const oldNameRule = loaded.name_rule == null ? null : String(loaded.name_rule).trim();
    if (noun) {
      apiBody.room_noun = noun;
      if (noun !== oldNoun) { body.room_noun = noun; ruleChanged = true; }
    }
    if (depthRaw) {
      const depthNum = Number(depthRaw);
      apiBody.panel_depth = depthNum;
      if (depthRaw !== oldDepth) { body.room_panel_depth = depthNum; ruleChanged = true; }
    }
    if (extractRule !== null && (extractRule !== '' || oldExtractRule !== null)) {
      apiBody.extract_rule = extractRule;
      if (extractRule !== (oldExtractRule == null ? '' : oldExtractRule)) { body.room_extract_rule = extractRule; ruleChanged = true; }
    } else if (extractRule === '' && oldExtractRule === null && ruleOpts.explicit_extract_rule) {
      apiBody.extract_rule = '';
      body.room_extract_rule = '';
      ruleChanged = true;
    }
    if (nameRule !== null && (nameRule !== '' || oldNameRule !== null)) {
      apiBody.name_rule = nameRule;
      if (nameRule !== (oldNameRule == null ? '' : oldNameRule)) { body.room_name_rule = nameRule; ruleChanged = true; }
    } else if (nameRule === '' && oldNameRule === null && ruleOpts.explicit_name_rule) {
      apiBody.name_rule = '';
      body.room_name_rule = '';
      ruleChanged = true;
    }
  }
  return { body, apiBody, err: '', changed: on !== (loaded.enabled !== false) || !!body.room_key_words || ruleChanged };
}
// 房间一块下面那一行：关着时说关了会怎样；开着时说明当前后端生效规则以及无需重新部署的生效方式。
function roomsConfigNote(on, rule) {
  if (!on) return '关掉后后端不建房间模型、不算房间归属，房间清单为空；点「保存房间规则」即可生效。';
  const parts = [];
  if (rule && rule.room_noun) parts.push(`节点类型 ${rule.room_noun}`);
  if (rule && rule.name_rule_text) parts.push(rule.name_rule_text);
  if (rule && rule.panel_depth > 0) parts.push(`面板取房间节点下第 ${rule.panel_depth} 层`);
  const cur = parts.length ? `后端当前生效：${parts.join('；')}。` : '';
  return `${cur}修改房间规则无需重新部署，保存后点「保存并重新初始化房间模型」即可按新规则重建。`;
}
const ROOM_RULE_PRESETS = {
  std_rm: {
    label: '标准 -RM 模式',
    enabled: true,
    room_noun: 'FRMW',
    panel_depth: 2,
    key_words: ['-RM'],
    extract_rule: '',
    name_rule: '^[A-Z]\\d{3}$'
  },
  dash_r_code: {
    label: '-R- 编码模式',
    enabled: true,
    room_noun: 'FRMW',
    panel_depth: 2,
    key_words: ['-R-'],
    extract_rule: '-R-([^-]+)',
    name_rule: '^[A-Z0-9]+[·.]\\d+$'
  }
};

function applyRoomRulePreset(key, prefix) {
  const preset = ROOM_RULE_PRESETS[key];
  if (!preset) return;
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const enEl = byId(p + '-room-enabled');
  if (enEl) enEl.checked = preset.enabled !== false;
  const kwEl = byId(p + '-room-keywords');
  if (kwEl) kwEl.value = (preset.key_words || []).join(', ');
  const nounEl = byId(p + '-room-noun');
  if (nounEl) nounEl.value = preset.room_noun || '';
  const depthEl = byId(p + '-room-panel-depth');
  if (depthEl) depthEl.value = preset.panel_depth ? String(preset.panel_depth) : '';
  const extractEl = byId(p + '-room-extract-rule');
  if (extractEl) extractEl.value = preset.extract_rule || '';
  const ruleEl = byId(p + '-room-name-rule');
  if (ruleEl) ruleEl.value = preset.name_rule || '';
  syncRoomsConfig(p);
  const msg = byId(p + '-room-save-msg');
  if (msg) {
    msg.className = 'form-msg field-msg';
    msg.textContent = `已填入「${preset.label}」，可点「预览房间号」查看匹配效果`;
  }
}

function toggleRoomsRulePanel() {
  const panel = byId('rooms-rule-panel');
  const btn = byId('rooms-rule-btn');
  if (!panel) return;
  const hidden = panel.classList.toggle('hidden');
  if (btn) btn.textContent = hidden ? '展开规则配置' : '收起规则配置';
}

let roomsRuleConfigLoading = false;
async function loadRoomsRuleConfig() {
  if (roomsRuleConfigLoading) return;
  const base = activeBase, ep = switchEpoch;
  roomsRuleConfigLoading = true;
  try {
    const res = await api('/v1/config', {}, base);
    if (base !== activeBase || ep !== switchEpoch) return;
    if (res && res.rooms) renderRoomsConfig(res.rooms);
  } catch (_) {
    // 房间清单页已有自己的错误提示，这里静默容错
  } finally {
    roomsRuleConfigLoading = false;
  }
}

function renderRoomsPanel(prefix, rooms) {
  const liveRule = (lastStatus && lastStatus.backend && lastStatus.backend.room_rule) || null;
  const enEl = byId(prefix + '-room-enabled');
  if (!enEl) return;
  enEl.checked = rooms.enabled !== false;
  const kwEl = byId(prefix + '-room-keywords');
  if (kwEl) kwEl.value = (rooms.key_words || (liveRule && liveRule.key_words) || []).join(', ');
  const nounEl = byId(prefix + '-room-noun');
  if (nounEl) nounEl.value = rooms.room_noun || (liveRule && liveRule.room_noun) || '';
  const depthEl = byId(prefix + '-room-panel-depth');
  if (depthEl) depthEl.value = (rooms.panel_depth != null && rooms.panel_depth > 0) ? String(rooms.panel_depth) : ((liveRule && liveRule.panel_depth > 0) ? String(liveRule.panel_depth) : '');
  const extractEl = byId(prefix + '-room-extract-rule');
  if (extractEl) {
    if (rooms.extract_rule !== undefined && rooms.extract_rule !== null) extractEl.value = rooms.extract_rule;
    else extractEl.value = (liveRule && liveRule.extract_rule) || '';
  }
  const ruleEl = byId(prefix + '-room-name-rule');
  if (ruleEl) {
    if (rooms.name_rule !== undefined && rooms.name_rule !== null) ruleEl.value = rooms.name_rule;
    else ruleEl.value = (liveRule && liveRule.name_rule) || '';
  }
  syncRoomsConfig(prefix);
}
function renderRoomsConfig(rooms) {
  lastConfigRooms = rooms || null;
  setHidden('cfg-rooms', !rooms);
  if (!rooms) return;
  renderRoomsPanel('cfg', rooms);
  renderRoomsPanel('rm', rooms);
}
function syncRoomsConfig(prefix) {
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const enEl = byId(p + '-room-enabled');
  if (!enEl) return;
  const on = enEl.checked;
  const kwEl = byId(p + '-room-keywords');
  if (kwEl) kwEl.disabled = !on;
  const nounEl = byId(p + '-room-noun');
  if (nounEl) nounEl.disabled = !on;
  const depthEl = byId(p + '-room-panel-depth');
  if (depthEl) depthEl.disabled = !on;
  const extractEl = byId(p + '-room-extract-rule');
  if (extractEl) extractEl.disabled = !on;
  const ruleEl = byId(p + '-room-name-rule');
  if (ruleEl) ruleEl.disabled = !on;
  const previewBtn = byId(p === 'rm' ? 'rm-btn-room-preview' : 'btn-room-preview');
  if (previewBtn) previewBtn.disabled = !on;
  const reinitBtn = byId(p === 'rm' ? 'rm-btn-room-save-reinit' : 'btn-room-save-reinit');
  if (reinitBtn) reinitBtn.disabled = !on;
  setText(p + '-room-note', roomsConfigNote(on, lastStatus && lastStatus.backend && lastStatus.backend.room_rule));
}
function readRoomsForm(prefix) {
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const loaded = lastConfigRooms || { enabled: true, key_words: [] };
  if (!lastConfigRooms && p === 'cfg') return { body: {}, apiBody: {}, err: '', changed: false };
  const liveRule = (lastStatus && lastStatus.backend && lastStatus.backend.room_rule) || null;
  const enEl = byId(p + '-room-enabled');
  const kwEl = byId(p + '-room-keywords');
  const nounEl = byId(p + '-room-noun');
  const depthEl = byId(p + '-room-panel-depth');
  const extractEl = byId(p + '-room-extract-rule');
  const ruleEl = byId(p + '-room-name-rule');
  const extractVal = extractEl ? extractEl.value.trim() : '';
  const ruleVal = ruleEl ? ruleEl.value.trim() : '';
  const hadLiveExtract = !!(liveRule && liveRule.extract_rule);
  const hadLiveRule = !!(liveRule && liveRule.name_rule);
  return roomsUpdate(
    loaded,
    enEl ? enEl.checked : true,
    roomKeywordsParse(kwEl ? kwEl.value : ''),
    {
      room_noun: nounEl ? nounEl.value : '',
      panel_depth: depthEl ? depthEl.value : '',
      extract_rule: extractVal,
      explicit_extract_rule: extractVal === '' && hadLiveExtract,
      name_rule: ruleVal,
      explicit_name_rule: ruleVal === '' && hadLiveRule
    }
  );
}

let roomRulePreviewing = false;
async function previewRoomRules(prefix) {
  if (roomRulePreviewing) return;
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const msg = byId(p + '-room-save-msg');
  const rooms = readRoomsForm(p);
  if (rooms.err) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = rooms.err;
    return;
  }
  const kwEl = byId(p + '-room-keywords');
  const nounEl = byId(p + '-room-noun');
  const depthEl = byId(p + '-room-panel-depth');
  const extractEl = byId(p + '-room-extract-rule');
  const ruleEl = byId(p + '-room-name-rule');
  const previewBody = {
    key_words: roomKeywordsParse(kwEl ? kwEl.value : ''),
    room_noun: (nounEl && nounEl.value.trim().toUpperCase()) || undefined,
    panel_depth: (depthEl && depthEl.value.trim()) ? Number(depthEl.value.trim()) : undefined,
    extract_rule: extractEl ? extractEl.value.trim() : '',
    name_rule: ruleEl ? ruleEl.value.trim() : ''
  };
  roomRulePreviewing = true;
  const btn = byId(p === 'rm' ? 'rm-btn-room-preview' : 'btn-room-preview');
  if (btn) btn.disabled = true;
  msg.className = 'form-msg field-msg';
  msg.textContent = '正在扫描模型并预览房间号…';
  try {
    const res = await api('/v1/config/rooms/preview', { method: 'POST', body: JSON.stringify(previewBody) });
    renderRoomPreview(res, p);
    msg.className = 'form-msg field-msg ok';
    const f = (res && res.funnel) || {};
    msg.textContent = `预览完成：共命中 ${f.compliant ?? 0} 间房（不改动现行规则）`;
  } catch (e) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = '预览失败: ' + errWhy(e);
  } finally {
    roomRulePreviewing = false;
    syncRoomsConfig(p);
  }
}

function plantUiRoomUrl(refno) {
  const link = typeof plantUiLinks === 'function' ? plantUiLinks(lastStatus) : { plantUi: '', backend: '' };
  const base = safeUrl(link.plantUi || link.backend || '');
  if (!base) return '';
  try {
    const u = new URL(base);
    u.searchParams.set('tab', 'room_tree');
    if (refno) u.searchParams.set('room', String(refno));
    return u.toString();
  } catch (_) {
    return '';
  }
}

function openPlantUiRoom(refno) {
  const url = plantUiRoomUrl(refno);
  if (!url) {
    toast('plant-ui 服务未就绪，请先启动 rs-server 或后端', 'bad');
    return;
  }
  window.open(url, '_blank', 'noopener,noreferrer');
}

function openPlantUiRoomRow(btn) {
  const tr = btn && btn.closest ? btn.closest('tr') : null;
  const cells = tr ? tr.querySelectorAll('td') : null;
  const refno = cells && cells[2] ? cells[2].textContent.trim() : '';
  openPlantUiRoom(refno);
}

function renderRoomPreview(res, prefix) {
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const box = byId(p + '-room-preview');
  if (!box) return;
  setHidden(p + '-room-preview', false);
  const f = (res && res.funnel) || {};
  const r = (res && res.rule) || {};
  const kws = Array.isArray(r.key_words) ? r.key_words.join(', ') : '';
  const total = Number(res && res.total_matched) || 0;
  const samples = Array.isArray(res && res.samples) ? res.samples : [];
  const rejected = Array.isArray(res && res.rejected) ? res.rejected : [];
  const more = total > samples.length ? `（展示前 ${samples.length} 条）` : '';
  setText(
    p + '-room-preview-summary',
    `预览：候选 ${r.room_noun || 'FRMW'} 节点 ${f.candidates ?? 0} 个 → 含关键字（${kws || '无'}）${f.keyword_hits ?? 0} 个 → 提取并合规 ${f.compliant ?? 0} 间房${more}`
  );
  const rows = [];
  for (const s of samples) {
    const numCell = s.refno
      ? `<button type="button" class="link-btn cell-mono" onclick="openPlantUiRoom('${esc(s.refno)}')" data-tip="在 plant-ui 房间树中打开"><strong>${esc(s.room_num)}</strong> ↗</button>`
      : `<strong>${esc(s.room_num)}</strong>`;
    rows.push(`<tr><td class="cell-mono">${esc(s.name)}</td><td class="cell-mono">${numCell}</td><td class="num">${esc(s.panels)}</td><td><span class="st-pill ok">匹配</span></td></tr>`);
  }
  for (const x of rejected) {
    rows.push(`<tr><td class="cell-mono">${esc(x.name)}</td><td class="cell-mono">${esc(x.room_num || '—')}</td><td class="num">${esc(x.panels)}</td><td><span class="st-pill bad">${esc(x.reason || '未通过')}</span></td></tr>`);
  }
  if (!rows.length) {
    rows.push('<tr><td colspan="4" class="empty-cell">当前规则没有匹配到任何房间节点，请检查节点类型、关键字或正则表达式</td></tr>');
  }
  setHtml(p + '-room-preview-body', rows.join(''));
}

let roomRuleSaving = false;
async function pushRoomRules(prefix) {
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const msg = byId(p + '-room-save-msg');
  const rooms = readRoomsForm(p);
  if (rooms.err) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = rooms.err;
    return null;
  }
  roomRuleSaving = true;
  const saveBtn = byId(p === 'rm' ? 'rm-btn-room-save' : 'btn-room-save');
  const reinitBtn = byId(p === 'rm' ? 'rm-btn-room-save-reinit' : 'btn-room-save-reinit');
  if (saveBtn) saveBtn.disabled = true;
  if (reinitBtn) reinitBtn.disabled = true;
  msg.className = 'form-msg field-msg';
  msg.textContent = '正在保存房间规则…';
  try {
    const res = await api('/v1/config/rooms', { method: 'PUT', body: JSON.stringify(rooms.apiBody) });
    msg.className = 'form-msg field-msg ok';
    msg.textContent = (res && res.message) || '房间规则已保存';
    await loadRoomsRuleConfig();
    return res || { ok: true, applied_live: true };
  } catch (e) {
    msg.className = 'form-msg field-msg err';
    msg.textContent = '保存失败: ' + errWhy(e);
    return null;
  } finally {
    roomRuleSaving = false;
    if (saveBtn) saveBtn.disabled = false;
    syncRoomsConfig(p);
  }
}

async function saveRoomRulesOnly(prefix) {
  if (roomRuleSaving) return;
  await pushRoomRules(prefix);
}

async function saveAndReinitRooms(prefix) {
  if (roomRuleSaving) return;
  const p = prefix === 'rm' ? 'rm' : 'cfg';
  const res = await pushRoomRules(p);
  if (!res) return;
  if (res.applied_live === false) return;
  const be = ((lastStatus && lastStatus.services) || []).find(s => s.name === 'backend');
  if (!be || be.state !== 'ok') {
    const msg = byId(p + '-room-save-msg');
    msg.className = 'form-msg field-msg ok';
    msg.textContent = '房间规则已保存；后端未运行，启动后端后将按新规则初始化';
    return;
  }
  await confirmRebuildRooms();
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
    byId('cfg-db-host').value = db.host || (typeof defaultHostIp === 'function' ? defaultHostIp() : '127.0.0.1');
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
  const dbHost = byId('cfg-db-host').value.trim() || (typeof defaultHostIp === 'function' ? defaultHostIp() : '127.0.0.1');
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
    if (!host) return '数据库 IP 不能为空（默认本机 IP）';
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
