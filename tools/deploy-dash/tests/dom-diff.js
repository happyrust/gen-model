// 对拍两次走查存下的页面结构（web-walk.js 的 dom 操作写的文本），规范 048：新页面的元素、类名、属性要和旧页面一样。
//   node dom-diff.js <基线目录> <新目录> [--context 2] [--max 40]
//   node dom-diff.js <基线.txt> <新.txt>
//
// 两个目录里同名的 .txt 逐个比：按行对齐（最长公共子序列），打印不一样的地方。
//   「- 」开头的行只在基线里有，「+ 」开头的行只在新的一组里有，前后各带 --context 行上下文。
//   每个文件最多打印 --max 行差异，多的只报数。
// 全部一致退出码 0；有不一样的、缺文件的退出码 1；用法不对退出码 2。
'use strict';
const fs = require('fs');
const path = require('path');

const [, , left, right, ...rest] = process.argv;
if (!left || !right) {
  console.error('用法: node dom-diff.js <基线目录|基线.txt> <新目录|新.txt> [--context 2] [--max 40]');
  process.exit(2);
}
const num = (name, dflt) => { const i = rest.indexOf(name); return i >= 0 ? Number(rest[i + 1]) : dflt; };
const context = num('--context', 2);
const maxLines = num('--max', 40);

// 按行对齐：返回 [标记, 文字] 的列表，标记是 ' '（两边都有）、'-'（只基线有）、'+'（只新的有）
function align(a, b) {
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const x = a.slice(head, a.length - tail), y = b.slice(head, b.length - tail);
  const n = x.length, m = y.length;
  const out = a.slice(0, head).map(l => [' ', l]);
  if (n * m > 30e6) {
    // 太大了不逐行对齐，整段当作换掉
    for (const l of x) out.push(['-', l]);
    for (const l of y) out.push(['+', l]);
  } else {
    const w = m + 1;
    const t = new Uint32Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        t[i * w + j] = x[i] === y[j] ? t[(i + 1) * w + j + 1] + 1 : Math.max(t[(i + 1) * w + j], t[i * w + j + 1]);
      }
    }
    let i = 0, j = 0;
    while (i < n && j < m) {
      if (x[i] === y[j]) { out.push([' ', x[i]]); i++; j++; }
      else if (t[(i + 1) * w + j] >= t[i * w + j + 1]) out.push(['-', x[i++]]);
      else out.push(['+', y[j++]]);
    }
    while (i < n) out.push(['-', x[i++]]);
    while (j < m) out.push(['+', y[j++]]);
  }
  for (const l of a.slice(a.length - tail)) out.push([' ', l]);
  return out;
}

function compare(fileA, fileB) {
  const read = f => fs.readFileSync(f, 'utf8').replace(/\r\n/g, '\n').replace(/\n$/, '').split('\n');
  const rows = align(read(fileA), read(fileB));
  const minus = rows.filter(r => r[0] === '-').length, plus = rows.filter(r => r[0] === '+').length;
  if (!minus && !plus) return { ok: true, note: `${rows.length} 行`, hunks: [] };
  // 只留有差异的行和它们前后的上下文
  const keep = new Array(rows.length).fill(false);
  rows.forEach((r, i) => {
    if (r[0] === ' ') return;
    for (let k = Math.max(0, i - context); k <= Math.min(rows.length - 1, i + context); k++) keep[k] = true;
  });
  const hunks = [];
  let shown = 0, gap = false;
  for (let i = 0; i < rows.length; i++) {
    if (!keep[i]) { gap = true; continue; }
    if (shown >= maxLines) { hunks.push(`…（后面还有，只打印前 ${maxLines} 行）`); break; }
    if (gap && hunks.length) hunks.push('…');
    gap = false;
    hunks.push(rows[i][0] + ' ' + rows[i][1]);
    shown++;
  }
  return { ok: false, note: `基线里有 ${minus} 行新的没有，新的有 ${plus} 行基线里没有`, hunks };
}

const pairs = [];
if (fs.statSync(left).isDirectory()) {
  const list = d => (fs.existsSync(d) ? fs.readdirSync(d).filter(f => f.toLowerCase().endsWith('.txt')) : []);
  for (const n of [...new Set([...list(left), ...list(right)])].sort()) pairs.push([n, path.join(left, n), path.join(right, n)]);
} else pairs.push([path.basename(left), left, right]);

let bad = 0;
for (const [name, a, b] of pairs) {
  let r;
  if (!fs.existsSync(a)) r = { ok: false, note: '基线里没有这份', hunks: [] };
  else if (!fs.existsSync(b)) r = { ok: false, note: '新的一组里没有这份', hunks: [] };
  else r = compare(a, b);
  if (!r.ok) bad++;
  console.log((r.ok ? 'OK   ' : 'DIFF ') + name + '  ' + r.note);
  for (const h of r.hunks) console.log('      ' + h);
}
console.log(`== ${pairs.length - bad}/${pairs.length} 份结构一致`);
process.exit(bad ? 1 : 0);
