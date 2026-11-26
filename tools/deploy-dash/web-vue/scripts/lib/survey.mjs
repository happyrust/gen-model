// 盘点的计算部分：规模、函数三分类、逐条断言归类、走查契约、浏览器存储与定时器。
// inventory.mjs 负责打印和生成台账。
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import * as acorn from 'acorn';
import { WEB_VUE, DEPLOY_DASH, LEGACY_DIR, TESTS_DIR, loadLegacy, isCallable, readText, freeVars, walkAll } from './legacy.mjs';

const lineCount = (s) => s.replace(/\n+$/, '').split('\n').length;

// 单测分段归到哪个里程碑：按小标题匹配，分段增减时不会错位
const SECTION_MILESTONE = [
  [/^safeUrl|站点维度|下任务收到 401|站点这一层/, 'M1'],
  [/服务菜单「设置…」/, 'M2–M4'],
  [/plant-ui 链接|后端有应答|自动打开 plant-ui|服务行直达|房间卡片|增量任务页|服务守护/, 'M2'],
  [/「房间」页|设置页（Spec 042）|设计库表头排序/, 'M3'],
  [/创建站点|升级只对默认站点/, 'M4'],
  [/异地协同/, 'M5']
];
// 契约里的 id 归到哪个里程碑：按所在的界面区域
const ID_MILESTONE = [
  [/^(btn-theme|conn-text|fleet-rows|pop|tip|toasts|site-select-wrap|target-site-select)$/, 'M1'],
  [/^(confirm-|token-|login-|view-)/, 'M1'],
  [/^(hero-|link-|services-|wd-)/, 'M2'],
  [/^(btn-pkg-compare|btn-open-upgrade|btn-refresh-versions|cmp-server-select)$/, 'M2'],
  [/^(cfg-|rooms-)/, 'M3'],
  [/^(site-|up-|btn-up-|svc-upgrade-modal$|btn-create-site$|btn-site-done$|preset-local$)/, 'M4']
];
// M0 以后补的场景各自属于哪个里程碑。契约名单后来补上的 id，上面的表对不上的按最先用到它的场景定里程碑
const SCENARIO_MILESTONE = [
  [/^walk-shell\.json$/, 'M1'],
  [/^walk-overview\.json$/, 'M2'],
  [/^walk-settings\.json$/, 'M3'],
  [/^walk-servers\.json$/, 'M4'],
  [/^walk-collab\.json$/, 'M5']
];
const pick = (table, text, fallback) => (table.find(([re]) => re.test(text)) || [null, fallback])[1];

export function survey() {
  const legacy = loadLegacy();
  const { decls, files } = legacy;
  const callables = [...decls.values()].filter(isCallable);
  const manifest = JSON.parse(readText(path.join(WEB_VUE, 'scripts', 'domain-manifest.json')));
  const domainOf = new Map();
  for (const [file, spec] of Object.entries(manifest.files)) for (const n of spec.names) domainOf.set(n, file);

  // ── 1. 规模 ──
  const body = readText(path.join(LEGACY_DIR, 'b-body.html'));
  const ids = new Set([...body.matchAll(/\sid="([^"]+)"/g)].map((m) => m[1]));
  const allJs = files.map((f) => f.src).join('\n');
  const count = (re, s = allJs) => (s.match(re) || []).length;
  const dashboard = fs.readFileSync(path.join(DEPLOY_DASH, 'deploy-agent', 'src', 'dashboard.html'));
  const kinds = {};
  for (const d of decls.values()) kinds[d.kind] = (kinds[d.kind] || 0) + 1;
  const scale = {
    fragments: files.length,
    jsLines: files.reduce((a, f) => a + f.lines, 0),
    headLines: lineCount(readText(path.join(LEGACY_DIR, 'a-head.html'))),
    cssLines: lineCount(readText(path.join(LEGACY_DIR, 'a2-extra.css'))),
    bodyLines: lineCount(body),
    dashboardLines: dashboard.toString('utf8').split('\n').length - 1,
    dashboardBytes: dashboard.length,
    functions: callables.length,
    lets: (kinds.let || 0) + (kinds.var || 0),
    consts: kinds.const || 0,
    mutableConsts: [...decls.values()].filter((d) => d.kind === 'const' && d.mutable).length,
    ids: ids.size,
    inlineHandlersBody: count(/\son[a-z]+="/g, body),
    inlineHandlersJs: count(/\son[a-z]+=\\?"/g),
    views: [...ids].filter((x) => /^view-/.test(x) && x !== 'view-tabs').length,
    modals: [...ids].filter((x) => /-modal$/.test(x)).length,
    awaitApi: count(/await api\(/g),
    innerHtml: count(/innerHTML\s*=/g),
    setHtml: count(/setHtml\(/g),
    escCalls: count(/\besc\(/g),
    switchEpoch: count(/\bswitchEpoch\b/g),
    unitLines: lineCount(readText(path.join(TESTS_DIR, 'web-unit.js')))
  };

  // ── 2. 函数三分类 ──
  const perFile = files.map((f) => {
    const r = { file: f.file, lines: f.lines, n: 0, keep: 0, sig: 0, rewrite: 0 };
    for (const d of callables) if (d.file === f.file) { r.n++; r[d.group]++; }
    return r;
  });
  const fnTotal = { keep: 0, sig: 0, rewrite: 0 };
  const lnTotal = { keep: 0, sig: 0, rewrite: 0 };
  for (const d of callables) { fnTotal[d.group]++; lnTotal[d.group] += d.lines; }

  // ── 3. 单测：逐条断言按它实际调用到的旧函数归类 ──
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'dash-inventory-'));
  const traceOut = path.join(tmp, 'trace.json');
  const namesFile = path.join(tmp, 'names.json');
  fs.writeFileSync(namesFile, JSON.stringify(callables.map((d) => d.name)));
  const run = spawnSync(process.execPath, [path.join(WEB_VUE, 'scripts', 'lib', 'unit-trace.cjs'), path.join(TESTS_DIR, 'web-unit.js'), traceOut, namesFile], { encoding: 'utf8' });
  if (!fs.existsSync(traceOut)) throw new Error('单测跟踪没跑成：' + (run.stderr || run.stdout));
  const trace = JSON.parse(fs.readFileSync(traceOut, 'utf8'));
  fs.rmSync(tmp, { recursive: true, force: true });
  const RANK = { keep: 0, sig: 1, rewrite: 2 };
  let prev = null;
  let prevSec = -1;
  for (const r of trace.records) {
    if (r.section !== prevSec) { prev = null; prevSec = r.section; }
    if (r.called.length) {
      let g = 'keep';
      for (const n of r.called) { const d = decls.get(n); if (d && RANK[d.group] > RANK[g]) g = d.group; }
      r.group = g;
      r.fns = r.called;
    } else if (r.textual || !prev) { r.group = 'text'; r.fns = []; }
    else { r.group = prev.group; r.fns = prev.fns; r.inherited = true; }
    if (r.group !== 'text') prev = r;
  }
  const asTotal = { keep: 0, sig: 0, rewrite: 0, text: 0 };
  for (const r of trace.records) asTotal[r.group]++;
  const secStats = trace.sections.map((s, i) => ({ i, title: s.title, line: s.line, milestone: pick(SECTION_MILESTONE, s.title, '—'), keep: 0, sig: 0, rewrite: 0, text: 0 }));
  for (const r of trace.records) secStats[r.section][r.group]++;
  const byMilestone = {};
  for (const s of secStats) {
    const total = s.keep + s.sig + s.rewrite + s.text;
    if (!total) continue;
    const m = byMilestone[s.milestone] || (byMilestone[s.milestone] = { sections: [], keep: 0, sig: 0, rewrite: 0, text: 0 });
    m.sections.push(s.i);
    for (const k of ['keep', 'sig', 'rewrite', 'text']) m[k] += s[k];
  }
  const unit = {
    records: trace.records,
    sections: secStats,
    byMilestone,
    total: asTotal,
    inherited: trace.records.filter((r) => r.inherited).length,
    failed: trace.records.filter((r) => !r.ok).length,
    exitCode: run.status
  };

  // ── 4. 走查场景依赖的页面契约 ──
  // 场景是一串步骤（数组）；walk-plan.json 这类对象不是场景
  const walkFiles = fs.readdirSync(TESTS_DIR).filter((f) => /^walk.*\.json$/.test(f)).sort()
    .filter((f) => Array.isArray(JSON.parse(readText(path.join(TESTS_DIR, f)))));
  // where：「种类 名字」→ 用到它的场景文件
  const contract = { files: walkFiles, steps: {}, totalSteps: 0, jsSteps: 0, globals: new Map(), ids: new Set(), runtimeIds: new Set(), dataAttrs: new Set(), classes: new Set(), where: new Map() };
  let curFile = '';
  const seen = (kind, name) => {
    const k = kind + ' ' + name;
    if (!contract.where.has(k)) contract.where.set(k, new Set());
    contract.where.get(k).add(curFile);
  };
  const scanSel = (q, isSel) => {
    for (const m of String(q).matchAll(/#([A-Za-z][\w-]*)/g)) { if (ids.has(m[1])) { contract.ids.add(m[1]); seen('id', m[1]); } else if (isSel) contract.runtimeIds.add(m[1]); }
    for (const m of String(q).matchAll(/\[(data-[\w-]+)/g)) { contract.dataAttrs.add(m[1]); seen('data', m[1]); }
    if (isSel) for (const m of String(q).matchAll(/\.([A-Za-z][\w-]*)/g)) { contract.classes.add(m[1]); seen('class', m[1]); }
  };
  const SEL_FNS = new Set(['querySelector', 'querySelectorAll', 'closest', 'matches']);
  const CLASS_FNS = new Set(['contains', 'add', 'remove', 'toggle']);
  for (const f of walkFiles) {
    curFile = f;
    const steps = JSON.parse(readText(path.join(TESTS_DIR, f)));
    contract.steps[f] = steps.length;
    contract.totalSteps += steps.length;
    for (const s of steps) {
      for (const q of [].concat(s.sel || [], s.sels || [])) scanSel(q, true);
      if (typeof s.js !== 'string') continue;
      contract.jsSteps++;
      let ast;
      try { ast = acorn.parse('(' + s.js + ')', { ecmaVersion: 'latest', sourceType: 'script' }); } catch (_) { continue; }
      for (const n of freeVars(ast)) if (decls.has(n)) { contract.globals.set(n, (contract.globals.get(n) || 0) + 1); seen('global', n); }
      walkAll(ast, (n) => {
        if (n.type === 'Literal' && typeof n.value === 'string') { if (ids.has(n.value)) { contract.ids.add(n.value); seen('id', n.value); } scanSel(n.value, false); }
        if (n.type !== 'CallExpression' || n.callee.type !== 'MemberExpression' || n.callee.computed) return;
        const pn = n.callee.property.name;
        const a = n.arguments[0];
        if (SEL_FNS.has(pn) && a && a.type === 'Literal' && typeof a.value === 'string') scanSel(a.value, true);
        if (SEL_FNS.has(pn) && a && a.type === 'TemplateLiteral') for (const q of a.quasis) scanSel(q.value.cooked, true);
        const obj = n.callee.object;
        if (CLASS_FNS.has(pn) && obj.type === 'MemberExpression' && obj.property && obj.property.name === 'classList' && a && a.type === 'Literal') { contract.classes.add(String(a.value)); seen('class', String(a.value)); }
      });
    }
  }
  contract.idMilestone = (id) => pick(ID_MILESTONE, id, 'M?');
  /** 用到这个名字的场景里最早的里程碑（kind：id / data / class / global） */
  contract.firstMilestone = (kind, name) =>
    [...(contract.where.get(kind + ' ' + name) || [])].map((f) => pick(SCENARIO_MILESTONE, f, 'M?')).filter((m) => m !== 'M?').sort()[0] || 'M?';

  // ── 5. 浏览器存储、定时器、计数器 ──
  const literalOf = (name) => { const d = decls.get(name); return d && d.kind === 'const' && d.node && d.node.type === 'Literal' ? String(d.node.value) : null; };
  const storage = new Map();
  const timers = [];
  for (const f of files) {
    const local = [...decls.values()].filter((x) => x.file === f.file);
    const enclosing = (pos) => { const d = local.find((x) => x.stmt.start <= pos && pos <= x.stmt.end); return d ? d.name : '（顶层）'; };
    walkAll(f.ast, (n) => {
      if (n.type !== 'CallExpression') return;
      const c = n.callee;
      if (c.type === 'MemberExpression' && !c.computed && c.object.type === 'Identifier' && /^(localStorage|sessionStorage)$/.test(c.object.name) && /^(getItem|setItem|removeItem)$/.test(c.property.name)) {
        const a = n.arguments[0];
        let key = '（计算得出）' + (a ? f.src.slice(a.start, a.end) : '');
        if (a && a.type === 'Identifier' && literalOf(a.name) !== null) key = literalOf(a.name);
        else if (a && a.type === 'Literal') key = String(a.value);
        const id = c.object.name + ' ' + key;
        const e = storage.get(id) || { store: c.object.name, key, ops: new Set(), sites: [] };
        e.ops.add(c.property.name);
        e.sites.push(f.file + ':' + n.loc.start.line);
        storage.set(id, e);
      }
      if (c.type === 'Identifier' && /^(setInterval|setTimeout)$/.test(c.name)) {
        timers.push({ kind: c.name, file: f.file, line: n.loc.start.line, fn: enclosing(n.start), text: f.src.slice(n.start, Math.min(n.end, n.start + 70)).replace(/\s+/g, ' ') });
      }
    });
  }
  const refCount = (name) => callables.filter((d) => d.free && d.free.has(name)).length;
  const counters = [...decls.values()].filter((d) => d.mutable && /epoch|seq$/i.test(d.name)).map((d) => d.name);

  return {
    legacy, decls, files, callables, manifest, domainOf, scale, perFile, fnTotal, lnTotal, unit, contract,
    storage: [...storage.values()].sort((a, b) => (a.store + a.key).localeCompare(b.store + b.key)),
    timers, counters, refCount
  };
}
