// 逐像素比截图，规范 048 的 SC-6：新页面的走查截图要和旧页面的基线一致。
//   node shot-diff.js <基线.png> <新.png> [--threshold 0.5] [--tolerance 8]
//   node shot-diff.js <基线目录> <新目录> [--threshold 0.5] [--tolerance 8]     两个目录里同名的 PNG 逐张比
//
// --threshold  一张图里允许不同的像素占比（百分数，缺省 0.5）
// --tolerance  一个像素的某个通道差多少以内算相同（0–255，缺省 8，用来容忍抗锯齿的细微差别）
// --write-noise <文件>  把每张图的差异占比写成 JSON。拿同一个页面的两次运行来比，得到的就是「页面自己的波动」：
//                      时刻、任务号、日志这些每次运行都不同的内容造成的差异。加了这个参数时只记录，退出码总是 0。
// --noise <文件>        读上面那份 JSON，每张图允许的差异 = 阈值 + 这张图自己的波动。
// 只用 Node 自带的 zlib 解 PNG，支持 Chrome 截图用的格式：8 位、不隔行的 RGB / RGBA。
// 全部在阈值内退出码 0；有超出的、尺寸不同的、缺图的退出码 1；用法不对退出码 2。
'use strict';
const fs = require('fs');
const path = require('path');
const zlib = require('zlib');

const [, , left, right, ...rest] = process.argv;
if (!left || !right) {
  console.error('用法: node shot-diff.js <基线.png|基线目录> <新.png|新目录> [--threshold 0.5] [--tolerance 8]');
  process.exit(2);
}
const num = (name, dflt) => { const i = rest.indexOf(name); return i >= 0 ? Number(rest[i + 1]) : dflt; };
const threshold = num('--threshold', 0.5);
const tolerance = num('--tolerance', 8);
const str = name => { const i = rest.indexOf(name); return i >= 0 ? rest[i + 1] : ''; };
const noiseFile = str('--noise');
const writeNoise = str('--write-noise');
const noise = noiseFile ? JSON.parse(fs.readFileSync(noiseFile, 'utf8')) : {};

function decodePng(file) {
  const buf = fs.readFileSync(file);
  if (buf.subarray(0, 8).toString('hex') !== '89504e470d0a1a0a') throw new Error('不是 PNG');
  let pos = 8;
  let width = 0, height = 0, depth = 0, colorType = 0, interlace = 0;
  const idat = [];
  while (pos < buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString('ascii', pos + 4, pos + 8);
    const data = buf.subarray(pos + 8, pos + 8 + len);
    if (type === 'IHDR') { width = data.readUInt32BE(0); height = data.readUInt32BE(4); depth = data[8]; colorType = data[9]; interlace = data[12]; }
    else if (type === 'IDAT') idat.push(data);
    else if (type === 'IEND') break;
    pos += 12 + len;
  }
  if (depth !== 8 || interlace !== 0 || (colorType !== 2 && colorType !== 6)) {
    throw new Error(`只支持 8 位、不隔行的 RGB / RGBA（这张是位深 ${depth}、颜色类型 ${colorType}、隔行 ${interlace}）`);
  }
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const out = Buffer.alloc(width * height * 4);
  let prev = Buffer.alloc(stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const line = Buffer.from(raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1)));
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? line[x - bpp] : 0;
      const b = prev[x];
      const c = x >= bpp ? prev[x - bpp] : 0;
      let v = line[x];
      if (filter === 1) v += a;
      else if (filter === 2) v += b;
      else if (filter === 3) v += (a + b) >> 1;
      else if (filter === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
        v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      }
      line[x] = v & 255;
    }
    for (let x = 0; x < width; x++) {
      const o = (y * width + x) * 4;
      const i = x * bpp;
      out[o] = line[i]; out[o + 1] = line[i + 1]; out[o + 2] = line[i + 2]; out[o + 3] = bpp === 4 ? line[i + 3] : 255;
    }
    prev = line;
  }
  return { width, height, data: out };
}

function compare(fileA, fileB, allow) {
  const a = decodePng(fileA);
  const b = decodePng(fileB);
  if (a.width !== b.width || a.height !== b.height) return { ok: false, pct: 100, note: `尺寸不同：基线 ${a.width}×${a.height}，新图 ${b.width}×${b.height}` };
  const total = a.width * a.height;
  let diff = 0;
  for (let i = 0; i < total * 4; i += 4) {
    if (Math.abs(a.data[i] - b.data[i]) > tolerance || Math.abs(a.data[i + 1] - b.data[i + 1]) > tolerance ||
        Math.abs(a.data[i + 2] - b.data[i + 2]) > tolerance || Math.abs(a.data[i + 3] - b.data[i + 3]) > tolerance) diff++;
  }
  const pct = diff * 100 / total;
  return { ok: pct <= allow, pct, note: `${a.width}×${a.height}，不同的像素 ${diff} 个（${pct.toFixed(3)}%，允许 ${allow.toFixed(3)}%）` };
}

const pairs = [];
if (fs.statSync(left).isDirectory()) {
  const names = new Set([...fs.readdirSync(left), ...fs.readdirSync(right)].filter(f => f.toLowerCase().endsWith('.png')));
  for (const n of [...names].sort()) pairs.push([n, path.join(left, n), path.join(right, n)]);
} else pairs.push([path.basename(left), left, right]);

let bad = 0;
const measured = {};
for (const [name, a, b] of pairs) {
  const allow = threshold + (Number(noise[name]) || 0);
  let r;
  if (!fs.existsSync(a)) r = { ok: false, note: '基线里没有这张' };
  else if (!fs.existsSync(b)) r = { ok: false, note: '新的一组里没有这张' };
  else { try { r = compare(a, b, allow); } catch (e) { r = { ok: false, note: '解不了：' + e.message }; } }
  if (typeof r.pct === 'number') measured[name] = Number(r.pct.toFixed(3));
  if (!r.ok) bad++;
  console.log((r.ok ? 'OK   ' : 'DIFF ') + name + '  ' + r.note);
}
if (writeNoise) {
  fs.writeFileSync(writeNoise, JSON.stringify(measured, null, 2) + '\n');
  console.log(`== 已把 ${Object.keys(measured).length} 张图的差异占比记到 ${writeNoise}`);
  process.exit(0);
}
console.log(`== ${pairs.length - bad}/${pairs.length} 张在允许范围内（阈值 ${threshold}%${noiseFile ? '，另加每张图自己的波动' : ''}，通道容差 ${tolerance}）`);
process.exit(bad ? 1 : 0);
