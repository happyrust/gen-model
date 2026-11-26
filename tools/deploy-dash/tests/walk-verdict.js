// 判定一次新页面的走查够不够里程碑的出口（规范 048）：
//   node walk-verdict.js <走查结果目录> --milestone M1 [--mode embedded|proxy] [--dist <web-vue/dist/index.html>] [--plan <walk-plan.json>]
//
// <走查结果目录> 是 walk-all.ps1 / walk-embedded.ps1 的 -Out。要过什么写在 walk-plan.json 的 milestones 里。
// 依次查下面几件事，全过退出码 0，有一件不过退出码 1，用法或环境不对退出码 2：
//   1. 跑的是当前的构建产物：summary.txt 里页面的 sha256 开头和 dist/index.html 的一样；该跑的轮都跑了。
//      内嵌模式（缺省，里程碑出口用）下页面地址就是模拟代理的地址；代理模式（日常用）下不是。
//   2. 断言不比旧页面的基线差：基线里通过的断言这次都通过，基线里没有的步骤失败（STEP-FAIL）这次也不能有。
//      只做了一部分的场景（plan 里写了 required）只看列出的那些断言。
//   3. 请求和基线一致：reqlog-diff.js，里程碑期间只比 plan 里 paths 圈定的接口。
//      出口登记了 ports（走查换了端口）时，新页面请求里写到的这些端口先换回基线的再比（reqlog-diff.js --ports）。
//   4. 截图和基线一致：shot-diff.js，超出容差的每一张都要在 plan 的 shots 里登记了原因。
//   5. 页面结构和基线一致：dom-diff.js 比场景里 dom 操作存下的结构（元素、类名、属性、文字），不一样的每一份都要在 plan 的 dom 里登记了原因。
//      基线里没有结构记录的轮（早先录的那几轮）不比。
//   6. （里程碑写了 net: true 才查）SC-1：走查期间页面只请求了它自己和 /v1/*（web-walk.js --netlog 记的全部请求）。
//      发往别的服务器的 /v1/*（连接服务器、异地协同）是页面本来的功能，第 3 件已经和旧页面比过，这里列出来不算不过。
//   7. （里程碑写了 storage: true 才查）SC-8：走完以后浏览器存储里的键不超出 plan 的 storage（抄自方案附录 B），
//      三种密钥哪个存储里都没有（web-walk.js --storage 记的）。
'use strict';
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { spawnSync } = require('child_process');

const [, , runArg, ...rest] = process.argv;
const opt = (name, dflt) => { const i = rest.indexOf(name); return i >= 0 ? rest[i + 1] : dflt; };
const milestone = opt('--milestone', '');
if (!runArg || !milestone) {
  console.error('用法: node walk-verdict.js <走查结果目录> --milestone <M1|M2|…> [--mode embedded|proxy] [--dist <dist/index.html>] [--plan <walk-plan.json>]');
  process.exit(2);
}
const runDir = path.resolve(runArg);
const planFile = path.resolve(opt('--plan', path.join(__dirname, 'walk-plan.json')));
const mode = opt('--mode', 'embedded');
const distFile = path.resolve(opt('--dist', path.join(__dirname, '..', 'web-vue', 'dist', 'index.html')));
const bail = msg => { console.error(msg); process.exit(2); };
if (!fs.existsSync(planFile)) bail(`没有计划文件 ${planFile}`);
const plan = JSON.parse(fs.readFileSync(planFile, 'utf8'));
const ms = (plan.milestones || {})[milestone];
if (!ms) bail(`walk-plan.json 里没有里程碑 ${milestone}。有的是：${Object.keys(plan.milestones || {}).join('、')}`);
if (!['embedded', 'proxy'].includes(mode)) bail('--mode 只能是 embedded 或 proxy');
const baseline = path.resolve(path.dirname(planFile), plan.baseline);
if (!fs.existsSync(runDir)) bail(`没有走查结果目录 ${runDir}`);
if (!fs.existsSync(baseline)) bail(`没有基线目录 ${baseline}`);

const problems = [];
const notes = [];
const fail = msg => { problems.push(msg); console.log('  不过：' + msg); };
const note = msg => { notes.push(msg); console.log('  ' + msg); };
const nameOf = scenario => path.basename(scenario, '.json');
const scenarioRule = scenario => (ms.scenarios || {})[scenario] || {};

// ── 1. 跑的是当前的构建产物 ──
console.log(`── 1. 跑的是不是当前的构建产物（${mode === 'embedded' ? '内嵌模式' : '代理模式'}）`);
const summaryFile = path.join(runDir, 'summary.txt');
if (!fs.existsSync(summaryFile)) bail(`没有 ${summaryFile}，这不是 walk-all.ps1 的结果目录`);
const summary = fs.readFileSync(summaryFile, 'utf8');
const head = /页面：(.+?)\/（sha256 开头 ([0-9a-f]*)）；模拟代理：(\S+)/.exec(summary);
const ranRounds = (/^轮：(.*)$/m.exec(summary) || ['', ''])[1].split('、').map(s => s.trim()).filter(Boolean);
if (!head) fail('summary.txt 里没有「页面：…（sha256 开头 …）」这一行');
else {
  const [, pageUrl, pageSha, agentUrl] = head;
  if (!fs.existsSync(distFile)) fail(`没有 ${distFile}，先在 web-vue 里 npm.cmd run build`);
  else {
    const distSha = crypto.createHash('sha256').update(fs.readFileSync(distFile)).digest('hex').slice(0, 16);
    if (pageSha !== distSha) fail(`这次走查打开的页面（sha256 开头 ${pageSha || '空'}）不是现在的构建产物（${distSha}），要重跑`);
    else note(`页面就是现在的构建产物（sha256 开头 ${distSha}）`);
  }
  if (mode === 'embedded' && pageUrl !== agentUrl) fail(`要的是内嵌模式，可这次页面在 ${pageUrl}、模拟代理在 ${agentUrl}（这是代理模式）`);
  if (mode === 'proxy' && pageUrl === agentUrl) fail('要的是代理模式，可这次页面地址就是模拟代理的地址');
}
if (/环境没备好/.test(summary)) fail('这次走查中途因为环境没备好停下了（见 summary.txt）');
const rounds = ms.rounds || [];
for (const r of rounds) {
  if (!(plan.rounds || {})[r]) bail(`walk-plan.json 的 rounds 里没有 ${r} 这一轮`);
  if (!ranRounds.includes(r)) fail(`这次没有跑 ${r} 这一轮（跑了：${ranRounds.join('、') || '无'}）`);
}

// ── 2. 断言不比基线差 ──
// 走查输出里一条断言一行：「OK   名字  (细节)」或「FAIL 名字  (细节)」；做不下去的步骤是「STEP-FAIL 操作 对象: 原因」。
// 同名的断言按出现的次序区分。
function parseLog(file) {
  const entries = new Map();
  const stepFails = [];
  let total = '';
  const seen = new Map();
  for (const line of fs.readFileSync(file, 'utf8').split(/\r?\n/)) {
    const m = /^(OK {3}|FAIL )(.*)$/.exec(line);
    if (m) {
      const cut = m[2].endsWith(')') ? m[2].indexOf('  (') : -1;
      const label = cut >= 0 ? m[2].slice(0, cut) : m[2];
      const n = (seen.get(label) || 0) + 1;
      seen.set(label, n);
      entries.set(n > 1 ? `${label} #${n}` : label, m[1].startsWith('OK'));
    } else if (line.startsWith('STEP-FAIL ')) {
      const text = line.slice('STEP-FAIL '.length);
      const colon = text.lastIndexOf(': ');
      stepFails.push(colon >= 0 ? text.slice(0, colon) : text);
    } else if (/^== \d+\/\d+ 通过/.test(line)) total = line;
  }
  return { entries, stepFails, total };
}

console.log('── 2. 断言和基线比');
const scenarios = [];
for (const r of rounds) for (const s of plan.rounds[r]) scenarios.push({ round: r, scenario: s });
for (const { scenario } of scenarios) {
  const rule = scenarioRule(scenario);
  if (rule.skip) { note(`${scenario}：这个里程碑先不看（${rule.skip}）`); continue; }
  const baseLog = path.join(baseline, 'logs', nameOf(scenario) + '.txt');
  const runLog = path.join(runDir, nameOf(scenario) + '.log');
  if (!fs.existsSync(baseLog)) { fail(`${scenario}：基线里没有 logs/${nameOf(scenario)}.txt`); continue; }
  if (!fs.existsSync(runLog)) { fail(`${scenario}：这次没有跑出 ${nameOf(scenario)}.log`); continue; }
  const b = parseLog(baseLog);
  const n = parseLog(runLog);
  if (!n.total) fail(`${scenario}：没有跑到结尾`);
  const worse = [];
  const better = [];
  if (rule.required) {
    for (const label of rule.required) {
      if (b.entries.get(label) !== true) worse.push(`「${label}」在基线里不存在或没通过，walk-plan.json 的 required 写错了`);
      else if (n.entries.get(label) !== true) worse.push(`「${label}」${n.entries.has(label) ? '没通过' : '没有跑到'}`);
    }
    for (const w of worse) fail(`${scenario}：${w}`);
    if (!worse.length) note(`${scenario}：这个里程碑要过的 ${rule.required.length} 条断言全部通过（整份 ${n.total.replace(/^== /, '')}，基线 ${b.total.replace(/^== /, '')}）`);
    continue;
  }
  for (const [label, ok] of b.entries) {
    if (!n.entries.has(label)) { if (ok) worse.push(`「${label}」没有跑到`); } else if (ok && !n.entries.get(label)) worse.push(`「${label}」基线通过，这次没通过`);
    else if (!ok && n.entries.get(label)) better.push(label);
  }
  for (const [label, ok] of n.entries) if (!b.entries.has(label) && !ok) worse.push(`「${label}」基线里没有这条，这次没通过`);
  const baseSteps = new Set(b.stepFails);
  for (const s of n.stepFails) if (!baseSteps.has(s)) worse.push(`步骤做不下去：${s}`);
  for (const w of worse) fail(`${scenario}：${w}`);
  if (!worse.length) {
    const same = [...b.entries].filter(([label, ok]) => !ok && n.entries.get(label) === false).map(([label]) => label);
    note(`${scenario}：${n.total.replace(/^== /, '')}，基线 ${b.total.replace(/^== /, '')}，不比基线差` +
      (same.length ? `；和基线一样没过的：${same.map(s => `「${s}」`).join('')}` : '') +
      (better.length ? `；基线没过、这次过了的：${better.map(s => `「${s}」`).join('')}` : ''));
  }
}

// ── 3. 请求和基线一致 ──
console.log('── 3. 请求和基线比' + (ms.paths ? `（只比路径符合 ${ms.paths} 的接口）` : '（不限接口）'));
const tool = name => path.join(__dirname, name);
const portMap = Object.entries((ms.ports || {}).map || {});
if (portMap.length) {
  if (!ms.ports.why) fail('这个出口登记了换端口（ports），可没写原因（why）');
  else note(`这个出口登记了换端口（${portMap.map(([n, o]) => `${n} → ${o}`).join('、')}）：新页面请求里写到的这些端口先换回基线的再比`);
}
for (const { scenario } of scenarios) {
  const rule = scenarioRule(scenario);
  if (rule.skip) continue;
  if (rule.required && !rule.reqlog) { note(`${scenario}：只做了一部分，请求先不比`); continue; }
  const a = path.join(baseline, 'reqlog', nameOf(scenario) + '.reqlog.jsonl');
  const b = path.join(runDir, nameOf(scenario) + '.reqlog.jsonl');
  if (!fs.existsSync(a)) { fail(`${scenario}：基线里没有请求记录`); continue; }
  if (!fs.existsSync(b)) { fail(`${scenario}：这次没有请求记录`); continue; }
  const args = [tool('reqlog-diff.js'), a, b];
  const paths = rule.paths || ms.paths;
  if (paths) args.push('--paths', paths);
  // 这份场景请求对拍的额外规则（只比键的字段、写请求按目标分串），登记在 walk-plan.json 的 reqlog 里
  const reqRule = (plan.reqlog || {})[scenario] || {};
  if (reqRule.ignoreBody && reqRule.ignoreBody.length) args.push('--ignore-body', reqRule.ignoreBody.join(','));
  if (reqRule.writesByOrigin) args.push('--writes-by-origin');
  if (portMap.length) args.push('--ports', portMap.map(([n, o]) => `${n}=${o}`).join(','));
  const r = spawnSync(process.execPath, args, { encoding: 'utf8' });
  const out = String(r.stdout || '').trim().split('\n');
  if (r.status === 0) note(`${scenario}：${out.filter(l => /^(旧页面|新页面)：/.test(l)).join('；')}；一致`);
  else {
    fail(`${scenario}：请求和基线不一致`);
    for (const l of out.slice(0, 40)) console.log('      ' + l);
  }
}

// ── 4. 截图和基线一致 ──
console.log('── 4. 截图和基线比');
const registered = ms.shots || {};
for (const r of rounds) {
  const a = path.join(baseline, 'shots', r);
  const b = path.join(runDir, 'shots', r);
  if (!fs.existsSync(a)) { note(`${r}：基线里这一轮没有截图`); continue; }
  if (!fs.existsSync(b)) { fail(`${r}：这次没有截图`); continue; }
  const args = [tool('shot-diff.js'), a, b];
  const noise = path.join(baseline, 'shot-noise', r + '.json');
  if (fs.existsSync(noise)) args.push('--noise', noise);
  const res = spawnSync(process.execPath, args, { encoding: 'utf8' });
  if (res.status !== 0 && res.status !== 1) { fail(`${r}：shot-diff.js 没跑成：${String(res.stderr || res.stdout).trim().slice(0, 200)}`); continue; }
  let okCount = 0;
  const explained = [];
  for (const line of String(res.stdout || '').split('\n')) {
    const m = /^(OK {3}|DIFF )(\S+) {2}(.*)$/.exec(line);
    if (!m) continue;
    const key = `${r}/${m[2]}`;
    if (m[1].startsWith('OK')) {
      okCount++;
      if (registered[key]) note(`${key} 已经在容差内，walk-plan.json 里的登记可以去掉了`);
      continue;
    }
    const why = registered[key] || registered[`${r}/*`];
    if (why) explained.push(`${m[2]}（${(/（([\d.]+%)，/.exec(m[3]) || ['', m[3]])[1]}）：${why}`);
    else fail(`${key} 超出容差且没有登记原因：${m[3]}`);
  }
  note(`${r}：${okCount} 张在容差内` + (explained.length ? `，${explained.length} 张超出但已登记原因` : ''));
  for (const e of explained) console.log('      ' + e);
}

// ── 5. 页面结构和基线一致 ──
console.log('── 5. 页面结构和基线比');
const domRegistered = ms.dom || {};
for (const r of rounds) {
  const a = path.join(baseline, 'dom', r);
  const b = path.join(runDir, 'dom', r);
  if (!fs.existsSync(a)) { note(`${r}：基线里这一轮没有结构记录`); continue; }
  if (!fs.existsSync(b)) { fail(`${r}：这次没有结构记录`); continue; }
  const res = spawnSync(process.execPath, [tool('dom-diff.js'), a, b], { encoding: 'utf8' });
  if (res.status !== 0 && res.status !== 1) { fail(`${r}：dom-diff.js 没跑成：${String(res.stderr || res.stdout).trim().slice(0, 200)}`); continue; }
  let okCount = 0;
  const explained = [];
  let printing = false;
  for (const line of String(res.stdout || '').split('\n')) {
    const m = /^(OK {3}|DIFF )(\S+) {2}(.*)$/.exec(line);
    if (!m) {
      // 不一样的地方跟在 DIFF 那一行后面：没登记原因的打印出来
      if (printing && line.startsWith('      ')) console.log('  ' + line);
      continue;
    }
    printing = false;
    const key = `${r}/${m[2]}`;
    if (m[1].startsWith('OK')) {
      okCount++;
      if (domRegistered[key]) note(`${key} 已经和基线一致，walk-plan.json 里的登记可以去掉了`);
      continue;
    }
    const why = domRegistered[key] || domRegistered[`${r}/*`];
    if (why) explained.push(`${m[2]}（${m[3]}）：${why}`);
    else { fail(`${key} 的结构和基线不一样且没有登记原因：${m[3]}`); printing = true; }
  }
  note(`${r}：${okCount} 份和基线一致` + (explained.length ? `，${explained.length} 份不一样但已登记原因` : ''));
  for (const e of explained) console.log('      ' + e);
}

// ── 6. SC-1：走查期间页面只请求它自己和 /v1/* ──
if (ms.net) {
  console.log('── 6. SC-1：走查期间页面请求了什么（只许页面本身和 /v1/*）');
  for (const { scenario } of scenarios) {
    if (scenarioRule(scenario).skip) continue;
    const f = path.join(runDir, nameOf(scenario) + '.netlog.jsonl');
    if (!fs.existsSync(f)) { fail(`${scenario}：这次没有全部请求的记录（web-walk.js 没带 --netlog？）`); continue; }
    const rows = fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map(l => JSON.parse(l));
    const c = { page: 0, api: 0, peer: 0, local: 0 };
    const peers = new Set();
    const bad = new Map();
    for (const r of rows) {
      const net = /^(https?|wss?)$/.test(r.scheme);
      if (!net && /^(data|blob|about)$/.test(r.scheme)) c.local++;
      else if (net && r.path.startsWith('/v1/')) { if (r.origin) { c.peer++; peers.add(r.origin); } else c.api++; }
      else if (net && !r.origin && r.type === 'Document' && r.path === '/') c.page++;
      else { const k = `${r.type || '?'} ${r.method} ${r.origin || '同源'}${r.path || r.scheme + ':'}`; bad.set(k, (bad.get(k) || 0) + 1); }
    }
    if (bad.size) {
      fail(`${scenario}：页面请求了它自己和 /v1/* 以外的东西`);
      for (const [k, n] of bad) console.log(`      ${k}  ×${n}`);
    } else {
      note(`${scenario}：${rows.length} 个请求，页面本身 ${c.page} 次、同源 /v1/* ${c.api} 个` +
        (c.peer ? `、发往别的服务器的 /v1/* ${c.peer} 个（${[...peers].join('、')}；第 3 项和旧页面比过）` : '') +
        (c.local ? `、不走网络的 ${c.local} 个（data: 一类）` : '') + '，没有别的');
    }
  }
}

// ── 7. SC-8：走完以后存储里的键不超出附录 B，三种密钥哪里都没有 ──
if (ms.storage) {
  const allow = plan.storage || {};
  const localOk = new Set(allow.local || []);
  const prefixes = allow.sessionPrefixes || [];
  const localPrefixes = allow.localPrefixes || [];
  if (!localOk.size) bail('walk-plan.json 里没有 storage.local（方案附录 B 的键）');
  console.log('── 7. SC-8：走完以后浏览器存储里的键（只许方案附录 B 里的）和三种密钥');
  for (const { scenario } of scenarios) {
    if (scenarioRule(scenario).skip) continue;
    const f = path.join(runDir, nameOf(scenario) + '.storage.json');
    if (!fs.existsSync(f)) { fail(`${scenario}：这次没有存储记录（web-walk.js 没带 --storage？）`); continue; }
    const s = JSON.parse(fs.readFileSync(f, 'utf8'));
    if (s.error) { fail(`${scenario}：走完以后读不到浏览器存储：${s.error}`); continue; }
    const extra = [
      ...s.local.filter(k => !localOk.has(k) && !localPrefixes.some(p => k.startsWith(p))).map(k => 'localStorage ' + k),
      ...s.session.filter(k => !prefixes.some(p => k.startsWith(p))).map(k => 'sessionStorage ' + k),
      ...(s.cookie ? ['cookie'] : []),
      ...s.idb.map(n => 'IndexedDB ' + n),
      ...s.caches.map(n => 'Cache Storage ' + n)
    ];
    if (extra.length) fail(`${scenario}：存储里有附录 B 以外的东西：${extra.join('、')}`);
    if (s.hits.length) fail(`${scenario}：密钥落进了存储：${s.hits.map(h => `${h.secret}在 ${h.where} ${h.key}`).join('、')}`);
    if (!extra.length && !s.hits.length) {
      const checked = Object.entries(s.checked || {}).filter(([, n]) => n > 0).map(([k, n]) => `${k} ${n} 个`).join('、');
      note(`${scenario}：localStorage ${s.local.length} 个键、sessionStorage ${s.session.length} 个键，都在附录 B 里；` +
        (checked ? `查了${checked}，存储里都没有` : '这份场景没碰到密钥'));
    }
  }
}

console.log('');
if (problems.length) {
  console.log(`== ${milestone} 的出口没过：${problems.length} 处`);
  process.exit(1);
}
console.log(`== ${milestone} 的出口通过（${rounds.join('、')}；${mode === 'embedded' ? '内嵌模式' : '代理模式'}）`);
