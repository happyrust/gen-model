// 【已弃用，--write / --check 会被拒绝，见下方说明】组装并校验 deploy-agent/src/dashboard.html（完全模块化拼装，不再依赖 backup/dashboard.before.html）。
// 用法：
//   node tools/deploy-dash/web/build/build.js            组装到 tools/deploy-dash/target/web/out.html 并做静态检查
//   node tools/deploy-dash/web/build/build.js --write    检查通过后写入 tools/deploy-dash/deploy-agent/src/dashboard.html
//   node tools/deploy-dash/web/build/build.js --check    在内存中组装并与磁盘现有 dashboard.html 逐字节比对（不一致则 exit(1)）
const fs = require('fs');
const path = require('path');
const cp = require('child_process');
const crypto = require('crypto');

// 旧网页已弃用（2026-11-26 feat/048 合入主线起）：`deploy-agent/src/dashboard.html` 是 web-vue 的构建产物，由
// `web-vue/scripts/gate.mjs --write` 写入、`--check` 核对（ADR-106，Spec 048 M6）。这里的分片只在观察期内留作
// domain / 样式同步的来源和 web-unit.js 的断言对象，不再加功能，清理见 Spec 048 T604。`--write` 会用旧页面覆盖
// Vue 版，`--check` 拿旧页面和 Vue 版比必然不一致，所以都拦下。
if (process.argv.includes('--write') || process.argv.includes('--check')) {
  console.error(
    '旧网页已弃用：dashboard.html 现在是 web-vue 的构建产物。请在 tools/deploy-dash/web-vue 里跑 ' +
      '`node scripts/gate.mjs --write`（写入）或 `node scripts/gate.mjs --check`（核对）。'
  );
  process.exit(2);
}

if (require.main === module && !process.execArgv.includes('--expose-internals') && !process.env.AIOS_BUILD_INNER) {
  try {
    require('internal/deps/acorn/acorn/dist/acorn');
  } catch (_) {
    const r = cp.spawnSync(process.execPath, ['--expose-internals', __filename, ...process.argv.slice(2)], {
      stdio: 'inherit',
      env: Object.assign({}, process.env, { AIOS_BUILD_INNER: '1' })
    });
    if (r.error) {
      console.error(r.error.message);
      process.exit(1);
    }
    process.exit(r.status == null ? 1 : r.status);
  }
}

const dir = __dirname;
const root = path.resolve(dir, '..');
const DEST = path.resolve(root, '..', 'deploy-agent', 'src', 'dashboard.html');
const OUT_DIR = path.resolve(root, '..', 'target', 'web');
const OUT = path.join(OUT_DIR, 'out.html');
const OUT_JS = path.join(OUT_DIR, 'out-script.js');
fs.mkdirSync(OUT_DIR, { recursive: true });

const WRITE = process.argv.includes('--write');
const CHECK = process.argv.includes('--check');

const JS_MODULES = [
  'c0-servers.js',
  'c1-core.js',
  'c2-status.js',
  'c3-actions.js',
  'd-dbnums.js',
  'd2-rooms.js',
  'e-jobs.js',
  'e2-queue.js',
  'f-svc.js',
  'f2-config.js',
  'f3-site.js',
  'g1-sha256.js',
  'g-upgrade-open.js',
  'g2-upgrade-cmp.js',
  'h-upgrade-progress.js',
  'g3-upgrade-exec.js',
  'j-collab.js',
  'j2-collab-topo.js',
  'j3-collab-live.js',
  'i-init.js'
];

const fail = [], warn = [];
const must = (cond, msg) => { if (!cond) fail.push(msg); };
const piece = name => fs.readFileSync(path.join(dir, name), 'utf8').replace(/^\uFEFF/, '').replace(/\r\n/g, '\n').replace(/^\n+|\n+$/g, '').split('\n');

// —— 1. 拼装 HTML 与模块化 JS ——
const head = piece('a-head.html');
let si = -1;
head.forEach((l, i) => { if (l.trim() === '</style>') si = i; });
must(head[0].trim() === '<!DOCTYPE html>', 'a-head.html 应以 <!DOCTYPE html> 开头');
must(si >= 0, 'a-head.html 里没找到 </style>');
must(head[head.length - 1].trim() === '</head>', 'a-head.html 应以 </head> 结尾');
if (si >= 0) head.splice(si, 0, ...piece('a2-extra.css'));

const bodyPiece = piece('b-body.html');
must(bodyPiece[0].trim() === '<body>', 'b-body.html 应以 <body> 开头');
must(!bodyPiece.some(l => /<\/?script/.test(l)), 'b-body.html 里不应有 script 标签');

const jsLines = [];
JS_MODULES.forEach((mod, idx) => {
  if (idx > 0) jsLines.push('');
  jsLines.push(...piece(mod));
});

const assembledLines = []
  .concat(head, [''], bodyPiece, ['', '<script>'], jsLines, ['</script>', '</body>', '</html>']);
const final = assembledLines.join('\n') + '\n';

// —— 2. 静态检查 ——
const sStart = final.indexOf('\n<script>\n');
const sEnd = final.lastIndexOf('\n</script>');
must(sStart > 0 && sEnd > sStart, '没找到主脚本');
const js = final.slice(sStart + '\n<script>\n'.length, sEnd);
const html = final.slice(0, sStart) + final.slice(sEnd);
const jsLine0 = final.slice(0, sStart + '\n<script>\n'.length).split('\n').length - 1;

fs.writeFileSync(OUT_JS, js);
const chk = cp.spawnSync(process.execPath, ['--check', OUT_JS], { encoding: 'utf8' });
must(chk.status === 0, 'node --check 没过：\n' + (chk.stderr || chk.stdout));

// 2a. 残留的原生弹窗 / 原生提示
for (const [re, what] of [[/(?<![\w.$])alert\(/g, 'alert('], [/(?<![\w.$])confirm\(/g, 'confirm('], [/(?<![\w.$])prompt\(/g, 'prompt('], [/\.title\s*=/g, '.title =']]) {
  const n = (js.match(re) || []).length;
  must(n === 0, `脚本里还有 ${n} 处 ${what}`);
}
must(!/\stitle="/.test(html.replace(/<title>[\s\S]*?<\/title>/, '')), '标记里还有原生 title= 提示');
if (/\stitle=\\?"/.test(js)) warn.push('脚本生成的标记里有 title=');

// 2b. 顶层函数重名
const fnDecl = [...js.matchAll(/^(?:async\s+)?function\s+([A-Za-z_$][\w$]*)\s*\(/gm)].map(m => m[1]);
const seenFn = new Set();
for (const n of fnDecl) { if (seenFn.has(n)) fail.push(`顶层函数重复定义：${n}`); seenFn.add(n); }

// 2c. AST 作用域分析（未定义名字、顶层声明冲突、内联事件处理）
const GLOBALS = new Set(('window document localStorage sessionStorage location navigator console fetch setTimeout clearTimeout setInterval clearInterval '
  + 'Promise Math JSON Date Number String Object Array Set Map WeakMap WeakSet Error TypeError RangeError RegExp Symbol Boolean BigInt parseInt parseFloat isNaN isFinite '
  + 'encodeURIComponent decodeURIComponent encodeURI decodeURI AbortController AbortSignal URL URLSearchParams FormData Blob File FileReader '
  + 'Uint8Array Uint16Array Uint32Array Int8Array Int32Array Float64Array ArrayBuffer DataView TextEncoder TextDecoder crypto performance '
  + 'requestAnimationFrame cancelAnimationFrame undefined NaN Infinity globalThis matchMedia getComputedStyle Event CustomEvent Node Element HTMLElement '
  + 'XMLHttpRequest Headers Request Response atob btoa structuredClone queueMicrotask Intl Reflect Proxy arguments').split(/\s+/));

let acorn = null;
try { acorn = require('internal/deps/acorn/acorn/dist/acorn'); } catch (_) { warn.push('跳过 AST 作用域检查（未加载 acorn）'); }

function patNames(p, set) {
  if (!p) return;
  switch (p.type) {
    case 'Identifier': set.add(p.name); break;
    case 'ObjectPattern': for (const q of p.properties) patNames(q.type === 'RestElement' ? q.argument : q.value, set); break;
    case 'ArrayPattern': for (const q of p.elements) patNames(q, set); break;
    case 'RestElement': patNames(p.argument, set); break;
    case 'AssignmentPattern': patNames(p.left, set); break;
  }
}
const SKIP = new Set(['type', 'loc', 'start', 'end']);
function kids(node, fn) {
  for (const k in node) {
    if (SKIP.has(k)) continue;
    const v = node[k];
    if (Array.isArray(v)) { for (const c of v) if (c && typeof c.type === 'string') fn(c); }
    else if (v && typeof v.type === 'string') fn(v);
  }
}
function collect(node, set) {
  if (!node || typeof node.type !== 'string') return;
  switch (node.type) {
    case 'FunctionDeclaration': if (node.id) set.add(node.id.name); return;
    case 'FunctionExpression': case 'ArrowFunctionExpression': return;
    case 'ClassDeclaration': if (node.id) set.add(node.id.name); break;
    case 'VariableDeclaration': for (const d of node.declarations) patNames(d.id, set); break;
    case 'CatchClause': if (node.param) patNames(node.param, set); break;
  }
  kids(node, c => collect(c, set));
}
function analyze(ast, parentScope, onUnknown) {
  const ref = (id, scope) => {
    for (let s = scope; s; s = s.parent) if (s.names.has(id.name)) return;
    if (!GLOBALS.has(id.name)) onUnknown(id.name, id.loc.start.line);
  };
  const walkPat = (p, scope) => {
    if (!p) return;
    switch (p.type) {
      case 'Identifier': return;
      case 'ObjectPattern':
        for (const q of p.properties) {
          if (q.type === 'RestElement') walkPat(q.argument, scope);
          else { if (q.computed) walk(q.key, scope); walkPat(q.value, scope); }
        }
        return;
      case 'ArrayPattern': for (const q of p.elements) walkPat(q, scope); return;
      case 'RestElement': walkPat(p.argument, scope); return;
      case 'AssignmentPattern': walkPat(p.left, scope); walk(p.right, scope); return;
      default: walk(p, scope);
    }
  };
  const fnScope = (node, scope) => {
    const s = { names: new Set(['arguments']), parent: scope };
    if (node.type === 'FunctionExpression' && node.id) s.names.add(node.id.name);
    for (const p of node.params) patNames(p, s.names);
    collect(node.body, s.names);
    for (const p of node.params) walkPat(p, s);
    walk(node.body, s);
  };
  const walk = (node, scope) => {
    if (!node || typeof node.type !== 'string') return;
    switch (node.type) {
      case 'Identifier': ref(node, scope); return;
      case 'MemberExpression': walk(node.object, scope); if (node.computed) walk(node.property, scope); return;
      case 'Property': if (node.computed) walk(node.key, scope); walk(node.value, scope); return;
      case 'MethodDefinition': case 'PropertyDefinition': if (node.computed) walk(node.key, scope); walk(node.value, scope); return;
      case 'FunctionDeclaration': case 'FunctionExpression': case 'ArrowFunctionExpression': fnScope(node, scope); return;
      case 'VariableDeclarator': walkPat(node.id, scope); walk(node.init, scope); return;
      case 'CatchClause': walk(node.body, scope); return;
      case 'LabeledStatement': walk(node.body, scope); return;
      case 'BreakStatement': case 'ContinueStatement': case 'MetaProperty': return;
      case 'ClassDeclaration': case 'ClassExpression': walk(node.superClass, scope); walk(node.body, scope); return;
    }
    kids(node, c => walk(c, scope));
  };
  const g = { names: new Set(), parent: parentScope || null };
  collect(ast, g.names);
  walk(ast, g);
  return g;
}

let handlerCount = 0;
if (acorn && chk.status === 0) {
  const unknown = new Map();
  let globalScope = null;
  try {
    const ast = acorn.parse(js, { ecmaVersion: 'latest', sourceType: 'script', locations: true });
    // 检查顶层声明重名（const/let/class/function）
    const topSeen = new Set();
    for (const stmt of ast.body) {
      const names = new Set();
      if ((stmt.type === 'FunctionDeclaration' || stmt.type === 'ClassDeclaration') && stmt.id) names.add(stmt.id.name);
      else if (stmt.type === 'VariableDeclaration') for (const d of stmt.declarations) patNames(d.id, names);
      for (const n of names) {
        if (topSeen.has(n)) fail.push(`顶层标识符重复声明：${n}`);
        topSeen.add(n);
      }
    }
    globalScope = analyze(ast, null, (name, line) => { if (!unknown.has(name)) unknown.set(name, []); unknown.get(name).push(line + jsLine0); });
  } catch (e) { fail.push('脚本解析失败：' + e.message); }
  for (const [name, lines] of unknown) fail.push(`用到了没定义的名字 ${name}（输出文件第 ${lines.slice(0, 6).join('、')} 行）`);

  const handlers = new Set();
  for (const m of html.matchAll(/\son[a-z]+="([^"]*)"/g)) handlers.add(m[1]);
  for (const m of js.matchAll(/\son[a-z]+=\\?"([^"]*?)\\?"/g)) handlers.add(m[1].replace(/\$\{[^}]*\}/g, '0'));
  if (globalScope) {
    for (const code of handlers) {
      handlerCount++;
      try {
        const ast = acorn.parse(`function __h(event){${code.replace(/&quot;/g, '"').replace(/&#39;/g, "'")}\n}`, { ecmaVersion: 'latest', sourceType: 'script', locations: true });
        analyze(ast, globalScope, name => fail.push(`内联处理函数用到了没定义的名字 ${name}：${code}`));
      } catch (e) { fail.push(`内联处理函数解析失败：${code}（${e.message}）`); }
    }
  }
}

// 2d. DOM ID 检查
const ids = new Set([...html.matchAll(/\sid="([^"]+)"/g)].map(m => m[1]));
const dupIds = [...html.matchAll(/\sid="([^"]+)"/g)].map(m => m[1]).filter((x, i, a) => a.indexOf(x) !== i);
for (const d of new Set(dupIds)) fail.push(`标记里 id 重复：${d}`);
const missingIds = new Set();
for (const m of js.matchAll(/(?:getElementById|byId|setText|setHtml|setHidden|setOff|showModal|hideModal|kpiTone|setLink)\(\s*'([^']+)'/g)) {
  if (!ids.has(m[1]) && !m[1].endsWith('-')) missingIds.add(m[1]);
}
for (const id of missingIds) fail.push(`脚本要找的元素 #${id} 在标记里没有`);

// 2e. 样式类检查
const css = (html.match(/<style>([\s\S]*?)<\/style>/) || [, ''])[1].replace(/\/\*[\s\S]*?\*\//g, '');
const cssClasses = new Set([...css.matchAll(/\.([A-Za-z_][\w-]*)/g)].map(m => m[1]));
const used = new Map();
const use = (c, where) => { if (/^[A-Za-z_][\w-]*$/.test(c) && !used.has(c)) used.set(c, where); };
for (const m of html.replace(/<style>[\s\S]*?<\/style>/, '').matchAll(/\sclass="([^"]*)"/g)) m[1].split(/\s+/).forEach(c => use(c, '标记'));
for (const m of js.matchAll(/class=\\?"([^"]*?)\\?"/g)) m[1].replace(/\$\{[^}]*\}/g, ' ').split(/\s+/).forEach(c => use(c, '脚本'));
for (const m of js.matchAll(/(?:className\s*=\s*|cls\s*[:=]\s*)'([^']*)'/g)) m[1].split(/\s+/).forEach(c => use(c, '脚本'));
for (const m of js.matchAll(/classList\.(?:add|remove|toggle|contains)\(\s*'([^']+)'/g)) use(m[1], '脚本');
const noStyle = [...used].filter(([c]) => !cssClasses.has(c));
if (noStyle.length) warn.push('没有对应样式的类：' + noStyle.map(([c, w]) => `${c}(${w})`).join(' '));

// —— 3. 输出与 --write / --check ——
const finalBuf = Buffer.from(final, 'utf8');
fs.writeFileSync(OUT, finalBuf);
const sha = crypto.createHash('sha256').update(finalBuf).digest('hex');
console.log(`组装：${final.split('\n').length - 1} 行，${finalBuf.length} 字节，sha256 ${sha.slice(0, 16)}…；脚本 ${js.split('\n').length} 行，顶层函数 ${fnDecl.length} 个，内联处理 ${handlerCount} 种，元素 id ${ids.size} 个`);
for (const w of warn) console.log('提醒：' + w);
if (fail.length) {
  for (const f of fail) console.log('未通过：' + f);
  console.log(`共 ${fail.length} 项未通过，没有写入正式文件。组装结果在 ${OUT}`);
  process.exit(1);
}

if (WRITE) {
  fs.writeFileSync(DEST, finalBuf);
  console.log('检查全部通过，已写入 ' + DEST);
}

if (CHECK) {
  if (!fs.existsSync(DEST)) {
    console.error('比对失败：磁盘上不存在 ' + DEST);
    process.exit(1);
  }
  const diskBuf = fs.readFileSync(DEST);
  if (!diskBuf.equals(finalBuf)) {
    const diskSha = crypto.createHash('sha256').update(diskBuf).digest('hex');
    console.error(`比对失败：${DEST} (${diskBuf.length} 字节, sha256 ${diskSha.slice(0, 16)}…) 与 build.js 组装产物 (${finalBuf.length} 字节, sha256 ${sha.slice(0, 16)}…) 不一致！请先运行 node tools/deploy-dash/web/build/build.js --write`);
    process.exit(1);
  }
  console.log('一致性比对通过：磁盘文件与组装结果逐字节一致 (' + DEST + ')');
}

if (!WRITE && !CHECK) {
  console.log('检查全部通过（没加 --write / --check，只写了 ' + OUT + '）');
}
