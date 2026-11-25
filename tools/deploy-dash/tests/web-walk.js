// 部署面板网页走查：
//   node web-walk.js <调试端口> <场景.json> [--run <沙盒目录>] [--shots <截图目录>]
//                    [--agent-port <端口>] [--mock-root <目录>]
//                    [--token-file <路径>] [--upgrade-key-file <路径>]
//                    [--pick1 <路径>] [--pick2 <路径>] [--var KEY=VALUE]
//
// 连一个开着远程调试端口的（无头）Chrome，按场景一步步做；
// 支持常规操作、typefile、typefileif、setfiles、clicktext、clickif、expect、noexceptions。
// shot 带 sels（选择器数组）只截这些元素合起来的那一块，四周留 pad（缺省 8）像素；不滚动页面，弹出的菜单不会被滚动关掉。
// 单步出错记为失败但不中断后续收集；全部断言通过返回退出码 0，有任何失败返回退出码 1。
// typefile / typefileif 读到的文件内容只送进页面，不打印。
// --reqlog <文件>：把页面发往 /v1/ 的请求逐条记下来（方法、路径、排序后的查询串、请求体），给 reqlog-diff.js 对拍两个页面用（规范 048）。
// 请求体里名字像口令、令牌、密钥的字段只记摘要，不记原值；请求头只记带没带令牌和自定义头的名字。不加这个参数时什么都不记。
// --netlog <文件>：页面发出的每个请求都记一行（不只 /v1/）：方法、类别（Document、Fetch、Image……）、协议、源（和页面同源的记空）、路径，
//   查询串和请求体不记。给 walk-verdict.js 核对规范 048 的 SC-1（走查期间页面只请求它自己和 /v1/*）。
// --storage <文件>：走完以后记下浏览器存储里有哪些键（localStorage、sessionStorage 的键，有没有 cookie，IndexedDB 和 Cache Storage 的名字），
//   再查三种密钥（升级密钥、协同共享密钥、Broker 口令）在哪个键里出现过，只记位置不记原值。给 walk-verdict.js 核对 SC-8。
//   升级密钥取 --upgrade-key-file 的内容；后两种取页面发出的 /v1/collab/config（shared_secret、broker.password）
//   和 /v1/collab/test-broker（password）请求体里的值，原值只放在内存里。
// dom 操作（{ op: 'dom', path, sels }）：把这几个元素的结构规整后写成文本，存到 --dom <目录>（缺省 <沙盒目录>/dom），给 dom-diff.js 对拍两个页面的结构用。
// 规整的办法见下面 DOM_DUMP 前的说明。
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const [,, portArg, scenarioPath, ...rest] = process.argv;
if (!portArg || !scenarioPath) {
  console.error('用法: node web-walk.js <cdpPort> <scenario.json> [--run dir] [--shots dir] [--agent-port port]');
  process.exit(2);
}

const opt = name => {
  const i = rest.indexOf(name);
  return i >= 0 ? rest[i + 1] : undefined;
};
const varsArg = () => {
  const map = {};
  for (let i = 0; i < rest.length; i++) {
    if (rest[i] === '--var' && rest[i + 1]) {
      const eq = rest[i + 1].indexOf('=');
      if (eq > 0) map[rest[i + 1].slice(0, eq)] = rest[i + 1].slice(eq + 1);
      i++;
    }
  }
  return map;
};

const runDir = path.resolve(opt('--run') || path.join(__dirname, '..', 'target', 'test-run'));
const shotsDir = path.resolve(opt('--shots') || path.join(runDir, 'shots'));
const mockRoot = path.resolve(opt('--mock-root') || path.join(runDir, 'mock'));
const agentPort = String(opt('--agent-port') || process.env.AGENT_PORT || '18691');
const agentUrl = `http://127.0.0.1:${agentPort}`;
const tokenFile = path.resolve(opt('--token-file') || path.join(mockRoot, 'run', 'gui', 'agent.token'));
const upgradeKeyFile = path.resolve(opt('--upgrade-key-file') || path.join(mockRoot, 'run', 'gui', 'upgrade.key'));
const pick1 = path.resolve(opt('--pick1') || path.join(runDir, 'web', 'pick', 'rs-server.exe'));
const pick2 = path.resolve(opt('--pick2') || path.join(runDir, 'web', 'pick2', 'rs-server.exe'));
const reqLogFile = opt('--reqlog') ? path.resolve(opt('--reqlog')) : '';
const netLogFile = opt('--netlog') ? path.resolve(opt('--netlog')) : '';
const storageFile = opt('--storage') ? path.resolve(opt('--storage')) : '';
const domDir = path.resolve(opt('--dom') || path.join(runDir, 'dom'));

// 在页面里执行：把几个元素的结构写成一行一个节点的文本。两个页面画出来一样、只是写法不同的地方要规整掉，不然全是噪声：
//   属性按名字排序，类名按字母排序；内联事件属性（on*）和注释节点不记；data-close 也不记（旧页面用它写「关这个弹窗调哪个全局函数」，
//   和内联事件属性是一回事）；空的 class、style 不记；
//   相邻的文本节点合成一段，空白压成一个空格（父元素是 white-space: pre 一类的除外）；
//   只有空白的文本：两边都是行内元素、父元素又不是弹性、网格、表格布局时才会画出一个空格，记成 ␣，其余不记；空的文本节点不记；
//   藏着的元素（display: none）只记它在、是藏着的（标签、id、class），里面的内容和别的属性不记：看不见的内容两个页面可以不一样
//   （旧页面藏起一个按钮时不清它上一次的字）；
//   文字和属性里的数（时刻、用时、百分比、进程号）每次运行都不一样，换成 #；id、class、data-act 这类定位用的属性不换；
//   页面把今天的时刻写成「时:分」、不是今天的写成「月-日 时:分」，跨过午夜录的和白天录的就不一样：前面的「月-日」去掉再换；
//   近 15 分钟的曲线和状态格子随采样点数变：曲线的路径（d）只记形状（ML、MH），一排状态格子（.ticks 里的 i.tick）只记个数；
//   输入框另记当时的值（.value）和勾没勾上（.checked）。
const DOM_DUMP = `(sels => {
  const BOX = /^(flex|inline-flex|grid|inline-grid|table|inline-table|table-row|table-row-group|table-header-group|table-footer-group)$/;
  const KEEP = /^(id|class|for|name|type|role|rel|target|colspan|rowspan|tabindex|viewBox|preserveAspectRatio|data-(act|svc|view|pop-act|pop-close|src|lv|chip|site|base|log|open-svc|up|share|edit|del|cfg-goto|upgrade-key)|aria-(hidden|haspopup|expanded|pressed|checked|disabled|current|modal|live|labelledby|describedby))$/;
  const mask = s => String(s).replace(/(?<![\\d-])\\d{2}-\\d{2} (\\d{2}:\\d{2})(?![:\\d])/g, '$1').replace(/\\d+(?:[.,:\\/]\\d+)*/g, '#');
  const inl = e => /^inline/.test(getComputedStyle(e).display);
  const lines = [];
  const walk = (n, depth) => {
    const pad = '  '.repeat(depth);
    const tag = n.localName;
    const cs = getComputedStyle(n);
    if (cs.display === 'none') {
      const cls = [...n.classList].sort().join(' ');
      lines.push(pad + '<' + tag + (n.id ? ' id=' + JSON.stringify(n.id) : '') + (cls ? ' class=' + JSON.stringify(cls) : '') + '>  （藏着，里面不记）');
      return;
    }
    const attrs = [];
    for (const a of [...n.attributes].sort((x, y) => (x.name < y.name ? -1 : x.name > y.name ? 1 : 0))) {
      if (/^on/.test(a.name) || a.name === 'data-close') continue;
      let v = a.value;
      if (a.name === 'class') v = v.split(/\\s+/).filter(Boolean).sort().join(' ');
      else if (a.name === 'style') v = mask(v.replace(/\\s+/g, '').replace(/;$/, ''));
      else if (a.name === 'href' && v.startsWith('#')) v = a.value;
      else if (a.name === 'd') v = v.replace(/[^A-Za-z]+/g, '').replace(/L+/g, 'L');
      else if (!KEEP.test(a.name)) v = mask(v);
      if ((a.name === 'class' || a.name === 'style') && !v) continue;
      attrs.push(a.name + '=' + JSON.stringify(v));
    }
    if (tag === 'input' || tag === 'select' || tag === 'textarea') {
      attrs.push('.value=' + JSON.stringify(mask(n.value)));
      if (n.type === 'checkbox' || n.type === 'radio') attrs.push('.checked=' + n.checked);
      if (n.disabled) attrs.push('.disabled');
    }
    lines.push(pad + '<' + tag + (attrs.length ? ' ' + attrs.join(' ') : '') + '>');
    const box = BOX.test(cs.display);
    const pre = /^(pre|pre-wrap|pre-line|break-spaces)$/.test(cs.whiteSpace);
    // 相邻的文本节点合成一段（中间隔着注释也算相邻）
    const kids = [];
    for (const c of n.childNodes) {
      if (c.nodeType === 1) kids.push(c);
      else if (c.nodeType === 3 && c.data) {
        const last = kids[kids.length - 1];
        if (typeof last === 'string') kids[kids.length - 1] = last + c.data; else kids.push(c.data);
      }
    }
    if (n.classList.contains('ticks') && kids.length && kids.every(c => typeof c !== 'string' && c.localName === 'i' && c.classList.contains('tick'))) {
      lines.push(pad + '  <i class="tick"> ×' + kids.length);
      return;
    }
    kids.forEach((c, i) => {
      if (typeof c !== 'string') { walk(c, depth + 1); return; }
      if (pre) { if (c) lines.push(pad + '  ' + JSON.stringify(mask(c))); return; }
      const before = i > 0, after = i < kids.length - 1;
      let t = c.replace(/\\s+/g, ' ');
      if (!t.trim()) { if (before && after && !box && inl(kids[i - 1]) && inl(kids[i + 1])) lines.push(pad + '  \u2423'); return; }
      if (box || !before) t = t.replace(/^ /, '');
      if (box || !after) t = t.replace(/ $/, '');
      lines.push(pad + '  ' + JSON.stringify(mask(t)));
    });
  };
  for (const sel of sels) {
    const e = document.querySelector(sel);
    lines.push('# ' + sel + (e ? '' : '  （页面上没有）'));
    if (e) walk(e, 0);
  }
  return lines.join('\\n') + '\\n';
})`;

// 请求体里像秘密的字段只留摘要：对拍要比的是「是不是同一个值」，用不着原值
function redactBody(text) {
  const digest = s => 'sha256:' + crypto.createHash('sha256').update(String(s)).digest('hex').slice(0, 12);
  let v;
  try { v = JSON.parse(text); } catch (_) { return { notJson: digest(text), bytes: Buffer.byteLength(String(text)) }; }
  const walk = (x, key) => {
    if (Array.isArray(x)) return x.map(y => walk(y, key));
    if (x && typeof x === 'object') return Object.fromEntries(Object.entries(x).map(([k, y]) => [k, walk(y, k)]));
    if (typeof x === 'string' && /pass|token|secret|key/i.test(key || '')) return digest(x);
    return x;
  };
  return walk(v, '');
}

// 在页面里执行：浏览器存储里有哪些键，传进来的密钥原值在哪个键（键名或值）里出现过。只回键名和命中的位置，不回值
const STORAGE_SCAN = `(async list => {
  const rows = st => { const o = []; for (let i = 0; i < st.length; i++) { const k = st.key(i); o.push([k, String(st.getItem(k) || '')]); } return o; };
  const out = { local: [], session: [], cookie: !!document.cookie, idb: [], caches: [], hits: [] };
  for (const [where, st, to] of [['localStorage', localStorage, 'local'], ['sessionStorage', sessionStorage, 'session']]) {
    const rs = rows(st);
    out[to] = rs.map(r => r[0]).sort();
    for (const [k, v] of rs) list.forEach((s, i) => { if (k.includes(s) || v.includes(s)) out.hits.push({ where, key: k, secret: i }); });
  }
  list.forEach((s, i) => { if (document.cookie.includes(s)) out.hits.push({ where: 'cookie', key: '', secret: i }); });
  try { out.idb = ((await indexedDB.databases()) || []).map(d => d.name); } catch (_) { out.idb = ['（读不到）']; }
  try { out.caches = typeof caches === 'undefined' ? [] : await caches.keys(); } catch (_) { out.caches = ['（读不到）']; }
  return out;
})`;

function sha256File(filePath) {
  try {
    if (!fs.existsSync(filePath)) return '';
    return crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex');
  } catch (_) {
    return '';
  }
}

const pick1Sha = sha256File(pick1);
const pick2Sha = sha256File(pick2);

const vars = Object.assign({
  RUN: runDir,
  MOCK_ROOT: mockRoot,
  AGENT_PORT: agentPort,
  AGENT_URL: agentUrl,
  TOKEN_FILE: tokenFile,
  UPGRADE_KEY_FILE: upgradeKeyFile,
  PICK1: pick1,
  PICK2: pick2,
  PICK1_SHA: pick1Sha,
  PICK1_SHA8: pick1Sha.slice(0, 8),
  PICK2_SHA: pick2Sha,
  PICK2_SHA8: pick2Sha.slice(0, 8)
}, varsArg());
// --netlog 里「同源」按场景打开的页面地址算，不按请求自己的文档地址：顶层导航到别处时文档地址就是那个别处
const walkPageOrigin = (() => { try { return new URL(vars.AGENT_URL).origin; } catch (_) { return ''; } })();

function substituteVars(rawText) {
  let out = rawText;
  for (const [k, v] of Object.entries(vars)) {
    const escaped = JSON.stringify(String(v)).slice(1, -1);
    out = out.split('${' + k + '}').join(escaped);
  }
  return out;
}

const base = 'http://127.0.0.1:' + portArg;
const sleep = ms => new Promise(r => setTimeout(r, ms));
const results = [];

async function main() {
  const steps = JSON.parse(substituteVars(fs.readFileSync(scenarioPath, 'utf8')));
  const targets = await (await fetch(base + '/json/list')).json();
  let page = targets.find(t => t.type === 'page');
  if (!page) page = await (await fetch(base + '/json/new?about:blank', { method: 'PUT' })).json();
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('ws connect failed')); });
  let id = 0;
  const pending = new Map();
  const logs = [];
  const reqs = [];
  const nets = [];
  // 协同共享密钥和 Broker 口令的原值只放在内存里，走完拿去查浏览器存储（--storage）
  const secrets = { shared: new Set(), broker: new Set() };
  let stepNo = 0, stepOp = '', stepLabel = '';
  // --netlog 的一行：类别、协议、源（和页面同源的记空）、路径；data:、blob: 这类不走网络的只记协议
  const netEntry = (url, method, type) => {
    let u = null;
    try { u = new URL(url); } catch (_) { /* 解析不了的只记协议 */ }
    const scheme = u ? u.protocol.replace(/:$/, '') : String(url).split(':')[0];
    const net = !!u && /^(https?|wss?)$/.test(scheme);
    return { step: stepNo, op: stepOp, method, type: type || '', scheme, origin: net && u.origin !== walkPageOrigin ? u.origin : '', path: net ? u.pathname : '' };
  };
  const noteSecrets = r => {
    if (typeof r.postData !== 'string') return;
    let u, b;
    try { u = new URL(r.url); b = JSON.parse(r.postData); } catch (_) { return; }
    if (!b || typeof b !== 'object') return;
    const add = (set, v) => { if (typeof v === 'string' && v) set.add(v); };
    if (u.pathname === '/v1/collab/config') { add(secrets.shared, b.shared_secret); add(secrets.broker, b.broker && b.broker.password); }
    else if (u.pathname === '/v1/collab/test-broker') add(secrets.broker, b.password);
  };
  let loadFired = null;
  const send = (method, params = {}) => new Promise((res, rej) => {
    const i = ++id;
    pending.set(i, { res, rej });
    ws.send(JSON.stringify({ id: i, method, params }));
  });
  ws.onmessage = ev => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message)); else p.res(m.result);
      return;
    }
    if (m.method === 'Runtime.consoleAPICalled') {
      logs.push('[console.' + m.params.type + '] ' + m.params.args.map(a => a.value ?? a.description ?? '').join(' '));
    } else if (m.method === 'Runtime.exceptionThrown') {
      const d = m.params.exceptionDetails;
      logs.push('[exception] ' + ((d.exception && d.exception.description) || d.text) + ' @' + (d.lineNumber + 1) + ':' + d.columnNumber);
    } else if (m.method === 'Log.entryAdded') {
      logs.push('[log.' + m.params.entry.level + '] ' + m.params.entry.text + ' ' + (m.params.entry.url || ''));
    } else if (m.method === 'Page.loadEventFired' && loadFired) {
      loadFired();
      loadFired = null;
    } else if (m.method === 'Page.javascriptDialogOpening') {
      logs.push('[dialog.' + m.params.type + '] ' + m.params.message);
      send('Page.handleJavaScriptDialog', { accept: true }).catch(() => {});
    } else if (m.method === 'Network.webSocketCreated' && netLogFile) {
      nets.push(netEntry(m.params.url, 'GET', 'WebSocket'));
    } else if (m.method === 'Network.requestWillBeSent') {
      if (netLogFile) nets.push(netEntry(m.params.request.url, m.params.request.method, m.params.type));
      if (storageFile) noteSecrets(m.params.request);
      if (!reqLogFile) return;
      const r = m.params.request;
      let u, pageOrigin = '';
      try { u = new URL(r.url); } catch (_) { return; }
      if (!u.pathname.startsWith('/v1/')) return;
      try { pageOrigin = new URL(m.params.documentURL).origin; } catch (_) { /* 没有文档地址就当作跨源 */ }
      const names = Object.keys(r.headers || {}).map(h => h.toLowerCase());
      reqs.push({
        step: stepNo, op: stepOp, label: stepLabel,
        method: r.method,
        // 发给页面自己这个源的不记源（两个页面的源可以不同）；发给别的服务器的记下来
        origin: u.origin === pageOrigin ? '' : u.origin,
        path: u.pathname,
        query: [...u.searchParams.entries()].map(([k, v]) => k + '=' + v).sort(),
        auth: names.includes('authorization'),
        xHeaders: names.filter(h => h.startsWith('x-')).sort(),
        body: r.postData === undefined ? (r.hasPostData ? { omitted: true } : null) : redactBody(r.postData)
      });
    }
  };
  await send('Page.enable');
  await send('Runtime.enable');
  await send('Log.enable');
  await send('DOM.enable');
  if (reqLogFile || netLogFile || storageFile) await send('Network.enable');
  const evalJs = async (js) => {
    const r = await send('Runtime.evaluate', { expression: js, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error('eval: ' + ((r.exceptionDetails.exception && r.exceptionDetails.exception.description) || r.exceptionDetails.text));
    return r.result.value;
  };
  const locate = (sel, text) => `(() => {
    const all = [...document.querySelectorAll(${JSON.stringify(sel)})];
    const e = all.find(x => x.getClientRects().length > 0 && ${text ? `(x.textContent || '').includes(${JSON.stringify(text)})` : 'true'});
    if (!e) return null;
    e.scrollIntoView({ block: 'center', inline: 'center' });
    const r = e.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2, disabled: !!e.disabled, value: 'value' in e ? String(e.value || '') : '' };
  })()`;
  const clickAt = async (p) => {
    await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: p.x, y: p.y });
    await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: p.x, y: p.y, button: 'left', clickCount: 1 });
    await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: p.x, y: p.y, button: 'left', clickCount: 1 });
  };
  const navWait = async (fn, settle) => {
    const done = new Promise(r => { loadFired = r; });
    await fn();
    await Promise.race([done, sleep(8000)]);
    await sleep(settle ?? 800);
  };
  const pressKey = async (k, shift) => {
    const vk = { Tab: 9, Enter: 13, Escape: 27, ' ': 32, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, F5: 116 }[k] || 0;
    const b = { key: k, code: k === ' ' ? 'Space' : k, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers: shift ? 8 : 0 };
    const text = k === 'Enter' ? '\r' : (k === ' ' ? ' ' : undefined);
    await send('Input.dispatchKeyEvent', Object.assign({ type: text ? 'keyDown' : 'rawKeyDown' }, b, text ? { text } : {}));
    await send('Input.dispatchKeyEvent', Object.assign({ type: 'keyUp' }, b));
  };
  const show = v => (typeof v === 'string' ? v : JSON.stringify(v));
  for (const s of steps) {
    stepNo++; stepOp = s.op; stepLabel = s.label || s.sel || '';
    try {
      switch (s.op) {
        case 'size':
          await send('Emulation.setDeviceMetricsOverride', { width: s.w, height: s.h, deviceScaleFactor: s.dpr || 1, mobile: !!s.mobile });
          await sleep(s.settle ?? 300);
          break;
        case 'goto':
          await navWait(() => send('Page.navigate', { url: s.url }), s.settle);
          break;
        case 'reload':
          await navWait(() => send('Page.reload', { ignoreCache: true }), s.settle);
          break;
        case 'wait':
          await sleep(s.ms);
          break;
        case 'eval': {
          const v = await evalJs(s.js);
          console.log('eval> ' + (s.label ? s.label + ': ' : '') + show(v));
          break;
        }
        case 'expect': {
          const v = await evalJs(s.js);
          const ok = !!(v && typeof v === 'object' && 'ok' in v ? v.ok : v);
          const detail = v && typeof v === 'object' && 'detail' in v ? v.detail : '';
          results.push({ label: s.label, ok });
          console.log((ok ? 'OK   ' : 'FAIL ') + s.label + (detail !== '' && detail !== undefined ? '  (' + show(detail) + ')' : ''));
          break;
        }
        case 'click':
        case 'clicktext':
        case 'clickif': {
          const p = await evalJs(locate(s.sel, s.text));
          if (!p) {
            if (s.op === 'clickif') { console.log('skip> ' + s.sel + (s.text ? ' 「' + s.text + '」' : '') + ' 不在'); break; }
            throw new Error('no element: ' + s.sel + (s.text ? ' 「' + s.text + '」' : ''));
          }
          if (p.disabled) console.log('note> ' + s.sel + ' 是禁用的');
          await clickAt(p);
          await sleep(s.settle ?? 300);
          break;
        }
        case 'key':
          await pressKey(s.key, s.shift);
          await sleep(s.settle ?? 150);
          break;
        case 'type':
          await send('Input.insertText', { text: s.text });
          await sleep(150);
          break;
        case 'typefile':
        case 'typefileif': {
          const exists = fs.existsSync(s.file);
          if (!exists) {
            if (s.op === 'typefileif') { console.log('skip> 文件不在：' + s.file); break; }
            throw new Error('missing file for ' + s.op + ': ' + s.file);
          }
          const secretVal = fs.readFileSync(s.file, 'utf8').trim();
          if (s.sel) {
            const p = await evalJs(locate(s.sel, s.text));
            if (!p) {
              if (s.op === 'typefileif') { console.log('skip> 输入框不在：' + s.sel); break; }
              throw new Error('no element: ' + s.sel);
            }
            if (s.onlyIfEmpty && p.value.trim().length > 0) {
              console.log('skip> 输入框已有值：' + s.sel);
              break;
            }
            await clickAt(p);
            if (s.clear !== false) {
              await evalJs(`(() => {
                const all = [...document.querySelectorAll(${JSON.stringify(s.sel)})];
                const e = all.find(x => x.getClientRects().length > 0);
                if (e && 'value' in e) {
                  e.focus();
                  e.value = '';
                  e.dispatchEvent(new Event('input', { bubbles: true }));
                }
              })()`);
            }
          }
          await send('Input.insertText', { text: secretVal });
          if (s.sel) {
            await evalJs(`(() => {
              const all = [...document.querySelectorAll(${JSON.stringify(s.sel)})];
              const e = all.find(x => x.getClientRects().length > 0);
              if (e) {
                e.dispatchEvent(new Event('input', { bubbles: true }));
                e.dispatchEvent(new Event('change', { bubbles: true }));
              }
            })()`);
          }
          await sleep(s.settle ?? 150);
          break;
        }
        case 'setfiles': {
          const doc = await send('DOM.getDocument', { depth: 0 });
          const q = await send('DOM.querySelector', { nodeId: doc.root.nodeId, selector: s.sel });
          if (!q.nodeId) throw new Error('no element: ' + s.sel);
          await send('DOM.setFileInputFiles', { nodeId: q.nodeId, files: s.files });
          await sleep(s.settle ?? 800);
          break;
        }
        case 'media':
          await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: s.scheme }] });
          break;
        case 'shot': {
          const params = { format: 'png' };
          if (s.sels) {
            const box = await evalJs(`(() => {
              const rs = ${JSON.stringify(s.sels)}.map(q => document.querySelector(q)).filter(e => e && e.getClientRects().length > 0).map(e => e.getBoundingClientRect());
              if (!rs.length) return null;
              const l = Math.min(...rs.map(r => r.left)), t = Math.min(...rs.map(r => r.top));
              return { x: l + scrollX, y: t + scrollY, w: Math.max(...rs.map(r => r.right)) - l, h: Math.max(...rs.map(r => r.bottom)) - t, vx: scrollX, vy: scrollY, vw: innerWidth, vh: innerHeight };
            })()`);
            if (!box) throw new Error('no element: ' + s.sels.join(', '));
            const pad = s.pad ?? 8;
            const x = Math.max(0, box.x - pad), y = Math.max(0, box.y - pad);
            params.clip = { x, y, width: box.x + box.w + pad - x, height: box.y + box.h + pad - y, scale: 1 };
            // captureBeyondViewport 会让 Chrome 临时改视口大小、触发 resize，页面就把弹出的菜单关了；要截的块在可视区里就不开
            const c = params.clip;
            if (c.x < box.vx || c.y < box.vy || c.x + c.width > box.vx + box.vw || c.y + c.height > box.vy + box.vh) params.captureBeyondViewport = true;
          } else if (s.full) {
            const m = await send('Page.getLayoutMetrics');
            const cs = m.cssContentSize || m.contentSize;
            params.clip = { x: 0, y: 0, width: cs.width, height: cs.height, scale: 1 };
            params.captureBeyondViewport = true;
          }
          const r = await send('Page.captureScreenshot', params);
          const out = path.join(shotsDir, s.path);
          fs.mkdirSync(path.dirname(out), { recursive: true });
          fs.writeFileSync(out, Buffer.from(r.data, 'base64'));
          console.log('shot> ' + s.path);
          break;
        }
        case 'dom': {
          const text = await evalJs(DOM_DUMP + '(' + JSON.stringify(s.sels || [s.sel]) + ')');
          const out = path.join(domDir, s.path);
          fs.mkdirSync(path.dirname(out), { recursive: true });
          fs.writeFileSync(out, text);
          console.log('dom> ' + s.path);
          break;
        }
        case 'logs':
          console.log(logs.length ? logs.join('\n') : '(no console output)');
          break;
        case 'noexceptions': {
          const ex = logs.filter(l => l.startsWith('[exception]'));
          results.push({ label: s.label, ok: ex.length === 0 });
          console.log((ex.length ? 'FAIL ' : 'OK   ') + s.label + '  (' + ex.length + ' 个未捕获异常)');
          break;
        }
        case 'clearlogs':
          logs.length = 0;
          break;
        default:
          throw new Error('unknown op ' + s.op);
      }
    } catch (e) {
      const what = s.label || s.sel || '';
      results.push({ label: 'step ' + s.op + ' ' + what, ok: false });
      console.log('STEP-FAIL ' + s.op + ' ' + what + ': ' + e.message);
    }
  }
  if (storageFile) {
    // 升级密钥取 --upgrade-key-file（场景里 typefileif 送进页面的就是它，同样去掉首尾空白）
    let upgradeKey = '';
    try { if (fs.existsSync(upgradeKeyFile)) upgradeKey = fs.readFileSync(upgradeKeyFile, 'utf8').trim(); } catch (_) { /* 读不到就不查这一种 */ }
    const list = [], kinds = [];
    if (upgradeKey) { list.push(upgradeKey); kinds.push('升级密钥'); }
    for (const v of secrets.shared) { list.push(v); kinds.push('协同共享密钥'); }
    for (const v of secrets.broker) { list.push(v); kinds.push('Broker 口令'); }
    let st;
    try {
      st = await evalJs(STORAGE_SCAN + '(' + JSON.stringify(list) + ')');
      st.hits = st.hits.map(h => ({ where: h.where, key: h.key, secret: kinds[h.secret] }));
    } catch (e) {
      st = { error: e.message };
    }
    st.checked = { '升级密钥': upgradeKey ? 1 : 0, '协同共享密钥': secrets.shared.size, 'Broker 口令': secrets.broker.size };
    fs.mkdirSync(path.dirname(storageFile), { recursive: true });
    fs.writeFileSync(storageFile, JSON.stringify(st, null, 2) + '\n');
    console.log('storage> ' + (st.error ? '读不到：' + st.error : `localStorage ${st.local.length} 个键、sessionStorage ${st.session.length} 个键，密钥命中 ${st.hits.length} 处`) + '，记在 ' + storageFile);
  }
  if (reqLogFile) {
    fs.mkdirSync(path.dirname(reqLogFile), { recursive: true });
    fs.writeFileSync(reqLogFile, reqs.map(r => JSON.stringify(r)).join('\n') + (reqs.length ? '\n' : ''));
    console.log('reqlog> ' + reqs.length + ' 个请求记在 ' + reqLogFile);
  }
  if (netLogFile) {
    fs.mkdirSync(path.dirname(netLogFile), { recursive: true });
    fs.writeFileSync(netLogFile, nets.map(r => JSON.stringify(r)).join('\n') + (nets.length ? '\n' : ''));
    console.log('netlog> ' + nets.length + ' 个请求记在 ' + netLogFile);
  }
  const failed = results.filter(r => !r.ok).length;
  console.log(`== ${results.length - failed}/${results.length} 通过` + (failed ? `，${failed} 项不符` : ''));
  ws.close();
  return failed > 0 ? 1 : 0;
}

main().then(code => process.exit(code), e => { console.error('FAILED: ' + e.message); process.exit(1); });
