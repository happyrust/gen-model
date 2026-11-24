// 构建产物门禁（方案 §3.8、§4.1）。源码层的检查在 ESLint 和 vue-tsc，这里只管产物。
//
//   node scripts/gate.mjs           构建两次，做静态检查，确认两次产物逐字节相同
//   node scripts/gate.mjs --check   另外比对产物和 deploy-agent/src/dashboard.html（M6 切换以后 CI 用）
//   node scripts/gate.mjs --write   检查通过后把产物写进 deploy-agent/src/dashboard.html（M6 切换时用）
//
// M6 之前 dashboard.html 仍由 web/build/build.js 生成，不要用 --write。
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { build } from 'vite';
import { WEB_VUE, DEPLOY_DASH } from './lib/legacy.mjs';

const DIST = path.join(WEB_VUE, 'dist');
const DEST = path.join(DEPLOY_DASH, 'deploy-agent', 'src', 'dashboard.html');
// 体积预算：旧页面 867,703 字节，预算取它的 1.5 倍。空壳（Vue + Pinia 运行时，未压缩）约 140 KB。
const MAX_BYTES = 1_300_000;

const args = new Set(process.argv.slice(2));
const fail = [];
const must = (cond, msg) => { if (!cond) fail.push(msg); };

async function buildOnce() {
  await build({ root: WEB_VUE, configFile: path.join(WEB_VUE, 'vite.config.ts'), logLevel: 'warn' });
  const files = fs.readdirSync(DIST, { recursive: true }).map(String).filter((f) => fs.statSync(path.join(DIST, f)).isFile());
  const html = fs.existsSync(path.join(DIST, 'index.html')) ? fs.readFileSync(path.join(DIST, 'index.html')) : Buffer.alloc(0);
  return { files, html };
}

const first = await buildOnce();
const second = await buildOnce();
const buf = second.html;
const text = buf.toString('utf8');
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');

// 1. 只有一个文件
must(second.files.length === 1 && second.files[0] === 'index.html', `dist/ 里应该只有 index.html，实际是：${second.files.join('、') || '（空）'}`);
must(buf.length > 0, '没有构建出 dist/index.html');

// 2. 两次构建逐字节相同（提交进库的产物要能在别的机器上复现）
must(first.html.equals(second.html), `连续两次构建的产物不一致（${sha(first.html).slice(0, 16)} 和 ${sha(second.html).slice(0, 16)}）`);

// 3. 编码和换行：仓库里一律 LF，无 BOM
must(!(buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf), '产物带 BOM');
must(!buf.includes(0x0d), '产物里有 CR，应该只有 LF');
must(text.startsWith('<!DOCTYPE html>'), '产物应以 <!DOCTYPE html> 开头');

// 4. 单文件、零外部请求
must(!/<script\b[^>]*\ssrc\s*=/i.test(text), '产物里有外部脚本（<script src=…>）');
must(!/<link\b[^>]*\shref\s*=/i.test(text), '产物里有 <link href=…>');
must(!/<(?:img|iframe|source|video|audio|embed|object)\b[^>]*\s(?:src|data)\s*=\s*["']?(?:https?:)?\/\//i.test(text), '产物里有指向外部地址的资源标签');
const opens = (text.match(/<script\b/gi) || []).length;
const closes = (text.match(/<\/script>/gi) || []).length;
must(opens === 1 && closes === 1, `产物里应该正好有一个内联脚本，实际 <script 出现 ${opens} 次、</script> 出现 ${closes} 次（脚本里的字符串不能含 </script>）`);
for (const m of text.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/gi)) {
  const css = m[1].replace(/\/\*[\s\S]*?\*\//g, '');
  must(!/@import\b/i.test(css), '样式里有 @import');
  const ext = css.match(/url\(\s*["']?(?!data:|#)[^)]*\)/i);
  must(!ext, `样式里有指向外部的 url()：${ext ? ext[0].slice(0, 80) : ''}`);
}

// 5. 体积
must(buf.length <= MAX_BYTES, `产物 ${buf.length} 字节，超过预算 ${MAX_BYTES} 字节`);

console.log(`产物：${text.split('\n').length - 1} 行，${buf.length} 字节，sha256 ${sha(buf).slice(0, 16)}…`);
if (fail.length) {
  for (const f of fail) console.error('未通过：' + f);
  console.error(`共 ${fail.length} 项未通过。`);
  process.exit(1);
}

if (args.has('--write')) {
  fs.writeFileSync(DEST, buf);
  console.log('检查全部通过，已写入 ' + DEST);
} else if (args.has('--check')) {
  const disk = fs.existsSync(DEST) ? fs.readFileSync(DEST) : null;
  if (!disk || !disk.equals(buf)) {
    console.error(`比对失败：${DEST}${disk ? `（${disk.length} 字节，sha256 ${sha(disk).slice(0, 16)}…）` : ' 不存在'}和构建产物不一致。先运行 node scripts/gate.mjs --write`);
    process.exit(1);
  }
  console.log('一致性比对通过：磁盘上的 dashboard.html 与构建产物逐字节一致');
} else {
  console.log('静态检查全部通过，两次构建一致（没加 --check / --write，不碰 dashboard.html）');
}
