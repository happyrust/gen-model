// 改坏抽查（方案 §4.2，对应宪法第 VI 条「若回退到旧写法就会红」）：
// 故意把实现改坏一处，确认看着它的用例会失败；跑完把文件改回去。用例移植走了样（测试通过但没护住行为）在这里会露出来。
//
//   node scripts/mutation-check.mjs              跑 scripts/mutations.mjs 里的全部
//   node scripts/mutation-check.mjs --only m2    只跑编号以它开头的（一个里程碑的，或者单独一条 m1-04；--only 可以省略）
//
// 每个里程碑往 mutations.mjs 里加自己的几条（不少于新用例的 5%），出口时跑一遍。它要跑几十遍测试，不进 npm run check。
// 全部「改坏以后用例确实失败」退出码 0；有改坏了测试还通过的，或者要改的那一处找不到，退出码 1。
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import mutations from './mutations.mjs';

const WEB_VUE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

const argv = process.argv.slice(2);
const only = (argv[0] === '--only' ? argv[1] : argv[0]) || '';
const vitest = path.join(WEB_VUE, 'node_modules', 'vitest', 'vitest.mjs');
const BACKUP = '.before-mutation';

// 上次跑到一半被打断（文件还是改坏的）：先用备份还原
for (const m of mutations) {
  const file = path.join(WEB_VUE, m.file);
  if (fs.existsSync(file + BACKUP)) {
    fs.writeFileSync(file, fs.readFileSync(file + BACKUP));
    fs.rmSync(file + BACKUP);
    console.log('上次没跑完，已还原 ' + m.file);
  }
}

const picked = mutations.filter((m) => m.id.startsWith(only));
if (!picked.length) {
  console.error('没有编号以「' + only + '」开头的改坏项');
  process.exit(1);
}

const bad = [];
for (const m of picked) {
  const file = path.join(WEB_VUE, m.file);
  const src = fs.readFileSync(file, 'utf8');
  const times = src.split(m.find).length - 1;
  if (times !== 1) {
    bad.push(m.id + '：要改的那一处在 ' + m.file + ' 里应该正好出现一次，实际 ' + times + ' 次（实现改过了，更新 mutations.mjs）');
    console.log('跳过 ' + m.id);
    continue;
  }
  fs.writeFileSync(file + BACKUP, src);
  fs.writeFileSync(file, src.replace(m.find, m.replace));
  let out = '';
  let status = 0;
  try {
    const r = spawnSync(process.execPath, [vitest, 'run', ...m.tests], { cwd: WEB_VUE, encoding: 'utf8', env: { ...process.env, NO_COLOR: '1' } });
    out = String(r.stdout || '') + String(r.stderr || '');
    status = r.status === null ? -1 : r.status;
  } finally {
    fs.writeFileSync(file, src);
    fs.rmSync(file + BACKUP);
  }
  // 指明的那条用例要出现在失败清单里（以 FAIL 开头的行）
  const failedLines = out.split('\n').filter((l) => /^\s*(FAIL|×)\s/.test(l));
  const caught = status !== 0 && failedLines.some((l) => l.includes(m.expect));
  if (caught) {
    console.log('抓到 ' + m.id + '：' + m.what + ' → 「' + m.expect + '」失败');
  } else {
    bad.push(m.id + '：' + m.what + '。改坏以后' + (status === 0 ? '测试仍然全部通过' : '失败的不是指明的那条「' + m.expect + '」，而是：' + failedLines.slice(0, 3).join(' / ')));
    console.log('漏掉 ' + m.id);
  }
}

if (bad.length) {
  for (const b of bad) console.error('未通过：' + b);
  console.error('共 ' + bad.length + ' 项未通过（抽查 ' + picked.length + ' 项）。');
  process.exit(1);
}
console.log('改坏抽查通过：' + picked.length + ' 处改坏都被对应的用例抓到，文件已全部还原');
