import { fmtClock, parseTs, sleep } from './core.js';

// ── 来自 j-collab.js ──

export function collabIdOk(raw) {
  return /^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$/.test(String(raw == null ? '' : raw).trim());
}

export function collabFitId(raw) {
  let s = String(raw == null ? '' : raw).replace(/[^A-Za-z0-9_-]/g, '-').replace(/^[^A-Za-z0-9]+/, '');
  if (!s) s = 'm';
  if (s.length > 32) s = s.slice(0, 32);
  return collabIdOk(s) ? s : 'm';
}

export function collabCodeKey(raw) {
  return String(raw == null ? '' : raw).trim().toLowerCase();
}

export function collabHost(raw) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s) return '';
  try {
    const u = new URL(/^https?:\/\//i.test(s) ? s : ('http://' + s));
    return u.hostname || '';
  } catch (_) {
    return '';
  }
}

export function collabServerId(node) {
  if (!node) return '';
  if (typeof node === 'string') return node;
  return String(node.origin || node.server || '');
}

export function collabMemberKey(m) {
  const origin = collabCodeKey(collabServerId(m));
  const site = collabCodeKey(m && (m.site || m.name));
  return origin + '|' + site;
}

export function collabSiteArg(m) {
  if (!m) return '';
  if (m.siteKey != null) return String(m.siteKey);
  if (m.isDefault || m.is_default) return '';
  return String(m.site || m.name || '');
}

export function collabApiBase(node) {
  if (!node || node.base == null) return '';
  return node.base;
}

export function defaultLocation(server, site) {
  let id = '';
  if (server && typeof server === 'object') id = String(server.name || '').trim() || collabHost(server.origin || server.base) || 'local';
  else id = String(server || '').trim() || 'local';
  const siteName = String(site || '').trim() || 'site';
  return collabFitId(id + '-' + siteName);
}

export function brokerHostFor(member, broker) {
  const a = collabCodeKey(collabServerId(member));
  const b = collabCodeKey(collabServerId(broker));
  if (a && a === b) return '127.0.0.1';
  return collabHost(broker && (broker.host || broker.origin || broker.base));
}

export function collabAdvertiseFor(member) {
  const host = collabHost(member && (member.origin || member.base));
  const port = member && Number(member.backendPort);
  if (!host || !port) return '';
  const shown = host.indexOf(':') >= 0 ? '[' + host + ']' : host;
  return 'http://' + shown + ':' + port;
}

export function collabAdvertiseOk(raw) {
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

export function collabBrokerHostOk(raw) {
  const s = String(raw == null ? '' : raw).trim();
  if (!s || /:\/\/|[/\s]/.test(s)) return false;
  return true;
}

export function collabDbList(list) {
  const out = [];
  const arr = Array.isArray(list) ? list : [];
  for (let i = 0; i < arr.length; i++) {
    if (arr[i] === '' || arr[i] == null) continue;
    const v = Number(arr[i]);
    if (Number.isInteger(v)) out.push(v);
  }
  return out;
}

export function collabMemberName(members, index) {
  const m = members && members[index];
  if (!m) return '成员' + (Number(index) + 1);
  return m.location || m.site || m.name || ('成员' + (Number(index) + 1));
}

export function validateCollabPlan(plan) {
  const errors = [];
  const members = (plan && Array.isArray(plan.members)) ? plan.members : [];
  const gid = String((plan && plan.group_id) || '').trim();
  if (!collabIdOk(gid)) errors.push({ rule: 'group_id', message: '组标识要以字母或数字开头，最长 32 个字符，只能含字母、数字、下划线和连字符' });
  if (members.length < 2) errors.push({ rule: 'member_count', message: '至少勾选 2 个成员' });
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
      if (overlap.length) errors.push({ rule: 'db_overlap', code: 'dbnums_overlap', a: i, b: j, dbnums: overlap, message: '「' + collabMemberName(members, i) + '」和「' + collabMemberName(members, j) + '」的自有库重叠：' + overlap.join('、') });
    }
  }
  if (members.length && !members.some(m => collabDbList(m && m.location_dbs).length > 0)) errors.push({ rule: 'no_owned', message: '至少一个成员要有自有库，不能全组只收不发' });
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

export function collabEntryVisible(servers) {
  return (servers || []).some(s => s && Array.isArray(s.caps) && s.caps.indexOf('collab.v1') >= 0);
}

export function collabCandidateSite(server, site, code) {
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
    writeGuard: site?.writeGuard,
    config: site?.config,
    managementIssue: site?.managementIssue,
    group: group,
    groupRev: group && group.rev != null ? Number(group.rev) : null,
    parseError: !!(site && site.parseError),
    status: site?.status,
    dbnums: (site && site.dbnums) || null
  };
}

export function collabCandidates(servers) {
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

export function collabGroupSig(g) {
  const members = ((g && g.members) || []).map(m => [
    collabCodeKey(m.server), m.site, m.location, collabDbList(m.location_dbs).join(','), m.broker_host, m.advertise_base
  ].join('|')).sort().join(';');
  const b = (g && g.broker) || {};
  return [collabCodeKey(g && g.group_id), collabCodeKey(g && g.project_code), b.server, b.host, b.port, b.username, members].join('#');
}

export function mergeGroups(groups) {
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

export function collabDefaultGroupId(code) {
  return collabFitId(collabCodeKey(code) || 'group');
}

export function collabBrokerReady(status) {
  if (!status || status.installed !== true) return { ok: false, message: '没装中继程序' };
  const owner = status.port_owner;
  if (owner && !(status.running && /mosquitto/i.test(String(owner.name || '')))) {
    return { ok: false, message: '端口被占用（' + (owner.name || '其它进程') + ' pid ' + (owner.pid == null ? '?' : owner.pid) + '）' };
  }
  return { ok: true, message: '中继可用' };
}

export function collabBrokerChoices(servers) {
  const out = [];
  const list = servers || [];
  for (let i = 0; i < list.length; i++) {
    const s = list[i];
    if (!s || !Array.isArray(s.caps) || s.caps.indexOf('broker.v1') < 0) continue;
    const b = s.broker || {};
    let reason = '';
    if (b.installed === false) reason = '没装中继程序';
    else if (b.installed !== true) reason = '还没读到中继状态';
    const pill = b.running ? { tone: 'ok', text: '在跑 :' + (b.port || 1883) } :
      reason ? { tone: 'dis', text: reason } : { tone: 'off', text: '已装 · 未启动' };
    out.push({ server: s, selectable: !reason, reason, pill, name: s.name || collabHost(s.origin) || '当前面板' });
  }
  return out;
}

export function collabMemberBlock(site, groupId) {
  const backend = site && site.backend;
  if (site?.managementIssue) return site.managementIssue;
  if (backend === 'down') return '后端没在跑';
  if (backend === 'unsupported') return '后端版本不支持异地协同';
  if (backend === 'unknown') return '没读到后端是否支持';
  const have = String((site && site.configGroupId) || '').trim();
  const want = String(groupId || '').trim();
  if (have && collabCodeKey(have) !== collabCodeKey(want)) return '已经属于别的组（' + have + '）';
  return '';
}

export function collabGroupIdConflict(groupId, projectCode, groups) {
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

export function collabRevFor(oldRev, opts) {
  const o = opts || {};
  if (o.same) {
    const rev = o.plannedRev != null ? Number(o.plannedRev) : (oldRev == null ? 1 : Number(oldRev));
    return { rev: rev, expect_rev: oldRev == null ? null : Number(oldRev) };
  }
  if (oldRev == null || oldRev === '') return { rev: 1, expect_rev: null };
  return { rev: Number(oldRev) + 1, expect_rev: Number(oldRev) };
}

export function collabPlanRev(members) {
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

export function collabUsername(groupId) {
  return 'collab-' + String(groupId || '').trim();
}

export function collabBuildGroup(plan, revInfo, now) {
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

export function collabStripSecrets(value) {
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

export function collabHasSecretKey(value) {
  if (Array.isArray(value)) return value.some(collabHasSecretKey);
  if (!value || typeof value !== 'object') return false;
  const keys = Object.keys(value);
  for (let i = 0; i < keys.length; i++) {
    if (keys[i] === 'password' || keys[i] === 'shared_secret' || keys[i] === 'token') return true;
    if (collabHasSecretKey(value[keys[i]])) return true;
  }
  return false;
}

export function collabMemberBody(plan, member, secrets, checkOnly) {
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
  for (const key of ['detect_interval_secs', 'manifest_interval_secs', 'backup_keep', 'inbox_max_attempts', 'require_signature', 'readonly_copies']) {
    if (m.config?.[key] != null) body[key] = m.config[key];
  }
  if (s.broker_password != null) body.broker.password = s.broker_password;
  if (s.shared_secret != null) body.shared_secret = s.shared_secret;
  return body;
}

export function collabHex(n, fill) {
  const buf = new Uint8Array(n);
  fill(buf);
  let s = '';
  for (let i = 0; i < buf.length; i++) {
    const h = buf[i].toString(16);
    s += h.length < 2 ? '0' + h : h;
  }
  return s;
}

export function collabGenerateSecrets(fill) {
  const rng = fill || function (buf) { crypto.getRandomValues(buf); };
  return { shared_secret: collabHex(32, rng), broker_password: collabHex(24, rng) };
}

export function collabMemberByKey(plan, key) {
  const list = (plan && plan.members) || [];
  for (let i = 0; i < list.length; i++) if (collabMemberKey(list[i]) === key) return list[i];
  return null;
}

// 进度页和重试都使用原计划的成员步骤，避免把轮换、编辑和新增成员都按新建组处理。
export function collabMemberOps(plan, member) {
  const mode = plan?.retryMode || plan?.mode;
  if (mode === 'rotate') return ['config', 'activate'];
  if (mode === 'add' && member.existing && plan.secrets && !plan.forceRotate) return ['group'];
  if (mode === 'edit' || (mode === 'add' && member.existing)) return ['config', 'group', 'activate'];
  return ['config', 'group', 'test-broker', 'activate'];
}

export function planSteps(plan) {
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
  const fail = mode === 'retry' ? p.failure : null;
  const original = p.retryMode || mode;
  if (fail?.phase === 'broker' || (!fail && (original === 'create' || original === 'rotate' || !p.secrets || p.forceRotate))) {
    pushBroker(['broker.account']);
  }
  for (const m of members) {
    if (fail?.phase === 'broker' && p.continueMembers === false) continue;
    if (fail?.phase === 'member' && collabMemberKey(m) !== fail.member) continue;
    const ops = collabMemberOps(p, m);
    pushOps(m, fail?.phase === 'member' ? ops.slice(Math.max(0, ops.indexOf(fail.op))) : ops);
  }
  steps.push({ phase: 'converge', op: 'converge', wave: 2, seq: 0, member: '' });
  return steps.map((s, n) => Object.assign({ n: n }, s));
}

export function collabRetryPlan(plan, result, onlyMember) {
  const prev = {};
  const at = (result && result.activated_at) || {};
  Object.keys(at).forEach(k => { prev[k] = at[k]; });
  const next = {
    mode: 'retry',
    retryMode: plan?.retryMode || plan?.mode,
    revSame: true,
    plannedRev: plan && plan.plannedRev,
    activated_at: prev,
    generations: result?.generations,
    continueMembers: false,
    failure: null,
    secrets: plan && plan.secrets
  };
  if (result?.brokerError?.op === 'validate') return null;
  if (result?.preflightError) return { ...plan, mode: next.retryMode, failure: null };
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
  next.brokerReady = result?.brokerReady;
  const prevMembers = (result && result.members) || {};
  next.priorSteps = prevSteps.filter(s => s?.member && s.ok !== false);
  next.priorMembers = {};
  Object.keys(prevMembers).forEach(k => {
    if (k !== key) next.priorMembers[k] = prevMembers[k];
  });
  return Object.assign({}, plan, next);
}

export function collabRemoveSteps(plan, memberKey) {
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

export function collabDissolveSteps(plan) {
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

export function collabBroadcastSteps(plan, op) {
  return (plan.members || []).map(m => ({ phase: 'member', op: op, member: collabMemberKey(m), wave: 0, seq: 0 }));
}

export function collabWithoutMember(plan, memberKey) {
  const members = (plan.members || []).filter(m => collabMemberKey(m) !== memberKey);
  return Object.assign({}, plan, { members: members, plannedRev: collabPlanRev(members) });
}

export function convergence(statuses, peers, n, locations) {
  const want = Number(n) || 0;
  const st = Array.isArray(statuses) ? statuses : [];
  const ps = Array.isArray(peers) ? peers : [];
  const reasons = [];
  if (st.length < want || ps.length < want) reasons.push('成员状态没齐');
  for (let i = 0; i < want; i++) {
    const s = st[i];
    const who = (s && s.location) || ('成员' + (i + 1));
    if (!s) { reasons.push(who + ' 没有状态'); continue; }
    if (s.pending_activation) reasons.push(who + ' 新配置尚未应用');
    const pub = s.publisher && s.publisher.state;
    const sub = s.subscriber && s.subscriber.state;
    if (pub !== 'connected' || sub !== 'connected') reasons.push(who + ' 还没连上');
    const peer = ps[i];
    if (!peer) { reasons.push(who + ' 没有对端清单'); continue; }
    const expected = locations?.filter((_, index) => index !== i);
    if (expected) {
      if (!s.active || collabCodeKey(s.location) !== collabCodeKey(locations[i])) reasons.push(who + ' 的运行身份未确认');
      if (expected.length) {
        const issue = manifestIssue(peer, expected);
        if (issue) reasons.push(who + ' ' + issue);
      }
    } else if (Number(peer.total) !== want - 1) reasons.push(who + ' 的对端数不是 ' + (want - 1));
    if (!Array.isArray(peer.warnings) || peer.warnings.some(w => w.kind !== 'stale' || !locations ||
      locations.some(loc => collabCodeKey(loc) === collabCodeKey(w.location)))) reasons.push(who + ' 还有冲突警告');
  }
  return { ok: reasons.length === 0, reasons: reasons };
}

export function collabRelayWord(status) {
  if (status?.configured == null) return { cls: 'dis', text: '状态未知' };
  if (!status.configured) return { cls: 'dis', text: '未配置' };
  if (status.pending_activation && status.intent !== 'stopped') return { cls: 'warn', text: '待应用' };
  if (status.active && status.intent === 'active') {
    const sides = [status.publisher?.state, status.subscriber?.state];
    if (sides.includes('disconnected')) return { cls: 'warn', text: '连接断开' };
    if (sides.some(st => st !== 'connected')) return { cls: 'warn', text: '在跑' };
    return { cls: 'ok', text: '在跑' };
  }
  if (!status.active && status.intent === 'active') return { cls: 'bad', text: '未在跑' };
  if (status.intent === 'stopped') return { cls: 'off', text: '已停止' };
  if (status.intent === 'never') return { cls: 'dis', text: '未激活' };
  return { cls: 'off', text: '未知' };
}

export function collabConnWord(side) {
  if (!side) return { cls: 'dis', text: '—' };
  if (side.state === 'connected') return { cls: 'ok', text: '已连接' };
  if (side.state === 'disconnected') return { cls: 'bad', text: '断开' };
  return { cls: 'off', text: '未运行' };
}

export function manifestIssue(peers, expected) {
  if (!Array.isArray(peers?.items)) return '清单未知';
  const items = expected ? peers.items.filter(it => expected.some(loc => collabCodeKey(loc) === collabCodeKey(it?.location))) : peers.items;
  if (expected?.length === 0) return '无对端';
  if (!items.length || expected?.some(loc => !items.some(it => collabCodeKey(it?.location) === collabCodeKey(loc)))) return '缺少清单';
  for (const item of items) {
    if (!item || item.parse_error || !Array.isArray(item.lag)) return '清单解析失败';
    if (item.outcome && item.outcome !== 'ok') return '清单被拒收';
    if (item.stale) return '清单过期' + (item.age_secs == null ? '' : ' · ' + item.age_secs + ' 秒前');
    if (item.lag.some(row => row?.status === 'no_local_watermark')) return '缺少本地水位';
  }
  return '';
}

export function collabLagSummary(peers) {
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

export function collabLagText(peers, expected) {
  if (!Array.isArray(peers?.items)) return '—';
  const lag = collabLagTotals([{ snap: { peers }, expected }]);
  if (lag.issue) return (lag.behind ? '已知 ' + lag.behind + ' 个库 · ' : '') + lag.issue;
  const max = lag.maxLag == null ? '—' : String(lag.maxLag);
  return String(lag.behind) + ' / ' + max;
}

export function collabAccountNeedsStart(res) {
  const st = collabUnwrap(res);
  return !!(st && (st.reloaded === false || st.running === false));
}

export function collabApplyPrior(result, plan) {
  if (!result) return result;
  const priorSteps = (plan && plan.priorSteps) || [];
  const priorMembers = (plan && plan.priorMembers) || {};
  if (!priorSteps.length && !Object.keys(priorMembers).length) return result;
  const touched = {};
  (result.steps || []).forEach(s => { if (s && s.member) touched[s.member] = true; });
  result.steps = priorSteps.concat(result.steps || []);
  result.members = result.members || {};
  Object.keys(priorMembers).forEach(k => {
    if (!touched[k] && priorMembers[k]) {
      result.members[k] = priorMembers[k];
      if (priorMembers[k].ok === false) result.ok = false;
    }
  });
  return result;
}

export function collabUnwrap(res) {
  if (!res || typeof res !== 'object') return {};
  if (res.data && typeof res.data === 'object' && !Array.isArray(res.data)) return res.data;
  return res;
}

export function collabGroupOf(res) {
  if (!res || typeof res !== 'object') return null;
  if (res.group && typeof res.group === 'object') return res.group;
  if (res.data && res.data.group && typeof res.data.group === 'object') return res.data.group;
  return null;
}

export function collabErrMessage(e) {
  if (!e) return '失败';
  if (e.status === 401) return '需要这台服务器的访问令牌';
  const msg = String(e.message || '');
  if (msg && !/^HTTP \d+$/.test(msg)) return msg;
  if (e.status) return '服务器返回 HTTP ' + e.status;
  return '连不上';
}

export function collabClassifyBackend(err) {
  if (!err) return 'up';
  if (err.status === 501 || err.code === 'collab_unsupported') return 'unsupported';
  if (err.code === 'backend_down') return 'down';
  return 'unknown';
}

export function collabActivateUncertain(e) {
  if (!e) return false;
  if (e.timeout) return true;
  if (e.status === 502) return true;
  return /超时|timeout/i.test(String(e.message || ''));
}

export function collabOpLabel(op) {
  const map = {
    'broker.account': '写中继账号',
    'broker.start': '启动中继',
    'broker.delete-account': '删除中继账号',
    'broker.status': '看中继状态',
    prepare: '预留站点',
    verify: '复核组版本和配置',
    release: '释放站点',
    'broker.verify': '核对账号归属',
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

export function collabPollDue(hidden, tick) {
  if (!hidden) return true;
  return Number(tick) % 6 === 0;
}

export function collabDissolveMatch(typed, groupId) {
  return String(typed == null ? '' : typed).trim() === String(groupId == null ? '' : groupId).trim();
}

export function collabSameMember(site, member) {
  if (!site || !member) return false;
  const ss = collabCodeKey(site.origin || site.server);
  const ms = collabCodeKey(member.server || member.origin);
  if (!ss || !ms || ss !== ms) return false;
  return collabCodeKey(site.site || site.name) === collabCodeKey(member.site);
}

function memberRequest(m, op, body) {
  return { op, site: collabSiteArg(m), base: collabApiBase(m), member: collabMemberKey(m),
    method: body === undefined ? 'GET' : 'POST', path: '/v1/collab/' + op, body };
}

function operationFor(plan, steps) {
  const kind = plan.retryMode || plan.mode;
  const operationId = collabHex(16, bytes => crypto.getRandomValues(bytes));
  const target = plan.groupDoc || collabBuildGroup(plan, { rev: plan.plannedRev }, plan.updated_at);
  const stations = {};
  const original = plan.members.find(x => x.group)?.group;
  for (const m of plan.members) {
    const key = collabMemberKey(m);
    const actions = steps.filter(x => x.member === key && x.op !== 'test-broker').map(x => x.op);
    if (m.managementIssue || m.writeGuard?.protocol !== 1 || !m.site || !m.origin || stations[key]) {
      throw new Error(m.managementIssue || '无法核实站点身份和管理版本，请刷新后重试');
    }
    if (kind !== 'cover' && m.group && (m.group.rev !== original.rev ||
        collabGroupSig(m.group) !== collabGroupSig(original))) {
      throw new Error('各站点的组定义不一致，请先核对组版本');
    }
    stations[key] = {
      site: m.site, project_code: plan.project_code, group_id: plan.group_id, location: m.location,
      kind, actions, expected: { group: m.group || null, write_guard: m.writeGuard },
      target: kind === 'dissolve' ? null : ['rotate', 'start', 'stop'].includes(kind) ? m.group : target,
      confirm: kind === 'dissolve' ? plan.confirm : null
    };
  }
  const broker = steps.some(x => x.phase === 'broker') ? {
    operation_id: operationId, project_code: plan.project_code, group_id: plan.group_id, kind,
    port: Number(plan.broker?.port), expected: plan.broker?.state?.write_guard,
    ensure_running: kind !== 'dissolve'
  } : null;
  if (broker && (broker.expected?.protocol !== 1 || !plan.broker.origin)) throw new Error('无法核实中继管理版本，已保留原账号');
  // 用独立副本固定整个操作，包括重试时不再修改的条件和成员列表。
  return JSON.parse(JSON.stringify({ id: operationId, stations, broker }));
}

function managementRequest(plan, m, phase, action, input = null) {
  const op = plan.operation;
  const req = memberRequest(m, 'management', {
    operation_id: op.id, phase, plan: op.stations[collabMemberKey(m)], action, input
  });
  req.op = action || phase;
  return req;
}

function brokerRequest(plan, phase) {
  const b = plan.operation.broker;
  const remove = b.kind === 'dissolve';
  const body = { ...b, phase };
  if (phase === 'apply' && !remove) body.password = plan.secrets?.broker_password;
  return { method: 'POST', path: '/v1/broker/management', base: collabApiBase(plan.broker), site: '',
    op: phase === 'verify' ? 'broker.verify' : remove ? 'broker.delete-account' : 'broker.account', body };
}

function applied(data, target) {
  return !!target && data?.active === true && data.running_generation === target &&
    data.config_generation === target && data.pending_activation === false;
}

export async function collabPollActivate(step, plan, secrets, call, io) {
  const limit = io && io.activateWaitMs != null ? io.activateWaitMs : 120000;
  const gap = io && io.activateGapMs != null ? io.activateGapMs : 5000;
  const t0 = Date.now();
  const statusReq = memberRequest(collabMemberByKey(plan, step.member), 'status');
  for (;;) {
    const st = await call(statusReq);
    const data = collabUnwrap(st);
    if (applied(data, step.expected_generation)) return { data, polled: true };
    if (!step.expected_generation || data?.config_generation !== step.expected_generation) return null;
    if (io?.alive && !io.alive()) return null;
    if (Date.now() - t0 >= limit) return null;
    if (io && io.sleep) await io.sleep(gap);
    else await sleep(gap);
  }
}

async function execute(step, plan, io, result, completed) {
  const { op, member: key } = step;
  if (io.alive && !io.alive()) throw Object.assign(new Error('操作已取消'), { aborted: true });
  if (step.phase === 'broker') {
    const b = collabUnwrap(await io.call(brokerRequest(plan, 'apply')));
    if (b.verified !== true || b.username !== collabUsername(plan.group_id)) throw new Error('未收到托管账号回执');
    if (op === 'broker.delete-account') {
      if (!b.removed) throw new Error('账号清理未完成，请重试');
    } else {
      if (!b.running || b.desired !== 'running' || b.port !== Number(plan.broker.port) || !(b.reloaded || b.started)) {
        throw new Error('未确认中继已经载入账号并运行，请核对中继状态');
      }
      result.brokerReady = true;
    }
    return;
  }
  const m = collabMemberByKey(plan, key);
  if (!m) throw new Error('找不到成员');
  if (op === 'push' || op === 'pull') return io.call(memberRequest(m, op, {}));
  if (op === 'test-broker') {
    if (completed?.includes('activate')) return;
    const data = collabUnwrap(await io.call(memberRequest(m, op, {
      host: m.broker_host, port: Number(plan.broker.port), username: collabUsername(plan.group_id),
      password: plan.secrets?.broker_password, group_id: plan.group_id
    })));
    if (!data.reachable || data.subscribe_ok === false) throw new Error(data.message || '中继探测没通过');
    return;
  }
  const generation = result.generations[key];
  let receipt;
  if (completed?.includes(op)) {
    if (op !== 'activate') return;
    receipt = { replayed: true };
  } else {
    const input = op === 'config' ? collabMemberBody(plan, m, plan.secrets, false) : null;
    try {
      receipt = collabUnwrap(await io.call(managementRequest(plan, m, 'apply', op, input)));
      if (!receipt.completed?.includes(op)) throw new Error('未收到该步骤的执行回执');
    } catch (e) {
      if (op !== 'activate' || !collabActivateUncertain(e)) throw e;
      const polled = await collabPollActivate({ ...step, expected_generation: generation }, plan, null, io.call, io);
      if (!polled) throw e;
      receipt = polled.data;
    }
  }
  if (op === 'config') {
    if (!receipt.config?.generation || !(receipt.saved || receipt.replayed)) throw new Error('未收到保存后的配置代次');
    result.generations[key] = receipt.config.generation;
  }
  if (op === 'activate') {
    const status = receipt.replayed ? collabUnwrap(await io.call(memberRequest(m, 'status'))) : receipt.status || receipt;
    if (generation ? !applied(status, generation) : !(status.active && !status.pending_activation && !status.config_generation && !status.running_generation)) {
      throw new Error('未确认目标配置已应用，请刷新核对后重试');
    }
    result.activated_at[key] = receipt.activated_at || status.activated_at;
  }
}

export async function collabRunSteps(steps, plan, io) {
  const rows = steps.filter(s => s.op !== 'converge');
  const managed = rows.some(s => !['push', 'pull'].includes(s.op));
  const result = { ok: false, stopped: false, aborted: false, steps: [], members: {},
    activated_at: { ...plan.activated_at }, generations: { ...plan.generations },
    brokerError: null, brokerReady: !!plan.brokerReady };
  const reservations = [];
  const completed = {};
  for (const step of rows) if (step.member) result.members[step.member] = { ok: false, skipped: true };
  let stage = 'validate';
  let current;
  try {
    if (managed) {
      plan.operation ??= operationFor(plan, rows);
      // 所有站点先预留、再复核。任何一个站点拒绝时都不能进入账号或成员写入。
      for (const phase of ['prepare', 'verify']) {
        stage = phase;
        for (const m of plan.members) {
          if (io.alive && !io.alive()) throw new Error('操作已取消');
          current = m;
          const key = collabMemberKey(m);
          if (phase === 'prepare') reservations.push(m);
          const data = collabUnwrap(await io.call(managementRequest(plan, m, phase)));
          if (phase === 'prepare') {
            const actions = plan.operation.stations[key].actions;
            if (!data.prepared || !Array.isArray(data.completed) || data.completed.some((a, i) => a !== actions[i]) ||
                (data.completed.includes('config') && !data.completed.includes('delete-config') && !data.generation)) {
              throw new Error('站点未确认原计划或配置代次');
            }
            completed[key] = data.completed;
            if (data.generation) result.generations[key] = data.generation;
          } else if (!data.verified) throw new Error('组版本或配置未通过复核');
        }
      }
      if (plan.operation.broker) {
        current = null;
        stage = 'broker.verify';
        if (!collabUnwrap(await io.call(brokerRequest(plan, 'verify'))).verified) throw new Error('中继未确认账号归属');
      }
    }
    result.ok = true;
    for (const wave of [...new Set(rows.map(s => s.wave || 0))].sort((a, b) => a - b)) {
      const batch = rows.filter(s => (s.wave || 0) === wave);
      await Promise.all([...new Set(batch.map(s => s.member))].map(async key => {
        for (const step of batch.filter(s => s.member === key)) {
          try {
            await execute(step, plan, io, result, completed[key]);
            result.steps.push({ ...step, ok: true });
            if (key) result.members[key] = { ok: true };
          } catch (e) {
            const message = collabErrMessage(e);
            result.ok = false;
            result.aborted ||= !!e.aborted;
            result.steps.push({ ...step, ok: false, message });
            if (key) result.members[key] = { ok: false, failedOp: step.op, message };
            else {
              result.stopped = true;
              result.brokerError = { op: step.op, message };
            }
            return;
          }
        }
      }));
      if (!result.ok) break;
    }
    return collabApplyPrior(result, plan);
  } catch (e) {
    const message = collabErrMessage(e);
    result.ok = false;
    result.stopped = true;
    result.preflightError = { op: stage, message, member: current && collabMemberKey(current) };
    if (current) result.members[collabMemberKey(current)] = { ok: false, failedOp: stage, message };
    else result.brokerError = { op: stage, message };
    return collabApplyPrior(result, plan);
  } finally {
    const releases = await Promise.allSettled(reservations.map(async m => {
      const data = collabUnwrap(await io.call(managementRequest(plan, m, 'release')));
      if (data.reserved !== false) throw new Error('未确认释放');
    }));
    result.releasePending = reservations.filter((_, i) => releases[i].status === 'rejected').map(m => m.location);
  }
}

export async function collabRunDeploy(plan, io) {
  const mode = plan && plan.mode;
  if (mode !== 'retry' && !(mode === 'rotate' && plan.members?.length === 1)) {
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

export async function collabPrecheck(plan, secrets, call) {
  const rows = [];
  let brokerOk = false;
  let brokerMsg = '';
  try {
    const res = await call({ op: 'broker.status', method: 'GET', base: collabApiBase(plan.broker), site: '',
      path: '/v1/broker/status?port=' + encodeURIComponent(String(plan.broker.port)) });
    const ready = collabBrokerReady(collabUnwrap(res));
    if (ready.ok && collabUnwrap(res).write_guard?.protocol !== 1) throw new Error('请先升级中继代理');
    if (ready.ok) plan.broker.state = collabUnwrap(res);
    brokerOk = ready.ok;
    brokerMsg = ready.message;
  } catch (e) {
    brokerMsg = collabErrMessage(e);
  }
  rows.push({ kind: 'broker', ok: brokerOk, message: brokerMsg });
  const memberRows = await Promise.all(((plan && plan.members) || []).map(async m => {
    const key = collabMemberKey(m);
    if (m.managementIssue || !m.writeGuard) return { kind: 'member', member: key, ok: false, message: m.managementIssue || '缺少配置版本' };
    const req = memberRequest(m, 'config', collabMemberBody(plan, m, secrets, true));
    req.method = 'PUT';
    try {
      await call(req);
      return { kind: 'member', member: key, ok: true, message: '预检通过' };
    } catch (e) {
      return { kind: 'member', member: key, ok: false, message: collabErrMessage(e) };
    }
  }));
  return { ok: brokerOk && memberRows.every(r => r.ok), rows: rows.concat(memberRows) };
}

// 计算单个成员在 S17 卡片内的局部错误提示（如自有库重叠）
export function collabMemberIssueText(memberIdx, check) {
  const errs = (check && check.errors) || [];
  const msgs = [];
  for (let i = 0; i < errs.length; i++) {
    const e = errs[i];
    if (e.index === memberIdx || e.a === memberIdx || e.b === memberIdx) msgs.push(e.message);
  }
  return msgs.join('；');
}

export function collabSetHtml(el, html) {
  if (!el || el._h === html) return;
  el._h = html;
  el.innerHTML = html;
}

export function collabLinkUp(snap) {
  const st = snap && snap.status;
  if (!st) return false;
  return st.publisher && st.publisher.state === 'connected' && st.subscriber && st.subscriber.state === 'connected';
}

export function collabAllQuiet(entries) {
  let known = 0;
  for (let i = 0; i < entries.length; i++) {
    const st = entries[i].snap && entries[i].snap.status;
    if (!st) continue;
    known += 1;
    if (st.active || st.intent === 'active') return false;
  }
  return known > 0;
}

export function collabDeadItems(snap) {
  const box = snap && snap.inbox;
  const items = !box ? [] : (Array.isArray(box) ? box : (box.items || []));
  const out = [];
  for (let i = 0; i < items.length; i++) if (items[i] && items[i].state === 'dead') out.push(items[i]);
  return out;
}

export function collabDeadCount(entry) {
  const box = entry.snap && entry.snap.status && entry.snap.status.inbox;
  if (box && box.dead != null) return Number(box.dead) || 0;
  return collabDeadItems(entry.snap).length;
}

export function collabInboxTotals(entries) {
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

export function collabLagTotals(entries) {
  const valid = [];
  let issue = '';
  let total = 0;
  for (const { snap, expected } of entries) {
    const peers = snap?.peers;
    const targets = expected || (peers?.items || []).map(it => it?.location);
    if (!targets.length && !expected) { issue ||= manifestIssue(peers); total++; }
    for (const target of targets) {
      total++;
      const items = peers?.items?.filter(it => collabCodeKey(it?.location) === collabCodeKey(target));
      const reason = manifestIssue({ items }, [target]);
      if (reason || items.length !== 1) issue ||= reason || '清单重复';
      else valid.push(items[0]);
    }
  }
  if (!total) return { behind: null, maxLag: null, issue: '无对端', valid: 0, total };
  const sum = collabLagSummary({ items: valid });
  return { ...sum, behind: issue && !sum.behind ? null : sum.behind, maxLag: issue ? null : sum.maxLag, issue, valid: valid.length, total };
}

export function collabClock(s) {
  const t = parseTs(s);
  if (isNaN(t)) return '—';
  return fmtClock(t);
}

export function collabInboxWord(it) {
  const state = it && it.state;
  if (state === 'settlement_pending') return { cls: 'warn', text: '待结算' };
  if (state === 'quarantined') return { cls: 'bad', text: '已隔离' };
  if (state === 'dead') return { cls: 'bad', text: '死信' };
  if (state === 'done' && it.last_status === 'skipped') return { cls: 'off', text: '已跳过' };
  if (state === 'done') return { cls: 'ok', text: '已落盘' };
  if (state === 'running') return { cls: 'warn', text: '传输中' };
  if (state === 'pending') return { cls: 'warn', text: '待处理' };
  if (state === 'superseded') return { cls: 'off', text: '已取代' };
  return { cls: 'off', text: state || '未知' };
}

export function collabRecentItems(entries) {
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


// ── 改签名的函数（方案 §3.4）：逻辑和旧分片 j-collab.js 一样，原来读的顶层状态和环境值改成入参，由 stores/collabStore.ts 传进来。
// 入参用旧的顶层变量名（collabProjects、collabDraft、collabFleet…），函数体照旧；只有调用别的改签名函数的地方补上入参。
// 这一段不参加逐字节比对 ──

// 旧的 collabProjectByKey(key)：原来读顶层的 collabProjects
export function collabProjectByKey(collabProjects, key) {
  for (let i = 0; i < collabProjects.length; i++) if (collabProjects[i].key === key) return collabProjects[i];
  return null;
}

// 旧的 collabDraftMember(key)：原来读顶层的 collabDraft
export function collabDraftMember(collabDraft, key) {
  const list = (collabDraft && collabDraft.members) || [];
  for (let i = 0; i < list.length; i++) if (collabMemberKey(list[i]) === key) return list[i];
  return null;
}

// 旧的 collabOpenBucket()：原来读顶层的 collabProjects、collabGroupKey
export function collabOpenBucket(collabProjects, collabGroupKey) {
  const project = collabProjectByKey(collabProjects, collabGroupKey);
  if (!project || !project.group || !project.group.buckets.length) return null;
  return { project: project, bucket: project.group.buckets[0] };
}

// 旧的 collabAllGroups()：原来读顶层的 collabProjects
export function collabAllGroups(collabProjects) {
  const out = [];
  for (let i = 0; i < collabProjects.length; i++) {
    const sites = collabProjects[i].sites || [];
    for (let j = 0; j < sites.length; j++) if (sites[j].group && sites[j].group.group_id) out.push(sites[j].group);
  }
  return out;
}

// 旧的 collabDraftBroker()：原来读顶层的 collabDraft、collabFleet
export function collabDraftBroker(collabDraft, collabFleet) {
  const origin = (collabDraft && collabDraft.brokerOrigin) || '';
  let found = null;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) if (fleet[i] && fleet[i].origin === origin) found = fleet[i];
  return {
    origin: origin,
    base: found ? found.base : origin,
    host: collabHost(origin),
    port: Number((collabDraft && collabDraft.brokerPort) || 1883),
    state: found?.broker,
    name: found ? (found.name || '') : ''
  };
}

// 旧的 collabIntendGroupId()：原来读顶层的 collabDraft
export function collabIntendGroupId(collabDraft) {
  if (!collabDraft) return '';
  if (collabDraft.group_id) return String(collabDraft.group_id).trim();
  return collabDefaultGroupId(collabDraft.project_code);
}

// 旧的 collabShellKey()：原来读顶层的 collabStage、collabDraft、collabGroupKey
export function collabShellKey({ collabStage, collabDraft, collabGroupKey }) {
  const d = collabDraft;
  return [collabStage, d && d.project_code || '', d && d.mode || '', collabGroupKey].join('|');
}

// 旧的 collabSummaryText()：原来读顶层的 collabStage、collabSecrets、collabBusy、collabLive、collabResult、collabFleet。
// collabSecrets 只看有没有
export function collabSummaryText({ collabStage, collabSecrets, collabBusy, collabLive, collabResult, collabFleet }) {
  if (collabStage === 'members' || collabStage === 'broker') return '勾选要进组的站点（至少两个），并选一台装了中继程序的服务器作为 broker。';
  if (collabStage === 'assign' || collabStage === 'check') return '给每个成员定 location 并勾自有库，右栏实时做前置校验与组网拓扑预览。';
  if (collabStage === 'precheck') return collabSecrets ? '密钥已在本页生成，只留在内存里，这里不显示。刷新或关掉页面后要轮换。' : '还没有生成本次下发的密钥。';
  if (collabStage === 'progress') return collabBusy ? (collabLive || '正在下发…') : (collabResult && collabResult.ok ? '下发做完了' : '下发停在失败的那一步');
  if (collabStage === 'status') return '';
  if (collabFleet == null) return '正在读取各台服务器上的同工程站点…';
  return '按工程把各台服务器上的同工程站点编成一组，经一台中继互相收发模型库。';
}

// 旧的 collabServerNameOf(origin)：原来读顶层的 collabFleet
export function collabServerNameOf(collabFleet, origin) {
  const fleet = collabFleet || [];
  const key = collabCodeKey(origin);
  for (let i = 0; i < fleet.length; i++) {
    if (fleet[i] && key && collabCodeKey(fleet[i].origin) === key) return fleet[i].name || collabHost(origin);
  }
  return collabHost(origin);
}

// 旧的 collabStatusEntries(open)：原来读顶层的 collabSnap
export function collabStatusEntries(collabSnap, open) {
  if (!open) return [];
  const latest = open.bucket.latest || {};
  const sites = (open.project && open.project.sites) || [];
  const rows = (collabSnap && collabSnap.rows) || [];
  return (latest.members || []).map(member => {
    const site = sites.find(s => collabSameMember(s, member));
    const key = site ? collabMemberKey(site) : collabMemberKey({ origin: member.server, site: member.site });
    const snap = rows.find(row => row.key === key);
    const expected = latest.members.filter(m => m !== member).map(m => m.location);
    return { expected, member: member, site: site || null, key: key, snap: snap || {} };
  });
}

// 旧的 collabPlanFromDraft()：原来读顶层的 collabDraft、collabSecrets，经 collabDraftBroker() 读 collabFleet
export function collabPlanFromDraft({ collabDraft, collabFleet, collabSecrets }) {
  const draft = collabDraft || {};
  const now = new Date().toISOString();
  const broker = collabDraftBroker(collabDraft, collabFleet);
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
    groupRev: m.groupRev, group: m.group, writeGuard: m.writeGuard, config: m.config, managementIssue: m.managementIssue,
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

// 旧的 collabFillHosts()：原来读顶层的 collabDraft，经 collabDraftBroker() 读 collabFleet。和以前一样就地改草稿里的成员
export function collabFillHosts(collabDraft, collabFleet) {
  const broker = collabDraftBroker(collabDraft, collabFleet);
  (collabDraft.members || []).forEach(m => {
    if (!m.picked) return;
    if (!m.broker_host_edited) m.broker_host = brokerHostFor(m, broker);
    if (!m.advertise_edited) m.advertise_base = collabAdvertiseFor(m) || m.advertise_base;
  });
}

// 旧的 collabMakeDraft(project, mode)：原来读顶层的 collabSecrets，并直接写 collabDraft、collabSecrets、collabPrecheckRows、
// collabResult、collabConverge。现在返回新的草稿和要留的密钥，由 store 写回去并清掉另外三个
export function collabMakeDraft(project, mode, collabSecrets) {
  const bucket = project.group && project.group.buckets[0];
  const keepExisting = (mode === 'add' || mode === 'edit') && !!bucket;
  const gid = keepExisting ? bucket.group_id : collabDefaultGroupId(project.code);
  const members = project.sites.map(s => {
    const prev = bucket && (bucket.latest.members || []).find(m => collabSameMember(s, m));
    const inGroup = !!(prev || (bucket && collabCodeKey(s.configGroupId) === collabCodeKey(gid)));
    return {
      origin: s.origin, base: s.base, serverName: s.serverName, site: s.site, siteKey: s.siteKey, isDefault: s.isDefault,
      code: s.code, backend: s.backend, backendPort: s.backendPort, configGroupId: s.configGroupId,
      groupRev: s.groupRev, group: s.group, writeGuard: s.writeGuard, config: s.config, managementIssue: s.managementIssue,
      location: (prev && prev.location) || defaultLocation({ name: s.serverName, origin: s.origin }, s.site || 'site'),
      location_dbs: prev && prev.location_dbs ? prev.location_dbs.slice() : [],
      broker_host: (prev && prev.broker_host) || '',
      broker_host_edited: !!(prev && prev.broker_host),
      advertise_base: (prev && prev.advertise_base) || collabAdvertiseFor(s),
      advertise_edited: !!(prev && prev.advertise_base),
      picked: keepExisting && inGroup, locked: keepExisting && inGroup,
      dbnums: null, dbnumsErr: '', joined_at: (prev && prev.joined_at) || ''
    };
  });
  const keepSecrets = keepExisting ? collabSecrets : null;
  const draft = {
    mode: mode, project_code: project.code, projectKey: project.key, group_id: gid,
    brokerOrigin: (keepExisting && bucket.latest.broker && bucket.latest.broker.server) || '',
    brokerPort: (keepExisting && bucket.latest.broker && bucket.latest.broker.port) || 1883,
    members: members, plannedRev: null, forceRotate: false
  };
  return { draft: draft, secrets: keepSecrets };
}

// 旧的 collabServerCapsOf(member)：原来读顶层的 collabFleet 和面板的 agentInfo
export function collabServerCapsOf({ collabFleet, agentInfo }, member) {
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

// 旧的 collabBrokerBase(group)：原来读顶层的 collabFleet 和全局的 location
export function collabBrokerBase({ collabFleet, location }, group) {
  const origin = group && group.broker && group.broker.server;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) if (fleet[i] && fleet[i].origin === origin) return fleet[i].base;
  if (origin && typeof location !== 'undefined' && origin === location.origin) return '';
  return origin || '';
}

// 旧的 collabStatusPlan()：原来经 collabOpenBucket() 读 collabProjects、collabGroupKey，读 collabSecrets，
// 经 collabBrokerBase() 读 collabFleet 和 location
export function collabStatusPlan({ collabProjects, collabGroupKey, collabFleet, collabSecrets, location }) {
  const open = collabOpenBucket(collabProjects, collabGroupKey);
  if (!open) return null;
  const latest = open.bucket.latest;
  const members = (latest.members || []).map(member => {
    const site = (open.project.sites || []).find(s => collabSameMember(s, member));
    if (!site) return null;
    return {
      origin: site.origin,
      base: site.base,
      site: member.site,
      siteKey: site.siteKey,
      location: member.location,
      location_dbs: member.location_dbs || [],
      broker_host: member.broker_host,
      advertise_base: member.advertise_base,
      code: latest.project_code,
      groupRev: site.groupRev, group: site.group, writeGuard: site.writeGuard, config: site.config, managementIssue: site.managementIssue,
      joined_at: member.joined_at, agent_url: member.agent_url,
      serverName: site.serverName
    };
  });
  // 全组操作需要完整的站点路由，不能对缺失的成员使用本机默认站点。
  if (members.includes(null) || open.project.group.buckets.length > 1 || !collabFleet?.some(s => s.origin && s.origin === latest.broker?.server)
    || open.bucket.behind?.some(r => r.rev === open.bucket.maxRev)) return null;
  return {
    mode: 'create',
    group_id: latest.group_id,
    project_code: latest.project_code,
    groupDoc: latest,
    broker: { state: collabFleet.find(s => s.origin === latest.broker?.server)?.broker, origin: (latest.broker && latest.broker.server) || '', base: collabBrokerBase({ collabFleet, location }, latest), host: latest.broker && latest.broker.host, port: latest.broker && latest.broker.port },
    members: members,
    plannedRev: latest.rev,
    secrets: collabSecrets,
    updated_at: new Date().toISOString()
  };
}

// 旧的 collabFirewallText()：原来读顶层的 collabDraft、collabFleet
export function collabFirewallText(collabDraft, collabFleet) {
  const origin = collabDraft && collabDraft.brokerOrigin;
  const fleet = collabFleet || [];
  for (let i = 0; i < fleet.length; i++) {
    const broker = fleet[i]?.broker;
    if (broker?.firewall && (!origin || fleet[i].origin === origin) && (!collabDraft || Number(collabDraft.brokerPort) === Number(broker.port || 1883))) {
      return String(broker.firewall.command || '');
    }
  }
  return '';
}

// 旧的 collabSelectedEdge()：原来读顶层的 collabTopoSel、collabTopoCache
export function collabSelectedEdge({ collabTopoSel, collabTopoCache }) {
  if (!collabTopoSel || collabTopoSel.indexOf('edge:') !== 0) return null;
  const key = collabTopoSel.slice(5);
  const edges = (collabTopoCache && collabTopoCache.edges) || [];
  for (let i = 0; i < edges.length; i++) if (edges[i].key === key) return edges[i];
  return null;
}
