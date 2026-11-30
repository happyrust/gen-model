// =========================================================================
// 异地协同（规范 046 第 8.4 节）
// 网页只调代理的 /v1/collab/*、/v1/collab/group、/v1/broker/*。
// 密钥只留在本页内存：不进浏览器保存的数据，不进日志，组定义里也不写。
// =========================================================================

function collabIdOk(raw) {
  return /^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$/.test(String(raw == null ? '' : raw).trim());
}
function collabFitId(raw) {
  let s = String(raw == null ? '' : raw).replace(/[^A-Za-z0-9_-]/g, '-').replace(/^[^A-Za-z0-9]+/, '');
  if (!s) s = 'm';
  if (s.length > 32) s = s.slice(0, 32);
  return collabIdOk(s) ? s : 'm';
}
function collabCodeKey(raw) {
  return String(raw == null ? '' : raw).trim().toLowerCase();
}
function collabHost(raw) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s) return '';
  try {
    const u = new URL(/^https?:\/\//i.test(s) ? s : ('http://' + s));
    return u.hostname || '';
  } catch (_) {
    return '';
  }
}
function collabServerId(node) {
  if (!node) return '';
  if (typeof node === 'string') return node;
  return String(node.origin || node.server || '');
}
function collabMemberKey(m) {
  const origin = collabCodeKey(collabServerId(m));
  const site = collabCodeKey(m && (m.site || m.name));
  return origin + '|' + site;
}
function collabSiteArg(m) {
  if (!m) return '';
  if (m.siteKey != null) return String(m.siteKey);
  if (m.isDefault || m.is_default) return '';
  return String(m.site || m.name || '');
}
function collabApiBase(node) {
  if (!node || node.base == null) return '';
  return node.base;
}
function defaultLocation(server, site) {
  let id = '';
  if (server && typeof server === 'object') id = String(server.name || '').trim() || collabHost(server.origin || server.base) || 'local';
  else id = String(server || '').trim() || 'local';
  const siteName = String(site || '').trim() || 'site';
  return collabFitId(id + '-' + siteName);
}
function brokerHostFor(member, broker) {
  const a = collabCodeKey(collabServerId(member));
  const b = collabCodeKey(collabServerId(broker));
  if (a && a === b) return '127.0.0.1';
  return collabHost(broker && (broker.host || broker.origin || broker.base));
}
function collabAdvertiseFor(member) {
  const host = collabHost(member && (member.origin || member.base));
  const port = member && Number(member.backendPort);
  if (!host || !port) return '';
  const shown = host.indexOf(':') >= 0 ? '[' + host + ']' : host;
  return 'http://' + shown + ':' + port;
}
function collabAdvertiseOk(raw) {
  try {
    const u = new URL(String(raw || ''));
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return false;
    if (!u.hostname || !u.port) return false;
    if (u.username || u.password || u.search || u.hash) return false;
    if (u.pathname && u.pathname !== '/') return false;
    return true;
  } catch (_) {
    return false;
  }
}
function collabBrokerHostOk(raw) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s || /:\/\/|[/\s]/.test(s)) return false;
  return true;
}
function collabDbList(list) {
  const out = [];
  const arr = Array.isArray(list) ? list : [];
  for (let i = 0; i < arr.length; i++) {
    if (arr[i] === '' || arr[i] == null) continue;
    const v = Number(arr[i]);
    if (Number.isInteger(v)) out.push(v);
  }
  return out;
}
function collabMemberName(members, index) {
  const m = members && members[index];
  if (!m) return '成员' + (Number(index) + 1);
  return m.location || m.site || m.name || ('成员' + (Number(index) + 1));
}
function validateCollabPlan(plan) {
  const errors = [];
  const members = (plan && Array.isArray(plan.members)) ? plan.members : [];
  const rotating = !!(plan && plan.mode === 'rotate');
  const gid = String((plan && plan.group_id) || '').trim();
  if (!collabIdOk(gid)) errors.push({ rule: 'group_id', message: '组标识要以字母或数字开头，最长 32 个字符，只能含字母、数字、下划线和连字符' });
  if (members.length < (rotating ? 1 : 2)) errors.push({ rule: 'member_count', message: rotating ? '至少需要 1 个成员' : '至少勾选 2 个成员' });
  const seenLoc = new Map();
  for (let i = 0; i < members.length; i++) {
    const m = members[i] || {};
    const loc = String(m.location || '').trim();
    if (!collabIdOk(loc)) errors.push({ rule: 'location', index: i, location: loc, message: '「' + collabMemberName(members, i) + '」的 location 不合格式' });
    const lk = loc.toLowerCase();
    if (lk && seenLoc.has(lk)) errors.push({ rule: 'location_dup', a: seenLoc.get(lk), b: i, location: loc, message: '「' + collabMemberName(members, seenLoc.get(lk)) + '」和「' + collabMemberName(members, i) + '」的 location 相同（不分大小写）' });
    else if (lk) seenLoc.set(lk, i);
    const dbs = collabDbList(m.location_dbs);
    const raw = Array.isArray(m.location_dbs) ? m.location_dbs : [];
    if (raw.length !== dbs.length) errors.push({ rule: 'db_range', index: i, message: '「' + collabMemberName(members, i) + '」有库号不是整数' });
    const seenDb = new Set();
    for (let d = 0; d < dbs.length; d++) {
      const n = dbs[d];
      if (n < 1 || n > 2147483647) errors.push({ rule: 'db_range', index: i, dbnum: n, message: '「' + collabMemberName(members, i) + '」的库号 ' + n + ' 不在 1 到 2147483647' });
      if (seenDb.has(n)) errors.push({ rule: 'db_dup', index: i, dbnum: n, message: '「' + collabMemberName(members, i) + '」的自有库号 ' + n + ' 重复了' });
      seenDb.add(n);
    }
    if (!collabBrokerHostOk(m.broker_host)) errors.push({ rule: 'broker_host', index: i, message: '「' + collabMemberName(members, i) + '」连接中继的主机名空着，或写成了带协议、斜杠的地址' });
    if (!collabAdvertiseOk(m.advertise_base)) errors.push({ rule: 'advertise_bad', index: i, message: '「' + collabMemberName(members, i) + '」的对外地址要写成 http://主机:端口，不能带路径' });
  }
  for (let i = 0; i < members.length; i++) {
    const left = new Set(collabDbList((members[i] || {}).location_dbs));
    for (let j = i + 1; j < members.length; j++) {
      const overlap = collabDbList((members[j] || {}).location_dbs).filter(n => left.has(n));
      if (overlap.length) errors.push({ rule: 'db_overlap', a: i, b: j, dbnums: overlap, message: '「' + collabMemberName(members, i) + '」和「' + collabMemberName(members, j) + '」的自有库重叠：' + overlap.join('、') });
    }
  }
  if (!rotating && members.length && !members.some(m => collabDbList(m && m.location_dbs).length > 0)) errors.push({ rule: 'no_owned', message: '至少一个成员要有自有库，不能全组只收不发' });
  if (members.length) {
    const want = collabCodeKey(plan && plan.project_code);
    let first = '';
    let bad = false;
    for (let i = 0; i < members.length; i++) {
      const c = collabCodeKey(members[i] && members[i].code);
      if (!c) bad = true;
      else if (!first) first = c;
      else if (c !== first) bad = true;
      if (want && c !== want) bad = true;
    }
    if (bad) errors.push({ rule: 'code_mismatch', message: '成员的工程代号不一致' });
  }
  const byServer = new Map();
  for (let i = 0; i < members.length; i++) {
    const sid = collabCodeKey(collabServerId(members[i])) || ('#' + i);
    if (!byServer.has(sid)) byServer.set(sid, []);
    byServer.get(sid).push(i);
  }
  byServer.forEach(indexes => {
    const seen = new Map();
    for (let k = 0; k < indexes.length; k++) {
      const i = indexes[k];
      const adv = String((members[i] && members[i].advertise_base) || '').trim().toLowerCase();
      if (!adv) continue;
      if (seen.has(adv)) errors.push({ rule: 'advertise_dup', a: seen.get(adv), b: i, message: '「' + collabMemberName(members, seen.get(adv)) + '」和「' + collabMemberName(members, i) + '」在同一台服务器上，对外地址却相同' });
      else seen.set(adv, i);
    }
  });
  return { ok: errors.length === 0, errors: errors };
}
function collabEntryVisible(servers) {
  return (servers || []).some(s => s && Array.isArray(s.caps) && s.caps.indexOf('collab.v1') >= 0);
}
function collabCandidateSite(server, site, code) {
  const origin = collabServerId(server);
  const isDefault = !!(site && (site.is_default || site.isDefault));
  const siteName = String((site && (site.site || site.name)) || '');
  const siteKey = site && site.siteKey != null ? String(site.siteKey) : (isDefault ? '' : siteName);
  const ports = (site && site.ports) || {};
  const backendPort = Number((site && site.backendPort) || ports.backend) || 0;
  const group = site && site.group && site.group.group_id ? site.group : null;
  const configGroupId = String((site && (site.configGroupId || (site.config && site.config.group_id))) || '');
  return {
    origin: origin,
    base: server && server.base != null ? server.base : '',
    serverName: String((server && (server.name || server.serverName)) || '') || collabHost(origin) || '当前面板',
    site: siteName,
    siteKey: siteKey,
    isDefault: isDefault,
    code: String(code || '').trim(),
    state: (site && site.state) || '',
    backend: (site && site.backend) || 'unknown',
    backendPort: backendPort,
    configGroupId: configGroupId,
    group: group,
    groupRev: group && group.rev != null ? Number(group.rev) : null,
    parseError: !!(site && site.parseError),
    dbnums: (site && site.dbnums) || null
  };
}
function collabCandidates(servers) {
  const list = Array.isArray(servers) ? servers : [];
  const visible = collabEntryVisible(list);
  const acc = new Map();
  let skipped = 0;
  for (let i = 0; i < list.length; i++) {
    const server = list[i];
    if (!collabEntryVisible([server])) { skipped += 1; continue; }
    const sites = (server && server.sites) || [];
    for (let j = 0; j < sites.length; j++) {
      const code = String((sites[j] && sites[j].code) || '').trim();
      const key = collabCodeKey(code);
      if (!key) continue;
      if (!acc.has(key)) acc.set(key, { code: code, key: key, sites: [] });
      const bucket = acc.get(key);
      if (bucket.code !== code && code && bucket.code.toLowerCase() === code.toLowerCase() && code !== code.toLowerCase()) bucket.code = code;
      bucket.sites.push(collabCandidateSite(server, sites[j], code));
    }
  }
  const projects = [];
  acc.forEach(p => {
    const merged = mergeGroups(p.sites.map(s => s.group).filter(Boolean));
    p.group = merged.buckets.length ? merged : null;
    p.inconsistent = !!merged.inconsistent;
    projects.push(p);
  });
  projects.sort((a, b) => a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
  return { visible: visible, skipped: skipped, projects: projects };
}
function collabGroupSig(g) {
  const members = ((g && g.members) || []).map(m => [
    collabCodeKey(m.server), m.site, m.location, collabDbList(m.location_dbs).join(','), m.broker_host, m.advertise_base
  ].join('|')).sort().join(';');
  const b = (g && g.broker) || {};
  return [collabCodeKey(g && g.group_id), collabCodeKey(g && g.project_code), b.server, b.host, b.port, b.username, members].join('#');
}
function mergeGroups(groups) {
  const list = (Array.isArray(groups) ? groups : []).filter(g => g && String(g.group_id || '').trim());
  const buckets = new Map();
  for (let i = 0; i < list.length; i++) {
    const g = list[i];
    const key = collabCodeKey(g.group_id);
    if (!buckets.has(key)) buckets.set(key, []);
    buckets.get(key).push({ index: i, group: g, rev: Number(g.rev) || 0, at: Date.parse(g.updated_at) || 0 });
  }
  const out = [];
  buckets.forEach(rows => {
    let max = -1;
    for (let i = 0; i < rows.length; i++) if (rows[i].rev > max) max = rows[i].rev;
    const tops = rows.filter(r => r.rev === max);
    tops.sort((a, b) => b.at - a.at);
    const latest = tops[0];
    const sig = collabGroupSig(latest.group);
    const behind = rows.filter(r => r !== latest && (r.rev !== max || collabGroupSig(r.group) !== sig));
    out.push({
      group_id: latest.group.group_id,
      key: collabCodeKey(latest.group.group_id),
      latest: latest.group,
      maxRev: max,
      inconsistent: behind.length > 0,
      behind: behind.map(r => ({ index: r.index, rev: r.rev, group: r.group }))
    });
  });
  return {
    buckets: out,
    inconsistent: out.some(b => b.inconsistent) || out.length > 1,
    latest: out.length ? out[0].latest : null
  };
}
function collabDefaultGroupId(code) {
  return collabFitId(collabCodeKey(code) || 'group');
}
function collabBrokerReady(status) {
  if (!status || status.installed !== true) return { ok: false, message: '没装中继程序' };
  const owner = status.port_owner;
  if (owner && !(status.running && /mosquitto/i.test(String(owner.name || '')))) {
    return { ok: false, message: '端口被占用（' + (owner.name || '其它进程') + ' pid ' + (owner.pid == null ? '?' : owner.pid) + '）' };
  }
  return { ok: true, message: '中继可用' };
}
function collabBrokerChoices(servers) {
  const out = [];
  const list = servers || [];
  for (let i = 0; i < list.length; i++) {
    const s = list[i];
    if (!s || !Array.isArray(s.caps) || s.caps.indexOf('broker.v1') < 0) continue;
    const b = s.broker || {};
    let reason = '';
    if (b.installed === false) reason = '没装中继程序';
    else if (b.installed !== true) reason = '还没读到中继状态';
    out.push({ server: s, selectable: !reason, reason: reason });
  }
  return out;
}
function collabMemberBlock(site, groupId) {
  const backend = site && site.backend;
  if (backend === 'down') return '后端没在跑';
  if (backend === 'unsupported') return '后端版本不支持异地协同';
  if (backend === 'unknown') return '没读到后端是否支持';
  const have = String((site && site.configGroupId) || '').trim();
  const want = String(groupId || '').trim();
  if (have && collabCodeKey(have) !== collabCodeKey(want)) return '已经属于别的组（' + have + '）';
  return '';
}
function collabGroupIdConflict(groupId, projectCode, groups) {
  const g = collabCodeKey(groupId);
  const p = collabCodeKey(projectCode);
  const list = groups || [];
  for (let i = 0; i < list.length; i++) {
    const row = list[i];
    if (!row || !g || collabCodeKey(row.group_id) !== g) continue;
    const pc = collabCodeKey(row.project_code);
    if (pc && p && pc !== p) return { conflict: true, group_id: row.group_id, project_code: row.project_code };
  }
  return { conflict: false };
}
function collabRevFor(oldRev, opts) {
  const o = opts || {};
  if (o.same) {
    const rev = o.plannedRev != null ? Number(o.plannedRev) : (oldRev == null ? 1 : Number(oldRev));
    return { rev: rev, expect_rev: oldRev == null ? null : Number(oldRev) };
  }
  if (oldRev == null || oldRev === '') return { rev: 1, expect_rev: null };
  return { rev: Number(oldRev) + 1, expect_rev: Number(oldRev) };
}
function collabPlanRev(members) {
  let max = 0;
  let any = false;
  const list = members || [];
  for (let i = 0; i < list.length; i++) {
    const m = list[i];
    if (m && m.groupRev != null && m.groupRev !== '') {
      any = true;
      const n = Number(m.groupRev) || 0;
      if (n > max) max = n;
    }
  }
  return any ? max + 1 : 1;
}
function collabUsername(groupId) {
  return 'collab-' + String(groupId || '').trim();
}
function collabBuildGroup(plan, revInfo, now) {
  const p = plan || {};
  const broker = p.broker || {};
  const stamp = now || '';
  const rev = revInfo && revInfo.rev != null ? Number(revInfo.rev) : 1;
  return {
    schema: 1,
    group_id: String(p.group_id || '').trim(),
    project_code: String(p.project_code || '').trim(),
    rev: rev,
    updated_at: stamp,
    updated_by: 'web-dashboard',
    broker: {
      server: collabServerId(broker),
      host: broker.host || collabHost(broker.origin || broker.base) || '',
      port: Number(broker.port) || 1883,
      username: collabUsername(p.group_id)
    },
    members: (p.members || []).map(m => ({
      server: collabServerId(m),
      agent_url: m.agent_url || m.origin || '',
      site: m.site || m.name || '',
      location: m.location,
      location_dbs: collabDbList(m.location_dbs),
      broker_host: m.broker_host,
      advertise_base: m.advertise_base,
      joined_at: m.joined_at || stamp
    }))
  };
}
function collabStripSecrets(value) {
  if (Array.isArray(value)) return value.map(collabStripSecrets);
  if (!value || typeof value !== 'object') return value;
  const out = {};
  const keys = Object.keys(value);
  for (let i = 0; i < keys.length; i++) {
    if (keys[i] === 'password' || keys[i] === 'shared_secret' || keys[i] === 'token') continue;
    out[keys[i]] = collabStripSecrets(value[keys[i]]);
  }
  return out;
}
function collabHasSecretKey(value) {
  if (Array.isArray(value)) return value.some(collabHasSecretKey);
  if (!value || typeof value !== 'object') return false;
  const keys = Object.keys(value);
  for (let i = 0; i < keys.length; i++) {
    if (keys[i] === 'password' || keys[i] === 'shared_secret' || keys[i] === 'token') return true;
    if (collabHasSecretKey(value[keys[i]])) return true;
  }
  return false;
}
function collabMemberBody(plan, member, secrets, checkOnly) {
  const p = plan || {};
  const m = member || {};
  const s = secrets || {};
  const body = {
    group_id: String(p.group_id || '').trim(),
    project_code: String(m.code || p.project_code || '').trim(),
    location: m.location,
    location_dbs: collabDbList(m.location_dbs),
    broker: {
      host: m.broker_host,
      port: Number((p.broker && p.broker.port) || 1883),
      username: collabUsername(p.group_id)
    },
    advertise_base: m.advertise_base,
    check_only: !!checkOnly
  };
  if (s.broker_password != null) body.broker.password = s.broker_password;
  if (s.shared_secret != null) body.shared_secret = s.shared_secret;
  return body;
}
function collabHex(n, fill) {
  const buf = new Uint8Array(n);
  fill(buf);
  let s = '';
  for (let i = 0; i < buf.length; i++) {
    const h = buf[i].toString(16);
    s += h.length < 2 ? '0' + h : h;
  }
  return s;
}
function collabGenerateSecrets(fill) {
  const rng = fill || function (buf) { crypto.getRandomValues(buf); };
  return { shared_secret: collabHex(32, rng), broker_password: collabHex(24, rng) };
}
function collabMemberByKey(plan, key) {
  const list = (plan && plan.members) || [];
  for (let i = 0; i < list.length; i++) if (collabMemberKey(list[i]) === key) return list[i];
  return null;
}
function planSteps(plan) {
  const p = plan || {};
  const mode = p.mode || 'create';
  const members = Array.isArray(p.members) ? p.members : [];
  const steps = [];
  const pushBroker = (ops) => {
    for (let i = 0; i < ops.length; i++) steps.push({ phase: 'broker', op: ops[i], wave: 0, seq: i, member: '' });
  };
  const pushOps = (m, ops) => {
    const key = collabMemberKey(m);
    for (let i = 0; i < ops.length; i++) steps.push({ phase: 'member', op: ops[i], wave: 1, seq: i, member: key });
  };
  const full = ['config', 'group', 'test-broker', 'activate'];
  if (mode === 'rotate') {
    pushBroker(['broker.account']);
    members.forEach(m => pushOps(m, ['config', 'activate']));
  } else if (mode === 'retry') {
    const fail = p.failure || {};
    if (fail.phase === 'broker') {
      const ops = ['broker.account', 'broker.start'];
      const from = fail.op === 'broker.start' ? 1 : 0;
      pushBroker(ops.slice(from));
      if (p.continueMembers !== false) members.forEach(m => pushOps(m, full));
    } else {
      const from = full.indexOf(fail.op);
      const slice = full.slice(from < 0 ? 0 : from);
      members.filter(m => collabMemberKey(m) === fail.member).forEach(m => pushOps(m, slice));
    }
  } else if (mode === 'edit') {
    // 修改已有成员的分库号或地址：全员重写 config + group 并重新激活；若无内存密钥则顺带轮换 broker 账号
    const rewrite = !p.secrets || p.forceRotate;
    if (rewrite) pushBroker(['broker.account']);
    members.forEach(m => pushOps(m, ['config', 'group', 'activate']));
  } else if (mode === 'add') {
    const rewrite = !p.secrets || p.forceRotate;
    if (rewrite) pushBroker(['broker.account']);
    members.forEach(m => {
      if (rewrite) pushOps(m, m.existing ? ['config', 'group', 'activate'] : full);
      else pushOps(m, m.existing ? ['group'] : full);
    });
  } else {
    pushBroker(['broker.account', 'broker.start']);
    members.forEach(m => pushOps(m, full));
  }
  steps.push({ phase: 'converge', op: 'converge', wave: 2, seq: 0, member: '' });
  return steps.map((s, n) => Object.assign({ n: n }, s));
}
function collabRetryPlan(plan, result, onlyMember) {
  const prev = {};
  const at = (result && result.activated_at) || {};
  Object.keys(at).forEach(k => { prev[k] = at[k]; });
  const next = {
    mode: 'retry',
    revSame: true,
    plannedRev: plan && plan.plannedRev,
    activated_at: prev,
    continueMembers: false,
    failure: null,
    secrets: plan && plan.secrets
  };
  if (result && result.brokerError && !onlyMember) {
    next.failure = { phase: 'broker', op: result.brokerError.op };
    next.continueMembers = true;
    return Object.assign({}, plan, next);
  }
  const members = (result && result.members) || {};
  let key = onlyMember || '';
  if (!key) {
    const failed = Object.keys(members).filter(k => members[k] && members[k].ok === false);
    if (failed.length !== 1) return null;
    key = failed[0];
  }
  if (!members[key] || members[key].ok !== false) return null;
  next.failure = { phase: 'member', member: key, op: members[key].failedOp };
  const prevSteps = (result && result.steps) || [];
  const prevMembers = (result && result.members) || {};
  next.priorSteps = prevSteps.filter(s => s && s.member && s.member !== key && s.ok !== false);
  next.priorMembers = {};
  Object.keys(prevMembers).forEach(k => {
    if (k !== key) next.priorMembers[k] = prevMembers[k];
  });
  return Object.assign({}, plan, next);
}
function collabRemoveSteps(plan, memberKey) {
  const steps = [];
  const gone = collabMemberByKey(plan, memberKey);
  if (!gone) return steps;
  ['stop', 'delete-config', 'delete-group'].forEach((op, seq) => {
    steps.push({ phase: 'member', op: op, member: memberKey, wave: 0, seq: seq });
  });
  (plan.members || []).forEach(m => {
    const key = collabMemberKey(m);
    if (key === memberKey) return;
    steps.push({ phase: 'member', op: 'group', member: key, wave: 1, seq: 0 });
  });
  return steps;
}
function collabDissolveSteps(plan) {
  const steps = [];
  (plan.members || []).forEach(m => {
    const key = collabMemberKey(m);
    ['stop', 'delete-config', 'delete-group'].forEach((op, seq) => {
      steps.push({ phase: 'member', op: op, member: key, wave: 0, seq: seq });
    });
  });
  steps.push({ phase: 'broker', op: 'broker.delete-account', wave: 1, seq: 0, member: '' });
  return steps;
}
function collabBroadcastSteps(plan, op) {
  return (plan.members || []).map(m => ({ phase: 'member', op: op, member: collabMemberKey(m), wave: 0, seq: 0 }));
}
function collabWithoutMember(plan, memberKey) {
  const members = (plan.members || []).filter(m => collabMemberKey(m) !== memberKey);
  return Object.assign({}, plan, { members: members, plannedRev: collabPlanRev(members) });
}
function convergence(statuses, peers, n) {
  const want = Number(n) || 0;
  const st = Array.isArray(statuses) ? statuses : [];
  const ps = Array.isArray(peers) ? peers : [];
  const reasons = [];
  if (st.length < want || ps.length < want) reasons.push('成员状态没齐');
  for (let i = 0; i < want; i++) {
    const s = st[i];
    const who = (s && s.location) || ('成员' + (i + 1));
    if (!s) { reasons.push(who + ' 没有状态'); continue; }
    const pub = s.publisher && s.publisher.state;
    const sub = s.subscriber && s.subscriber.state;
    if (pub !== 'connected' || sub !== 'connected') reasons.push(who + ' 还没连上');
    const peer = ps[i];
    if (!peer) { reasons.push(who + ' 没有对端清单'); continue; }
    if (Number(peer.total) !== want - 1) reasons.push(who + ' 的对端数不是 ' + (want - 1));
    if (!Array.isArray(peer.warnings) || peer.warnings.length) reasons.push(who + ' 还有冲突警告');
  }
  return { ok: reasons.length === 0, reasons: reasons };
}
function collabRelayWord(status) {
  if (!status || !status.configured) return { cls: 'dis', text: '未配置' };
  if (status.active && status.intent === 'active') return { cls: 'ok', text: '在跑' };
  if (!status.active && status.intent === 'active') return { cls: 'bad', text: '未在跑' };
  if (status.intent === 'stopped') return { cls: 'off', text: '已停止' };
  if (status.intent === 'never') return { cls: 'dis', text: '未激活' };
  return { cls: 'off', text: '未知' };
}
function collabConnWord(side) {
  if (!side) return { cls: 'dis', text: '—' };
  if (side.state === 'connected') return { cls: 'ok', text: '已连接' };
  if (side.state === 'disconnected') return { cls: 'bad', text: '断开' };
  return { cls: 'off', text: '未运行' };
}
function collabLagSummary(peers) {
  const items = (peers && peers.items) || [];
  let behind = 0;
  let maxLag = null;
  let numeric = false;
  let lagRows = 0;
  for (let i = 0; i < items.length; i++) {
    behind += Number(items[i].behind_count) || 0;
    const lags = items[i].lag || [];
    for (let j = 0; j < lags.length; j++) {
      lagRows += 1;
      const raw = lags[j] && lags[j].lag;
      if (raw == null) continue;
      const n = Number(raw);
      if (!Number.isFinite(n)) continue;
      numeric = true;
      if (maxLag == null || n > maxLag) maxLag = n;
    }
  }
  if (!numeric) maxLag = (behind > 0 || lagRows > 0) ? null : 0;
  return { behind: behind, maxLag: maxLag };
}
function collabLagText(peers) {
  const lag = collabLagSummary(peers);
  const max = lag.maxLag == null ? '—' : String(lag.maxLag);
  return String(lag.behind) + ' / ' + max;
}
function collabAccountNeedsStart(res) {
  const st = collabUnwrap(res);
  return !!(st && (st.reloaded === false || st.running === false));
}
function collabApplyPrior(result, plan) {
  if (!result) return result;
  const priorSteps = (plan && plan.priorSteps) || [];
  const priorMembers = (plan && plan.priorMembers) || {};
  if (!priorSteps.length && !Object.keys(priorMembers).length) return result;
  const touched = {};
  (result.steps || []).forEach(s => { if (s && s.member) touched[s.member] = true; });
  const kept = [];
  for (let i = 0; i < priorSteps.length; i++) {
    const s = priorSteps[i];
    if (s && s.member && !touched[s.member] && s.ok !== false) kept.push(s);
  }
  result.steps = kept.concat(result.steps || []);
  result.members = result.members || {};
  Object.keys(priorMembers).forEach(k => {
    if (!touched[k] && priorMembers[k]) result.members[k] = priorMembers[k];
  });
  return result;
}
function collabUnwrap(res) {
  if (!res || typeof res !== 'object') return {};
  if (res.data && typeof res.data === 'object' && !Array.isArray(res.data)) return res.data;
  return res;
}
function collabGroupOf(res) {
  if (!res || typeof res !== 'object') return null;
  if (res.group && typeof res.group === 'object') return res.group;
  if (res.data && res.data.group && typeof res.data.group === 'object') return res.data.group;
  return null;
}
function collabErrMessage(e) {
  if (!e) return '失败';
  if (e.status === 401) return '需要这台服务器的访问令牌';
  const msg = String(e.message || '');
  if (msg && !/^HTTP \d+$/.test(msg)) return msg;
  if (e.status) return '服务器返回 HTTP ' + e.status;
  return '连不上';
}
function collabClassifyBackend(err) {
  if (!err) return 'up';
  if (err.status === 501 || err.code === 'collab_unsupported') return 'unsupported';
  if (err.code === 'backend_down') return 'down';
  return 'unknown';
}
function collabActivateUncertain(e) {
  if (!e) return false;
  if (e.timeout) return true;
  if (e.status === 502) return true;
  return /超时|timeout/i.test(String(e.message || ''));
}
function collabOpLabel(op) {
  const map = {
    'broker.account': '写中继账号',
    'broker.start': '启动中继',
    'broker.delete-account': '删除中继账号',
    'broker.status': '看中继状态',
    config: '下发成员配置',
    group: '写入组定义',
    'test-broker': '探测中继',
    activate: '激活',
    stop: '停止',
    push: '推送',
    pull: '拉齐',
    'delete-config': '删除成员配置',
    'delete-group': '删除组定义',
    converge: '等待收敛',
    'group-get': '读取组定义'
  };
  return map[op] || op;
}
function collabPollDue(hidden, tick) {
  if (!hidden) return true;
  return Number(tick) % 6 === 0;
}
function collabDissolveMatch(typed, groupId) {
  return String(typed == null ? '' : typed).trim() === String(groupId == null ? '' : groupId).trim();
}
function collabSameMember(site, member) {
  if (!site || !member) return false;
  const ss = collabCodeKey(site.origin || site.server);
  const ms = collabCodeKey(member.server || member.origin);
  if (!ss || !ms || ss !== ms) return false;
  return collabCodeKey(site.site || site.name) === collabCodeKey(member.site);
}
function collabStepRequest(step, plan, secrets) {
  const op = step.op;
  const p = plan || {};
  if (op === 'broker.account') {
    return { op: op, method: 'PUT', path: '/v1/broker/accounts', site: '', base: collabApiBase(p.broker), body: { group_id: p.group_id, password: secrets && secrets.broker_password } };
  }
  if (op === 'broker.start') {
    return { op: op, method: 'POST', path: '/v1/broker/start', site: '', base: collabApiBase(p.broker), body: { port: Number((p.broker && p.broker.port) || 1883), bind: '0.0.0.0' } };
  }
  if (op === 'broker.delete-account') {
    return { op: op, method: 'DELETE', path: '/v1/broker/accounts', site: '', base: collabApiBase(p.broker), body: { group_id: p.group_id } };
  }
  if (op === 'broker.status') {
    const port = Number((p.broker && p.broker.port) || 1883);
    return { op: op, method: 'GET', path: '/v1/broker/status?port=' + encodeURIComponent(String(port)), site: '', base: collabApiBase(p.broker) };
  }
  const m = collabMemberByKey(p, step.member) || {};
  const common = { op: op, site: collabSiteArg(m), base: collabApiBase(m), member: step.member };
  if (op === 'config') return Object.assign(common, { method: 'PUT', path: '/v1/collab/config', body: collabMemberBody(p, m, secrets, false) });
  if (op === 'group') {
    const rev = p.plannedRev != null ? p.plannedRev : collabPlanRev(p.members);
    const built = p.groupDoc || collabBuildGroup(p, { rev: rev }, p.updated_at || '');
    const group = collabStripSecrets(built);
    const expect = m.groupRev == null || m.groupRev === '' ? null : Number(m.groupRev);
    return Object.assign(common, { method: 'PUT', path: '/v1/collab/group', body: { group: group, expect_rev: expect } });
  }
  if (op === 'test-broker') {
    return Object.assign(common, {
      method: 'POST', path: '/v1/collab/test-broker',
      body: {
        host: m.broker_host,
        port: Number((p.broker && p.broker.port) || 1883),
        username: collabUsername(p.group_id),
        password: secrets && secrets.broker_password,
        group_id: p.group_id
      }
    });
  }
  if (op === 'activate' || op === 'stop' || op === 'push' || op === 'pull') {
    const path = op === 'activate' ? '/v1/collab/activate' : op === 'stop' ? '/v1/collab/stop' : op === 'push' ? '/v1/collab/push' : '/v1/collab/pull';
    return Object.assign(common, { method: 'POST', path: path, body: {} });
  }
  if (op === 'delete-config') return Object.assign(common, { method: 'DELETE', path: '/v1/collab/config' });
  if (op === 'delete-group') return Object.assign(common, { method: 'DELETE', path: '/v1/collab/group' });
  if (op === 'status' || op === 'peers' || op === 'doctor') {
    const path = op === 'status' ? '/v1/collab/status' : op === 'peers' ? '/v1/collab/peers' : '/v1/collab/doctor';
    return Object.assign(common, { method: 'GET', path: path });
  }
  return Object.assign(common, { method: 'GET', path: '/v1/collab/status' });
}
function collabCoverRequest(site, latest) {
  const expect = site && site.group && site.group.rev != null && !site.parseError ? Number(site.group.rev) : null;
  return {
    op: 'group',
    method: 'PUT',
    path: '/v1/collab/group',
    site: collabSiteArg(site),
    base: collabApiBase(site),
    member: collabMemberKey(site),
    body: { group: collabStripSecrets(latest), expect_rev: expect }
  };
}
async function collabPollActivate(step, plan, secrets, call, io) {
  const limit = io && io.activateWaitMs != null ? io.activateWaitMs : 120000;
  const gap = io && io.activateGapMs != null ? io.activateGapMs : 5000;
  const t0 = Date.now();
  const statusReq = collabStepRequest({ op: 'status', phase: 'member', member: step.member }, plan, secrets);
  for (;;) {
    const st = await call(statusReq);
    const data = collabUnwrap(st);
    if (data && data.active) return { data: { activated_at: data.activated_at || '', active: true }, polled: true };
    if (Date.now() - t0 >= limit) return null;
    if (io && io.sleep) await io.sleep(gap);
    else await sleep(gap);
  }
}
async function collabExecStep(step, plan, secrets, call, io) {
  if (!step || step.op === 'converge') return {};
  if (io && io.alive && io.alive() === false) {
    const err = new Error('已离开这一页');
    err.aborted = true;
    throw err;
  }
  const req = collabStepRequest(step, plan, secrets);
  if (step.op === 'group' && plan && plan.mode === 'retry') {
    const got = await call({ op: 'group-get', method: 'GET', path: '/v1/collab/group', site: req.site, base: req.base, member: req.member });
    const g = collabGroupOf(got);
    if (g && Number(g.rev) === Number(plan.plannedRev)) return got;
    if (req.body) req.body.expect_rev = g && g.rev != null ? Number(g.rev) : null;
  }
  try {
    const res = await call(req);
    if (step.op === 'broker.start') {
      const st = collabUnwrap(res);
      if (st && st.running === false) throw new Error(st.last_error || '中继没启动');
    }
    if (step.op === 'test-broker') {
      const data = collabUnwrap(res);
      if (!data.reachable || data.subscribe_ok === false) throw new Error(data.message || '中继探测没通过');
    }
    return res;
  } catch (e) {
    if (e && e.aborted) throw e;
    if ((step.op === 'delete-config' || step.op === 'delete-group' || step.op === 'broker.delete-account') && e && e.status === 404) return { removed: false };
    if (step.op === 'activate' && collabActivateUncertain(e)) {
      const polled = await collabPollActivate(step, plan, secrets, call, io);
      if (polled) return polled;
    }
    throw e;
  }
}
async function collabRunSteps(steps, plan, io) {
  const call = io && io.call;
  const secrets = (plan && plan.secrets) || {};
  const result = { ok: true, stopped: false, aborted: false, steps: [], members: {}, activated_at: {}, brokerError: null };
  const prevAt = (plan && plan.activated_at) || {};
  Object.keys(prevAt).forEach(k => { result.activated_at[k] = prevAt[k]; });
  ((plan && plan.members) || []).forEach(m => { result.members[collabMemberKey(m)] = { ok: true, failedOp: '', message: '' }; });
  const waves = [];
  (steps || []).forEach(step => {
    if (!step || step.op === 'converge') return;
    const w = step.wave || 0;
    while (waves.length <= w) waves.push([]);
    waves[w].push(step);
  });
  for (let w = 0; w < waves.length; w++) {
    const list = waves[w];
    if (!list || !list.length) continue;
    const grouped = new Map();
    const order = [];
    for (let i = 0; i < list.length; i++) {
      const step = list[i];
      const key = step.phase === 'broker' ? '\0broker' : step.member;
      if (!grouped.has(key)) { grouped.set(key, []); order.push(key); }
      grouped.get(key).push(step);
    }
    await Promise.all(order.map(async key => {
      const seq = grouped.get(key);
      for (let i = 0; i < seq.length; i++) {
        if (result.aborted || (key === '\0broker' && result.stopped)) return;
        const step = seq[i];
        try {
          const res = await collabExecStep(step, plan, secrets, call, io);
          result.steps.push({ op: step.op, phase: step.phase, member: step.member || '', ok: true });
          if (step.op === 'activate') {
            const data = collabUnwrap(res);
            if (data && data.activated_at) result.activated_at[key] = data.activated_at;
          }
          if (step.op === 'broker.account' && plan && plan.mode === 'rotate' && collabAccountNeedsStart(res)) {
            try {
              await collabExecStep({ op: 'broker.start', phase: 'broker', member: '' }, plan, secrets, call, io);
              result.steps.push({ op: 'broker.start', phase: 'broker', member: '', ok: true });
            } catch (e2) {
              if (e2 && e2.aborted) { result.aborted = true; result.ok = false; return; }
              result.ok = false;
              result.steps.push({ op: 'broker.start', phase: 'broker', member: '', ok: false, message: collabErrMessage(e2) });
              result.stopped = true;
              result.brokerError = { op: 'broker.start', message: collabErrMessage(e2) };
              return;
            }
          }
        } catch (e) {
          if (e && e.aborted) { result.aborted = true; result.ok = false; return; }
          result.ok = false;
          result.steps.push({ op: step.op, phase: step.phase, member: step.member || '', ok: false, message: collabErrMessage(e) });
          if (key === '\0broker') {
            result.stopped = true;
            result.brokerError = { op: step.op, message: collabErrMessage(e) };
            return;
          }
          if (result.members[key]) result.members[key] = { ok: false, failedOp: step.op, message: collabErrMessage(e) };
          return;
        }
      }
    }));
    if (result.stopped || result.aborted || !result.ok) return collabApplyPrior(result, plan);
  }
  return collabApplyPrior(result, plan);
}
async function collabRunDeploy(plan, io) {
  const mode = plan && plan.mode;
  if (mode !== 'retry') {
    const check = validateCollabPlan(plan);
    if (!check.ok) {
      return {
        ok: false, stopped: true, aborted: false, steps: [], members: {},
        activated_at: Object.assign({}, (plan && plan.activated_at) || {}),
        brokerError: { op: 'validate', message: (check.errors[0] && check.errors[0].message) || '校验没过' }
      };
    }
  }
  return collabRunSteps(planSteps(plan), plan, io);
}
async function collabPrecheck(plan, secrets, call) {
  const rows = [];
  let brokerOk = false;
  let brokerMsg = '';
  try {
    const res = await call(collabStepRequest({ op: 'broker.status', phase: 'broker', member: '' }, plan, secrets));
    const ready = collabBrokerReady(collabUnwrap(res));
    brokerOk = ready.ok;
    brokerMsg = ready.message;
  } catch (e) {
    brokerMsg = collabErrMessage(e);
  }
  rows.push({ kind: 'broker', ok: brokerOk, message: brokerMsg });
  const memberRows = await Promise.all(((plan && plan.members) || []).map(async m => {
    const key = collabMemberKey(m);
    const req = collabStepRequest({ op: 'config', member: key, phase: 'member' }, plan, secrets);
    req.body = collabMemberBody(plan, m, secrets, true);
    try {
      await call(req);
      return { kind: 'member', member: key, ok: true, message: '预检通过' };
    } catch (e) {
      return { kind: 'member', member: key, ok: false, message: collabErrMessage(e) };
    }
  }));
  return { ok: brokerOk && memberRows.every(r => r.ok), rows: rows.concat(memberRows) };
}

// -------------------------------------------------------------------------
// 页面状态。collabSecrets 只放这里，任何写入浏览器存储的路径都不经过它。
// -------------------------------------------------------------------------
let collabStage = 'list';
let collabFleet = null;
let collabProjects = [];
let collabDraft = null;
let collabSecrets = null;
let collabBusy = false;
let collabEpoch = 0;
let collabEntryEpoch = 0;
let collabFleetBusy = false;
let collabTickN = 0;
let collabPrecheckRows = null;
let collabResult = null;
let collabLive = '';
let collabGroupKey = '';
let collabSnap = null;
let collabDoctor = null;
let collabViewMode = collabStoredView();
let collabMemberOpen = '';
let collabTopoSel = '';
let collabTopoCache = null;
let collabOpKind = '';
let collabOpMember = '';
let collabOpened = false;
let collabConverge = null;
let collabBooted = false;
let collabStatusInFlight = false;
let collabRefreshSeq = 0;
let collabReplayTimers = [];

function collabServerList() {
  const selfOrigin = (typeof location !== 'undefined' && location.origin) ? location.origin : '';
  const selfName = (typeof agentInfo !== 'undefined' && agentInfo && typeof activeBase !== 'undefined' && !activeBase && agentInfo.name) ? agentInfo.name : '';
  const list = [{ base: '', origin: selfOrigin, name: selfName }];
  const saved = typeof loadSavedServers === 'function' ? loadSavedServers() : [];
  for (let i = 0; i < saved.length; i++) {
    const s = saved[i];
    if (!s || !s.base || s.base === selfOrigin) continue;
    list.push({ base: s.base, origin: s.base, name: s.name || '' });
  }
  return list;
}
function collabProjectByKey(key) {
  for (let i = 0; i < collabProjects.length; i++) if (collabProjects[i].key === key) return collabProjects[i];
  return null;
}
function collabDraftMember(key) {
  const list = (collabDraft && collabDraft.members) || [];
  for (let i = 0; i < list.length; i++) if (collabMemberKey(list[i]) === key) return list[i];
  return null;
}
function collabOpenBucket() {
  const project = collabProjectByKey(collabGroupKey);
  if (!project || !project.group || !project.group.buckets.length) return null;
  return { project: project, bucket: project.group.buckets[0] };
}
function collabAllGroups() {
  const out = [];
  for (let i = 0; i < collabProjects.length; i++) {
    const sites = collabProjects[i].sites || [];
    for (let j = 0; j < sites.length; j++) if (sites[j].group && sites[j].group.group_id) out.push(sites[j].group);
  }
  return out;
}
function collabDraftBroker() {
  const origin = (collabDraft && collabDraft.brokerOrigin) || '';
  let found = null;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) if (fleet[i] && fleet[i].origin === origin) found = fleet[i];
  return {
    origin: origin,
    base: found ? found.base : '',
    host: collabHost(origin),
    port: Number((collabDraft && collabDraft.brokerPort) || 1883),
    name: found ? (found.name || '') : ''
  };
}
function collabIntendGroupId() {
  if (!collabDraft) return '';
  if (collabDraft.group_id) return String(collabDraft.group_id).trim();
  return collabDefaultGroupId(collabDraft.project_code);
}
function collabStoredView() {
  try {
    const v = localStorage.getItem('aios_collab_status_view');
    if (v === 'topo') return 'topo';
  } catch (_) {}
  return 'list';
}
function collabShellKey() {
  const d = collabDraft;
  return [collabStage, d && d.project_code || '', d && d.mode || '', collabGroupKey].join('|');
}
function collabSummaryText() {
  if (collabStage === 'members' || collabStage === 'broker') return '勾选要进组的站点（至少两个），并选一台装了中继程序的服务器作为 broker。';
  if (collabStage === 'assign' || collabStage === 'check') return '给每个成员定 location 并勾自有库，右栏实时做前置校验与组网拓扑预览。';
  if (collabStage === 'precheck') return collabSecrets ? '密钥已在本页生成，只留在内存里，这里不显示。刷新或关掉页面后要轮换。' : '还没有生成本次下发的密钥。';
  if (collabStage === 'progress') return collabBusy ? (collabLive || '正在下发…') : (collabResult && collabResult.ok ? '下发做完了' : '下发停在失败的那一步');
  if (collabStage === 'status') return '';
  if (collabFleet == null) return '正在读取各台服务器上的同工程站点…';
  return '按工程把各台服务器上的同工程站点编成一组，经一台中继互相收发模型库。';
}
function collabBtn(act, label, kind, off, tip) {
  const dis = off ? ' aria-disabled="true"' : '';
  const tipAttr = tip ? ` data-tip="${esc(tip)}"` : '';
  return `<button type="button" class="${kind}" data-collab-act="${act}"${dis}${tipAttr}>${esc(label)}</button>`;
}
function collabToolsHtml() {
  if (collabStage === 'list') {
    const guideOpen = collabGuideOpen == null ? (!collabProjects.some(p => p && p.group && p.group.buckets && p.group.buckets.length)) : !!collabGuideOpen;
    return collabBtn('toggle-guide', guideOpen ? '收起组网教程' : '组网教程…', 'btn-sm', false, '5 步快速学会异地协同组网')
      + collabBtn('refresh', '刷新', 'btn-sm', collabFleetBusy, '');
  }
  if (collabStage === 'progress') return collabBtn('back-list', '返回工程列表', 'btn-sm', collabBusy, collabBusy ? '下发还没结束' : '');
  if (collabStage === 'status') return '';
  const isFirst = collabStage === 'members';
  let html = collabBtn('back', isFirst ? '返回' : '上一步', 'btn-sm', collabBusy, '');
  if (collabStage === 'precheck') {
    const ready = collabPrecheckRows && collabPrecheckRows.ok && !collabBusy;
    html += collabBtn('deploy', '下发并激活', 'primary', !ready, ready ? '' : '预检通过后才能下发');
  } else if (collabStage === 'assign' || collabStage === 'check') {
    const ok = validateCollabPlan(collabPlanFromDraft()).ok;
    html += collabBtn('next', '下一步：预检', 'primary', !ok, ok ? '' : '先解决前置校验里的错误');
  } else {
    html += collabBtn('next', '下一步：分库与地址', 'primary', false, '');
  }
  return html;
}
function collabStepsHtml() {
  // 4 步向导（Spec 047 S16–S19）：① 成员与 broker → ② 分库与地址 → ③ 预检 → ④ 下发并激活
  const steps = [
    ['members', '成员与 broker'],
    ['assign', '分库与地址'],
    ['precheck', '预检'],
    ['progress', '下发并激活']
  ];
  let cur = collabStage;
  if (cur === 'broker') cur = 'members';
  if (cur === 'check') cur = 'assign';
  const idx = steps.findIndex(s => s[0] === cur);
  if (idx < 0) return '';
  const tip = typeof collabStepTipHtml === 'function' ? collabStepTipHtml(collabStage) : '';
  return '<ol class="collab-steps">' + steps.map((s, n) => {
    const stepCls = n === idx ? 'collab-step collab-step-on' : (n < idx ? 'collab-step collab-step-done' : 'collab-step');
    return `<li class="${stepCls}"><span>${n + 1}</span>${esc(s[1])}</li>`;
  }).join('') + '</ol>' + tip;
}
function collabPill(tone, text) {
  return `<span class="st-pill ${tone}">${esc(text)}</span>`;
}
function collabBackendPill(backend) {
  if (backend === 'up') return collabPill('ok', '后端在跑');
  if (backend === 'down') return collabPill('bad', '后端没在跑');
  if (backend === 'unsupported') return collabPill('dis', '后端不支持');
  return collabPill('warn', '没读到');
}
function collabListHtml() {
  if (collabFleet == null) return '<p class="empty-cell">正在读取各台服务器上的同工程站点…</p>';
  const guideHtml = typeof collabGuideCardHtml === 'function' ? collabGuideCardHtml(collabFleet, collabProjects) : '';
  if (!collabProjects.length) {
    const skipped = (collabFleet || []).filter(s => !collabEntryVisible([s])).length;
    const why = skipped ? '连着的服务器里，有 ' + skipped + ' 台面板服务没有异地协同能力（版本较旧），其余也没有读到带工程代号的站点。' : '没有读到带工程代号的站点。';
    return '<div class="ct-page">' + guideHtml + '<p class="empty-cell">' + esc(why) + '</p></div>';
  }
  // 顶部汇总指标与三块布局（Spec 047 S15：协同组卡 + 可组网工程表 + 右栏 broker 主机卡）
  const groupCards = [];
  let groupCount = 0;
  let readyProjects = 0;
  collabProjects.forEach(p => {
    if (p.group && p.group.buckets.length) {
      groupCount += p.group.buckets.length;
      const b = p.group.buckets[0];
      const latest = b.latest || {};
      const members = latest.members || [];
      const bSrv = collabCodeKey(latest.broker && latest.broker.server);
      const chips = members.map(m => {
        const isBrokerHost = bSrv && collabCodeKey(m.server) === bSrv;
        const dbs = (m.location_dbs || []).length ? ('库 ' + m.location_dbs.join(', ')) : '只收不发';
        return '<span class="ct-member-chip"><b>' + esc(m.location || m.site || '') + '</b> · ' + esc(dbs) + (isBrokerHost ? ' · broker 在这台' : '') + '</span>';
      }).join('');
      const stPill = p.inconsistent ? collabPill('warn', '组定义不一致') : collabPill('ok', '已建组');
      const acts = collabBtn('open-status', '查看', 'primary btn-sm', false, '')
        + collabBtn('open-edit', '改分库 / 地址', 'btn-sm', false, '修改已有成员的自有分库号或连接地址')
        + collabBtn('open-add', '加成员', 'btn-sm', false, '');
      groupCards.push('<div class="ct-group-card" data-collab-project="' + esc(p.key) + '">'
        + '<div class="ct-group-head"><span class="ct-gid">' + esc(b.group_id) + '</span><span class="tag-pill">工程 ' + esc(p.code) + '</span>'
        + '<span class="tag-pill">' + members.length + ' 个成员</span>' + stPill + '<div class="collab-acts">' + acts + '</div></div>'
        + '<div class="ct-chip-row">' + chips + '</div></div>');
    } else {
      const avail = (p.sites || []).filter(s => !collabMemberBlock(s, collabDefaultGroupId(p.code))).length;
      if (avail >= 2) readyProjects += 1;
    }
  });
  const choices = collabBrokerChoices(collabFleet || []);
  let runningBrokers = 0;
  let anyFw = '';
  const brokerRows = choices.map(c => {
    const s = c.server;
    const b = s.broker || {};
    if (b.running) runningBrokers += 1;
    if (!anyFw && b.firewall && b.firewall.command) anyFw = String(b.firewall.command);
    const label = s.name || collabHost(s.origin) || '当前面板';
    const st = b.running ? collabPill('ok', '在跑 :' + (b.port || 1883)) : (c.selectable ? collabPill('off', '已装 · 未启动') : collabPill('dis', c.reason || '不可用'));
    return '<div class="ct-define-row"><span>' + esc(label) + '</span><span>' + st + '</span></div>';
  }).join('') || '<p class="card-note ct-foot-note">还没有读到支持 broker.v1 的服务器。</p>';
  const brokerFw = anyFw
    ? '<div class="ct-pad"><label class="collab-fw">放行入站端口命令<textarea readonly rows="2">' + esc(anyFw) + '</textarea></label>' + collabBtn('copy-fw', '复制命令', 'btn-sm', false, '') + '</div>'
    : '';
  const rows = collabProjects.map(p => {
    const names = p.sites.map(s => s.serverName + ' / ' + (s.site || '默认站点')).join('、');
    let group = '还没有组';
    let acts = collabBtn('open-wizard', '组网', 'btn-sm', false, '');
    if (p.group && p.group.buckets.length) {
      const b = p.group.buckets[0];
      group = b.group_id + ' · ' + ((b.latest.members || []).length) + ' 个成员';
      if (p.inconsistent) group += ' · 组定义不一致';
      acts = collabBtn('open-status', '查看', 'btn-sm', false, '')
        + collabBtn('open-edit', '改分库', 'btn-sm', false, '')
        + collabBtn('open-add', '加成员', 'btn-sm', false, '');
    } else if (p.sites.length < 2) {
      group = '只有 ' + p.sites.length + ' 个站点，至少要 2 个';
      acts = collabBtn('open-wizard', '组网', 'btn-sm', true, group);
    } else {
      const readyN = p.sites.filter(s => !collabMemberBlock(s, collabDefaultGroupId(p.code))).length;
      group = readyN >= 2 ? ('可以组网（' + readyN + ' 个站点可用）') : ('仅 ' + readyN + ' 个站点可勾');
      if (readyN < 2) acts = collabBtn('open-wizard', '组网', 'btn-sm', true, group);
    }
    return '<tr data-collab-project="' + esc(p.key) + '"><td class="cell-mono">' + esc(p.code) + '</td><td>' + esc(String(p.sites.length)) + '<div class="card-note">' + esc(names) + '</div></td><td>' + esc(group) + '</td><td class="collab-acts">' + acts + '</td></tr>';
  }).join('');
  const kpis = '<div class="ct-kpis">'
    + collabKpi(groupCount ? 'ok' : '', '协同组', String(groupCount), '个', groupCount ? '点击查看进入组状态与拓扑实况' : '还没有建立协同组')
    + collabKpi('', '可组网工程', String(readyProjects), '个', '同代号至少 2 个站点可用')
    + collabKpi(runningBrokers ? 'ok' : '', 'broker 主机', String(runningBrokers), '台在跑', choices.length + ' 台服务器支持 broker.v1')
    + collabKpi('', '工程总数', String(collabProjects.length), '个', '按工程代号自动归并')
    + '</div>';
  const groupSec = groupCards.length
    ? '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">协同组</h3></div><div class="ct-group-list">' + groupCards.join('') + '</div></section>'
    : '';
  return '<div class="ct-page">' + kpis + guideHtml
    + '<div class="ct-main"><div class="collab-stack">' + groupSec
    + '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">可组网的工程</h3></div>'
    + '<div class="table-scroll"><table class="data-table"><thead><tr><th>工程代号</th><th>站点</th><th>组</th><th>操作</th></tr></thead><tbody>' + rows + '</tbody></table></div></section></div>'
    + '<div class="ct-side"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">broker 主机</h3></div>' + brokerRows + brokerFw + '</section>'
    + '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">怎么同步</h3></div><p class="card-note ct-foot-note">每个成员勾选自己的自有库（可写），其余成员自动订阅并在收到通知后直接拉取 CBA 增量包落盘。</p></section></div></div></div>';
}
function collabBrokerCardHtml() {
  const choices = collabBrokerChoices(collabFleet || []);
  const gid = collabIntendGroupId();
  const conflict = collabGroupIdConflict(gid, collabDraft && collabDraft.project_code, collabAllGroups());
  if (collabDraft && !collabDraft.brokerOrigin) {
    const firstOk = choices.find(c => c.selectable);
    if (firstOk && firstOk.server) collabDraft.brokerOrigin = firstOk.server.origin;
  }
  let radios = choices.map(c => {
    const s = c.server;
    const on = collabDraft && collabDraft.brokerOrigin === s.origin;
    const name = s.name || collabHost(s.origin) || '当前面板';
    const b = s.broker || {};
    const pill = b.running
      ? collabPill('ok', '在跑 :' + (b.port || 1883))
      : (c.selectable ? collabPill('off', '已装 · 未启动') : collabPill('dis', c.reason || '不可用'));
    if (on) {
      return '<label class="ct-radio-row ct-radio-row-on"><input type="radio" name="collab-broker" data-collab-field="broker" value="' + esc(s.origin) + '" checked' + (c.selectable ? '' : ' disabled') + '><span class="ct-radio-name">' + esc(name) + '</span>' + pill + '</label>';
    }
    return '<label class="ct-radio-row"><input type="radio" name="collab-broker" data-collab-field="broker" value="' + esc(s.origin) + '"' + (c.selectable ? '' : ' disabled') + '><span class="ct-radio-name">' + esc(name) + '</span>' + pill + '</label>';
  }).join('');
  if (!radios) radios = '<p class="card-note">没有服务器报 broker.v1。面板服务版本较旧，或还没读到。</p>';
  const port = (collabDraft && collabDraft.brokerPort) || 1883;
  const fw = collabFirewallText();
  const msg = conflict.conflict ? '组标识和工程「' + conflict.project_code + '」的组撞了' : '';
  return '<div class="collab-stack"><div class="ct-radio-list">' + radios + '</div>'
    + '<div class="ct-field-grid2"><label class="ct-field"><span>组标识 (group_id)</span><input type="text" data-collab-field="group-id" value="' + esc(gid) + '"' + (collabDraft && collabDraft.mode === 'add' ? ' readonly' : '') + '></label>'
    + '<label class="ct-field"><span>监听端口</span><input type="number" min="1" max="65535" data-collab-field="port" value="' + esc(port) + '"></label></div>'
    + '<p class="field-msg' + (msg ? ' err' : '') + '" data-collab-broker-msg>' + esc(msg) + '</p>'
    + (fw ? '<div class="collab-fw"><div class="ct-fw-head"><span>防火墙命令（在 Broker 服务器放行端口）</span>' + collabBtn('copy-fw', '复制命令', 'btn-sm', false, '') + '</div><textarea readonly rows="2">' + esc(fw) + '</textarea></div>' : '')
    + '</div>';
}
function collabMembersHtml() {
  const gid = collabIntendGroupId();
  const list = (collabDraft && collabDraft.members) || [];
  const pickedCount = list.filter(m => m.picked).length;
  const rows = list.map(m => {
    const block = m.locked ? '' : collabMemberBlock(m, gid);
    const off = !!block || !!m.locked;
    const why = block || (m.locked ? '已在这组里' : '支持异地协同');
    return '<tr><td class="col-check"><input type="checkbox" data-collab-field="pick" data-member="' + esc(collabMemberKey(m)) + '"' + (m.picked ? ' checked' : '') + (off ? ' disabled' : '') + ' aria-label="选择 ' + esc(m.site || m.serverName) + '"></td>'
      + '<td><b>' + esc(m.serverName) + '</b></td><td class="cell-mono">' + esc(m.site || '默认站点') + '</td><td>' + collabBackendPill(m.backend) + '</td>'
      + '<td>' + (why ? '<span class="card-note">' + esc(why) + '</span>' : '') + '</td></tr>';
  }).join('');
  const bName = collabServerNameOf(collabDraft && collabDraft.brokerOrigin) || '未选';
  return '<div class="ct-page">' + collabStepsHtml()
    + '<div class="ct-main"><div class="collab-stack"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">选成员</h3><span data-collab-picked-badge>' + collabPill(pickedCount >= 2 ? 'ok' : 'warn', '已勾 ' + pickedCount + ' 个成员') + '</span></div>'
    + '<div class="table-scroll"><table class="data-table"><thead><tr><th class="col-check"></th><th>服务器</th><th>站点</th><th>后端状态</th><th>协同能力说明</th></tr></thead><tbody>' + rows + '</tbody></table></div>'
    + '<p class="card-note ct-foot-note" data-collab-picked-foot>✓ 已勾选成员的后端版本一致 · Broker 主机：<b>' + esc(bName) + '</b> · 下一步配置各站分库号与地址</p></section></div>'
    + '<div class="ct-side"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">broker 主机与组标识</h3></div><div class="ct-pad">' + collabBrokerCardHtml() + '</div></section></div></div></div>';
}
function collabPatchMembersMeta() {
  const root = byId('collab-body');
  if (!root || !collabDraft) return;
  const pickedCount = (collabDraft.members || []).filter(m => m.picked).length;
  const badgeEl = root.querySelector('[data-collab-picked-badge]');
  if (badgeEl) collabSetHtml(badgeEl, collabPill(pickedCount >= 2 ? 'ok' : 'warn', '已勾 ' + pickedCount + ' 个成员'));
  const bName = collabServerNameOf(collabDraft.brokerOrigin) || '未选';
  const footEl = root.querySelector('[data-collab-picked-foot]');
  if (footEl) collabSetHtml(footEl, '✓ 已勾选成员的后端版本一致 · Broker 主机：<b>' + esc(bName) + '</b> · 下一步配置各站分库号与地址');
  root.querySelectorAll('[data-collab-field="broker"]').forEach(r => {
    const lbl = r.closest ? r.closest('.ct-radio-row') : null;
    if (lbl) lbl.classList.toggle('ct-radio-row-on', !!r.checked);
  });
}
function collabBrokerHtml() {
  return '<div class="ct-page">' + collabStepsHtml() + collabBrokerCardHtml() + '</div>';
}
function collabFirewallText() {
  const origin = collabDraft && collabDraft.brokerOrigin;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) {
    if (fleet[i] && (!origin || fleet[i].origin === origin) && fleet[i].broker && fleet[i].broker.firewall) return String(fleet[i].broker.firewall.command || '');
  }
  return '';
}
function collabDbsHtml(m) {
  if (!m || m.dbnums == null) return '<span class="card-note">正在读取设计库…</span>';
  if (m.dbnumsErr) return '<span class="field-msg err">' + esc(m.dbnumsErr) + '</span> ' + collabBtn('reload-dbs', '再读一次', 'btn-sm', false, '');
  if (!m.dbnums.length) return '<span class="card-note">这个站点没有设计库，可以只收不发。</span>';
  const have = new Set(collabDbList(m.location_dbs));
  return '<div class="ct-dbs-head">自有设计库（只勾选由本站写入的库；不勾表示只接收对端库）：</div><div class="collab-dbs">' + m.dbnums.map(d => {
    const n = Number(d.dbnum);
    const label = String(n) + (d.name ? ' ' + d.name : '');
    const checked = have.has(n);
    if (checked) {
      return '<label class="ct-db-pill ct-db-pill-on"><input type="checkbox" data-collab-db="' + esc(n) + '" data-member="' + esc(collabMemberKey(m)) + '" value="' + esc(n) + '" checked><span>' + esc(label) + '</span></label>';
    }
    return '<label class="ct-db-pill"><input type="checkbox" data-collab-db="' + esc(n) + '" data-member="' + esc(collabMemberKey(m)) + '" value="' + esc(n) + '"><span>' + esc(label) + '</span></label>';
  }).join('') + '</div>';
}
// 按 S17 展示全部 6 类前置校验项，通过标绿、未过标红并写出原因
function collabAssignCheckBoxHtml() {
  const plan = collabPlanFromDraft();
  const check = validateCollabPlan(plan);
  const byRule = {};
  for (let i = 0; i < check.errors.length; i++) {
    const e = check.errors[i];
    if (!byRule[e.rule]) byRule[e.rule] = [];
    byRule[e.rule].push(e.message);
  }
  const rules = [
    { label: '组标识与成员人数', errs: (byRule.group_id || []).concat(byRule.member_count || []) },
    { label: '成员 location 唯一且合法', errs: (byRule.location || []).concat(byRule.location_dup || []) },
    { label: '自有库两两不重叠', errs: (byRule.db_overlap || []).concat(byRule.db_dup || []).concat(byRule.db_range || []) },
    { label: '至少一个成员有自有库', errs: byRule.no_owned || [] },
    { label: '成员工程代号一致', errs: byRule.code_mismatch || [] },
    { label: '中继与对外下载地址合法', errs: (byRule.broker_host || []).concat(byRule.advertise_bad || []).concat(byRule.advertise_dup || []) }
  ];
  const badge = check.ok ? collabPill('ok', '全部通过') : collabPill('bad', check.errors.length + ' 项没过');
  const items = rules.map(r => {
    if (r.errs.length) {
      return '<li>' + collabPill('bad', '不过') + ' <b>' + esc(r.label) + '</b>：' + esc(r.errs.join('；')) + '</li>';
    }
    return '<li>' + collabPill('ok', '通过') + ' ' + esc(r.label) + '</li>';
  }).join('');
  return '<div class="ct-card-head"><h3 class="ct-card-title">前置校验</h3>' + badge + '</div><ul class="collab-check">' + items + '</ul>';
}
// 计算单个成员在 S17 卡片内的局部错误提示（如自有库重叠）
function collabMemberIssueText(memberIdx, check) {
  const errs = (check && check.errors) || [];
  const msgs = [];
  for (let i = 0; i < errs.length; i++) {
    const e = errs[i];
    if (e.index === memberIdx || e.a === memberIdx || e.b === memberIdx) msgs.push(e.message);
  }
  return msgs.join('；');
}
function collabAssignHtml() {
  const bOrigin = collabCodeKey(collabDraft && collabDraft.brokerOrigin);
  const plan = collabPlanFromDraft();
  const check = validateCollabPlan(plan);
  const pickedList = ((collabDraft && collabDraft.members) || []).filter(m => m.picked);
  const cards = pickedList.map((m, idx) => {
    const key = collabMemberKey(m);
    const onBroker = bOrigin && collabCodeKey(m.origin) === bOrigin;
    const issue = collabMemberIssueText(idx, check);
    return '<section class="ct-card"><div class="ct-card-head"><div class="ct-top-left"><h3 class="ct-card-title">' + esc(m.serverName) + ' · ' + esc(m.site || '默认站点') + '</h3>'
      + (onBroker ? '<span class="tag-pill">broker 在这台</span>' : '')
      + '</div><span data-collab-member-badge="' + esc(key) + '">' + (issue ? collabPill('bad', '需修正') : collabPill('ok', '配置就绪')) + '</span></div>'
      + '<div class="ct-pad"><div class="ct-field-grid3">'
      + '<label class="ct-field"><span>站点标识 (location)</span><input type="text" data-collab-field="location" data-member="' + esc(key) + '" value="' + esc(m.location || '') + '"></label>'
      + '<label class="ct-field"><span>连接中继的主机</span><input type="text" data-collab-field="broker-host" data-member="' + esc(key) + '" value="' + esc(m.broker_host || '') + '"></label>'
      + '<label class="ct-field"><span>对外下载地址</span><input type="text" data-collab-field="advertise" data-member="' + esc(key) + '" value="' + esc(m.advertise_base || '') + '"></label></div>'
      + '<div data-collab-dbs="' + esc(key) + '">' + collabDbsHtml(m) + '</div>'
      + '<p class="field-msg' + (issue ? ' err' : '') + '" data-collab-member-err="' + esc(key) + '">' + esc(issue) + '</p></div></section>';
  }).join('');
  return '<div class="ct-page">' + collabStepsHtml()
    + '<div class="ct-main"><div class="collab-stack">' + cards + '</div>'
    + '<div class="ct-side"><section class="ct-card" data-collab-assign-check>' + collabAssignCheckBoxHtml() + '</section>'
    + '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">将组成的网</h3></div>'
    + '<div class="ct-topo"><div data-collab-assign-topo class="ct-host"></div></div>'
    + '<p class="card-note ct-foot-note">改库号或地址后实时更新拓扑预览。</p></section></div></div></div>';
}
function collabCheckHtml() {
  return '<div class="ct-page">' + collabStepsHtml() + '<section class="ct-card">' + collabAssignCheckBoxHtml() + '</section></div>';
}
function collabPrecheckHtml() {
  const rows = (collabPrecheckRows && collabPrecheckRows.rows) || [];
  const gid = collabIntendGroupId();
  const keyCard = '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">密钥</h3>'
    + (collabSecrets ? collabPill('ok', '已生成') : collabPill('warn', '未生成')) + '</div>'
    + '<div class="ct-define-row"><span>共享密钥（64 位十六进制）</span><span class="cell-mono">••••••••••••••••</span></div>'
    + '<div class="ct-define-row"><span>broker 口令（48 位 · 账号 ' + esc(collabUsername(gid)) + '）</span><span class="cell-mono">••••••••••••</span></div>'
    + '<p class="card-note ct-foot-note">口令和共享密钥经这台面板下发，和访问令牌一样是明文，只留在这次打开的页面里。页面上不显示这两段值。</p></section>';
  if (!rows.length) {
    return '<div class="ct-page">' + collabStepsHtml() + '<div class="collab-stack">' + keyCard + '<p class="empty-cell">正在预检…</p></div></div>';
  }
  const passCount = rows.filter(r => r.ok).length;
  const body = rows.map(r => {
    const who = r.kind === 'broker' ? '中继' : collabMemberLabel(r.member);
    return '<tr><td><b>' + esc(who) + '</b></td><td>' + collabPill(r.ok ? 'ok' : 'bad', r.ok ? '通过' : '没过') + '</td><td>' + esc(r.message || '') + '</td></tr>';
  }).join('');
  const fw = collabFirewallText();
  const sideCard = '<div class="ct-side"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">下发步骤</h3></div>'
    + '<div class="ct-pad"><ol class="ct-op-steps"><li>在 broker 创建或更新账号 ' + esc(collabUsername(gid)) + ' 并启动</li>'
    + '<li>并发向各成员写配置、写组定义、测 broker、激活</li>'
    + '<li>轮询等待全组连通与对端收敛（最多 120 秒）</li></ol></div></section>'
    + (fw ? '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">需放行的端口</h3>' + collabBtn('copy-fw', '复制命令', 'btn-sm', false, '') + '</div><div class="ct-pad"><div class="collab-fw"><textarea readonly rows="2">' + esc(fw) + '</textarea></div></div></section>' : '')
    + '</div>';
  return '<div class="ct-page">' + collabStepsHtml() + '<div class="ct-main"><div class="collab-stack">' + keyCard
    + '<section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">逐台预检</h3>' + collabPill(passCount === rows.length ? 'ok' : 'bad', passCount + ' / ' + rows.length + ' 通过') + '</div>'
    + '<div class="table-scroll"><table class="data-table"><thead><tr><th>对象</th><th>结果</th><th>说明</th></tr></thead><tbody>' + body + '</tbody></table></div></section></div>'
    + sideCard + '</div></div>';
}
function collabMemberLabel(key) {
  const m = (collabDraft && collabDraftMember(key)) || (collabResult && null);
  if (m) return (m.serverName ? m.serverName + ' / ' : '') + (m.location || m.site || key);
  const planMembers = (collabDraft && collabDraft._plan && collabDraft._plan.members) || [];
  for (let i = 0; i < planMembers.length; i++) if (collabMemberKey(planMembers[i]) === key) return planMembers[i].location || planMembers[i].site || key;
  return key;
}
function collabProgressHtml() {
  const stepBar = typeof collabStepsHtml === 'function' ? collabStepsHtml() : '';
  const result = collabResult;
  if (!result && collabBusy) return stepBar + '<p class="empty-cell">' + esc(collabLive || '正在下发…') + '</p>';
  if (!result) return stepBar + '<p class="empty-cell">还没有下发</p>';
  const lines = [];
  if (result.brokerError) {
    lines.push('<tr><td>中继</td><td>' + collabPill('bad', '失败') + '</td><td>' + esc(collabOpLabel(result.brokerError.op)) + '</td><td>' + esc(result.brokerError.message) + '</td><td>' + (collabSecrets ? collabBtn('retry-broker', '重试中继', 'btn-sm', collabBusy, '') : collabBtn('rotate', '轮换并重试', 'btn-sm', collabBusy, '')) + '</td></tr>');
  } else {
    lines.push('<tr><td>中继</td><td>' + collabPill('ok', '完成') + '</td><td>启动中继</td><td>账号与进程已就绪</td><td></td></tr>');
  }
  const members = (collabDraft && collabDraft._plan && collabDraft._plan.members) || [];
  const pipeOps = ['config', 'group', 'test-broker', 'activate'];
  members.forEach(m => {
    const key = collabMemberKey(m);
    const info = (result.members || {})[key] || { ok: true, message: '' };
    const mSteps = (result.steps || []).filter(s => s.member === key);
    const last = mSteps.slice(-1)[0];
    const activated = !!(result.activated_at && result.activated_at[key]);
    const word = info.ok ? (last ? '完成' : (activated ? '已激活' : '未开始')) : '失败';
    const cls = info.ok ? ((last || activated) ? 'ok' : 'dis') : 'bad';
    const stepLabel = last ? collabOpLabel(last.op) : (activated ? collabOpLabel('activate') : '—');
    const pipePills = pipeOps.map(op => {
      const done = mSteps.some(s => s.op === op && s.ok !== false) || (op === 'activate' && activated && info.ok);
      const failed = !info.ok && info.failedOp === op;
      if (failed) return '<span class="ct-step ct-step-bad">' + esc(collabOpLabel(op)) + '</span>';
      if (done) return '<span class="ct-step ct-step-done">' + esc(collabOpLabel(op)) + '</span>';
      return '<span class="ct-step">' + esc(collabOpLabel(op)) + '</span>';
    }).join('');
    const retry = !info.ok ? (collabSecrets ? collabBtn('retry-member', '重试这一台', 'btn-sm', collabBusy, '') : collabBtn('rotate', '轮换并重试', 'btn-sm', collabBusy, '')) : '';
    const errBox = !info.ok && info.message
      ? '<div class="ct-op-bad">' + esc(info.message) + '</div>'
      : '';
    lines.push('<tr data-member="' + esc(key) + '"><td>' + esc(m.location || m.site) + '</td><td>' + collabPill(cls, word) + '</td><td>' + esc(stepLabel) + '<div class="ct-steps">' + pipePills + '</div></td><td>' + (errBox || esc(info.message || '正常')) + '</td><td>' + retry + '</td></tr>');
  });
  let extra = '';
  if (collabConverge && !collabConverge.ok) extra = '<div class="collab-banner collab-banner-warn">120 秒内还没收敛。' + esc((collabConverge.reasons || []).join('；')) + '</div>';
  else if (collabConverge && collabConverge.ok) extra = '<div class="collab-banner">各成员的两条连接都已连上，对端也齐了。</div>';
  const doctors = (collabSnap && collabSnap.doctors) || [];
  if (doctors.length) extra += '<ul class="collab-check">' + doctors.map(d => '<li>' + collabPill(d.status === 'fail' ? 'bad' : 'warn', d.status) + ' ' + esc((d.location || '') + ' ' + (d.message || d.id || '')) + '</li>').join('') + '</ul>';
  const snapRows = (collabSnap && collabSnap.rows) || [];
  const eviRows = snapRows.map(r => {
    const st = r && r.status;
    const up = !!(st && st.publisher && st.publisher.state === 'connected' && st.subscriber && st.subscriber.state === 'connected');
    const peerN = r && r.peers && r.peers.total != null ? r.peers.total : 0;
    return '<div class="ct-define-row"><span>' + esc((r && r.location) || '') + '</span><span>' + (up ? ('已连上 · 对端 ' + peerN) : '未连上') + '</span></div>';
  }).join('') || '<p class="card-note ct-foot-note">正在等待收敛快照…</p>';
  return '<div class="ct-page">' + stepBar + extra
    + '<div class="ct-main"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">逐个进度</h3></div>'
    + '<div class="table-scroll"><table class="data-table"><thead><tr><th>成员</th><th>结果</th><th>步骤</th><th>说明</th><th></th></tr></thead><tbody>' + lines.join('') + '</tbody></table></div></section>'
    + '<div class="ct-side"><section class="ct-card"><div class="ct-card-head"><h3 class="ct-card-title">收敛与证据</h3></div>' + eviRows
    + '<p class="card-note ct-foot-note">刷新页面会丢失本页内存里的临时密钥，之后重试需走全组轮换。</p></section></div></div></div>';
}
function collabSetHtml(el, html) {
  if (!el || el._h === html) return;
  el._h = html;
  el.innerHTML = html;
}
function collabSetView(view) {
  collabViewMode = view === 'topo' ? 'topo' : 'list';
  try { localStorage.setItem('aios_collab_status_view', collabViewMode); } catch (_) {}
  renderCollab();
}
function collabServerNameOf(origin) {
  const fleet = collabFleet || [];
  const key = collabCodeKey(origin);
  for (let i = 0; i < fleet.length; i++) {
    if (fleet[i] && key && collabCodeKey(fleet[i].origin) === key) return fleet[i].name || collabHost(origin);
  }
  return collabHost(origin);
}
function collabStatusEntries(open) {
  if (!open) return [];
  const latest = open.bucket.latest || {};
  const sites = (open.project && open.project.sites) || [];
  const rows = (collabSnap && collabSnap.rows) || [];
  return (latest.members || []).map(member => {
    const site = sites.find(s => collabSameMember(s, member));
    const key = site ? collabMemberKey(site) : collabMemberKey({ origin: member.server, site: member.site });
    let snap = null;
    for (let i = 0; i < rows.length; i++) {
      if (rows[i].key === key || rows[i].location === member.location) { snap = rows[i]; break; }
    }
    return { member: member, site: site || null, key: key, snap: snap || {} };
  });
}
function collabLinkUp(snap) {
  const st = snap && snap.status;
  if (!st) return false;
  return st.publisher && st.publisher.state === 'connected' && st.subscriber && st.subscriber.state === 'connected';
}
function collabAllQuiet(entries) {
  let known = 0;
  for (let i = 0; i < entries.length; i++) {
    const st = entries[i].snap && entries[i].snap.status;
    if (!st) continue;
    known += 1;
    if (st.active || st.intent === 'active') return false;
  }
  return known > 0;
}
function collabDeadItems(snap) {
  const box = snap && snap.inbox;
  const items = !box ? [] : (Array.isArray(box) ? box : (box.items || []));
  const out = [];
  for (let i = 0; i < items.length; i++) if (items[i] && items[i].state === 'dead') out.push(items[i]);
  return out;
}
function collabDeadCount(entry) {
  const box = entry.snap && entry.snap.status && entry.snap.status.inbox;
  if (box && box.dead != null) return Number(box.dead) || 0;
  return collabDeadItems(entry.snap).length;
}
function collabInboxTotals(entries) {
  let pending = 0;
  let dead = 0;
  let done = 0;
  for (let i = 0; i < entries.length; i++) {
    const box = entries[i].snap && entries[i].snap.status && entries[i].snap.status.inbox;
    if (!box) continue;
    pending += (Number(box.pending) || 0) + (Number(box.running) || 0) + (Number(box.retrying) || 0);
    dead += Number(box.dead) || 0;
    done += Number(box.done) || 0;
  }
  return { pending: pending, dead: dead, done: done };
}
function collabLagTotals(entries) {
  let behind = 0;
  let maxLag = null;
  let numeric = false;
  for (let i = 0; i < entries.length; i++) {
    const sum = collabLagSummary(entries[i].snap && entries[i].snap.peers);
    behind += sum.behind;
    if (sum.maxLag != null) {
      numeric = true;
      if (maxLag == null || sum.maxLag > maxLag) maxLag = sum.maxLag;
    }
  }
  return { behind: behind, maxLag: numeric ? maxLag : (behind > 0 ? null : 0) };
}
function collabClock(s) {
  const t = parseTs(s);
  if (isNaN(t)) return '—';
  return fmtClock(t);
}
function collabInboxWord(it) {
  const state = it && it.state;
  if (state === 'dead') return { cls: 'bad', text: '死信' };
  if (state === 'done' && it.last_status === 'skipped') return { cls: 'off', text: '已跳过' };
  if (state === 'done') return { cls: 'ok', text: '已落盘' };
  if (state === 'running') return { cls: 'warn', text: '传输中' };
  if (state === 'pending') return { cls: 'warn', text: '待处理' };
  if (state === 'superseded') return { cls: 'off', text: '已取代' };
  return { cls: 'off', text: state || '未知' };
}
function collabKpi(tone, label, value, unit, foot) {
  const inner = '<div class="ct-kpi-label">' + esc(label) + '</div><div class="ct-kpi-val">' + esc(String(value))
    + (unit ? '<span class="ct-kpi-unit">' + esc(unit) + '</span>' : '') + '</div><div class="ct-kpi-foot">' + esc(foot) + '</div>';
  if (tone === 'bad') return '<section class="ct-kpi ct-kpi-bad">' + inner + '</section>';
  if (tone === 'warn') return '<section class="ct-kpi ct-kpi-warn">' + inner + '</section>';
  if (tone === 'ok') return '<section class="ct-kpi ct-kpi-ok">' + inner + '</section>';
  return '<section class="ct-kpi">' + inner + '</section>';
}
function collabStatusTopHtml(open, entries) {
  const latest = open.bucket.latest || {};
  const n = entries.length;
  let up = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) up += 1;
  let connCls = 'off';
  let connText = '读取中';
  if (collabSnap && n && up === n) { connCls = 'ok'; connText = '全部连通'; }
  else if (collabSnap && up > 0) { connCls = 'warn'; connText = '部分连通'; }
  else if (collabSnap) { connCls = 'bad'; connText = '未连通'; }
  const stamp = collabSnap && collabSnap.at ? ('更新于 ' + fmtClock(collabSnap.at) + ' · 每 10 秒') : '还没刷新';
  const dis = collabBusy ? ' aria-disabled="true"' : '';
  const runBtn = collabAllQuiet(entries)
    ? '<button type="button" class="btn-sm" data-collab-act="start"' + dis + '>' + icon('play') + '启动全组</button>'
    : '<button type="button" class="btn-sm" data-collab-act="stop"' + dis + '>' + icon('square') + '停止全组</button>';
  return '<div class="ct-top"><div class="ct-top-left">'
    + '<button type="button" class="btn-sm" data-collab-act="back-list">返回</button>'
    + '<span class="ct-gid">' + esc(latest.group_id || open.bucket.group_id || '') + '</span>'
    + '<span class="tag-pill">工程 ' + esc(latest.project_code || '') + '</span>'
    + '<span class="tag-pill">' + n + ' 个成员</span>'
    + collabPill(connCls, connText)
    + '<span class="card-note">' + esc(stamp) + '</span>'
    + '</div><div class="ct-top-actions">'
    + '<button type="button" class="btn-sm" data-collab-act="push"' + dis + '>' + icon('upload') + '推送</button>'
    + '<button type="button" class="btn-sm" data-collab-act="pull"' + dis + '>' + icon('down') + '拉齐</button>'
    + runBtn
    + '<button type="button" class="btn-sm" data-collab-act="add"' + dis + '>' + icon('plus') + '加成员…</button>'
    + '<button type="button" class="btn-sm" data-collab-act="edit"' + dis + '>改分库 / 地址…</button>'
    + '<button type="button" class="btn-sm" data-collab-act="rotate"' + dis + '>' + icon('key') + '轮换密钥…</button>'
    + '<button type="button" class="danger btn-sm" data-collab-act="dissolve"' + dis + '>解散组…</button>'
    + '</div></div>';
}
function collabKpisHtml(open, entries) {
  const n = entries.length;
  let up = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) up += 1;
  const lag = collabLagTotals(entries);
  const box = collabInboxTotals(entries);
  const latest = open.bucket.latest || {};
  const b = latest.broker || {};
  const st = collabSnap && collabSnap.broker;
  const port = b.port || (st && st.port) || 1883;
  const host = b.host || collabHost(b.server) || '';
  const user = b.username || collabUsername(latest.group_id);
  const max = lag.maxLag == null ? '—' : String(lag.maxLag);
  const connTone = collabSnap && n && up === n ? 'ok' : (collabSnap && up === 0 ? 'bad' : (up ? 'warn' : ''));
  const inVal = box.dead > 0 ? String(box.dead) : String(box.pending);
  const inUnit = box.dead > 0 ? '条死信' : '待处理';
  const brokerVal = st ? (st.running ? '在跑' : '没在跑') : '—';
  const brokerFoot = [host && (host + ':' + port), user, st && st.version].filter(Boolean).join(' · ') || '—';
  return '<div class="ct-kpis">'
    + collabKpi(connTone, '连通', up + ' / ' + n, '个成员', up === n && n ? '发布与订阅都已连上' : '发布与订阅')
    + collabKpi(lag.behind > 0 ? 'warn' : '', '对端滞后', String(lag.behind), '个库', '最大滞后 ' + max + ' 个会话')
    + collabKpi(box.dead > 0 ? 'bad' : '', '收件箱', inVal, inUnit, '待处理 ' + box.pending + ' · 死信 ' + box.dead + ' · 已完成 ' + box.done)
    + collabKpi(st ? (st.running ? 'ok' : 'bad') : '', 'broker', brokerVal, '', brokerFoot)
    + '</div>';
}
function collabMemberHeadHtml() {
  const listOn = collabViewMode !== 'topo';
  const listBtn = listOn
    ? '<button type="button" class="seg-btn active" data-collab-act="view-list" aria-pressed="true">列表</button>'
    : '<button type="button" class="seg-btn" data-collab-act="view-list" aria-pressed="false">列表</button>';
  const topoBtn = listOn
    ? '<button type="button" class="seg-btn" data-collab-act="view-topo" aria-pressed="false">拓扑</button>'
    : '<button type="button" class="seg-btn active" data-collab-act="view-topo" aria-pressed="true">拓扑</button>';
  return '<div class="ct-card-head"><h3 class="ct-card-title">成员</h3><div class="seg-tabs" role="group" aria-label="成员视图">' + listBtn + topoBtn + '</div></div>';
}
function collabPreviewWord(entry) {
  if (collabDoctor && collabDoctor.key === entry.key && !collabDoctor.loading) {
    if (collabDoctor.error) return { cls: 'bad', text: '预检失败' };
    const checks = collabDoctor.checks || [];
    const fail = checks.filter(c => c.status === 'fail').length;
    const warn = checks.filter(c => c.status === 'warn').length;
    if (!fail && !warn) return { cls: 'ok', text: checks.length + ' 项通过' };
    const bits = [];
    if (fail) bits.push(fail + ' 项失败');
    if (warn) bits.push(warn + ' 项提醒');
    return { cls: fail ? 'bad' : 'warn', text: bits.join(' · ') };
  }
  const deadN = collabDeadCount(entry);
  if (deadN) return { cls: 'bad', text: '死信 ' + deadN };
  const relay = collabRelayWord(entry.snap && entry.snap.status);
  if (relay.cls === 'ok') return { cls: 'ok', text: '在跑' };
  return { cls: relay.cls, text: relay.text };
}
function collabExpandHtml(entry) {
  const dead = collabDeadItems(entry.snap);
  const deadN = collabDeadCount(entry);
  let html = '';
  if (deadN) {
    const errs = [];
    const froms = [];
    for (let i = 0; i < dead.length; i++) {
      const it = dead[i];
      const src = it.location || it.from || '';
      if (src && froms.indexOf(src) < 0) froms.push(src);
      const db = it.dbnum != null ? ('库 ' + it.dbnum) : (it.file_name || '一条');
      errs.push(db + '：' + (it.last_error || '死信') + (it.declared_sesno != null ? ('，会话 ' + it.declared_sesno) : ''));
    }
    let push = '';
    for (let i = 0; i < froms.length && i < 3; i++) {
      push += '<button type="button" class="btn-sm" data-collab-act="push-loc" data-loc="' + esc(froms[i]) + '">让 ' + esc(froms[i]) + ' 推送</button>';
    }
    const more = deadN > dead.length ? (' 还有 ' + (deadN - dead.length) + ' 条没出现在最近 15 条里。') : '';
    html += '<div class="ct-dead"><div class="ct-dead-text">' + esc('收件箱有 ' + deadN + ' 条死信。' + errs.join('；') + more) + '</div>' + push + '</div>';
  }
  if (collabDoctor && collabDoctor.key === entry.key) html += collabDoctorHtml();
  else html += '<p class="card-note">点「重新预检」看这一台的检查项。</p>';
  const retryOff = dead.length ? '' : ' aria-disabled="true"';
  html += '<div class="ct-detail-acts">'
    + '<button type="button" class="primary btn-sm" data-collab-act="retry-member-dead" data-member="' + esc(entry.key) + '"' + retryOff + '>重试死信</button>'
    + '<button type="button" class="btn-sm" data-collab-act="doctor" data-member="' + esc(entry.key) + '">重新预检</button>'
    + '<button type="button" class="danger btn-sm" data-collab-act="remove" data-member="' + esc(entry.key) + '">移出这个成员…</button>'
    + '</div>';
  return html;
}
function collabStatusListHtml(entries) {
  if (!entries.length) return '<p class="empty-cell">这组还没有成员。</p>';
  const rows = [];
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const m = entry.member;
    const where = (entry.site && entry.site.serverName) || collabServerNameOf(m.server) || '';
    const relay = collabRelayWord(entry.snap && entry.snap.status);
    const pub = collabConnWord(entry.snap && entry.snap.status && entry.snap.status.publisher);
    const sub = collabConnWord(entry.snap && entry.snap.status && entry.snap.status.subscriber);
    const preview = collabPreviewWord(entry);
    const deadN = collabDeadCount(entry);
    const open = collabMemberOpen === entry.key;
    const dbs = (m.location_dbs || []).join(' ');
    const chev = open
      ? '<button type="button" class="icon-btn sm" data-collab-act="member-open" data-member="' + esc(entry.key) + '" aria-label="收起"><span class="ct-chev ct-chev-on">' + icon('down') + '</span></button>'
      : '<button type="button" class="icon-btn sm" data-collab-act="member-open" data-member="' + esc(entry.key) + '" aria-label="展开"><span class="ct-chev">' + icon('down') + '</span></button>';
    rows.push('<tr class="ct-row" data-member="' + esc(entry.key) + '" data-collab-act="member-open"><td>' + esc(where) + (m.site ? (' · ' + esc(m.site)) : '') + '<div class="ct-member-loc">' + esc(m.location || '') + '</div></td>'
      + '<td class="cell-mono">' + esc(dbs || '只收不发') + '</td>'
      + '<td>' + collabPill(relay.cls, relay.text) + '<div class="card-note">发 ' + esc(pub.text) + ' · 订 ' + esc(sub.text) + '</div></td>'
      + '<td class="num">' + esc(collabLagText(entry.snap && entry.snap.peers)) + '</td>'
      + '<td class="num">' + (deadN ? collabPill('bad', String(deadN)) : '0') + '</td>'
      + '<td>' + collabPill(preview.cls, preview.text) + '</td><td>' + chev + '</td></tr>');
    if (open) rows.push('<tr class="ct-expand" data-member="' + esc(entry.key) + '"><td colspan="7">' + collabExpandHtml(entry) + '</td></tr>');
  }
  return '<div class="table-scroll"><table class="data-table"><thead><tr><th>站点 / location</th><th>自有库</th><th>中继 / 连接</th><th>对端滞后</th><th>死信</th><th>预检</th><th></th></tr></thead><tbody>' + rows.join('') + '</tbody></table></div>'
    + '<p class="card-note ct-foot-note">滞后是我的自有库水位减去对方已收到的水位。只收不发的成员没有出站下载。</p>';
}
function collabRecentItems(entries) {
  const out = [];
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const box = entry.snap && entry.snap.inbox;
    const items = !box ? [] : (Array.isArray(box) ? box : (box.items || []));
    for (let j = 0; j < items.length; j++) {
      const it = items[j];
      if (!it) continue;
      out.push({ item: it, entry: entry, at: Date.parse(it.updated_at || it.created_at || it.msg_timestamp || '') || 0 });
    }
  }
  out.sort(function (a, b) { return b.at - a.at; });
  return out.slice(0, 15);
}
function collabRecentRow(row) {
  const it = row.item;
  const word = collabInboxWord(it);
  const from = it.location || it.from || '—';
  const to = row.entry.member.location || '—';
  const db = it.dbnum != null ? ('库 ' + it.dbnum) : (it.file_name || '');
  const ses = it.declared_sesno != null ? ('会话 ' + it.declared_sesno) : '';
  const retry = it.state === 'dead' && it.id
    ? '<button type="button" class="btn-sm" data-collab-act="retry-inbox" data-member="' + esc(row.entry.key) + '" data-inbox-id="' + esc(it.id) + '">重试</button>'
    : '';
  const meta = '<div class="ct-recent-meta">' + esc(collabClock(it.updated_at || it.created_at || it.msg_timestamp)) + '</div>';
  const route = '<div class="ct-recent-route">' + esc([db, ses].filter(Boolean).join(' ')) + '<div class="card-note">' + esc(from + ' → ' + to) + '</div></div>';
  const side = '<div class="ct-recent-meta">' + collabPill(word.cls, word.text) + retry + '</div>';
  if (it.state === 'dead') return '<div class="ct-recent-row ct-recent-row-dead">' + meta + route + side + '</div>';
  return '<div class="ct-recent-row">' + meta + route + side + '</div>';
}
function collabRecentHtml(entries) {
  const totals = collabInboxTotals(entries);
  const items = collabRecentItems(entries);
  let body = '<p class="empty-cell">最近没有同步记录</p>';
  if (!collabSnap) body = '<p class="empty-cell">正在读取…</p>';
  else if (!items.length) {
    let missing = entries.length > 0;
    for (let i = 0; i < entries.length; i++) if (entries[i].snap && entries[i].snap.inbox) missing = false;
    body = '<p class="empty-cell">' + (missing ? '没读到收件箱' : '最近没有同步记录') + '</p>';
  } else {
    const rows = [];
    for (let i = 0; i < items.length; i++) rows.push(collabRecentRow(items[i]));
    body = '<div class="ct-recent-list">' + rows.join('') + '</div>';
  }
  return '<div class="ct-card-head"><h3 class="ct-card-title">最近同步</h3></div>' + body
    + '<p class="card-note ct-foot-note">待处理 ' + totals.pending + ' · 死信 ' + totals.dead + ' · 已完成 ' + totals.done + ' · 各成员最近 15 条</p>';
}
function collabDefineHtml(open) {
  const latest = open.bucket.latest || {};
  const bad = !!(open.project.inconsistent || open.bucket.inconsistent);
  const rev = latest.rev != null ? latest.rev : open.bucket.maxRev;
  const b = latest.broker || {};
  const port = b.port || 1883;
  const host = b.host || collabHost(b.server) || '';
  const who = collabServerNameOf(b.server);
  const user = b.username || collabUsername(latest.group_id);
  const secret = collabSecrets ? '已设置，只写不回显' : '本页没有上次的密钥。轮换会重新生成，只写不回显';
  const when = latest.updated_at ? (fmtDateTime(latest.updated_at) + (latest.updated_by ? (' · ' + latest.updated_by) : '')) : '—';
  return '<div class="ct-card-head"><h3 class="ct-card-title">组定义</h3><span class="card-note">rev ' + esc(rev) + '</span>' + (bad ? collabPill('warn', '不一致') : collabPill('ok', '一致')) + '</div>'
    + '<div class="ct-define-row"><span>broker</span><span>' + esc([who, host && (host + ':' + port), user].filter(Boolean).join(' · ')) + '</span></div>'
    + '<div class="ct-define-row"><span>密钥</span><span>' + esc(secret) + '</span></div>'
    + '<div class="ct-define-row"><span>最近修改</span><span>' + esc(when) + '</span></div>'
    + '<div class="ct-define-acts"><button type="button" class="btn-sm" data-collab-act="edit">改分库 / 地址…</button><button type="button" class="btn-sm" data-collab-act="rotate">轮换密钥…</button><button type="button" class="danger btn-sm" data-collab-act="dissolve">解散组…</button></div>';
}
function collabBrokerFace(open, entries) {
  const latest = open.bucket.latest || {};
  const b = latest.broker || {};
  const st = collabSnap && collabSnap.broker;
  const port = b.port || (st && st.port) || 1883;
  const host = b.host || collabHost(b.server) || '';
  const running = !!(st && st.running);
  let links = 0;
  for (let i = 0; i < entries.length; i++) if (collabLinkUp(entries[i].snap)) links += 1;
  const bits = [];
  if (st && st.version) bits.push(String(st.version));
  bits.push(st ? (running ? '在跑' : '没在跑') : '状态未知');
  bits.push(links + ' 个连接');
  let up = '';
  if (st && st.started_at && running) {
    const t = parseTs(st.started_at);
    if (!isNaN(t)) up = '已运行 ' + fmtDur(Date.now() - t);
  }
  return {
    a: bits.join(' · '),
    b: [collabServerNameOf(b.server), host ? (host + ':' + port) : '', up].filter(Boolean).join(' · '),
    state: st ? (running ? 'ok' : 'bad') : 'idle'
  };
}
function collabTopoFaces(entries) {
  const faces = {};
  const nodeLive = (collabLiveState && collabLiveState.nodeLive) || {};
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const m = entry.member;
    const where = (entry.site && entry.site.serverName) || collabServerNameOf(m.server) || '';
    const relay = collabRelayWord(entry.snap && entry.snap.status);
    const deadN = collabDeadCount(entry);
    const dbs = (m.location_dbs || []).join(' ');
    const live = nodeLive[m.location] || {};
    let state = 'idle';
    if (deadN || relay.cls === 'bad' || live.state === 'failed') state = 'bad';
    else if (relay.cls === 'ok') state = 'ok';
    else if (relay.cls === 'warn' || relay.cls === 'off') state = 'warn';
    faces[m.location] = {
      name: (where ? where + ' · ' : '') + (m.site || ''),
      loc: m.location || '',
      dbs: dbs || '只收不发',
      meta: relay.text + (deadN ? (' · 死信 ' + deadN) : ''),
      state: state,
      liveText: live.text || '',
      liveState: live.state || 'idle',
      percent: live.percent != null ? live.percent : null,
      flash: !!live.flash,
      taskId: live.taskId || ''
    };
  }
  return faces;
}
function collabEdgeDetailHtml(edge, entries) {
  let sender = null;
  let receiver = null;
  for (let i = 0; i < entries.length; i++) {
    if (entries[i].member.location === edge.from) sender = entries[i];
    if (entries[i].member.location === edge.to) receiver = entries[i];
  }
  const title = edge.kind === 'mqtt' ? (edge.from + ' → broker') : (edge.from + ' → ' + edge.to);
  const dbs = edge.dbs && edge.dbs.length ? ('库 ' + edge.dbs.join(' ')) : '';
  const addr = sender && sender.member.advertise_base ? ('下载地址 ' + sender.member.advertise_base) : '';
  const lagBit = edge.lagCount && !(edge.reason && edge.reason.indexOf('滞后') >= 0) ? ('滞后 ' + edge.lagCount + ' 个库') : '';
  let liveBit = '';
  if (edge.kind === 'download' && collabLiveState && Array.isArray(collabLiveState.items)) {
    const subBits = [];
    for (let i = 0; i < collabLiveState.items.length; i++) {
      const it = collabLiveState.items[i];
      if (it.from !== edge.from) continue;
      for (let r = 0; r < it.receivers.length; r++) {
        const rec = it.receivers[r];
        if (rec.to !== edge.to) continue;
        if (!rec.inFlight && !it.active && rec.outcome !== 'dead' && rec.outcome !== 'retrying') continue;
        const sizeStr = collabFmtBytes(it.cba_bytes);
        const diffStr = it.diff ? ('变更 +' + it.diff.inserted + '/-' + it.diff.deleted + '/~' + it.diff.modified) : '';
        const stStr = rec.inFlight
          ? (rec.stage + (rec.percent != null ? (' ' + rec.percent + '%') : ''))
          : (rec.outcome || '已落盘');
        subBits.push([it.code, stStr, sizeStr, diffStr].filter(Boolean).join(' '));
      }
    }
    if (subBits.length) liveBit = '实况：' + subBits.join('；');
  }
  const text = esc([edge.kind === 'mqtt' ? 'MQTT 连线' : 'CBA 下载', dbs, liveBit, edge.reason || '', lagBit, addr].filter(Boolean).join(' · '));
  let acts = '';
  if (edge.kind === 'download') {
    acts += '<button type="button" class="btn-sm" data-collab-act="push-loc" data-loc="' + esc(edge.from) + '">让 ' + esc(edge.from) + ' 推送</button>';
    acts += '<button type="button" class="primary btn-sm" data-collab-act="retry-selected"' + (edge.deadCount ? '' : ' aria-disabled="true"') + '>重试死信</button>';
  } else if (sender) {
    acts += '<button type="button" class="btn-sm" data-collab-act="doctor" data-member="' + esc(sender.key) + '">重新预检</button>';
  }
  return '<div class="ct-detail-text"><b>' + esc(title) + '</b> ' + text + '</div><div class="ct-detail-acts">' + acts + '</div>';
}
function collabNodeDetailHtml(entry) {
  const m = entry.member;
  const relay = collabRelayWord(entry.snap && entry.snap.status);
  const pub = collabConnWord(entry.snap && entry.snap.status && entry.snap.status.publisher);
  const sub = collabConnWord(entry.snap && entry.snap.status && entry.snap.status.subscriber);
  const dead = collabDeadItems(entry.snap);
  const deadN = collabDeadCount(entry);
  const dbs = (m.location_dbs || []).join(' ') || '只收不发';
  const text = esc([dbs, relay.text, '发布 ' + pub.text, '订阅 ' + sub.text, '滞后 ' + collabLagText(entry.snap && entry.snap.peers), deadN ? ('死信 ' + deadN) : '', m.advertise_base ? ('下载地址 ' + m.advertise_base) : ''].filter(Boolean).join(' · '));
  const acts = '<button type="button" class="btn-sm" data-collab-act="push-loc" data-loc="' + esc(m.location) + '">让 ' + esc(m.location) + ' 推送</button>'
    + '<button type="button" class="primary btn-sm" data-collab-act="retry-member-dead" data-member="' + esc(entry.key) + '"' + (dead.length ? '' : ' aria-disabled="true"') + '>重试死信</button>'
    + '<button type="button" class="btn-sm" data-collab-act="doctor" data-member="' + esc(entry.key) + '">重新预检</button>'
    + '<button type="button" class="danger btn-sm" data-collab-act="remove" data-member="' + esc(entry.key) + '">移出这个成员…</button>';
  return '<div class="ct-detail-text"><b>' + esc(m.location || '') + '</b> ' + text + '</div><div class="ct-detail-acts">' + acts + '</div>';
}
function collabTopoDetailHtml(open, entries) {
  if (!collabTopoSel) return '';
  if (collabTopoSel.indexOf('edge:') === 0) {
    const key = collabTopoSel.slice(5);
    const edges = (collabTopoCache && collabTopoCache.edges) || [];
    let edge = null;
    for (let i = 0; i < edges.length; i++) if (edges[i].key === key) edge = edges[i];
    if (!edge) return '<div class="ct-detail-text">这条连线已经不在当前布局里。</div>';
    return collabEdgeDetailHtml(edge, entries);
  }
  if (collabTopoSel.indexOf('node:') === 0) {
    const key = collabTopoSel.slice(5);
    if (key === 'broker') {
      const face = collabBrokerFace(open, entries);
      const user = ((open.bucket.latest || {}).broker || {}).username || collabUsername(open.bucket.group_id);
      return '<div class="ct-detail-text"><b>broker</b> ' + esc([face.a, face.b, '账号 ' + user].filter(Boolean).join(' · ')) + '</div>';
    }
    let entry = null;
    for (let i = 0; i < entries.length; i++) if (entries[i].member.location === key) entry = entries[i];
    if (!entry) return '<div class="ct-detail-text">这个节点已经不在组里。</div>';
    return collabNodeDetailHtml(entry);
  }
  return '';
}
function collabPaintTopo(host, open, entries) {
  if (!host || !open) return;
  const group = open.bucket.latest || { members: [] };
  const width = host.clientWidth >= 320 ? host.clientWidth : 836;
  const layout = topoLayout(group, { width: width });
  if (layout.overflow) {
    if (host.dataset.mode !== 'overflow') {
      host.dataset.mode = 'overflow';
      host.style.height = '';
      host.innerHTML = '<p class="ct-overflow">' + esc(layout.reason) + '</p><p class="ct-overflow"><button type="button" class="btn-sm" data-collab-act="view-list">改看列表</button></p>';
    }
    collabTopoCache = { layout: layout, edges: [] };
    return;
  }
  if (host.dataset.mode !== 'canvas') {
    host.dataset.mode = 'canvas';
    host.textContent = '';
  }
  const edges = topoEdgeState(topoEdges(group, layout), (collabSnap && collabSnap.rows) || []);
  const edgeLive = (collabLiveState && collabLiveState.edgeLive) || {};
  for (let i = 0; i < edges.length; i++) {
    const elv = edgeLive[edges[i].key];
    if (!elv) continue;
    edges[i].liveState = elv.liveState || '';
    edges[i].flying = !!elv.flying;
    edges[i].flowing = !!elv.flowing;
    edges[i].liveChip = elv.chip || '';
    edges[i].concurrentCount = elv.concurrentCount || 1;
  }
  collabTopoCache = { layout: layout, edges: edges };
  const hidden = typeof document !== 'undefined' && !!document.hidden;
  topoMount(host, {
    layout: layout,
    edges: edges,
    selected: collabTopoSel,
    faces: collabTopoFaces(entries),
    broker: collabBrokerFace(open, entries),
    reducedMotion: collabReducedMotion() || hidden
  });
}
function collabStatusShellHtml() {
  return '<div class="ct-page"><div data-collab-status-top></div><div data-collab-status-banner></div><div data-collab-status-kpis></div>'
    + '<div class="ct-main"><section class="ct-card ct-members"><div data-collab-member-head></div><div data-collab-list></div>'
    + '<div data-collab-topo class="ct-topo"><div data-collab-topo-host class="ct-host"></div><div data-collab-topo-detail class="ct-detail"></div>'
    + '<div class="ct-legend"><span class="ct-swatch">MQTT 连线</span><span class="ct-swatch ct-swatch-bc">广播</span><span class="ct-swatch ct-swatch-dl">CBA 下载</span><span class="ct-swatch ct-swatch-done">刚落盘</span><span class="ct-swatch ct-swatch-bad">死信 / 失败</span></div>'
    + '<div data-collab-topo-live></div>'
    + '</div></section><div class="ct-side"><section class="ct-card" data-collab-recent></section><section class="ct-card" data-collab-define></section></div></div></div>';
}
function collabPaintStatus() {
  const root = byId('collab-body');
  if (!root) return;
  const open = collabOpenBucket();
  if (!open) {
    collabSetHtml(root.querySelector('[data-collab-status-top]'), '<p class="empty-cell">这一组已经不在了。</p>');
    collabSetHtml(root.querySelector('[data-collab-status-banner]'), '');
    collabSetHtml(root.querySelector('[data-collab-status-kpis]'), '');
    collabSetHtml(root.querySelector('[data-collab-member-head]'), '');
    collabSetHtml(root.querySelector('[data-collab-list]'), '');
    collabSetHtml(root.querySelector('[data-collab-recent]'), '');
    collabSetHtml(root.querySelector('[data-collab-define]'), '');
    return;
  }
  const entries = collabStatusEntries(open);
  collabSetHtml(root.querySelector('[data-collab-status-top]'), collabStatusTopHtml(open, entries));
  const banner = (open.project.inconsistent || open.bucket.inconsistent)
    ? '<div class="collab-banner collab-banner-warn">这几台的组定义不一致（最新是 rev ' + esc(open.bucket.maxRev) + '）。<button type="button" class="btn-sm" data-collab-act="cover">以最新的覆盖</button></div>'
    : '';
  collabSetHtml(root.querySelector('[data-collab-status-banner]'), banner);
  collabSetHtml(root.querySelector('[data-collab-status-kpis]'), collabKpisHtml(open, entries));
  collabSetHtml(root.querySelector('[data-collab-member-head]'), collabMemberHeadHtml());
  const listBox = root.querySelector('[data-collab-list]');
  const topoBox = root.querySelector('[data-collab-topo]');
  const topo = collabViewMode === 'topo';
  if (listBox) listBox.classList.toggle('hidden', topo);
  if (topoBox) topoBox.classList.toggle('hidden', !topo);
  if (!topo) collabSetHtml(listBox, collabStatusListHtml(entries));
  else {
    collabPaintTopo(root.querySelector('[data-collab-topo-host]'), open, entries);
    collabSetHtml(root.querySelector('[data-collab-topo-detail]'), collabTopoDetailHtml(open, entries));
    collabSetHtml(root.querySelector('[data-collab-topo-live]'), collabLiveBarHtml(collabLiveState));
  }
  collabSetHtml(root.querySelector('[data-collab-recent]'), topo && collabLiveState ? collabLiveSideHtml(entries, collabLiveState) : collabRecentHtml(entries));
  collabSetHtml(root.querySelector('[data-collab-define]'), collabDefineHtml(open));
}
function collabDoctorHtml() {
  if (!collabDoctor) return '';
  if (collabDoctor.loading) return '<span class="card-note">正在预检…</span>';
  if (collabDoctor.error) return '<span class="field-msg err">' + esc(collabDoctor.error) + '</span>';
  const checks = collabDoctor.checks || [];
  if (!checks.length) return '<span class="card-note">没有预检项</span>';
  const bad = checks.filter(c => c.status === 'fail' || c.status === 'warn');
  if (!bad.length) {
    let text = '全部 ' + checks.length + ' 项预检通过';
    if (collabDoctor.latency_ms != null && collabDoctor.latency_ms !== '') text += '，耗时 ' + collabDoctor.latency_ms + ' ms';
    return '<div class="collab-banner">' + collabPill('ok', text) + '</div>';
  }
  return '<ul class="collab-check">' + bad.map(c => '<li>' + collabPill(c.status === 'fail' ? 'bad' : 'warn', c.status) + ' ' + esc(c.message || c.id) + (c.fix ? ' ' + esc(c.fix) : '') + '</li>').join('') + '</ul>';
}
function collabShellHtml() {
  if (collabStage === 'list') return '<div data-collab-slot></div>';
  if (collabStage === 'members') return collabMembersHtml();
  if (collabStage === 'broker') return collabBrokerHtml();
  if (collabStage === 'assign') return collabAssignHtml();
  if (collabStage === 'check') return collabCheckHtml();
  if (collabStage === 'precheck' || collabStage === 'progress') return '<div data-collab-slot></div>';
  if (collabStage === 'status') return collabStatusShellHtml();
  return '';
}
function collabSlotHtml() {
  if (collabStage === 'list') return collabListHtml();
  if (collabStage === 'precheck') return collabPrecheckHtml();
  if (collabStage === 'progress') return collabProgressHtml();
  return '';
}
function renderCollab() {
  const body = byId('collab-body');
  if (!body) return;
  const sec = byId('view-collab');
  if (sec) sec.classList.toggle('ct-status-on', collabStage === 'status');
  setText('collab-summary', collabSummaryText());
  const tools = byId('collab-tools');
  const th = collabToolsHtml();
  if (tools && tools._h !== th) { tools.innerHTML = th; tools._h = th; }
  const key = collabShellKey();
  if (body.dataset.key !== key) {
    body.dataset.key = key;
    body.innerHTML = collabShellHtml();
  }
  if (collabStage === 'status') collabPaintStatus();
  else {
    const slot = body.querySelector('[data-collab-slot]');
    if (slot) {
      const html = collabSlotHtml();
      if (slot._h !== html) { slot.innerHTML = html; slot._h = html; }
    }
  }
  collabFillDbs();
  if (collabStage === 'assign') collabPaintAssignPreview();
}
function collabPaintAssignPreview() {
  const root = byId('collab-body');
  if (!root || collabStage !== 'assign') return;
  const plan = collabPlanFromDraft();
  const check = validateCollabPlan(plan);
  const checkBox = root.querySelector('[data-collab-assign-check]');
  if (checkBox) collabSetHtml(checkBox, collabAssignCheckBoxHtml());
  const pickedList = ((collabDraft && collabDraft.members) || []).filter(m => m.picked);
  pickedList.forEach((m, idx) => {
    const key = collabMemberKey(m);
    const issue = collabMemberIssueText(idx, check);
    const errEl = root.querySelector('[data-collab-member-err="' + key + '"]');
    if (errEl) {
      errEl.textContent = issue;
      errEl.className = 'field-msg' + (issue ? ' err' : '');
    }
    const badgeEl = root.querySelector('[data-collab-member-badge="' + key + '"]');
    if (badgeEl) collabSetHtml(badgeEl, issue ? collabPill('bad', '需修正') : collabPill('ok', '配置就绪'));
  });
  const tools = byId('collab-tools');
  const th = collabToolsHtml();
  if (tools && tools._h !== th) { tools.innerHTML = th; tools._h = th; }
  const host = root.querySelector('[data-collab-assign-topo]');
  if (!host) return;
  const groupDoc = collabBuildGroup(plan, { rev: 1 }, '');
  const width = host.clientWidth >= 280 ? host.clientWidth : 360;
  const layout = topoLayout(groupDoc, { width: width });
  if (layout.overflow) {
    host.dataset.mode = 'overflow';
    host.style.height = '';
    host.innerHTML = '<p class="ct-overflow">' + esc(layout.reason) + '</p>';
    return;
  }
  if (host.dataset.mode !== 'canvas') {
    host.dataset.mode = 'canvas';
    host.textContent = '';
  }
  const edges = topoEdges(groupDoc, layout);
  const faces = {};
  (groupDoc.members || []).forEach(m => {
    faces[m.location] = {
      name: m.site || m.location,
      loc: m.location || '',
      dbs: (m.location_dbs || []).join(' ') || '只收不发',
      meta: m.advertise_base || '',
      state: 'ok'
    };
  });
  topoMount(host, {
    layout: layout,
    edges: edges,
    selected: '',
    faces: faces,
    broker: {
      a: (groupDoc.broker.host || '') + ':' + (groupDoc.broker.port || 1883),
      b: groupDoc.broker.username || '',
      state: 'ok'
    },
    reducedMotion: true
  });
}
function collabFillDbs() {
  const root = byId('collab-body');
  if (!root || collabStage !== 'assign') return;
  root.querySelectorAll('[data-collab-dbs]').forEach(box => {
    const m = collabDraftMember(box.getAttribute('data-collab-dbs'));
    if (!m) return;
    const stamp = (m.dbnums ? String(m.dbnums.length) : 'x') + '|' + (m.dbnumsErr || '');
    if (box.dataset.stamp === stamp) return;
    box.dataset.stamp = stamp;
    box.innerHTML = collabDbsHtml(m);
  });
}
function collabPlanFromDraft() {
  const draft = collabDraft || {};
  const now = new Date().toISOString();
  const broker = collabDraftBroker();
  const members = (draft.members || []).filter(m => m.picked).map(m => ({
    origin: m.origin,
    base: m.base,
    serverName: m.serverName,
    site: m.site,
    siteKey: m.siteKey,
    isDefault: m.isDefault,
    code: m.code,
    location: String(m.location || '').trim(),
    location_dbs: collabDbList(m.location_dbs),
    broker_host: String(m.broker_host || '').trim(),
    advertise_base: String(m.advertise_base || '').trim(),
    groupRev: m.groupRev,
    existing: !!m.locked,
    joined_at: m.joined_at || now,
    backendPort: m.backendPort,
    agent_url: m.origin || ''
  }));
  return {
    mode: draft.mode || 'create',
    group_id: String(draft.group_id || '').trim(),
    project_code: draft.project_code,
    broker: broker,
    members: members,
    plannedRev: draft.plannedRev != null ? draft.plannedRev : collabPlanRev(members),
    updated_at: now,
    secrets: collabSecrets,
    forceRotate: !!draft.forceRotate,
    revSame: !!draft.revSame,
    failure: draft.failure || null,
    activated_at: draft.activated_at || {},
    continueMembers: draft.continueMembers !== false
  };
}
function collabReadBrokerDom() {
  const root = byId('collab-body');
  if (!root || !collabDraft) return;
  const gid = root.querySelector('[data-collab-field="group-id"]');
  if (gid && collabDraft.mode !== 'add') collabDraft.group_id = gid.value.trim();
  const port = root.querySelector('[data-collab-field="port"]');
  if (port) collabDraft.brokerPort = Number(port.value) || 1883;
}
function collabReadAssignDom() {
  const root = byId('collab-body');
  if (!root || !collabDraft) return;
  root.querySelectorAll('[data-collab-field="location"], [data-collab-field="broker-host"], [data-collab-field="advertise"]').forEach(el => {
    const m = collabDraftMember(el.getAttribute('data-member'));
    if (!m) return;
    const f = el.getAttribute('data-collab-field');
    if (f === 'location') m.location = el.value.trim();
    else if (f === 'broker-host') { m.broker_host = el.value.trim(); m.broker_host_edited = true; }
    else if (f === 'advertise') { m.advertise_base = el.value.trim(); m.advertise_edited = true; }
  });
  root.querySelectorAll('[data-collab-dbs]').forEach(box => {
    if (!box.querySelector('[data-collab-db]')) return;
    const m = collabDraftMember(box.getAttribute('data-collab-dbs'));
    if (!m) return;
    const nums = [];
    box.querySelectorAll('[data-collab-db]').forEach(el => { if (el.checked) nums.push(Number(el.value)); });
    m.location_dbs = nums;
  });
}
function collabPatchBrokerMsg() {
  const root = byId('collab-body');
  if (!root || !collabDraft) return;
  collabReadBrokerDom();
  const el = root.querySelector('[data-collab-broker-msg]');
  if (!el) return;
  const conflict = collabGroupIdConflict(collabIntendGroupId(), collabDraft.project_code, collabAllGroups());
  const msg = conflict.conflict ? '组标识和工程「' + conflict.project_code + '」的组撞了' : '';
  el.textContent = msg;
  el.className = 'field-msg' + (msg ? ' err' : '');
}
function collabFillSteps(id, lines) {
  const ul = byId(id);
  if (!ul) return;
  const html = (lines || []).map(t => '<li>' + esc(t) + '</li>').join('');
  if (ul._h === html) return;
  ul._h = html;
  ul.innerHTML = html;
}
function collabOpShow(kind) {
  const names = ['dissolve', 'remove', 'rotate'];
  for (let i = 0; i < names.length; i++) {
    const el = byId('collab-op-' + names[i]);
    if (el) el.classList.toggle('hidden', names[i] !== kind);
  }
}
function collabOpSync() {
  const ok = byId('collab-op-ok');
  if (!ok) return;
  let on = collabOpKind === 'remove' || collabOpKind === 'rotate';
  if (collabOpKind === 'dissolve') {
    const open = collabOpenBucket();
    const input = byId('collab-dissolve-input');
    on = !!(open && input && collabDissolveMatch(input.value, open.bucket.group_id));
  }
  ok.disabled = !on;
  if (on) ok.removeAttribute('aria-disabled');
  else ok.setAttribute('aria-disabled', 'true');
}
function collabOpCancel() {
  collabOpKind = '';
  hideModal('collab-op-modal');
}
function collabOpOpenDissolve() {
  const open = collabOpenBucket();
  if (!open) return;
  const latest = open.bucket.latest || {};
  const n = (latest.members || []).length;
  const b = latest.broker || {};
  const who = collabServerNameOf(b.server) || '中继';
  const user = b.username || collabUsername(latest.group_id || open.bucket.group_id);
  collabOpKind = 'dissolve';
  collabOpMember = '';
  setText('collab-op-title', '解散协同组 ' + (latest.group_id || open.bucket.group_id || '') + '？');
  setText('collab-dissolve-label', '输入组标识 ' + (latest.group_id || open.bucket.group_id || '') + ' 确认');
  collabFillSteps('collab-dissolve-steps', [
    n + ' 个成员依次：停止中继 → 删除协同配置 → 删除组定义',
    'broker ' + who + '：删除账号 ' + user + '（broker 本身继续跑，其他组不受影响）',
    '保留：各站的台账和压缩包，再加入时接着用'
  ]);
  const input = byId('collab-dissolve-input');
  if (input) input.value = '';
  collabOpShow('dissolve');
  const ok = byId('collab-op-ok');
  if (ok) { ok.className = 'danger-solid'; ok.textContent = '解散组'; }
  collabOpSync();
  showModal('collab-op-modal', '#collab-dissolve-input');
}
function collabOpOpenRemove(memberKey) {
  const plan = collabStatusPlan();
  const who = plan && collabMemberByKey(plan, memberKey);
  if (!who) return;
  const left = Math.max(0, ((plan.members || []).length) - 1);
  collabOpKind = 'remove';
  collabOpMember = memberKey;
  setText('collab-op-title', '移出成员 ' + (who.location || '') + '？');
  collabFillSteps('collab-remove-steps', [
    '先停止它的中继',
    '删除它的协同配置和组定义',
    '其余 ' + left + ' 个成员改写组定义，不再包含它'
  ]);
  const box = byId('collab-remove-rotate');
  if (box) box.checked = true;
  collabOpShow('remove');
  const ok = byId('collab-op-ok');
  if (ok) { ok.className = 'danger-solid'; ok.textContent = '移出'; }
  collabOpSync();
  showModal('collab-op-modal', '#collab-op-cancel');
}
function collabOpOpenRotate() {
  const plan = (collabDraft && collabDraft._plan) || collabStatusPlan();
  if (!plan) return;
  const n = (plan.members || []).length;
  const who = collabServerNameOf(plan.broker && (plan.broker.origin || plan.broker.server)) || '中继';
  collabOpKind = 'rotate';
  collabOpMember = '';
  setText('collab-op-title', '轮换全组密钥？');
  collabFillSteps('collab-rotate-steps', [
    '重新生成共享密钥和 broker 口令（只在本页内存）',
    'broker ' + who + '：更新账号的口令并重启',
    n + ' 个成员逐个写新配置并重新激活'
  ]);
  collabOpShow('rotate');
  const ok = byId('collab-op-ok');
  if (ok) { ok.className = 'primary'; ok.textContent = '开始轮换'; }
  collabOpSync();
  showModal('collab-op-modal', '#collab-op-cancel');
}
async function collabOpOk() {
  const ok = byId('collab-op-ok');
  if (!ok || ok.disabled || collabBusy) return;
  const kind = collabOpKind;
  const member = collabOpMember;
  const rotate = !!(byId('collab-remove-rotate') && byId('collab-remove-rotate').checked);
  collabOpCancel();
  if (kind === 'dissolve') await collabDissolve();
  else if (kind === 'remove') await collabRemove(member, rotate);
  else if (kind === 'rotate') await collabRotate(true);
}
function collabFillHosts() {
  const broker = collabDraftBroker();
  (collabDraft.members || []).forEach(m => {
    if (!m.picked) return;
    if (!m.broker_host_edited) m.broker_host = brokerHostFor(m, broker);
    if (!m.advertise_edited) m.advertise_base = collabAdvertiseFor(m) || m.advertise_base;
  });
}
function collabMakeDraft(project, mode) {
  const bucket = project.group && project.group.buckets[0];
  const keepExisting = (mode === 'add' || mode === 'edit') && !!bucket;
  const gid = keepExisting ? bucket.group_id : collabDefaultGroupId(project.code);
  const members = project.sites.map(s => {
    const prev = bucket && (bucket.latest.members || []).find(m => collabSameMember(s, m));
    const inGroup = !!(prev || (bucket && collabCodeKey(s.configGroupId) === collabCodeKey(gid)));
    const block = collabMemberBlock(s, gid);
    return {
      origin: s.origin, base: s.base, serverName: s.serverName, site: s.site, siteKey: s.siteKey, isDefault: s.isDefault,
      code: s.code, backend: s.backend, backendPort: s.backendPort, configGroupId: s.configGroupId,
      groupRev: s.groupRev,
      location: (prev && prev.location) || defaultLocation({ name: s.serverName, origin: s.origin }, s.site || 'site'),
      location_dbs: prev && prev.location_dbs ? prev.location_dbs.slice() : [],
      broker_host: (prev && prev.broker_host) || '',
      broker_host_edited: !!(prev && prev.broker_host),
      advertise_base: (prev && prev.advertise_base) || collabAdvertiseFor(s),
      advertise_edited: !!(prev && prev.advertise_base),
      picked: keepExisting && inGroup && !block, locked: keepExisting && inGroup && !block,
      dbnums: null, dbnumsErr: '', joined_at: (prev && prev.joined_at) || ''
    };
  });
  const keepSecrets = keepExisting ? collabSecrets : null;
  collabDraft = {
    mode: mode, project_code: project.code, projectKey: project.key, group_id: gid,
    brokerOrigin: (keepExisting && bucket.latest.broker && bucket.latest.broker.server) || '',
    brokerPort: (keepExisting && bucket.latest.broker && bucket.latest.broker.port) || 1883,
    members: members, plannedRev: null, forceRotate: false
  };
  collabSecrets = keepSecrets;
  collabPrecheckRows = null;
  collabResult = null;
  collabConverge = null;
}
async function collabLoadDbnums(member, epoch) {
  try {
    const res = await api('/v1/dbnums', { site: collabSiteArg(member), silentAuth: true }, collabApiBase(member), getTokenForBase(collabApiBase(member)));
    if (epoch !== collabEpoch) return;
    if (res && res.at == null && (!(res.dbnums) || !res.dbnums.length)) {
      member.dbnums = [];
      member.dbnumsErr = '设计库清单还没到，过一会儿再读';
    } else {
      member.dbnums = (res && res.dbnums) || [];
      member.dbnumsErr = '';
    }
  } catch (e) {
    if (epoch !== collabEpoch) return;
    member.dbnums = [];
    member.dbnumsErr = collabErrMessage(e);
  }
  collabFillDbs();
}
function collabEnsureDbnums() {
  const epoch = collabEpoch;
  (collabDraft.members || []).forEach(m => {
    if (!m.picked || m.dbnums) return;
    m.dbnums = null;
    collabLoadDbnums(m, epoch);
  });
}
async function collabProbeSite(server, row, stale) {
  const base = server.base;
  const token = getTokenForBase(base);
  const isDefault = !!(row && row.is_default);
  const siteArg = isDefault ? '' : String((row && row.name) || '');
  const opt = { site: siteArg, silentAuth: true };
  let code = String((row && row.code) || '').trim();
  let backendPort = row && row.ports && row.ports.backend || 0;
  let siteName = String((row && row.name) || '');
  if (!code || !backendPort) {
    try {
      const cfg = await api('/v1/config', opt, base, token);
      const p = cfg && cfg.project;
      if (!code && p && p.code) code = String(p.code).trim();
      if (!siteName && p && p.name) siteName = String(p.name);
      if (!backendPort && cfg && Array.isArray(cfg.services)) {
        const be = cfg.services.find(s => s && s.name === 'backend');
        if (be && be.port) backendPort = Number(be.port) || 0;
      }
    } catch (_) {}
  }
  if (stale()) return null;
  let backend = 'unknown';
  let status = null;
  try {
    const res = await api('/v1/collab/status', opt, base, token);
    status = collabUnwrap(res);
    backend = 'up';
  } catch (e) {
    backend = collabClassifyBackend(e);
  }
  if (stale()) return null;
  let configGroupId = '';
  try {
    const res = await api('/v1/collab/config', opt, base, token);
    const cfg = collabUnwrap(res);
    const c = cfg && cfg.config ? cfg.config : null;
    if (c && c.group_id) configGroupId = String(c.group_id);
  } catch (_) {}
  let group = null;
  let parseError = false;
  try {
    const res = await api('/v1/collab/group', opt, base, token);
    if (res && res.parse_error) parseError = true;
    group = collabGroupOf(res);
  } catch (_) {}
  if (stale()) return null;
  return {
    name: siteName, site: siteName, is_default: isDefault, siteKey: siteArg, code: code, state: (row && row.state) || '',
    ports: { backend: backendPort }, backend: backend, backendPort: backendPort,
    configGroupId: configGroupId, group: group, parseError: parseError, status: status
  };
}
async function collabProbeServer(server, stale) {
  const base = server.base || '';
  const token = getTokenForBase(base);
  const quiet = { site: '', silentAuth: true };
  let info = null;
  try {
    info = await api('/v1/info', quiet, base, token);
  } catch (e) {
    if (stale()) return null;
    return { origin: server.origin, base: base, name: server.name || '', caps: [], error: collabErrMessage(e), sites: [], broker: null };
  }
  if (stale()) return null;
  const caps = info && Array.isArray(info.caps) ? info.caps.slice() : [];
  const out = { origin: server.origin, base: base, name: server.name || (info && info.name) || '', caps: caps, error: '', sites: [], broker: null };
  if (caps.indexOf('broker.v1') >= 0) {
    try { out.broker = await api('/v1/broker/status', quiet, base, token); }
    catch (e) { out.broker = { error: collabErrMessage(e) }; }
  }
  if (stale()) return null;
  if (caps.indexOf('collab.v1') < 0) return out;
  let rows = null;
  try {
    const list = await api('/v1/sites', quiet, base, token);
    if (list && Array.isArray(list.sites)) rows = list.sites;
  } catch (_) {}
  if (stale()) return null;
  if (!rows) rows = [{ name: '', is_default: true, state: 'configured', ports: null, code: '' }];
  const sites = [];
  for (let i = 0; i < rows.length; i++) {
    if (rows[i] && rows[i].state === 'missing') continue;
    const one = await collabProbeSite(out, rows[i], stale);
    if (stale()) return null;
    if (one && String(one.code || '').trim()) sites.push(one);
  }
  out.sites = sites;
  return stale() ? null : out;
}
async function collabRefreshEntry() {
  const epoch = ++collabEntryEpoch;
  const servers = collabServerList();
  const caps = await Promise.all(servers.map(async s => {
    try {
      const info = await api('/v1/info', { site: '', silentAuth: true }, s.base, getTokenForBase(s.base));
      return info && Array.isArray(info.caps) ? info.caps : [];
    } catch (_) { return []; }
  }));
  if (epoch !== collabEntryEpoch) return;
  const show = collabEntryVisible(caps.map(c => ({ caps: c })));
  setHidden('tab-collab', !show);
  if (!show && curView === 'collab') switchView('overview');
}
async function collabRefreshFleet() {
  if (collabFleetBusy) return;
  collabFleetBusy = true;
  const epoch = collabEpoch;
  try {
    const servers = collabServerList();
    const probed = await Promise.all(servers.map(s => collabProbeServer(s, () => epoch !== collabEpoch)));
    if (epoch !== collabEpoch) return;
    collabFleet = probed.filter(Boolean);
    const found = collabCandidates(collabFleet);
    collabProjects = found.projects;
    setHidden('tab-collab', !found.visible);
    if (!found.visible && curView === 'collab') switchView('overview');
    else if (curView === 'collab') renderCollab();
  } finally {
    collabFleetBusy = false;
  }
}
async function collabSend(req) {
  const base = req.base || '';
  const opts = { method: req.method || 'GET', site: req.site == null ? '' : req.site };
  if (req.silent) opts.silentAuth = true;
  if (req.body !== undefined) opts.body = JSON.stringify(req.body);
  return api(req.path, opts, base, getTokenForBase(base));
}
function collabIo(epoch) {
  return {
    activateWaitMs: 120000,
    activateGapMs: 5000,
    sleep: ms => sleep(ms),
    alive: () => epoch === collabEpoch,
    call: async req => {
      collabLive = collabOpLabel(req.op);
      if (curView === 'collab') renderCollab();
      const sent = Object.assign({}, req, { silent: false });
      return collabSend(sent);
    }
  };
}
async function collabStartPrecheck() {
  const epoch = ++collabEpoch;
  collabStage = 'precheck';
  collabBusy = true;
  collabPrecheckRows = null;
  if (!collabSecrets) collabSecrets = collabGenerateSecrets();
  const plan = collabPlanFromDraft();
  collabDraft._plan = plan;
  renderCollab();
  try {
    const rows = await collabPrecheck(plan, collabSecrets, req => collabSend(Object.assign({ silent: true }, req)));
    if (epoch !== collabEpoch) return;
    collabPrecheckRows = rows;
  } catch (e) {
    if (epoch !== collabEpoch) return;
    collabPrecheckRows = { ok: false, rows: [{ kind: 'broker', ok: false, message: collabErrMessage(e) }] };
  } finally {
    if (epoch === collabEpoch) collabBusy = false;
  }
  if (epoch === collabEpoch) renderCollab();
}
async function collabStartDeploy(plan) {
  const epoch = ++collabEpoch;
  collabStage = 'progress';
  collabBusy = true;
  collabResult = null;
  collabConverge = null;
  collabLive = '正在下发…';
  if (collabDraft) collabDraft._plan = plan;
  renderCollab();
  let result = null;
  try {
    result = await collabRunDeploy(plan, collabIo(epoch));
  } finally {
    if (epoch === collabEpoch) collabBusy = false;
  }
  if (epoch !== collabEpoch) return;
  collabResult = result;
  collabLive = '';
  renderCollab();
  if (result && result.ok && !result.stopped) await collabWaitConverge(plan, epoch);
  if (epoch === collabEpoch) renderCollab();
}
function collabServerCapsOf(member) {
  const origin = collabCodeKey(collabServerId(member));
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) {
    if (fleet[i] && origin && collabCodeKey(fleet[i].origin) === origin && Array.isArray(fleet[i].caps)) {
      return fleet[i].caps;
    }
  }
  if (!origin && typeof agentInfo !== 'undefined' && agentInfo && Array.isArray(agentInfo.caps)) return agentInfo.caps;
  return null;
}
async function collabReadSnap(plan, epoch) {
  const members = (plan && plan.members) || [];
  const rows = await Promise.all(members.map(async m => {
    const key = collabMemberKey(m);
    const base = collabApiBase(m);
    const site = collabSiteArg(m);
    const caps = collabServerCapsOf(m);
    const hasActivityCap = !caps || caps.indexOf('collab.activity.v1') >= 0;
    let status = null;
    let peers = null;
    try { status = collabUnwrap(await api('/v1/collab/status', { site: site, silentAuth: true }, base, getTokenForBase(base))); }
    catch (e) { status = null; }
    try { peers = collabUnwrap(await api('/v1/collab/peers', { site: site, silentAuth: true }, base, getTokenForBase(base))); }
    catch (e) { peers = null; }
    let inbox = null;
    try { inbox = collabUnwrap(await api('/v1/collab/inbox?limit=15', { site: site, silentAuth: true }, base, getTokenForBase(base))); }
    catch (e) { inbox = null; }
    let activity = null;
    let activityDegraded = !hasActivityCap;
    if (hasActivityCap) {
      try {
        activity = collabUnwrap(await api('/v1/collab/activity?recent=20', { site: site, silentAuth: true }, base, getTokenForBase(base)));
      } catch (e) {
        activity = null;
        activityDegraded = true;
      }
    }
    return { key: key, location: m.location, status: status, peers: peers, inbox: inbox, activity: activity, activityDegraded: activityDegraded, caps: caps };
  }));
  if (epoch != null && epoch !== collabEpoch) return null;
  return rows;
}
async function collabWaitConverge(plan, epoch) {
  const t0 = Date.now();
  while (Date.now() - t0 < 120000) {
    if (epoch !== collabEpoch) return;
    const rows = await collabReadSnap(plan, epoch);
    if (!rows || epoch !== collabEpoch) return;
    collabSnap = { rows: rows, doctors: [] };
    const got = convergence(rows.map(r => r.status), rows.map(r => r.peers), rows.length);
    collabConverge = got;
    renderCollab();
    if (got.ok) return;
    await sleep(5000);
  }
  if (epoch !== collabEpoch) return;
  collabConverge = collabConverge || { ok: false, reasons: ['120 秒内还没收敛'] };
  const rows = (collabSnap && collabSnap.rows) || [];
  const doctors = [];
  for (let i = 0; i < rows.length; i++) {
    if (epoch !== collabEpoch) return;
    try {
      const m = (plan.members || [])[i];
      const res = await api('/v1/collab/doctor', { site: collabSiteArg(m), silentAuth: true }, collabApiBase(m), getTokenForBase(collabApiBase(m)));
      const data = collabUnwrap(res);
      (data.checks || []).forEach(c => {
        if (c && (c.status === 'fail' || c.status === 'warn')) doctors.push(Object.assign({ location: m.location }, c));
      });
    } catch (_) {}
  }
  if (collabSnap) collabSnap.doctors = doctors;
  renderCollab();
}
async function collabReadBroker(latest) {
  if (!latest || !latest.broker) return null;
  const base = collabBrokerBase(latest);
  const port = Number(latest.broker.port) || 1883;
  try {
    return collabUnwrap(await api('/v1/broker/status?port=' + encodeURIComponent(String(port)), { site: '', silentAuth: true }, base, getTokenForBase(base)));
  } catch (_) {
    return null;
  }
}
async function collabRefreshStatus() {
  const open = collabOpenBucket();
  if (!open || collabBusy) return;
  const epoch = collabEpoch;
  const seq = ++collabRefreshSeq;
  collabStatusInFlight = true;
  const latest = open.bucket.latest;
  const members = (latest.members || []).map(member => {
    const site = (open.project.sites || []).find(s => collabSameMember(s, member));
    return site || { origin: member.server, server: member.server, site: member.site, siteKey: '', base: '', location: member.location };
  });
  try {
    const pair = await Promise.all([collabReadSnap({ members: members }, epoch), collabReadBroker(latest)]);
    if (!pair[0] || epoch !== collabEpoch || seq !== collabRefreshSeq || collabStage !== 'status') return;
    const now = Date.now();
    collabSnap = { rows: pair[0], doctors: (collabSnap && collabSnap.doctors) || [], broker: pair[1], at: now };
    collabLiveEvents = liveEvents(collabLiveState, { rows: pair[0] }, now);
    collabLiveState = liveMerge(latest, pair[0], now, collabLiveState);
    if (typeof collabScheduleSyntheticReplay === 'function') collabScheduleSyntheticReplay(collabLiveEvents, latest, pair[0], now);
    renderCollab();
  } finally {
    if (seq === collabRefreshSeq) collabStatusInFlight = false;
  }
}
// 拓扑视图下每 2 秒只拉一次各成员的 activity（SC-7），全量刷新在途时自动让路避免旧结果反盖
async function collabRefreshLiveOnly() {
  const open = collabOpenBucket();
  if (!open || collabBusy || collabStatusInFlight || collabStage !== 'status') return;
  const epoch = collabEpoch;
  const seq = ++collabRefreshSeq;
  const latest = open.bucket.latest;
  const prevRows = (collabSnap && collabSnap.rows) || [];
  const members = (latest.members || []).map(member => {
    const site = (open.project.sites || []).find(s => collabSameMember(s, member));
    return site || { origin: member.server, server: member.server, site: member.site, siteKey: '', base: '', location: member.location };
  });
  const rows = await Promise.all(members.map(async m => {
    const key = collabMemberKey(m);
    const base = collabApiBase(m);
    const site = collabSiteArg(m);
    const caps = collabServerCapsOf(m);
    let prev = null;
    for (let i = 0; i < prevRows.length; i++) {
      if (prevRows[i].key === key || prevRows[i].location === m.location) { prev = prevRows[i]; break; }
    }
    const hasActivityCap = (!caps || caps.indexOf('collab.activity.v1') >= 0) && !(prev && prev.activityDegraded);
    let activity = null;
    let activityDegraded = !hasActivityCap;
    let inbox = prev ? prev.inbox : null;
    if (hasActivityCap) {
      try {
        activity = collabUnwrap(await api('/v1/collab/activity?recent=20', { site: site, silentAuth: true }, base, getTokenForBase(base)));
      } catch (e) {
        activity = null;
        activityDegraded = true;
      }
    }
    if (activityDegraded) {
      try {
        inbox = collabUnwrap(await api('/v1/collab/inbox?limit=15', { site: site, silentAuth: true }, base, getTokenForBase(base)));
      } catch (_) {}
    }
    return {
      key: key,
      location: m.location,
      status: prev ? prev.status : null,
      peers: prev ? prev.peers : null,
      inbox: inbox,
      activity: activity,
      activityDegraded: activityDegraded,
      caps: caps
    };
  }));
  if (epoch !== collabEpoch || seq !== collabRefreshSeq || collabStage !== 'status') return;
  const now = Date.now();
  collabSnap = { rows: rows, doctors: (collabSnap && collabSnap.doctors) || [], broker: collabSnap && collabSnap.broker, at: now };
  collabLiveEvents = liveEvents(collabLiveState, { rows: rows }, now);
  collabLiveState = liveMerge(latest, rows, now, collabLiveState);
  if (typeof collabScheduleSyntheticReplay === 'function') collabScheduleSyntheticReplay(collabLiveEvents, latest, rows, now);
  renderCollab();
}
function collabStatusPlan() {
  const open = collabOpenBucket();
  if (!open) return null;
  const latest = open.bucket.latest;
  const members = (latest.members || []).map(member => {
    const site = (open.project.sites || []).find(s => collabSameMember(s, member));
    return {
      origin: (site && site.origin) || member.server,
      base: site ? site.base : '',
      site: member.site,
      siteKey: site ? site.siteKey : '',
      location: member.location,
      location_dbs: member.location_dbs || [],
      broker_host: member.broker_host,
      advertise_base: member.advertise_base,
      code: latest.project_code,
      groupRev: site && site.groupRev != null ? site.groupRev : latest.rev,
      serverName: site ? site.serverName : collabHost(member.server)
    };
  });
  return {
    mode: 'create',
    group_id: latest.group_id,
    project_code: latest.project_code,
    broker: { origin: (latest.broker && latest.broker.server) || '', base: collabBrokerBase(latest), host: latest.broker && latest.broker.host, port: latest.broker && latest.broker.port },
    members: members,
    plannedRev: latest.rev,
    secrets: collabSecrets,
    updated_at: new Date().toISOString()
  };
}
function collabBrokerBase(group) {
  const origin = group && group.broker && group.broker.server;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) if (fleet[i] && fleet[i].origin === origin) return fleet[i].base;
  if (origin && typeof location !== 'undefined' && origin === location.origin) return '';
  return origin || '';
}
async function collabRunOpList(steps, plan) {
  const epoch = ++collabEpoch;
  collabBusy = true;
  renderCollab();
  const result = await collabRunSteps(steps, plan, collabIo(epoch));
  if (epoch !== collabEpoch) return null;
  collabBusy = false;
  return result;
}
function collabGoWizard(project, mode) {
  collabMakeDraft(project, mode);
  if (mode === 'edit' && (collabDraft.members || []).filter(m => m.picked).length >= 2) {
    collabFillHosts();
    collabStage = 'assign';
    collabGroupKey = '';
    renderCollab();
    collabEnsureDbnums();
    return;
  }
  collabStage = 'members';
  collabGroupKey = '';
  renderCollab();
}
function collabGoStatus(project) {
  collabStage = 'status';
  collabGroupKey = project.key;
  collabDoctor = null;
  collabMemberOpen = '';
  collabTopoSel = '';
  collabTopoCache = null;
  collabEpoch += 1;
  renderCollab();
  collabRefreshStatus();
}
async function collabOnAct(act, el) {
  const viewOnly = act === 'back-list' || act === 'view-list' || act === 'view-topo' || act === 'member-open' || act === 'topo-edge' || act === 'topo-node';
  if (collabBusy && !viewOnly) return;
  const projectKey = el && el.closest ? (el.closest('[data-collab-project]') && el.closest('[data-collab-project]').getAttribute('data-collab-project')) : '';
  const memberKey = el && el.closest ? (el.closest('[data-member]') && el.closest('[data-member]').getAttribute('data-member')) : '';
  if (act === 'refresh') { collabRefreshFleet(); return; }
  if (act === 'refresh-status') { collabRefreshStatus(); return; }
  if (act === 'open-wizard' || act === 'open-add' || act === 'open-edit' || act === 'open-status' || act === 'add' || act === 'edit') {
    const key = projectKey || collabGroupKey;
    const project = collabProjectByKey(key);
    if (!project) return;
    if (act === 'open-status') collabGoStatus(project);
    else if (act === 'open-edit' || act === 'edit') collabGoWizard(project, 'edit');
    else collabGoWizard(project, (act === 'open-add' || act === 'add') ? 'add' : 'create');
    return;
  }
  if (act === 'back' || act === 'back-list') {
    if (collabStage !== 'list' && collabStage !== 'status' && act === 'back' && ['broker', 'assign', 'check', 'precheck'].indexOf(collabStage) >= 0) {
      if (collabStage === 'assign' || collabStage === 'broker') collabReadAssignDom();
      if (collabStage === 'broker') collabReadBrokerDom();
      if (collabStage === 'precheck') collabStage = 'assign';
      else collabStage = 'members';
      renderCollab();
      return;
    }
    if (collabBusy) return;
    collabEpoch += 1;
    collabBusy = false;
    collabStage = 'list';
    collabDraft = null;
    collabSecrets = null;
    collabMemberOpen = '';
    collabTopoSel = '';
    renderCollab();
    return;
  }
  if (act === 'view-list' || act === 'view-topo') { collabSetView(act === 'view-topo' ? 'topo' : 'list'); return; }
  if (act === 'toggle-guide') {
    const autoOpen = !collabProjects.some(p => p && p.group && p.group.buckets && p.group.buckets.length);
    const curOpen = collabGuideOpen == null ? autoOpen : !!collabGuideOpen;
    collabGuideOpen = !curOpen;
    renderCollab();
    return;
  }
  if (act === 'guide-step') {
    collabGuideStep = Math.max(0, Math.min(4, Number(el.getAttribute('data-step')) || 0));
    collabGuideOpen = true;
    renderCollab();
    return;
  }
  if (act === 'guide-prev') {
    collabGuideStep = Math.max(0, (Number(collabGuideStep) || 0) - 1);
    collabGuideOpen = true;
    renderCollab();
    return;
  }
  if (act === 'guide-next') {
    collabGuideStep = Math.min(4, (Number(collabGuideStep) || 0) + 1);
    collabGuideOpen = true;
    renderCollab();
    return;
  }
  if (act === 'open-guide-step') {
    if (collabBusy) return;
    collabGuideStep = Math.max(0, Math.min(4, Number(el.getAttribute('data-step')) || 0));
    collabGuideOpen = true;
    collabStage = 'list';
    renderCollab();
    return;
  }
  if (act === 'guide-import') {
    if (typeof openImportSitesModal === 'function') openImportSitesModal();
    return;
  }
  if (act === 'guide-start-wizard') {
    const key = el.getAttribute('data-collab-project') || projectKey;
    const project = collabProjectByKey(key) || collabProjects[0];
    if (project) collabGoWizard(project, 'create');
    return;
  }
  if (act === 'guide-open-topo') {
    const key = el.getAttribute('data-collab-project') || projectKey;
    const project = collabProjectByKey(key);
    if (project) {
      collabSetView('topo');
      collabGoStatus(project);
    }
    return;
  }
  if (act === 'live-pause') { collabLivePaused = !collabLivePaused; renderCollab(); return; }
  if (act === 'live-filter') { collabLiveOnlyActive = !collabLiveOnlyActive; renderCollab(); return; }
  if (act === 'go-task') {
    const taskId = el && el.getAttribute ? (el.getAttribute('data-task-id') || '') : '';
    if (typeof switchView === 'function') switchView('queue');
    if (taskId) toast('已切到增量任务（' + taskId + '）', 'info');
    setTimeout(() => {
      const runBox = byId('q-run');
      const recBox = byId('q-recent');
      const target = (runBox && runBox.textContent && taskId && runBox.textContent.indexOf(taskId) >= 0) ? runBox : (runBox && runBox.classList.contains('on') ? runBox : recBox);
      if (target && target.scrollIntoView) {
        target.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
        target.classList.add('ct-flash-highlight');
        setTimeout(() => target.classList.remove('ct-flash-highlight'), 1800);
      }
    }, 60);
    return;
  }
  if (act === 'member-open') {
    collabMemberOpen = collabMemberOpen === memberKey ? '' : memberKey;
    renderCollab();
    return;
  }
  if (act === 'topo-edge') {
    const key = el.getAttribute('data-edge-key') || '';
    const sel = 'edge:' + key;
    collabTopoSel = collabTopoSel === sel ? '' : sel;
    renderCollab();
    return;
  }
  if (act === 'topo-node') {
    const key = el.getAttribute('data-node-key') || '';
    const sel = 'node:' + key;
    collabTopoSel = collabTopoSel === sel ? '' : sel;
    renderCollab();
    return;
  }
  if (act === 'retry-inbox') { collabRetryInbox(memberKey, [el.getAttribute('data-inbox-id') || '']); return; }
  if (act === 'retry-member-dead') { collabRetryMemberDead(memberKey); return; }
  if (act === 'retry-selected') { collabRetrySelected(); return; }
  if (act === 'push-loc') { collabPushLocations([el.getAttribute('data-loc') || '']); return; }
  if (act === 'next') { collabNext(); return; }
  if (act === 'deploy') { collabConfirmDeploy(); return; }
  if (act === 'copy-fw') { collabCopyFw(); return; }
  if (act === 'reload-dbs') {
    const key = el.getAttribute('data-member') || memberKey;
    const m = collabDraftMember(key);
    if (!m) return;
    m.dbnums = null;
    m.dbnumsErr = '';
    const root = byId('collab-body');
    const boxes = root ? root.querySelectorAll('[data-collab-dbs]') : [];
    for (let i = 0; i < boxes.length; i++) if (boxes[i].getAttribute('data-collab-dbs') === key) boxes[i].dataset.stamp = '';
    collabLoadDbnums(m, collabEpoch);
    return;
  }
  if (act === 'retry-broker' || act === 'retry-member') { collabRetryFrom(act, memberKey); return; }
  if (act === 'rotate') { collabRotate(); return; }
  if (act === 'stop' || act === 'start' || act === 'push' || act === 'pull') { collabBroadcast(act); return; }
  if (act === 'remove') { collabOpOpenRemove(memberKey); return; }
  if (act === 'dissolve') { collabOpOpenDissolve(); return; }
  if (act === 'dissolve-go') { collabDissolve(); return; }
  if (act === 'cover') { collabCover(); return; }
  if (act === 'doctor') { collabToggleDoctor(memberKey); return; }
}
function collabNext() {
  if (!collabDraft) return;
  if (collabStage === 'members' || collabStage === 'broker') {
    const root = byId('collab-body');
    if (root) root.querySelectorAll('[data-collab-field="pick"]').forEach(el => {
      const m = collabDraftMember(el.getAttribute('data-member'));
      if (m && !m.locked && !el.disabled) m.picked = !!el.checked;
    });
    collabReadBrokerDom();
    const gidNow = collabIntendGroupId();
    collabDraft.group_id = gidNow;
    (collabDraft.members || []).forEach(m => {
      if (m.locked) m.picked = true;
      else if (collabMemberBlock(m, gidNow)) m.picked = false;
    });
    const picked = (collabDraft.members || []).filter(m => m.picked);
    const fresh = picked.filter(m => !m.locked);
    if (picked.length < 2) { toast('至少勾选 2 个成员', 'warn'); return; }
    if (collabDraft.mode === 'add' && !fresh.length) { toast('先勾一个还没进组的站点', 'warn'); return; }
    if (!collabIdOk(collabDraft.group_id)) { toast('组标识不合格式', 'warn'); return; }
    const conflict = collabGroupIdConflict(collabDraft.group_id, collabDraft.project_code, collabAllGroups());
    if (conflict.conflict) { toast('这个组标识已经用在工程「' + conflict.project_code + '」上', 'warn'); return; }
    if (!collabDraft.brokerOrigin) { toast('先选一台中继', 'warn'); return; }
    const port = Number(collabDraft.brokerPort);
    if (!port || port < 1 || port > 65535) { toast('端口要在 1 到 65535', 'warn'); return; }
    collabFillHosts();
    collabStage = 'assign';
    renderCollab();
    collabEnsureDbnums();
    return;
  }
  if (collabStage === 'assign' || collabStage === 'check') {
    collabReadAssignDom();
    const check = validateCollabPlan(collabPlanFromDraft());
    if (!check.ok) { toast(check.errors[0].message, 'warn'); renderCollab(); return; }
    if (!collabSecrets && (collabDraft.mode === 'add' || collabDraft.mode === 'edit')) {
      collabDraft.forceRotate = true;
      toast('本页没有上次的密钥，本次下发会一并轮换全组密钥', 'warn');
    }
    collabStartPrecheck();
  }
}
async function collabConfirmDeploy() {
  if (!collabPrecheckRows || !collabPrecheckRows.ok || !collabSecrets) return;
  const plan = collabPlanFromDraft();
  const ok = await askConfirm({
    title: '下发并激活？',
    body: '将向 ' + plan.members.length + ' 个成员写入协同配置并激活。口令和共享密钥只在这次下发里使用，不写进组定义。',
    okLabel: '下发并激活'
  });
  if (!ok) return;
  collabDraft.plannedRev = plan.plannedRev;
  await collabStartDeploy(collabPlanFromDraft());
}
function collabRetryFrom(act, memberKey) {
  const plan = collabDraft && collabDraft._plan;
  if (!plan || !collabResult || !collabSecrets) { collabRotate(); return; }
  const next = act === 'retry-broker' ? collabRetryPlan(plan, collabResult) : collabRetryPlan(plan, collabResult, memberKey);
  if (!next) { toast('没有可以单独重试的那一步', 'warn'); return; }
  next.secrets = collabSecrets;
  collabStartDeploy(next);
}
async function collabRotate(skipConfirm) {
  const plan = (collabDraft && collabDraft._plan) || collabStatusPlan();
  if (!plan) return;
  if (!skipConfirm) { collabOpOpenRotate(); return; }
  collabSecrets = collabGenerateSecrets();
  const next = Object.assign({}, plan, { mode: 'rotate', secrets: collabSecrets, revSame: true });
  if (collabDraft) collabDraft._plan = next;
  await collabStartDeploy(next);
}
async function collabBroadcast(act) {
  const plan = collabStatusPlan();
  if (!plan) return;
  const op = act === 'start' ? 'activate' : act;
  if (act === 'stop') {
    const ok = await askConfirm({ title: '停止全组？', body: '每个成员的中继都会停。组定义还在，可以再启动。', okLabel: '停止', danger: true });
    if (!ok) return;
  }
  const result = await collabRunOpList(collabBroadcastSteps(plan, op), plan);
  if (!result) return;
  toast(result.ok ? (collabOpLabel(op) + '已发给每个成员') : '有成员没做成', result.ok ? 'ok' : 'bad');
  collabRefreshStatus();
}
async function collabRemove(memberKey, rotateAfter) {
  const plan = collabStatusPlan();
  if (!plan || !memberKey) return;
  const reduced = collabWithoutMember(plan, memberKey);
  const doc = collabBuildGroup(reduced, { rev: reduced.plannedRev }, new Date().toISOString());
  const runPlan = Object.assign({}, plan, { groupDoc: doc, plannedRev: doc.rev, secrets: collabSecrets });
  const result = await collabRunOpList(collabRemoveSteps(plan, memberKey), runPlan);
  if (!result) return;
  toast(result.ok ? '已移出' : '移出没全部做成', result.ok ? 'ok' : 'bad');
  if (result.ok && rotateAfter) { await collabRotate(true); return; }
  if (result.ok) toast('建议轮换密钥。', 'warn', { actionLabel: '轮换密钥', onAction: function () { collabRotate(); }, sticky: true });
  collabEpoch += 1;
  await collabRefreshFleet();
  if (collabStage === 'status') collabRefreshStatus();
}
async function collabDissolve() {
  const open = collabOpenBucket();
  const plan = collabStatusPlan();
  if (!open || !plan) return;
  const input = byId('collab-dissolve-input');
  if (!input || !collabDissolveMatch(input.value, open.bucket.group_id)) {
    toast('输入的组标识和「' + open.bucket.group_id + '」不一致', 'warn');
    return;
  }
  const result = await collabRunOpList(collabDissolveSteps(plan), plan);
  if (!result) return;
  toast(result.ok ? '组已解散' : '解散没全部做成', result.ok ? 'ok' : 'bad');
  collabSecrets = null;
  collabStage = 'list';
  collabMemberOpen = '';
  collabTopoSel = '';
  collabEpoch += 1;
  collabRefreshFleet();
}
async function collabRetryInbox(memberKey, ids) {
  const plan = collabStatusPlan();
  const m = plan && collabMemberByKey(plan, memberKey);
  const list = (ids || []).filter(Boolean);
  if (!m) { toast('没有这个成员', 'warn'); return; }
  if (!list.length) { toast('没有可重试的死信', 'warn'); return; }
  let bad = 0;
  for (let i = 0; i < list.length; i++) {
    try {
      await collabSend({
        method: 'POST',
        path: '/v1/collab/inbox/' + encodeURIComponent(String(list[i])) + '/retry',
        site: collabSiteArg(m),
        base: collabApiBase(m),
        silent: true,
        body: {}
      });
    } catch (e) {
      bad += 1;
      toast(collabErrMessage(e), 'bad');
    }
  }
  if (!bad) toast('已把死信放回队列', 'ok');
  else if (bad < list.length) toast('还有死信没能重试', 'warn');
  collabRefreshStatus();
}
function collabRetryMemberDead(memberKey) {
  const entries = collabStatusEntries(collabOpenBucket());
  let entry = null;
  for (let i = 0; i < entries.length; i++) if (entries[i].key === memberKey) entry = entries[i];
  if (!entry) return;
  const ids = [];
  const dead = collabDeadItems(entry.snap);
  for (let i = 0; i < dead.length; i++) if (dead[i].id) ids.push(dead[i].id);
  collabRetryInbox(memberKey, ids);
}
function collabSelectedEdge() {
  if (!collabTopoSel || collabTopoSel.indexOf('edge:') !== 0) return null;
  const key = collabTopoSel.slice(5);
  const edges = (collabTopoCache && collabTopoCache.edges) || [];
  for (let i = 0; i < edges.length; i++) if (edges[i].key === key) return edges[i];
  return null;
}
function collabRetrySelected() {
  const edge = collabSelectedEdge();
  if (!edge) return;
  const entries = collabStatusEntries(collabOpenBucket());
  let entry = null;
  for (let i = 0; i < entries.length; i++) if (entries[i].member.location === edge.to) entry = entries[i];
  if (!entry) return;
  const ids = [];
  const items = edge.deadItems || [];
  for (let i = 0; i < items.length; i++) if (items[i].id) ids.push(items[i].id);
  collabRetryInbox(entry.key, ids);
}
async function collabPushLocations(locs) {
  const plan = collabStatusPlan();
  if (!plan) return;
  const keys = [];
  const members = plan.members || [];
  for (let i = 0; i < members.length; i++) {
    if (locs.indexOf(members[i].location) >= 0) keys.push(collabMemberKey(members[i]));
  }
  if (!keys.length) { toast('没有这个成员', 'warn'); return; }
  const steps = [];
  for (let i = 0; i < keys.length; i++) steps.push({ phase: 'member', op: 'push', member: keys[i], wave: 0, seq: 0 });
  const result = await collabRunOpList(steps, plan);
  if (!result) return;
  toast(result.ok ? '已让它推送' : '推送没做成', result.ok ? 'ok' : 'bad');
  collabRefreshStatus();
}
async function collabCover() {
  const open = collabOpenBucket();
  if (!open) return;
  const latest = open.bucket.latest;
  const sites = (open.project.sites || []).filter(s => {
    if (!s.group && !s.parseError) return false;
    if (s.group && collabCodeKey(s.group.group_id) !== open.bucket.key) return false;
    return s.parseError || !s.group || Number(s.group.rev) !== open.bucket.maxRev;
  });
  if (!sites.length) { toast('没有落后的成员', 'info'); return; }
  const epoch = ++collabEpoch;
  collabBusy = true;
  renderCollab();
  let bad = 0;
  for (let i = 0; i < sites.length; i++) {
    if (epoch !== collabEpoch) return;
    try { await collabSend(collabCoverRequest(sites[i], latest)); }
    catch (e) { bad += 1; toast(collabErrMessage(e), 'bad'); }
  }
  collabBusy = false;
  if (epoch === collabEpoch) toast(bad ? '还有成员没盖上' : '已用最新的组定义覆盖', bad ? 'warn' : 'ok');
  collabRefreshFleet();
}
async function collabToggleDoctor(memberKey) {
  const plan = collabStatusPlan();
  const m = plan && collabMemberByKey(plan, memberKey);
  if (!m) return;
  collabMemberOpen = memberKey;
  collabDoctor = { key: memberKey, loading: true, checks: [], error: '' };
  renderCollab();
  const epoch = collabEpoch;
  try {
    const res = await api('/v1/collab/doctor', { site: collabSiteArg(m), silentAuth: true }, collabApiBase(m), getTokenForBase(collabApiBase(m)));
    if (epoch !== collabEpoch) return;
    const data = collabUnwrap(res);
    collabDoctor = { key: memberKey, loading: false, checks: data.checks || [], error: '', latency_ms: data.latency_ms };
  } catch (e) {
    if (epoch !== collabEpoch) return;
    collabDoctor = { key: memberKey, loading: false, checks: [], error: collabErrMessage(e) };
  }
  renderCollab();
}
async function collabCopyFw() {
  const text = collabFirewallText();
  if (!text) return;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      toast('已复制防火墙命令', 'ok');
      return;
    }
  } catch (_) {}
  toast('没能复制，请选中命令自己复制', 'warn');
}
function collabOnField(el) {
  if (!el || !el.getAttribute) return;
  const field = el.getAttribute('data-collab-field');
  if (field === 'dissolve') { collabOpSync(); return; }
  if (!collabDraft) return;
  if (field === 'group-id' || field === 'port') { collabPatchBrokerMsg(); return; }
  if (field === 'broker') { collabDraft.brokerOrigin = el.value; collabPatchMembersMeta(); return; }
  if (field === 'pick') {
    const m = collabDraftMember(el.getAttribute('data-member'));
    if (m && !m.locked) m.picked = !!el.checked;
    collabPatchMembersMeta();
    return;
  }
  const m = collabDraftMember(el.getAttribute('data-member'));
  if (!m) return;
  if (field === 'location') m.location = el.value.trim();
  else if (field === 'broker-host') { m.broker_host = el.value.trim(); m.broker_host_edited = true; }
  else if (field === 'advertise') { m.advertise_base = el.value.trim(); m.advertise_edited = true; }
  if (collabStage === 'assign') collabPaintAssignPreview();
}
function collabOnDb(el) {
  const box = el.closest && el.closest('[data-collab-dbs]');
  const m = box ? collabDraftMember(box.getAttribute('data-collab-dbs')) : null;
  if (!m) return;
  const nums = [];
  box.querySelectorAll('[data-collab-db]').forEach(boxEl => {
    const pill = boxEl.closest ? boxEl.closest('.ct-db-pill') : null;
    if (pill) pill.classList.toggle('ct-db-pill-on', !!boxEl.checked);
    if (boxEl.checked) nums.push(Number(boxEl.value));
  });
  m.location_dbs = nums;
  if (collabStage === 'assign') collabPaintAssignPreview();
}
function enterCollab() {
  if (!collabOpened) {
    collabOpened = true;
    collabStage = 'list';
  }
  renderCollab();
  if (collabStage === 'list') collabRefreshFleet();
  else if (collabStage === 'status') collabRefreshStatus();
}
function collabLiveTick() {
  if (curView !== 'collab') return;
  const hidden = typeof document !== 'undefined' && !!document.hidden;
  const ms = livePollMs({ hidden: hidden, viewMode: collabViewMode, stage: collabStage, paused: collabLivePaused });
  if (ms === 2000 && !collabBusy) collabRefreshLiveOnly();
}
function collabTick() {
  collabTickN += 1;
  const hidden = typeof document !== 'undefined' && !!document.hidden;
  if (!collabPollDue(hidden, collabTickN)) return;
  if (typeof agentInfo !== 'undefined' && agentInfo && Array.isArray(agentInfo.caps) && agentInfo.caps.indexOf('collab.v1') >= 0) setHidden('tab-collab', false);
  if (curView === 'collab' && collabStage === 'status' && !collabBusy) { collabRefreshStatus(); return; }
  if (collabTickN % 6 === 0) {
    if (curView === 'collab' && collabStage === 'list' && !collabBusy) collabRefreshFleet();
    else collabRefreshEntry();
  }
}
function collabBoot() {
  if (collabBooted) return;
  const root = byId('view-collab');
  if (!root) return;
  collabBooted = true;
  root.addEventListener('click', e => {
    const btn = e.target && e.target.closest ? e.target.closest('[data-collab-act]') : null;
    if (!btn || btn.getAttribute('aria-disabled') === 'true') return;
    collabOnAct(btn.getAttribute('data-collab-act'), btn);
  });
  root.addEventListener('input', e => {
    const el = e.target;
    if (!el || !el.getAttribute) return;
    if (el.getAttribute('data-collab-db') != null) collabOnDb(el);
    else if (el.getAttribute('data-collab-field')) collabOnField(el);
  });
  root.addEventListener('change', e => {
    const el = e.target;
    if (!el || !el.getAttribute) return;
    if (el.getAttribute('data-collab-db') != null) collabOnDb(el);
    else if (el.getAttribute('data-collab-field')) collabOnField(el);
  });
  const opModal = byId('collab-op-modal');
  if (opModal) {
    opModal.addEventListener('input', collabOpSync);
    opModal.addEventListener('change', collabOpSync);
  }
  collabRefreshEntry();
  setInterval(collabTick, 10000);
  setInterval(collabLiveTick, 2000);
}
collabBoot();
