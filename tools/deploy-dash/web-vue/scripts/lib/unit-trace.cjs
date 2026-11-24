// 在进程内运行 tests/web-unit.js 的一份插桩副本（只在内存里改，不落盘），
// 记录每条断言实际调用了哪些旧的顶层函数。由 inventory.mjs 起子进程调用：
//   node scripts/lib/unit-trace.cjs <web-unit.js> <结果.json> <旧函数名单.json>
// 结果：{ sections: [{title, line}], records: [{section, line, name, ok, called, textual}] }
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const Module = require('module');

const [, , unitFile, outFile, namesFile] = process.argv;
if (!unitFile || !outFile || !namesFile) {
  console.error('用法: node unit-trace.cjs <web-unit.js> <out.json> <names.json>');
  process.exit(2);
}
const legacyNames = new Set(JSON.parse(fs.readFileSync(namesFile, 'utf8')));
const file = path.resolve(unitFile);
const orig = fs.readFileSync(file, 'utf8').replace(/\r\n/g, '\n').split('\n');
const lines = orig.slice();

// 分段：顶格的「// ── 标题 ──」，或者紧跟着一个顶格块的单行注释。插桩语句加在下一行行首，不改变行号。
const sections = [{ title: '（文件开头）', line: 1 }];
for (let i = 0; i < orig.length; i++) {
  let title = null;
  const m = orig[i].match(/^\/\/ ── (.+?)\s*$/);
  if (m) title = m[1].replace(/\s*─+\s*$/, '');
  else if (/^\/\/ /.test(orig[i]) && orig[i + 1] === '{' && !/^\/\/ /.test(orig[i - 1] || '')) title = orig[i].slice(3);
  if (title !== null) {
    sections.push({ title, line: i + 1 });
    lines[i + 1] = 'globalThis.__sec(' + (sections.length - 1) + ');' + (lines[i + 1] || '');
  }
}
let hooked = 0;
for (let i = 0; i < lines.length; i++) {
  if (orig[i] === 'function eq(name, got, want) {') { lines[i] += ' globalThis.__eq(name, got === want);'; hooked++; }
  // 异步用例排到文件末尾才跑：跑的时候把分段号切回登记它的那一段
  if (orig[i] === 'const asyncCases = [];') {
    lines[i] += ' asyncCases.push = function (fn) { const s = globalThis.__cur; return Array.prototype.push.call(this, async function () { globalThis.__sec(s); return fn.apply(this, arguments); }); };';
  }
}
if (hooked !== 1) {
  console.error('没找到 eq 的定义，web-unit.js 的写法变了，unit-trace.cjs 要跟着改');
  process.exit(2);
}

// 断言没有调用函数时，看它的语句里有没有提到「读进来的源码或文档」的变量，有就算文本断言
const srcVars = new Set();
for (const m of orig.join('\n').matchAll(/(?:const|let)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:read|fs\.readFileSync)\(/g)) srcVars.add(m[1]);
const srcRe = new RegExp("read\\('" + (srcVars.size ? '|\\b(' + [...srcVars].join('|') + ')\\b' : ''));

// 载进 vm 上下文的旧函数包一层，记下谁被调用过
let called = new Set();
const wrapped = new WeakSet();
function wrapFn(ctx, name) {
  let f;
  try { f = ctx[name]; } catch (_) { return; }
  if (typeof f !== 'function' || wrapped.has(f)) return;
  const w = function () {
    called.add(name);
    if (new.target) return Reflect.construct(f, arguments);
    return f.apply(this, arguments);
  };
  try { w.prototype = f.prototype; } catch (_) { /* 箭头函数没有 prototype */ }
  wrapped.add(w);
  try { ctx[name] = w; } catch (_) { /* 只读属性就算了 */ }
}
const runInContext = vm.runInContext;
vm.runInContext = function (code, ctx) {
  const r = runInContext.apply(this, arguments);
  try {
    for (const m of String(code).matchAll(/^(?:async\s+)?(?:function|class)\s+([A-Za-z_$][\w$]*)/gm)) {
      if (legacyNames.has(m[1])) wrapFn(ctx, m[1]);
    }
  } catch (_) { /* 记录不到不影响测试本身 */ }
  return r;
};

const records = [];
globalThis.__cur = 0;
globalThis.__sec = (i) => { globalThis.__cur = i; };
globalThis.__eq = (name, ok) => {
  const stack = new Error().stack.split('\n');
  let line = 0;
  let seen = 0;
  for (const s of stack) {
    const m = s.match(/web-unit\.js:(\d+):\d+/);
    if (m && ++seen === 2) { line = Number(m[1]); break; }
  }
  const text = orig.slice(Math.max(0, line - 1), line + 2).join(' ');
  const fns = [...called];
  called = new Set();
  records.push({ section: globalThis.__cur, line, name: String(name), ok: !!ok, called: fns, textual: fns.length === 0 && srcRe.test(text) });
};

const log = console.log;
console.log = function () {};
process.on('exit', () => {
  console.log = log;
  fs.writeFileSync(outFile, JSON.stringify({ sections, records }));
});

const m = new Module(file, null);
m.filename = file;
m.paths = Module._nodeModulePaths(path.dirname(file));
m._compile(lines.join('\n'), file);
