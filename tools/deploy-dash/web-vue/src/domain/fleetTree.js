// 侧栏的站点树：把各台服务器上的站点按工程归并。
//
// 一条站点记录来自 `GET /v1/sites`（本页所在的那台用已经读到的清单，其余的由巡检顺带读）。
// 工程代号（`code`）优先做归并键；没有代号时用工程名（`name`，不分大小写）。
// 只有出现在两台及以上服务器上的工程才收成项目组，其余保持原来的服务器行，避免单机场景多出一层嵌套。
import { hostOf } from './core.js';
import { siteKey, siteRowInfo } from './servers.js';

/** 组网状态的键：服务器地址（本页所在的那台是空串）加站点取值（默认站点是空串） */
export function collabKeyOf(base, key) {
  return (base || '') + '\u0000' + (key || '');
}

/** 一个站点按哪个工程归并：有工程代号用代号，没有用工程名；都没有返回空串（不归并） */
export function projectKeyOf(row) {
  const code = String((row && row.code) || '').trim().toLowerCase();
  if (code) return 'code:' + code;
  const name = String((row && row.name) || '').trim().toLowerCase();
  return name ? 'name:' + name : '';
}

function defaultRow(cached) {
  return {
    name: String((cached && cached.name) || ''),
    is_default: true,
    state: 'configured',
    dir: '',
    ports: null,
    version: '',
    services: null,
    code: ''
  };
}

function sitePorts(row) {
  const p = row && row.ports;
  if (!p) return '';
  return `端口：数据库 ${p.database} · 后端 ${p.backend} · rs-server ${p.rs_server} · 前端 ${p.frontend}`;
}

export function netOf(collab) {
  if (!collab || !collab.configured) return { tone: 'off', tip: '未组网' };
  const id = String(collab.group_id || '').trim();
  const prefix = '已组网' + (id ? ' ' + id : '');
  if (collab.active && collab.degraded) return { tone: 'warn', tip: prefix + ' · 连接异常' };
  if (collab.active) return { tone: 'ok', tip: prefix + ' · 实时同步中' };
  return { tone: 'warn', tip: prefix + ' · 已配置，未启动' };
}

function isServerFailure(cached) {
  if (!cached || cached.health !== 'bad') return false;
  const word = String(cached.word || '');
  return word === '离线' || word === '未授权' || word === '版本不符' || word === '内容异常' || word.startsWith('HTTP ');
}

function makeNode(server, row, ctx) {
  const base = server.base || '';
  const key = siteKey(row);
  const gone = row.state === 'missing';
  const isCurrentServer = !!server.isCurrent;
  const isActiveSite = base === ctx.currentBase && key === ctx.curSite && !!ctx.activeSiteInfo;
  const serverFail = !row.is_default && !isActiveSite && isServerFailure(ctx.fleetCache[base]);
  const info = serverFail
    ? ctx.fleetCache[base]
    : siteRowInfo(row, {
        curSite: base === ctx.currentBase ? ctx.curSite : '\u0000',
        activeSiteInfo: base === ctx.currentBase ? ctx.activeSiteInfo : null,
        fleetCache: ctx.fleetCache,
        activeBase: base
      });
  const health = info.health || 'idle';
  const word = info.word || '—';
  const addr = isCurrentServer ? ctx.pageHost : hostOf(base);
  const serverLabel = isCurrentServer ? '本机' : (String(server.name || '').trim() || addr);
  const title = String(row.name || '').trim() || (isCurrentServer ? '当前站点' : serverLabel);
  const collab = ctx.siteCollab[collabKeyOf(base, key)] || null;
  const net = netOf(collab);
  const many = ctx.siteCount > 1;
  const defaultTag = many && !!row.is_default;
  const tip = [
    '站点 ' + title + (defaultTag ? '（默认站点，装在安装目录里）' : ''),
    '服务器 ' + serverLabel + (addr ? ' · ' + addr : ''),
    sitePorts(row),
    row.version ? '程序版本 ' + row.version : '',
    info.full || info.word || '',
    net.tip,
    gone ? '把它的文件夹放回原处，再重启代理' : ''
  ].filter(Boolean).join('\n');
  return {
    kind: 'site',
    base,
    isCurrentServer,
    siteKey: key,
    isActive: base === ctx.currentBase && key === ctx.curSite,
    gone,
    title,
    serverLabel,
    addr,
    health,
    word,
    full: info.full || word,
    defaultTag,
    code: String(row.code || '').trim(),
    collabConfigured: !!(collab && collab.configured),
    collabActive: !!(collab && collab.active),
    collabDegraded: !!(collab && collab.configured && collab.active && collab.degraded),
    groupId: collab && collab.group_id ? String(collab.group_id) : '',
    netTone: net.tone,
    netTip: net.tip,
    tip
  };
}

function makeGroup(key, nodes) {
  const title = nodes.map((n) => n.title).find((t) => t && t !== '当前站点') || key;
  const code = nodes.map((n) => n.code).find(Boolean) || '';
  const on = nodes.filter((n) => n.collabConfigured);
  const activeOk = on.filter((n) => n.collabActive && !n.collabDegraded);
  const ids = [];
  for (const n of on) if (n.groupId && ids.indexOf(n.groupId) < 0) ids.push(n.groupId);
  const allGood = on.length === nodes.length && activeOk.length === nodes.length && ids.length <= 1;
  const tone = on.length === 0 ? 'off' : allGood ? 'ok' : 'warn';
  let tip = '未组网';
  if (on.length) {
    const suffix = ids.length > 1
      ? ' · 组标识不一致'
      : allGood
        ? ' · 实时同步中'
        : on.some((n) => n.collabDegraded)
          ? ' · 连接异常'
          : activeOk.length === 0
            ? ' · 已配置，未启动'
            : ' · 部分未启动';
    tip = `已组网 ${on.length}/${nodes.length} 个站点` + (ids.length ? ' · ' + ids.join('、') : '') + suffix;
  }
  for (const n of nodes) {
    n.tag = n.defaultTag ? '默认' : (n.title && n.title !== title ? n.title : '');
    n.inProject = true;
  }
  return {
    kind: 'project',
    key,
    title,
    code,
    sites: nodes,
    netTone: tone,
    netTip: tip,
    current: nodes.some((n) => n.isCurrentServer || n.isActive)
  };
}

/**
 * 由服务器行、各台的站点清单和组网状态算出侧栏要画的东西。
 * 返回 `groups`（两台及以上服务器共有的工程）和 `ungrouped`（其余站点，顺序跟着服务器）。
 */
export function buildFleetTree(input) {
  const servers = Array.isArray(input && input.servers) ? input.servers : [];
  const currentBase = (input && input.currentBase) || '';
  const currentSites = input && Array.isArray(input.currentSites) ? input.currentSites : null;
  const sitesByBase = (input && input.sitesByBase) || {};
  const fleetCache = (input && input.fleetCache) || {};
  const ctx = {
    currentBase,
    curSite: (input && input.curSite) || '',
    activeSiteInfo: (input && input.activeSiteInfo) || null,
    fleetCache,
    siteCollab: (input && input.siteCollab) || {},
    pageHost: (input && input.pageHost) || '',
    siteCount: 1
  };
  const ungrouped = [];
  const buckets = new Map();
  let sequence = 0;
  servers.forEach((server) => {
    const base = server.base || '';
    const cachedRows = Array.isArray(sitesByBase[base]) && sitesByBase[base].length ? sitesByBase[base] : null;
    let rows = base === currentBase
      ? (currentSites && currentSites.length ? currentSites : cachedRows)
      : cachedRows;
    if (!rows || !rows.length) rows = [defaultRow(fleetCache[base])];
    ctx.siteCount = rows.length;
    rows.forEach((row, index) => {
      const node = makeNode(server, row, ctx);
      node.order = sequence++;
      node.siteOrder = index;
      const key = projectKeyOf(row);
      if (!key) {
        ungrouped.push(node);
        return;
      }
      if (!buckets.has(key)) buckets.set(key, []);
      buckets.get(key).push(node);
    });
  });
  const groups = [];
  buckets.forEach((nodes, key) => {
    if (new Set(nodes.map((n) => n.base)).size < 2) { ungrouped.push(...nodes); return; }
    groups.push(makeGroup(key, nodes));
  });
  groups.sort((a, b) => (a.current === b.current ? (a.title < b.title ? -1 : a.title > b.title ? 1 : 0) : (a.current ? -1 : 1)));
  ungrouped.sort((a, b) => (a.order - b.order));
  return { groups, ungrouped };
}
