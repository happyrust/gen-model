// =========================================================================
// 纯 JS 流式 SHA-256、HMAC-SHA256 与本地产物版本识别（不依赖 crypto.subtle）
// =========================================================================
class Sha256 {
  constructor() {
    this.h = new Uint32Array([
      0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
      0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19
    ]);
    this.buf = new Uint8Array(64);
    this.bufLen = 0;
    this.totalBytes = 0;
    this.w = new Uint32Array(64);
  }
  static K = new Uint32Array([
    0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
    0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
    0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
    0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
    0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
    0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
    0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
    0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2
  ]);
  compress(chunk, off) {
    const w = this.w, h = this.h, K = Sha256.K;
    for (let i = 0; i < 16; i++) {
      const j = off + i * 4;
      w[i] = ((chunk[j] << 24) | (chunk[j+1] << 16) | (chunk[j+2] << 8) | chunk[j+3]) >>> 0;
    }
    for (let i = 16; i < 64; i++) {
      const s0 = ((w[i-15] >>> 7) | (w[i-15] << 25)) ^ ((w[i-15] >>> 18) | (w[i-15] << 14)) ^ (w[i-15] >>> 3);
      const s1 = ((w[i-2] >>> 17) | (w[i-2] << 15)) ^ ((w[i-2] >>> 19) | (w[i-2] << 13)) ^ (w[i-2] >>> 10);
      w[i] = (w[i-16] + s0 + w[i-7] + s1) >>> 0;
    }
    let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const temp1 = (hh + S1 + ch + K[i] + w[i]) >>> 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;
      hh = g; g = f; f = e; e = (d + temp1) >>> 0;
      d = c; c = b; b = a; a = (temp1 + temp2) >>> 0;
    }
    h[0] = (h[0] + a) >>> 0; h[1] = (h[1] + b) >>> 0; h[2] = (h[2] + c) >>> 0; h[3] = (h[3] + d) >>> 0;
    h[4] = (h[4] + e) >>> 0; h[5] = (h[5] + f) >>> 0; h[6] = (h[6] + g) >>> 0; h[7] = (h[7] + hh) >>> 0;
  }
  update(input) {
    const data = typeof input === 'string' ? new TextEncoder().encode(input) : input;
    let pos = 0;
    this.totalBytes += data.length;
    if (this.bufLen > 0) {
      const take = Math.min(64 - this.bufLen, data.length);
      this.buf.set(data.subarray(0, take), this.bufLen);
      this.bufLen += take;
      pos += take;
      if (this.bufLen === 64) {
        this.compress(this.buf, 0);
        this.bufLen = 0;
      }
    }
    while (pos + 64 <= data.length) {
      this.compress(data, pos);
      pos += 64;
    }
    if (pos < data.length) {
      this.buf.set(data.subarray(pos), 0);
      this.bufLen = data.length - pos;
    }
  }
  digestBytes() {
    const bitLenHi = Math.floor((this.totalBytes * 8) / 0x100000000) >>> 0;
    const bitLenLo = ((this.totalBytes * 8) >>> 0);
    const pad = new Uint8Array(this.bufLen < 56 ? 64 - this.bufLen : 128 - this.bufLen);
    pad[0] = 0x80;
    const dv = new DataView(pad.buffer);
    dv.setUint32(pad.length - 8, bitLenHi, false);
    dv.setUint32(pad.length - 4, bitLenLo, false);
    this.update(pad);
    const out = new Uint8Array(32);
    const odv = new DataView(out.buffer);
    for (let i = 0; i < 8; i++) odv.setUint32(i * 4, this.h[i], false);
    return out;
  }
  digestHex() {
    const out = this.digestBytes();
    let hex = '';
    for (let i = 0; i < out.length; i++) hex += out[i].toString(16).padStart(2, '0');
    return hex;
  }
}

function sha256Bytes(data) {
  const h = new Sha256();
  h.update(data);
  return h.digestBytes();
}

function sha256Hex(data) {
  const h = new Sha256();
  h.update(data);
  return h.digestHex();
}

function hmacSha256(keyBytes, message) {
  const msgBytes = typeof message === 'string' ? new TextEncoder().encode(message) : message;
  const key = keyBytes.length > 64 ? sha256Bytes(keyBytes) : keyBytes;
  const ipad = new Uint8Array(64);
  const opad = new Uint8Array(64);
  for (let i = 0; i < 64; i++) {
    const kb = i < key.length ? key[i] : 0;
    ipad[i] = kb ^ 0x36;
    opad[i] = kb ^ 0x5c;
  }
  const inner = new Sha256();
  inner.update(ipad);
  inner.update(msgBytes);
  const innerDigest = inner.digestBytes();
  const outer = new Sha256();
  outer.update(opad);
  outer.update(innerDigest);
  return outer.digestHex();
}

function parseHexKeyBytes(raw) {
  const t = String(raw || '').trim();
  if (!/^[0-9a-fA-F]{64}$/.test(t)) return null;
  const out = new Uint8Array(32);
  for (let i = 0; i < 32; i++) out[i] = parseInt(t.slice(i * 2, i * 2 + 2), 16);
  return out;
}

function scanRsServerCommit(bytes) {
  for (let i = 0; i + 27 <= bytes.length; i++) {
    if (bytes[i] === 0x48 && bytes[i+1] === 0xB9 &&
        bytes[i+10] === 0x48 && bytes[i+11] === 0x89 && bytes[i+12] === 0x48 && bytes[i+13] === 0x05 &&
        bytes[i+14] === 0x48 && bytes[i+15] === 0xB9 &&
        bytes[i+24] === 0x48 && bytes[i+25] === 0x89 && bytes[i+26] === 0x08) {
      let p2 = '', p1 = '';
      for (let k = 0; k < 8; k++) { const c = bytes[i + 2 + k]; if (c >= 0x21 && c < 0x7f) p2 += String.fromCharCode(c); }
      for (let k = 0; k < 8; k++) { const c = bytes[i + 16 + k]; if (c >= 0x21 && c < 0x7f) p1 += String.fromCharCode(c); }
      if (p1.length === 8 && p2.length === 8) {
        const s = p1.slice(0, 5) + p2;
        if (/^[0-9a-f]{7,12}(?:-dirty)?$/.test(s)) return 'rs-server ' + s;
      }
    }
  }
  return '';
}

function extractExeMetaFromChunk(svc, bytes, state) {
  const dec = new TextDecoder('latin1').decode(bytes);
  if (svc === 'rs_server') {
    // 0.2 起 rs-server 在二进制里留 `rs-server-version=<Cargo.toml 的 version>\0`，打包时给了提交号的
    // 还留 `rs-server-commit=<提交号>\0`（rs-server 的 src/metadata_web/meta.rs）。要见到收尾的 NUL
    // 才算：标记跨块时前一块里只有半截。
    if (!state.rsMarkerVer) {
      const mk = dec.match(/rs-server-version=(\d[0-9A-Za-z.+_-]{4,63})\x00/);
      if (mk) state.rsMarkerVer = mk[1];
    }
    if (!state.rsCommit) {
      const mc = dec.match(/rs-server-commit=([0-9a-f]{7,40}(?:-dirty)?)\x00/);
      if (mc) state.rsCommit = mc[1];
    }
    if (!state.rsMarkerVer && !state.rsVer) {
      const found = scanRsServerCommit(bytes);
      if (found) state.rsVer = found;
    }
  }
  if (svc === 'database' && !state.dbVer) {
    const m = dec.match(/(\d+\.\d+\.\d+\+20\d{6}\.[0-9a-f]{7,12})/i)
      || dec.match(/surrealdb-(\d+\.\d+\.\d+[^\x00-\x1f\s"'<>\\]{0,40})/i)
      || dec.match(/(2\.1\.\d+)surrealdb/i);
    if (m) state.dbVer = m[1];
  }
  if (svc === 'backend' && (!state.beVer || !state.beBuildId || !state.beBuiltAt)) {
    // 构建号紧挨在 e3d_model_build_id 前面。build.rs 缺省是 `+g<提交>.<Unix 秒>[.dirty]`；0.1.49 以前发版脚本打的
    // `+release.<UTC 时间>.g<提交>[.dirty]`、补丁脚本打的 `+patch.<UTC 时间>` 也还有程序在用，所以不挑形状。
    const bm = dec.match(/(\d+\.\d+\.\d+)(\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)\x00?e3d_model_build_id/);
    if (bm) {
      if (!state.beVer) state.beVer = bm[1];
      if (!state.beBuildId) state.beBuildId = bm[1] + bm[2];
    }
    const cli = dec.match(/aios-database (\d+\.\d+\.\d+(?:[-+][0-9A-Za-z._-]+)?) \(built ([^\x00\r\n)]+)\)/);
    if (cli) {
      if (!state.beVer) state.beVer = cli[1];
      if (!state.beBuiltAt) state.beBuiltAt = cli[2].trim();
    } else if (!state.beVer) {
      const m = dec.match(/aios-database[\/\\ @:\x00-]([^\x00]{0,40}?)(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z._-]+)?)/i);
      if (m) state.beVer = m[2];
    }
  }
}

function findReleaseComponent(pkgReleaseMeta, svc, sha256) {
  if (!pkgReleaseMeta || !Array.isArray(pkgReleaseMeta.components)) return null;
  const wantId = { database: 'database', backend: 'backend', rs_server: 'rs-server', frontend: 'plant3d-web' }[svc];
  if (!wantId) return null;
  const comp = pkgReleaseMeta.components.find(c => c && c.id === wantId);
  if (!comp) return null;
  if (sha256 && comp.sha256 && String(comp.sha256).toLowerCase() !== String(sha256).toLowerCase()) return null;
  return comp;
}

async function analyzeLocalSingleFile(svc, file, pkgReleaseMeta = null) {
  const CHUNK = 2 * 1024 * 1024;
  const hasher = new Sha256();
  const scanState = { rsMarkerVer: '', rsCommit: '', rsVer: '', dbVer: '', beVer: '', beBuildId: '', beBuiltAt: '' };
  let tail = new Uint8Array(0);
  for (let off = 0; off < file.size; off += CHUNK) {
    const slice = file.slice(off, Math.min(off + CHUNK, file.size));
    const buf = new Uint8Array(await slice.arrayBuffer());
    hasher.update(buf);
    if (svc !== 'frontend' && !file.name.toLowerCase().endsWith('.zip')) {
      const merged = new Uint8Array(tail.length + buf.length);
      merged.set(tail, 0);
      merged.set(buf, tail.length);
      extractExeMetaFromChunk(svc, merged, scanState);
      tail = merged.slice(Math.max(0, merged.length - 256));
    }
    await sleep(0);
  }
  const sha = hasher.digestHex();
  const comp = findReleaseComponent(pkgReleaseMeta, svc, sha);
  let version = '';
  let buildId = '';
  let builtAt = '';
  if (svc === 'database') {
    version = scanState.dbVer || (comp && comp.version ? String(comp.version) : '');
    if (comp && comp.build_id) buildId = String(comp.build_id);
  } else if (svc === 'backend') {
    version = scanState.beVer || (comp && comp.version ? String(comp.version) : '');
    buildId = scanState.beBuildId || (comp && comp.build_id ? String(comp.build_id) : '');
    builtAt = scanState.beBuiltAt || (comp && comp.built_at ? String(comp.built_at) : '');
    if (!version) {
      const m = file.name.match(/(\d+\.\d+\.\d+(?:-[0-9A-Za-z._-]+)?)/);
      if (m) version = m[1];
    }
  } else if (svc === 'rs_server') {
    version = scanState.rsMarkerVer || scanState.rsVer || (comp && comp.version ? String(comp.version) : '');
    if (scanState.rsCommit) buildId = 'rs-server ' + scanState.rsCommit;
    else if (scanState.rsVer) buildId = scanState.rsVer;
    else if (comp && comp.build_id) buildId = String(comp.build_id);
    else if (comp && comp.commit) buildId = 'rs-server ' + comp.commit;
  } else if (svc === 'frontend') {
    if (comp && comp.version) version = String(comp.version);
    else {
      const m = file.name.match(/(\d+\.\d+\.\d+(?:-[0-9A-Za-z._-]+)?)/);
      version = m ? m[1] : 'zip 包';
    }
    if (comp && comp.build_id) buildId = String(comp.build_id);
  }
  return {
    version: version || '未识别版本号',
    build_id: buildId || null,
    built_at: builtAt || '',
    path: file.name,
    bytes: file.size,
    sha256: sha,
    short_sha: sha.slice(0, 8),
    modified_at: file.lastModified ? new Date(file.lastModified).toISOString() : '',
    file_count: 1
  };
}

async function analyzeFrontendDirFiles(items) {
  const sorted = items.slice().sort((a, b) => (a.relPath < b.relPath ? -1 : a.relPath > b.relPath ? 1 : 0));
  let totalBytes = 0;
  let maxMtime = 0;
  let verMeta = null;
  const enc = new TextEncoder();
  const dirH = new Sha256();
  const CHUNK = 2 * 1024 * 1024;
  for (const it of sorted) {
    totalBytes += it.file.size;
    if (it.file.lastModified > maxMtime) maxMtime = it.file.lastModified;
    if (it.relPath.toLowerCase() === 'version.json') {
      try { verMeta = JSON.parse(await it.file.text()); } catch (_) {}
    }
    const h = new Sha256();
    for (let off = 0; off < it.file.size; off += CHUNK) {
      const buf = new Uint8Array(await it.file.slice(off, Math.min(off + CHUNK, it.file.size)).arrayBuffer());
      h.update(buf);
    }
    const hex = h.digestHex();
    dirH.update(enc.encode(`${it.relPath}:${it.file.size}:${hex}\n`));
  }
  const sha = dirH.digestHex();
  const version = verMeta && verMeta.version ? String(verMeta.version) : `${sorted.length} 个文件`;
  const commit = verMeta && verMeta.commit ? String(verMeta.commit) : '';
  const builtAt = verMeta && verMeta.buildDate ? String(verMeta.buildDate) : '';
  const buildId = (verMeta && verMeta.version && commit) ? `${verMeta.version} (${commit.slice(0, 8)})` : null;
  return {
    version,
    build_id: buildId,
    commit,
    built_at: builtAt,
    path: `www/ (${sorted.length} files)`,
    bytes: totalBytes,
    sha256: sha,
    short_sha: sha.slice(0, 8),
    modified_at: maxMtime ? new Date(maxMtime).toISOString() : '',
    file_count: sorted.length
  };
}

function normalizeFrontendDirItems(fileList) {
  const items = [];
  for (const f of Array.from(fileList)) {
    const rawRel = (f.webkitRelativePath || f.name).replace(/\\/g, '/');
    const parts = rawRel.split('/').filter(Boolean);
    let rel = rawRel;
    const wwwIdx = parts.findIndex(p => p.toLowerCase() === 'www');
    if (wwwIdx >= 0) rel = parts.slice(wwwIdx + 1).join('/');
    else if (parts.length > 1) rel = parts.slice(1).join('/');
    if (!rel || rel.startsWith('.') || rel.endsWith('.bak')) continue;
    items.push({ relPath: rel, file: f });
  }
  return items;
}

function normalizeSemverTuple(v) {
  if (!v) return null;
  const m = String(v).match(/(\d+)\.(\d+)\.(\d+)/);
  return m ? [parseInt(m[1], 10), parseInt(m[2], 10), parseInt(m[3], 10)] : null;
}

function compareSemverStr(a, b) {
  const ta = normalizeSemverTuple(a);
  const tb = normalizeSemverTuple(b);
  if (!ta || !tb) return null;
  for (let i = 0; i < 3; i++) {
    if (ta[i] !== tb[i]) return tb[i] - ta[i];
  }
  return 0;
}

function diffUiMeta(diff) {
  if (!diff) return { cssCls: '', label: '', summary: '' };
  const st = diff.status || '';
  if (st === 'up_to_date' || st === 'same') {
    return { cssCls: 'same', label: diff.label || '版本一致', summary: diff.summary || '' };
  }
  if (st === 'update_available' || st === 'upgrade') {
    const lbl = diff.label || (diff.version_changed ? '有新版本' : '内容有更新');
    return { cssCls: 'upgrade', label: lbl, summary: diff.summary || '' };
  }
  if (st === 'not_installed') {
    return { cssCls: 'upgrade', label: diff.label || '待首次部署', summary: diff.summary || '' };
  }
  return { cssCls: 'changed', label: diff.label || '版本差异', summary: diff.summary || '' };
}

function computeClientVersionDiff(installed, candidate) {
  if (!installed || !candidate) return null;
  if (!installed.exists && installed.exists !== undefined) {
    return { status: 'not_installed', label: '待首次部署 ' + (candidate.version || ''), summary: `当前未安装，可部署新版本 ${candidate.version || ''}` };
  }
  if (installed.sha256 && candidate.sha256 && installed.sha256.toLowerCase() === candidate.sha256.toLowerCase()) {
    return { status: 'up_to_date', label: '版本一致', summary: 'SHA-256 与当前线上完全一致，无需重复推送' };
  }
  const cmp = compareSemverStr(installed.version, candidate.version);
  if (cmp !== null && cmp > 0) {
    return { status: 'update_available', label: '可升级 → ' + candidate.version, summary: `检测到新版本 ${candidate.version}（当前 ${installed.version || '未知'}）` };
  }
  if (cmp !== null && cmp < 0) {
    return { status: 'changed', label: '较旧版本 ' + candidate.version, summary: `候选版本 ${candidate.version} 低于当前线上 ${installed.version}` };
  }
  if (candidate.build_id && installed.build_id && candidate.build_id !== installed.build_id) {
    return { status: 'update_available', label: '构建差异 ' + candidate.build_id, summary: `构建标识不同（当前 ${installed.build_id} → 候选 ${candidate.build_id}）` };
  }
  if (candidate.bytes && installed.bytes && candidate.bytes === installed.bytes && installed.version === candidate.version && candidate.file_count > 1) {
    return { status: 'up_to_date', label: '版本一致', summary: '版本号、构建标识与总大小均一致' };
  }
  return { status: 'changed', label: '内容有差异', summary: `文件哈希或体积不同（当前 ${installed.short_sha || '--'} → 候选 ${candidate.short_sha || '--'}）` };
}

function fmtBytesMB(b) {
  if (!b && b !== 0) return '--';
  if (b >= 1024 * 1024) return (b / (1024 * 1024)).toFixed(2) + ' MB (' + b.toLocaleString() + ' B)';
  if (b >= 1024) return (b / 1024).toFixed(1) + ' KB';
  return b + ' B';
}
