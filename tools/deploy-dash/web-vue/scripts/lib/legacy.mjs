// 旧分片（tools/deploy-dash/web/build/*.js）的静态分析：顶层声明、自由变量、三分类。
// inventory.mjs（盘点）和 verify-domain-sync.mjs（domain 同步检查）共用。
// 分类口径见 specs/048-deploy-dash-vue/plan.md §2.2。
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as acorn from 'acorn';

const here = path.dirname(fileURLToPath(import.meta.url));
export const WEB_VUE = path.resolve(here, '..', '..');
export const DEPLOY_DASH = path.resolve(WEB_VUE, '..');
export const LEGACY_DIR = path.join(DEPLOY_DASH, 'web', 'build');
export const TESTS_DIR = path.join(DEPLOY_DASH, 'tests');
export const REPO = path.resolve(DEPLOY_DASH, '..', '..');
export const SPEC_DIR = path.join(REPO, 'specs', '048-deploy-dash-vue');

export const readText = (file) => fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, '').replace(/\r\n/g, '\n');

// 分片顺序以旧 build.js 的 JS_MODULES 为准
export function legacyModules() {
  const src = readText(path.join(LEGACY_DIR, 'build.js'));
  const m = src.match(/const JS_MODULES = \[([\s\S]*?)\];/);
  if (!m) throw new Error('build.js 里没找到 JS_MODULES');
  return [...m[1].matchAll(/'([^']+)'/g)].map((x) => x[1]);
}

export const parseScript = (src) => acorn.parse(src, { ecmaVersion: 'latest', sourceType: 'script', locations: true });

// ── 作用域分析：口径和旧 build.js 的 AST 检查一致（块级声明按函数作用域算） ──

const SKIP = new Set(['type', 'loc', 'start', 'end', 'range']);

export function patNames(p, set) {
  if (!p) return;
  switch (p.type) {
    case 'Identifier': set.add(p.name); break;
    case 'ObjectPattern': for (const q of p.properties) patNames(q.type === 'RestElement' ? q.argument : q.value, set); break;
    case 'ArrayPattern': for (const q of p.elements) patNames(q, set); break;
    case 'RestElement': patNames(p.argument, set); break;
    case 'AssignmentPattern': patNames(p.left, set); break;
  }
}

export function kids(node, fn) {
  for (const k in node) {
    if (SKIP.has(k)) continue;
    const v = node[k];
    if (Array.isArray(v)) { for (const c of v) if (c && typeof c.type === 'string') fn(c); }
    else if (v && typeof v.type === 'string') fn(v);
  }
}

export function walkAll(node, fn) {
  if (!node || typeof node.type !== 'string') return;
  fn(node);
  kids(node, (c) => walkAll(c, fn));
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
  kids(node, (c) => collect(c, set));
}

// 返回这棵子树里「用到了但没在子树内声明」的名字
export function freeVars(root) {
  const out = new Set();
  const ref = (id, scope) => {
    for (let s = scope; s; s = s.parent) if (s.names.has(id.name)) return;
    out.add(id.name);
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
    kids(node, (c) => walk(c, scope));
  };
  const g = { names: new Set(), parent: null };
  collect(root, g.names);
  walk(root, g);
  return out;
}

// ── 全局名的归类 ──

// 碰 DOM、存储、网络、窗口：用到就算「重写」
export const EFFECT_GLOBALS = new Set(
  ('document window localStorage sessionStorage fetch XMLHttpRequest history getComputedStyle ' +
    'requestAnimationFrame cancelAnimationFrame alert confirm prompt Event CustomEvent Node Element HTMLElement ' +
    'FileReader FormData Request Response').split(' ')
);
// 只读的环境值：用到就算「改签名」（改成入参）
export const ENV_GLOBALS = new Set(['location', 'navigator', 'matchMedia']);
// 定时器：只用来等待，不算副作用
export const TIMER_GLOBALS = new Set(['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval']);
// 浏览器和 Node 都有的运行时全局：domain 里允许用
export const RUNTIME_GLOBALS = new Set(
  ('console URL URLSearchParams TextEncoder TextDecoder crypto performance AbortController AbortSignal ' +
    'structuredClone atob btoa queueMicrotask Blob File Headers').split(' ')
);
const ES_GLOBALS = new Set(
  ('undefined NaN Infinity globalThis Object Function Array Number String Boolean Symbol BigInt Math JSON Date RegExp ' +
    'Error TypeError RangeError SyntaxError ReferenceError EvalError URIError AggregateError Promise Map Set WeakMap WeakSet ' +
    'WeakRef Proxy Reflect ArrayBuffer SharedArrayBuffer DataView Int8Array Uint8Array Uint8ClampedArray Int16Array Uint16Array ' +
    'Int32Array Uint32Array Float32Array Float64Array BigInt64Array BigUint64Array parseInt parseFloat isNaN isFinite ' +
    'encodeURIComponent decodeURIComponent encodeURI decodeURI escape unescape Intl arguments').split(' ')
);

const MUTATORS = new Set(['push', 'pop', 'shift', 'unshift', 'splice', 'sort', 'reverse', 'fill', 'copyWithin', 'set', 'add', 'delete', 'clear']);
// 用这些构造器创建的顶层 const 当容器用，按可变状态算；new Intl.Collator() 这类不可变对象不算
const CONTAINER_CTORS = new Set(['Map', 'Set', 'WeakMap', 'WeakSet', 'Array', 'Object']);
const HTML_TAG = /<\/?[a-z][a-z0-9]*(\s|>|\/>)/;
const HTML_TAG_TPL = /<\/?[a-z][a-z0-9]*(\s|>|\/>|$)/;

function hasHtmlLiteral(node) {
  let hit = false;
  walkAll(node, (n) => {
    if (hit) return;
    if (n.type === 'Literal' && typeof n.value === 'string' && HTML_TAG.test(n.value)) hit = true;
    else if (n.type === 'TemplateElement' && HTML_TAG_TPL.test(n.value.cooked || '')) hit = true;
  });
  return hit;
}

const rootName = (n) => {
  while (n && n.type === 'MemberExpression') n = n.object;
  return n && n.type === 'Identifier' ? n.name : null;
};

/**
 * 读入全部旧分片，返回：
 *   files  每个分片的源码、行数、顶层副作用语句数
 *   decls  name -> 顶层声明（function / class / const / let / var），带分类结果 group：keep / sig / rewrite
 *   unknownGlobals  没归类的全局名 -> 用到它的声明（保守按「重写」算）
 */
export function loadLegacy() {
  const mods = legacyModules();
  const files = [];
  const decls = new Map();
  for (const [order, file] of mods.entries()) {
    const src = readText(path.join(LEGACY_DIR, file));
    const ast = parseScript(src);
    let sideStatements = 0;
    const add = (d) => {
      if (decls.has(d.name)) throw new Error(`顶层名字重复：${d.name}（${decls.get(d.name).file} 和 ${file}）`);
      decls.set(d.name, { ...d, file, order, src, reasons: new Set(), deps: new Set() });
    };
    for (const st of ast.body) {
      if (st.type === 'FunctionDeclaration' || st.type === 'ClassDeclaration') {
        add({ name: st.id.name, kind: st.type === 'ClassDeclaration' ? 'class' : 'function', node: st, stmt: st, async: !!st.async });
      } else if (st.type === 'VariableDeclaration') {
        const siblings = new Set();
        for (const d of st.declarations) patNames(d.id, siblings);
        for (const d of st.declarations) {
          const names = new Set();
          patNames(d.id, names);
          for (const name of names) add({ name, kind: st.kind, node: d.init, stmt: st, siblings: [...siblings] });
        }
      } else sideStatements++;
    }
    files.push({ file, order, src, ast, lines: src.replace(/\n+$/, '').split('\n').length, sideStatements });
  }

  // 被修改过的顶层 const（当缓存或容器用）按可变状态算
  const mutated = new Set();
  const markIfConst = (name) => { const d = name && decls.get(name); if (d && d.kind === 'const') mutated.add(name); };
  for (const f of files) {
    walkAll(f.ast, (n) => {
      if (n.type === 'AssignmentExpression' && n.left.type === 'MemberExpression') markIfConst(rootName(n.left));
      else if (n.type === 'UpdateExpression' && n.argument.type === 'MemberExpression') markIfConst(rootName(n.argument));
      else if (n.type === 'UnaryExpression' && n.operator === 'delete' && n.argument.type === 'MemberExpression') markIfConst(rootName(n.argument));
      else if (n.type === 'CallExpression' && n.callee.type === 'MemberExpression' && !n.callee.computed) {
        const prop = n.callee.property.name;
        if (MUTATORS.has(prop) && n.callee.object.type === 'Identifier') markIfConst(n.callee.object.name);
        if (prop === 'assign' && n.callee.object.type === 'Identifier' && n.callee.object.name === 'Object' && n.arguments[0]) markIfConst(rootName(n.arguments[0]));
      }
    });
  }
  for (const [name, d] of decls) {
    const isContainer = d.node && d.node.type === 'NewExpression' && d.node.callee.type === 'Identifier' && CONTAINER_CTORS.has(d.node.callee.name);
    d.mutable = d.kind === 'let' || d.kind === 'var' || (d.kind === 'const' && (mutated.has(name) || isContainer));
  }

  // 直接原因
  const unknownGlobals = new Map();
  for (const [name, d] of decls) {
    if (!d.node) continue;
    const root = d.kind === 'function' || d.kind === 'class'
      ? { type: 'Program', body: [d.node] }
      : { type: 'Program', body: [{ type: 'ExpressionStatement', expression: d.node }] };
    const free = freeVars(root);
    free.delete(name);
    d.free = free;
    d.html = hasHtmlLiteral(d.node);
    if (d.html) d.reasons.add('html');
    for (const v of free) {
      const t = decls.get(v);
      if (t) {
        if (t.mutable) d.reasons.add('state');
        else d.deps.add(v);
      } else if (EFFECT_GLOBALS.has(v)) d.reasons.add('eff');
      else if (ENV_GLOBALS.has(v)) d.reasons.add('env');
      else if (TIMER_GLOBALS.has(v)) d.reasons.add('timer');
      else if (!RUNTIME_GLOBALS.has(v) && !ES_GLOBALS.has(v)) {
        d.reasons.add('eff');
        if (!unknownGlobals.has(v)) unknownGlobals.set(v, []);
        unknownGlobals.get(v).push(name);
      }
    }
    d.direct = new Set(d.reasons);
  }
  // 沿调用关系传递
  for (let changed = true; changed;) {
    changed = false;
    for (const d of decls.values()) {
      for (const dep of d.deps) for (const r of decls.get(dep).reasons) if (!d.reasons.has(r)) { d.reasons.add(r); changed = true; }
    }
  }
  for (const d of decls.values()) {
    d.group = d.reasons.has('eff') || d.reasons.has('html') ? 'rewrite' : d.reasons.has('state') || d.reasons.has('env') ? 'sig' : 'keep';
    d.line = d.stmt.loc.start.line;
    d.lines = d.stmt.loc.end.line - d.stmt.loc.start.line + 1;
  }
  return { mods, files, decls, unknownGlobals };
}

export const isCallable = (d) => d.kind === 'function' || d.kind === 'class';

// 声明的原文（整条语句）
export const declText = (d) => d.src.slice(d.stmt.start, d.stmt.end);

// 紧贴在声明上方的 // 注释行（中间没有空行）
export function leadingComment(d) {
  const lines = d.src.split('\n');
  const out = [];
  for (let i = d.stmt.loc.start.line - 2; i >= 0; i--) {
    if (/^\s*\/\//.test(lines[i])) out.unshift(lines[i]);
    else break;
  }
  return out;
}
