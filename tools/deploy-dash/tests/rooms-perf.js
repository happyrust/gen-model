// 房间页的性能对拍（规范 048 的 SC-7）：房间多的时候，「点房间页签到表画出头一批」和「在搜索框里输入到表画好」各用了多久，
// 旧页面和新页面各量几遍。通常由 rooms-perf.ps1 备好模拟代理、预览服务和无头浏览器以后调用。
//
// 用法：node tests/rooms-perf.js <调试端口> --page old=<地址> --page new=<地址> [--token <令牌>] [--rooms 5000] [--runs 5] [--out <结果.json>]
// 地址自己带着 #token= 就照用；没带的接上 --token 给的那一个。
//
// 每一遍都重新打开页面（地址带 #token=），等服务表出来，先切到概览，再量：
//   首屏：点「房间」页签，到摘要写出「共 N 间」、表里至少有头一批（300 行），再等浏览器画完这一帧；
//         里面含读 /v1/rooms 的那一趟请求（两个页面请求的是同一个模拟代理）；
//   输入筛选：等整张表画完，依次在搜索框里写几个词（最后一个是清空），每个词从写进去到结果画出来记一个数，一遍的数是它们的和。
// 几个页面轮流量（旧、新、旧、新……），免得机器忙闲不均偏向一边。每个页面取中位数，新页面和旧页面的比值不超过 1.2 算达标。
// 退出码：0 达标，1 有一项超了，2 没量成。
'use strict';
const fs = require('fs');

const args = process.argv.slice(2);
const cdpPort = Number(args[0]);
const opt = (name, dflt) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : dflt; };
const pages = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] !== '--page') continue;
  const at = args[i + 1].indexOf('=');
  const url = args[i + 1].slice(at + 1);
  pages.push({ name: args[i + 1].slice(0, at), url: url.includes('#token=') ? url : url.replace(/\/$/, '') + '/#token=' });
}
const token = opt('--token', '');
const rooms = Number(opt('--rooms', '5000'));
const runs = Number(opt('--runs', '5'));
const outFile = opt('--out', '');
const LIMIT = 1.2;
// 模拟代理造的房间：房间号 A000…，名称 /MOCK-RM-<房间号>，编号 2000x_<序号>。几个词命中的行数有多有少。
// 新页面在下一个微任务里才改页面，写进去以后要等「匹配 x / N 间」那句换掉才算画了新结果，所以相邻两个词命中的行数不能一样
const TERMS = ['b12', 'mock-rm-c', '20001', ''];

if (!cdpPort || pages.length < 2 || pages.some((p) => p.url.endsWith('#token=') && !token)) {
  console.log('用法：node tests/rooms-perf.js <调试端口> --page old=<地址> --page new=<地址> [--token <令牌>] [--rooms 5000] [--runs 5] [--out <结果.json>]');
  process.exit(2);
}
for (const p of pages) if (p.url.endsWith('#token=')) p.url += encodeURIComponent(token);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const median = (xs) => { const s = xs.slice().sort((a, b) => a - b); const n = s.length; return n ? (n % 2 ? s[(n - 1) / 2] : (s[n / 2 - 1] + s[n / 2]) / 2) : NaN; };
const ms = (x) => (Number.isFinite(x) ? x.toFixed(1) : '—');

// 在页面里跑的几段：等到条件成立（页面变了就看一眼），等浏览器画完这一帧
const HELPERS = `
  const until = (ok, ms, what) => new Promise((resolve, reject) => {
    if (ok()) return resolve();
    const timer = setTimeout(() => {
      obs.disconnect();
      reject(new Error('等了 ' + ms + ' 毫秒没等到' + what + '（摘要「' + text('rooms-summary') + '」，匹配「' + text('rooms-match') + '」，表里 ' + rows() + ' 行）'));
    }, ms);
    const obs = new MutationObserver(() => { if (ok()) { clearTimeout(timer); obs.disconnect(); resolve(); } });
    obs.observe(document.body, { childList: true, subtree: true, characterData: true, attributes: true });
  });
  const painted = () => new Promise((r) => requestAnimationFrame(() => setTimeout(r, 0)));
  const rows = () => document.querySelectorAll('#rooms-body tr').length;
  const text = (id) => { const e = document.getElementById(id); return e ? e.textContent.trim() : ''; };
`;

const FIRST_SCREEN = (n) => `(async () => {
  ${HELPERS}
  const t0 = performance.now();
  document.querySelector('[data-view="rooms"]').click();
  await until(() => text('rooms-summary').startsWith('共 ${n} 间') && rows() >= Math.min(300, ${n}), 30000, '房间表的头一批');
  await painted();
  const took = performance.now() - t0;
  // 等整张表补完（后面量输入筛选时不带着还没补完的活）
  await until(() => rows() === ${n}, 30000, '整张表补完');
  await painted();
  return took;
})()`;

const FILTER = (n, terms) => `(async () => {
  ${HELPERS}
  const box = document.getElementById('rooms-filter');
  const out = [];
  for (const term of ${JSON.stringify(terms)}) {
    await painted();
    const before = text('rooms-match');
    const t0 = performance.now();
    box.value = term;
    box.dispatchEvent(new Event('input', { bubbles: true }));
    let want = ${n};
    await until(() => {
      const now = text('rooms-match');
      if (now === before) return false;
      const m = /^匹配 (\\d+) \\/ ${n} 间$/.exec(now);
      if (term) { if (!m) return false; want = Number(m[1]); } else if (now) return false;
      return rows() >= Math.min(300, want) || (want === 0 && /没有符合的房间/.test(text('rooms-body')));
    }, 30000, '「' + term + '」的筛选结果');
    const dom = performance.now() - t0;
    await painted();
    out.push({ term, rows: want, dom, ms: performance.now() - t0 });
    await until(() => rows() === want || (want === 0 && rows() === 1), 30000, '「' + term + '」的结果补完');
  }
  return out;
})()`;

async function connect() {
  const base = 'http://127.0.0.1:' + cdpPort;
  const targets = await (await fetch(base + '/json/list')).json();
  let page = targets.find((t) => t.type === 'page');
  if (!page) page = await (await fetch(base + '/json/new?about:blank', { method: 'PUT' })).json();
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error('连不上浏览器的调试端口')); });
  let id = 0;
  const pending = new Map();
  let loaded = null;
  ws.onmessage = (ev) => {
    const m = JSON.parse(ev.data);
    if (m.id && pending.has(m.id)) {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message)); else p.res(m.result);
    } else if (m.method === 'Page.loadEventFired' && loaded) {
      loaded();
      loaded = null;
    }
  };
  const send = (method, params = {}) => new Promise((res, rej) => { const i = ++id; pending.set(i, { res, rej }); ws.send(JSON.stringify({ id: i, method, params })); });
  const evalJs = async (js) => {
    const r = await send('Runtime.evaluate', { expression: js, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error((r.exceptionDetails.exception && r.exceptionDetails.exception.description) || r.exceptionDetails.text);
    return r.result.value;
  };
  const open = async (url) => {
    const done = new Promise((r) => { loaded = r; });
    await send('Page.navigate', { url });
    await Promise.race([done, sleep(30000)]);
  };
  await send('Page.enable');
  await send('Runtime.enable');
  return { ws, evalJs, open };
}

async function main() {
  const cdp = await connect();
  const res = Object.fromEntries(pages.map((p) => [p.name, { url: p.url, first: [], filter: [], terms: [] }]));
  for (let run = 1; run <= runs; run++) {
    for (const p of pages) {
      // 换一个空白页再打开：上一遍的页面连同它的定时器一起丢掉
      await cdp.open('about:blank');
      await cdp.open(p.url);
      await cdp.evalJs(`(async () => { ${HELPERS}
        await until(() => document.querySelectorAll('#services-tbody tr.svc-row').length > 0, 30000, '服务表');
        document.querySelector('[data-view="overview"]').click();
        await painted();
      })()`);
      await sleep(800);
      const first = await cdp.evalJs(FIRST_SCREEN(rooms));
      const terms = await cdp.evalJs(FILTER(rooms, TERMS));
      const sum = terms.reduce((a, t) => a + t.ms, 0);
      res[p.name].first.push(first);
      res[p.name].filter.push(sum);
      res[p.name].terms.push(terms);
      console.log(`第 ${run} 遍 ${p.name.padEnd(4)} 首屏 ${ms(first).padStart(7)} 毫秒  输入筛选 ${ms(sum).padStart(7)} 毫秒（${terms.map((t) => (t.term || '清空') + ' ' + t.rows + ' 行 ' + ms(t.ms) + '，其中页面改完 ' + ms(t.dom)).join('；')}）`);
    }
  }
  cdp.ws.close();
  const [base, ...others] = pages.map((p) => p.name);
  const summary = { rooms, runs, terms: TERMS, limit: LIMIT, at: new Date().toISOString(), pages: {} };
  let over = false;
  console.log('');
  for (const name of [base, ...others]) {
    const r = res[name];
    const first = median(r.first);
    const filter = median(r.filter);
    const ratio = name === base ? null : { first: first / median(res[base].first), filter: filter / median(res[base].filter) };
    if (ratio && (ratio.first > LIMIT || ratio.filter > LIMIT)) over = true;
    summary.pages[name] = { url: r.url.replace(/#token=.*$/, ''), first: r.first, filter: r.filter, terms: r.terms, median: { first, filter }, ratio };
    console.log(`${name.padEnd(4)} 中位数：首屏 ${ms(first)} 毫秒，输入筛选 ${ms(filter)} 毫秒` + (ratio ? `；是 ${base} 的 ${ratio.first.toFixed(2)} 倍和 ${ratio.filter.toFixed(2)} 倍` : ''));
  }
  summary.pass = !over;
  console.log(over ? `有一项超过 ${LIMIT} 倍` : `都不超过 ${LIMIT} 倍`);
  if (outFile) fs.writeFileSync(outFile, JSON.stringify(summary, null, 2));
  process.exit(over ? 1 : 0);
}

main().catch((e) => { console.log('没量成：' + (e && e.message)); process.exit(2); });
