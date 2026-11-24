// 单测迁移台账的检查（方案 §4.2）：台账 specs/048-deploy-dash-vue/test-ledger.md 记着每条旧断言去了哪里，这里拿它和新测试对一遍。
//
//   node scripts/ledger-check.mjs --ported          只核对已经处置的行（进 npm run check：移植过的用例以后不能悄悄改名或删掉）
//   node scripts/ledger-check.mjs --milestone M2    另外要求到 M2 为止该处置的行都处置了（里程碑出口）
//   node scripts/ledger-check.mjs --final           整份台账没有「未处置」（M6 出口）
//   node scripts/ledger-check.mjs --fill 4,5,6      把这几段里还没处置、而新测试里已经有同名用例的行填上去向（会改台账文件）
//
// 查四件事：
// 1. 「照搬」类的行，状态是「不动」（这些断言留在 web-unit.js，继续对着照搬过来的函数跑）。
// 2. 「已移植」的行：去向里写的测试文件存在，里面确实有这条用例——名字和旧断言相同，或者是去向里用 用例「…」 指明的那一条。
// 3. 「已删除」的行，以及不是照搬却「不动」的行：去向里写了理由。
// 4. 「未处置」的行：只有还没轮到的才允许。轮没轮到看段标题里的里程碑（跨里程碑的段按第一个算）；个别要推后的行，
//    去向以「M3：」这样的写法开头，说明推到哪个里程碑、为什么。
//
// 用例清单取自 vitest list（载入测试文件收集名字，不跑用例）。全部符合退出码 0，否则 1。
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { SPEC_DIR, WEB_VUE, readText } from './lib/legacy.mjs';

const LEDGER = path.join(SPEC_DIR, 'test-ledger.md');
const STATES = ['不动', '未处置', '已移植', '已删除'];

const args = process.argv.slice(2);
const argOf = (name) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] || '' : null; };
const final = args.includes('--final');
const fill = argOf('--fill');
const msArg = argOf('--milestone');
const msNum = (s) => { const m = /^M(\d)$/.exec(String(s || '').trim()); return m ? Number(m[1]) : NaN; };
const portedOnly = args.includes('--ported');
const upto = final ? 9 : portedOnly ? 0 : msNum(msArg);
if (fill === null && isNaN(upto)) {
  console.error('用法：node scripts/ledger-check.mjs --ported | --milestone M2 | --final | --fill 4,5,6');
  process.exit(1);
}

// ── 新测试里有哪些用例 ──
function listTests() {
  const tmp = path.join(os.tmpdir(), `ledger-check-${process.pid}.json`);
  const vitest = path.join(WEB_VUE, 'node_modules', 'vitest', 'vitest.mjs');
  // --staticParse=false：真正载入测试文件来收集。缺省的静态解析认不出循环里生成的用例名
  const r = spawnSync(process.execPath, [vitest, 'list', '--staticParse=false', '--json=' + tmp], { cwd: WEB_VUE, encoding: 'utf8', env: { ...process.env, NO_COLOR: '1' } });
  if (r.status !== 0 || !fs.existsSync(tmp)) {
    console.error('vitest list 没跑成：\n' + String(r.stdout || '') + String(r.stderr || ''));
    process.exit(1);
  }
  const list = JSON.parse(fs.readFileSync(tmp, 'utf8'));
  fs.rmSync(tmp);
  /** 测试文件（相对 web-vue/）→ 用例全名（「分组 > 用例」） */
  const byFile = new Map();
  for (const t of list) {
    const file = String(t.file || '').replace(/\\/g, '/').replace(/^.*\/web-vue\//, '');
    if (!byFile.has(file)) byFile.set(file, []);
    byFile.get(file).push(String(t.name || ''));
  }
  return byFile;
}
const tests = listTests();
const testCount = [...tests.values()].reduce((a, v) => a + v.length, 0);
const hasTest = (file, name) => (tests.get(file) || []).some((n) => n === name || n.endsWith(' > ' + name));
const filesWith = (name) => [...tests.keys()].filter((f) => hasTest(f, name));

// ── 读台账 ──
const raw = fs.readFileSync(LEDGER, 'utf8');
const eol = raw.includes('\r\n') ? '\r\n' : '\n';
const bom = raw.startsWith('\uFEFF') ? '\uFEFF' : '';
const lines = readText(LEDGER).split('\n');
const cut = (line) => line.split(/(?<!\\)\|/).slice(1, -1).map((c) => c.trim());
const sections = [];
let cur = null;
lines.forEach((line, at) => {
  const h = /^## 段 (\d+)（([^）]*)）(.*)$/.exec(line);
  if (h) {
    const first = /M(\d)/.exec(h[2]);
    cur = { no: Number(h[1]), label: h[2], title: h[3].trim(), ms: first ? Number(first[1]) : 0, rows: [] };
    sections.push(cur);
    return;
  }
  if (!cur || !/^\| \d+ \|/.test(line)) return;
  const c = cut(line);
  if (c.length !== 6) { cur.rows.push({ at, no: Number(c[0]), broken: `这一行应该有 6 格，实际 ${c.length} 格` }); return; }
  const later = /^M(\d)：/.exec(c[4]);
  cur.rows.push({
    at, no: Number(c[0]), name: c[1].split('\\|').join('|'), kind: c[2].replace(/\*$/, ''), dest: c[4], state: c[5],
    /** 这一行轮到哪个里程碑处置 */
    ms: later ? Number(later[1]) : cur.ms
  });
});

/** 去向里 用例「…」 指明的用例名：名字里可以再套「」，几条的话紧挨着写（用例「a」「b」）。没有这种写法返回空数组 */
function namedCases(dest) {
  const out = [];
  let i = dest.indexOf('用例「');
  if (i < 0) return out;
  i += 2;
  while (dest[i] === '「') {
    let depth = 0, j = i;
    for (; j < dest.length; j++) {
      if (dest[j] === '「') depth++;
      else if (dest[j] === '」' && --depth === 0) break;
    }
    if (j >= dest.length) break;
    out.push(dest.slice(i + 1, j));
    i = j + 1;
  }
  return out;
}
const testFileOf = (dest) => { const m = /`web-vue\/(tests\/[^`]+)`/.exec(dest); return m ? m[1] : ''; };

// ── --fill：给有同名用例的行填上去向 ──
if (fill !== null) {
  const want = new Set(fill.split(',').map((s) => Number(s.trim())).filter((n) => n > 0));
  let filled = 0;
  const left = [];
  for (const sec of sections) {
    if (!want.has(sec.no)) continue;
    for (const r of sec.rows) {
      if (r.broken || r.kind === '照搬' || r.state !== '未处置' || r.dest) continue;
      const files = filesWith(r.name);
      if (files.length === 1) {
        const c = cut(lines[r.at]);
        lines[r.at] = `| ${c[0]} | ${c[1]} | ${c[2]} | ${c[3]} | \`web-vue/${files[0]}\`（同名用例） | 已移植 |`;
        filled++;
      } else {
        left.push(`  段 ${sec.no} #${r.no} [${r.kind}] ${r.name}` + (files.length ? `    ← 同名用例在 ${files.length} 个文件里：${files.join('、')}` : ''));
      }
    }
  }
  if (filled) fs.writeFileSync(LEDGER, bom + lines.join(eol));
  console.log(`填了 ${filled} 行（新测试里有同名用例）。`);
  if (left.length) console.log(`还有 ${left.length} 行没找到同名用例，要手工处置：\n` + left.join('\n'));
  process.exit(0);
}

// ── 检查 ──
const bad = [];
const tally = [];
for (const sec of sections) {
  const n = { 已移植: 0, 已删除: 0, 不动: 0, 推后: 0, 未处置: 0 };
  let due = false;
  for (const r of sec.rows) {
    const where = `段 ${sec.no} #${r.no}`;
    if (r.broken) { bad.push(`${where}：${r.broken}`); continue; }
    if (!STATES.includes(r.state)) { bad.push(`${where}：状态「${r.state}」不在 ${STATES.join('、')} 里`); continue; }
    if (r.kind === '照搬') {
      n.不动++;
      if (r.state !== '不动') bad.push(`${where}：照搬类的断言留在 web-unit.js，状态应该是「不动」，现在是「${r.state}」`);
      continue;
    }
    if (r.ms <= upto) due = true;
    if (r.state === '未处置') {
      if (r.ms <= upto) { n.未处置++; bad.push(`${where}：还没处置（${r.kind}）${r.name}`); }
      else n.推后++;
      continue;
    }
    if (r.state === '已移植') {
      n.已移植++;
      const file = testFileOf(r.dest);
      if (!file) { bad.push(`${where}：已移植，但去向里没写测试文件（写成 \`web-vue/tests/…\`）`); continue; }
      if (!tests.has(file)) { bad.push(`${where}：去向里的 ${file} 不存在，或者里面一条用例都没有`); continue; }
      const named = namedCases(r.dest);
      for (const name of named.length ? named : [r.name]) {
        if (!hasTest(file, name)) bad.push(`${where}：${file} 里没有名字是「${name}」的用例`);
      }
      continue;
    }
    // 已删除，或者不是照搬却留在 web-unit.js 不动：要有理由
    n[r.state]++;
    const why = r.dest.replace(/^留在 `web-unit\.js`[：:，,]?/, '').trim();
    if (why.length < 6) bad.push(`${where}：状态是「${r.state}」（${r.kind}），去向里要写理由`);
  }
  if (due || final) tally.push(`  段 ${String(sec.no).padStart(2)}（${sec.label}）已移植 ${n.已移植}，已删除 ${n.已删除}，不动 ${n.不动}` + (n.推后 ? `，推后 ${n.推后}` : '') + (n.未处置 ? `，未处置 ${n.未处置}` : ''));
}

const scope = final ? '整份台账' : portedOnly ? '只核对已经处置的行' : `到 ${msArg} 为止`;
if (tally.length) console.log(tally.join('\n'));
if (bad.length) {
  for (const b of bad.slice(0, 60)) console.error('不符：' + b);
  if (bad.length > 60) console.error(`……还有 ${bad.length - 60} 处`);
  console.error(`台账检查没过（${scope}）：${bad.length} 处不符。`);
  process.exit(1);
}
const total = sections.reduce((a, s) => a + s.rows.length, 0);
const ported = sections.reduce((a, s) => a + s.rows.filter((r) => r.state === '已移植').length, 0);
console.log(`台账检查通过（${scope}）：${sections.length} 段 ${total} 行` + (portedOnly ? '' : '，该处置的都处置了')
  + `，「已移植」的 ${ported} 行在新测试（${tests.size} 个文件 ${testCount} 条）里都找得到对应的用例。`);
