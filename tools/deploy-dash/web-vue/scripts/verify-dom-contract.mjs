// 页面契约检查（方案 §3.6 的 C1–C5）：走查场景依赖的 id、data-*、类名、全局名，实现以后不能再从源码里消失。
// 名单在 scripts/dom-contract.json，由 inventory.mjs 从场景文件里量出来。
//
//   node scripts/verify-dom-contract.mjs           标记为 done 的条目必须还在源码里；打印进度
//   node scripts/verify-dom-contract.mjs --write   把源码里已经有的条目标记为 done（里程碑出口时跑一次）
//   node scripts/verify-dom-contract.mjs --final   所有条目都必须在（M6 出口）
//
// 条目带 absentInLegacy（写明原因）的，是旧页面本来就没有、只在场景的备选选择器里出现的名字：新页面不用实现，--final 不算它。
//
// 另外顺带检查模板里的静态 id 有没有重复，接替旧 build.js 的「标记里 id 重复」。
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const WEB_VUE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const readText = (file) => fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, '').replace(/\r\n/g, '\n');

const FILE = path.join(WEB_VUE, 'scripts', 'dom-contract.json');
const SRC = path.join(WEB_VUE, 'src');
const args = new Set(process.argv.slice(2));
const contract = JSON.parse(readText(FILE));

// domain/ 是从旧分片照搬的纯函数，里面出现的名字不算「页面上有」
const list = (dir) => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
  e.isDirectory() ? (e.name === 'domain' ? [] : list(path.join(dir, e.name))) : [path.join(dir, e.name)]);
const sources = list(SRC).filter((f) => /\.(vue|ts)$/.test(f)).map((f) => ({ file: f, text: readText(f) }));
const join = (pred) => sources.filter(pred).map((s) => s.text).join('\n');
const all = join(() => true);
const templates = join((s) => s.file.endsWith('.vue'));
const bridge = join((s) => s.file.split(path.sep).includes('compat'));

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const has = (name, text) => new RegExp('(?<![\\w-])' + escapeRe(name) + '(?![\\w-])').test(text);
// id 要真的写在模板里才算：写死的 id="x"，或者绑定的 :id="…'x'…"。别处（类名、注释、脚本里的字符串）提到同一个词不算
const hasId = (id) => new RegExp('\\sid="' + escapeRe(id) + '"').test(templates)
  || new RegExp(':id="[^"]*\'' + escapeRe(id) + '\'[^"]*"').test(templates);
const GROUPS = [
  { key: 'ids', label: 'id', name: (e) => e.id, present: (e) => hasId(e.id) },
  { key: 'dataAttrs', label: 'data-*', name: (e) => e.name, present: (e) => has(e.name, templates) },
  { key: 'classes', label: '类名', name: (e) => e.name, present: (e) => has(e.name, all) },
  { key: 'globals', label: '全局名', name: (e) => e.name, present: (e) => has(e.name, bridge) }
];

const fail = [];
const progress = [];
let changed = false;
for (const g of GROUPS) {
  let n = 0;
  const legacyAbsent = [];
  for (const e of contract[g.key]) {
    const here = g.present(e);
    if (here) n++;
    else if (e.absentInLegacy) legacyAbsent.push(g.name(e));
    if (e.done && !here) fail.push(`${g.label} ${g.name(e)} 已经标记为实现，现在在源码里找不到了`);
    if (args.has('--final') && !here && !e.absentInLegacy) fail.push(`${g.label} ${g.name(e)} 还没有实现`);
    if (args.has('--write') && here && !e.done) { e.done = true; changed = true; }
  }
  progress.push(`${g.label} ${n}/${contract[g.key].length}` + (legacyAbsent.length ? `（${legacyAbsent.join('、')} 旧页面也没有，不用实现）` : ''));
}

// 模板里的静态 id 不能重复
const seen = new Map();
for (const s of sources.filter((x) => x.file.endsWith('.vue'))) {
  for (const m of s.text.matchAll(/\sid="([^"{}]+)"/g)) {
    const rel = path.relative(WEB_VUE, s.file);
    if (seen.has(m[1])) fail.push(`模板里 id 重复：${m[1]}（${seen.get(m[1])} 和 ${rel}）`);
    else seen.set(m[1], rel);
  }
}

if (changed) {
  fs.writeFileSync(FILE, JSON.stringify(contract, null, 2) + '\n');
  console.log('已把源码里现有的条目标记为实现：scripts/dom-contract.json');
}
console.log('页面契约已实现：' + progress.join('，') + `；模板里的静态 id ${seen.size} 个`);
if (fail.length) {
  for (const f of fail) console.error('未通过：' + f);
  console.error(`共 ${fail.length} 项未通过。`);
  process.exit(1);
}
console.log(args.has('--final') ? '页面契约全部实现。' : '页面契约检查通过（还没实现的条目不算失败，M6 出口用 --final）。');
