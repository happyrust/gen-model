// 对拍两份请求记录（web-walk.js --reqlog 写的），规范 048 的 SC-2：新页面发给面板服务的请求要和旧页面一致。
//   node reqlog-diff.js <旧页面.jsonl> <新页面.jsonl> [--ignore-query k1,k2] [--ignore-body k1,k2] [--paths <正则>] [--writes-by-origin]
//                       [--ports 新=旧,新=旧]
//
// 规则：
//   写请求（GET 以外）：逐条比，顺序、目标、路径、查询串、请求体、带没带令牌、自定义头的名字都要一致。
//   读请求（GET）：按「目标、路径、查询键的集合」比有没有，不比次数——轮询发几次和时机有关。
//   路径里纯数字的一段（任务号这类，模拟代理每次运行接着往下编）不比具体的数，只比位置：/v1/jobs/12 和 /v1/jobs/20 算同一种。
//   发往别的服务器的请求，目标只比协议和主机名，不比端口：模拟代理起在哪个端口是环境的事（缺省的被占着就得换一个）。
//   浏览器替跨源请求发的预检（OPTIONS）不是页面自己发的，先后也没有定数，不参加比对。
//   --ignore-query / --ignore-body：每次都变的查询参数或请求体字段（时间戳、随机数），只比有没有这个键，不比值。
//   --paths <正则>：只比路径符合这个正则的请求。新页面分里程碑做，还没做到的页面不会发它们的请求，
//                  每个里程碑用它只比已经做完的那些接口；M6 全量对拍时不加这个参数。
//   --writes-by-origin：写请求按发往哪台分成几串，每串各比各的先后，串和串之间谁先谁后不比。页面同时给几台发请求时用
//                       （异地协同的下发：各成员一串、彼此并发，台与台之间的先后看各台应答的快慢，每次不同）。
//                       哪台是哪台按它在记录里第一次出现（读写都算）的先后认，端口照旧不比。
//   --ports 新=旧,…：这次的模拟代理没起在录基线时的端口（缺省的被占着）。新页面请求体和查询串里写到的「主机:端口」，
//                    端口在表里的先换回基线时的再比；只换表里列的，换回来还对不上的照样算不一致。
// 全部一致退出码 0，有差异退出码 1，用法不对退出码 2。
'use strict';
const fs = require('fs');

const [, , fileA, fileB, ...rest] = process.argv;
if (!fileA || !fileB) {
  console.error('用法: node reqlog-diff.js <旧页面.jsonl> <新页面.jsonl> [--ignore-query k1,k2] [--ignore-body k1,k2] [--paths <正则>]');
  process.exit(2);
}
const list = name => { const i = rest.indexOf(name); return new Set(i >= 0 ? String(rest[i + 1] || '').split(',').filter(Boolean) : []); };
const ignoreQuery = list('--ignore-query');
const ignoreBody = list('--ignore-body');
const pathsArg = rest.indexOf('--paths') >= 0 ? String(rest[rest.indexOf('--paths') + 1] || '') : '';
const onlyPaths = pathsArg ? new RegExp(pathsArg) : null;
const byOrigin = rest.includes('--writes-by-origin');
const portMap = new Map([...list('--ports')].map(p => p.split('=')).filter(([n, o]) => /^\d+$/.test(n) && /^\d+$/.test(o)));
const mapPorts = x => {
  if (typeof x === 'string') return x.replace(/\b(localhost|\d{1,3}(?:\.\d{1,3}){3}):(\d+)\b/g, (m, host, port) => (portMap.has(port) ? `${host}:${portMap.get(port)}` : m));
  if (Array.isArray(x)) return x.map(mapPorts);
  if (x && typeof x === 'object') return Object.fromEntries(Object.entries(x).map(([k, v]) => [k, mapPorts(v)]));
  return x;
};
const load = f => fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map(l => JSON.parse(l))
  .filter(r => r.method !== 'OPTIONS' && (!onlyPaths || onlyPaths.test(String(r.path))));

// 请求体：键排序；要忽略的字段只留个占位
const norm = x => {
  if (Array.isArray(x)) return x.map(norm);
  if (x && typeof x === 'object') {
    return Object.fromEntries(Object.keys(x).sort().map(k => [k, ignoreBody.has(k) ? '(不比)' : norm(x[k])]));
  }
  return x;
};
const pathOf = r => String(r.path).replace(/\/\d+(?=\/|$)/g, '/:n');
const queryOf = r => (r.query || []).map(q => (ignoreQuery.has(q.split('=')[0]) ? q.split('=')[0] + '=(不比)' : q));
const originOf = r => String(r.origin || '').replace(/:\d+$/, ':(端口)');
const writeKey = r => JSON.stringify([r.method, originOf(r), pathOf(r), queryOf(r), !!r.auth, r.xHeaders || [], norm(r.body)]);
const readKey = r => JSON.stringify([originOf(r), pathOf(r), [...new Set((r.query || []).map(q => q.split('=')[0]))].sort()]);
const show = r => `${r.method} ${r.origin || ''}${r.path}${(r.query || []).length ? '?' + r.query.join('&') : ''}${r.body ? ' ' + JSON.stringify(r.body).slice(0, 200) : ''}  （第 ${r.step} 步 ${r.op}${r.label ? '：' + String(r.label).slice(0, 40) : ''}）`;

const a = load(fileA);
const b = load(fileB).map(r => (portMap.size ? { ...r, query: mapPorts(r.query), body: mapPorts(r.body) } : r));
const isWrite = r => r.method !== 'GET';
const wa = a.filter(isWrite);
const wb = b.filter(isWrite);
const problems = [];

// 写请求排成几串比：缺省整份记录一串；--writes-by-origin 时按发往哪台分串。
// 规整掉端口以后一样的几台（本机上起的几个模拟代理），按它们第一次出现的先后叫第 1 台、第 2 台
const writeRuns = list => {
  if (!byOrigin) return new Map([['', list.filter(isWrite)]]);
  const seen = new Map();
  const runs = new Map();
  for (const r of list) {
    const norm = originOf(r);
    if (!seen.has(norm)) seen.set(norm, []);
    const hosts = seen.get(norm);
    if (!hosts.includes(r.origin || '')) hosts.push(r.origin || '');
    if (!isWrite(r)) continue;
    const key = (norm || '本页') + ' 第 ' + (hosts.indexOf(r.origin || '') + 1) + ' 台';
    if (!runs.has(key)) runs.set(key, []);
    runs.get(key).push(r);
  }
  return runs;
};
const runsA = writeRuns(a);
const runsB = writeRuns(b);
for (const key of new Set([...runsA.keys(), ...runsB.keys()])) {
  const xa = runsA.get(key) || [];
  const xb = runsB.get(key) || [];
  const tag = key ? `（发往${key}）` : '';
  for (let i = 0; i < Math.max(xa.length, xb.length) && problems.length < 20; i++) {
    if (!xa[i]) problems.push(`写请求${tag} #${i + 1}：新页面多发了一条\n    新：${show(xb[i])}`);
    else if (!xb[i]) problems.push(`写请求${tag} #${i + 1}：新页面少发了一条\n    旧：${show(xa[i])}`);
    else if (writeKey(xa[i]) !== writeKey(xb[i])) problems.push(`写请求${tag} #${i + 1} 不一致\n    旧：${show(xa[i])}\n    新：${show(xb[i])}`);
  }
  if (problems.length >= 20) { problems.push('（写请求的差异太多，后面的不列了）'); break; }
}

const ra = new Map(a.filter(r => !isWrite(r)).map(r => [readKey(r), r]));
const rb = new Map(b.filter(r => !isWrite(r)).map(r => [readKey(r), r]));
for (const [k, r] of ra) if (!rb.has(k)) problems.push(`读请求：新页面没有发过\n    旧：${show(r)}`);
for (const [k, r] of rb) if (!ra.has(k)) problems.push(`读请求：旧页面没有发过\n    新：${show(r)}`);

if (onlyPaths) console.log(`只比路径符合 ${onlyPaths} 的请求`);
if (portMap.size) console.log(`新页面请求体与查询串里的端口先换回基线时的再比：${[...portMap].map(([n, o]) => `${n} → ${o}`).join('、')}`);
console.log(`旧页面：写请求 ${wa.length} 条，读请求 ${ra.size} 种（共 ${a.length - wa.length} 条）`);
console.log(`新页面：写请求 ${wb.length} 条，读请求 ${rb.size} 种（共 ${b.length - wb.length} 条）`);
if (problems.length) {
  for (const p of problems) console.log('不一致：' + p);
  console.log(`== 有 ${problems.length} 处不一致`);
  process.exit(1);
}
console.log('== 请求一致');
