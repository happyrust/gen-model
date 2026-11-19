// 网页面板里几个纯函数的单测：不起浏览器，直接从 web/build 的源码里取函数来跑。
//   node tools/deploy-dash/tests/web-unit.js
// 有一条不对就以退出码 1 结束。
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const crypto = require('crypto');

const build = path.join(__dirname, '..', 'web', 'build');
const read = (name) => fs.readFileSync(path.join(build, name), 'utf8');

// 顶层函数都是 `function 名字(...) {` 起、单独一行的 `}` 收。
function grab(src, name) {
  const m = src.match(new RegExp('(?:async )?function ' + name + '\\([^)]*\\) \\{[\\s\\S]*?\\n\\}\\n'));
  if (!m) throw new Error('源码里没找到函数 ' + name);
  return m[0];
}

const ctx = { location: { origin: 'http://10.0.0.5:8600' }, URL, URLSearchParams, TextEncoder, console };
vm.createContext(ctx);
vm.runInContext(grab(read('c1-core.js'), 'safeUrl'), ctx);
vm.runInContext(grab(read('g3-upgrade-exec.js'), 'svcPushUse'), ctx);
// g1-sha256.js 整个是纯函数（Sha256、hmacSha256、parseHexKeyBytes……），整份载进来。
vm.runInContext(read('g1-sha256.js'), ctx);

let failed = 0;
function eq(name, got, want) {
  if (got === want) {
    console.log('ok   ' + name);
  } else {
    failed++;
    console.log('FAIL ' + name + '：得到 ' + JSON.stringify(got) + '，应为 ' + JSON.stringify(want));
  }
}
// 要等异步函数跑完才能验的用例先记在这里，同步的都跑完以后在文件末尾按顺序跑
const asyncCases = [];
const tick = () => new Promise(resolve => setImmediate(resolve));

// ── safeUrl：只放行 http(s) 和落在本页这个源上的相对路径 ──
eq('safeUrl 反斜杠相对路径（浏览器会当成 //evil.com）', ctx.safeUrl('/\\evil.com'), '');
eq('safeUrl 两个反斜杠', ctx.safeUrl('/\\\\evil.com/x'), '');
eq('safeUrl 协议相对地址', ctx.safeUrl('//evil.com'), '');
eq('safeUrl javascript:', ctx.safeUrl('javascript:alert(1)'), '');
eq('safeUrl 协议名里夹制表符', ctx.safeUrl('java\tscript:alert(1)'), '');
eq('safeUrl data:', ctx.safeUrl('data:text/html,x'), '');
eq('safeUrl 绝对地址里带反斜杠', ctx.safeUrl('http://a\\b'), '');
eq('safeUrl 空', ctx.safeUrl(null), '');
eq('safeUrl 正常相对路径', ctx.safeUrl('/setup.html?a=1#b'), '/setup.html?a=1#b');
eq('safeUrl 相对路径按解析后的写法给', ctx.safeUrl('/a/../b'), '/b');
eq('safeUrl 正常绝对地址', ctx.safeUrl('http://10.0.0.5:3100/'), 'http://10.0.0.5:3100/');

// ── svcPushUse：和代理那头 deploy_dash_proto::svc_push_use 的单测是同一组期望值 ──
eq('svcPushUse 没有查询串', ctx.svcPushUse('post', '/v1/services/upgrade/'), 'svc_push:POST /v1/services/upgrade');
eq(
  'svcPushUse 排序并重新编码',
  ctx.svcPushUse('PUT', '/v1/services/upload?service=backend&rel_path=' + encodeURIComponent('bin/a b.exe') + '&offset=0'),
  'svc_push:PUT /v1/services/upload?offset=0&rel_path=bin%2Fa%20b.exe&service=backend'
);
eq(
  'svcPushUse 参数顺序不影响',
  ctx.svcPushUse('PUT', '/v1/services/upload?offset=0&service=backend&rel_path=bin%2Fa+b.exe'),
  'svc_push:PUT /v1/services/upload?offset=0&rel_path=bin%2Fa%20b.exe&service=backend'
);
eq(
  'svcPushUse 中文、& = 换行',
  ctx.svcPushUse('PUT', '/v1/services/upload?rel_path=' + encodeURIComponent('工程&x=1\n')),
  'svc_push:PUT /v1/services/upload?rel_path=%E5%B7%A5%E7%A8%8B%26x%3D1%0A'
);
eq(
  "svcPushUse encodeURIComponent 不转的 !*'() 也要转",
  ctx.svcPushUse('PUT', '/v1/services/upload?rel_path=' + encodeURIComponent("a!*'().js")),
  'svc_push:PUT /v1/services/upload?rel_path=a%21%2A%27%28%29.js'
);

// ── 纯 JS 的 HMAC-SHA256 和 Node 自带的对一下（内网 http 页面用不了 crypto.subtle，所以面板自己算） ──
const hmacRef = (key, msg) => crypto.createHmac('sha256', Buffer.from(key)).update(msg, 'utf8').digest('hex');
for (const [label, keyLen, msg] of [
  ['32 字节密钥', 32, 'aios-upgrade-v1\nsvc_push:POST /v1/services/upgrade\nabc\ndef'],
  ['空消息', 32, ''],
  ['恰好 64 字节密钥', 64, 'x'],
  ['超过 64 字节的密钥', 100, '工程'],
]) {
  const key = new Uint8Array(keyLen).map((_, i) => (i * 7 + 3) & 0xff);
  eq('hmacSha256 ' + label, ctx.hmacSha256(key, msg), hmacRef(key, msg));
}

// ── plant-ui 链接：启用了 rs-server 就指它的根路径（没起好时置灰说原因），后端另列「后端界面」；没启用还是后端那份 ──
vm.runInContext(grab(read('c2-status.js'), 'reasonPhrase'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'rsServerDownReason'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'hostPortUrl'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'serviceWebUrl'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'plantUiLinks'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'startedPlantUiAct'), ctx);
vm.runInContext(grab(read('c3-actions.js'), 'openServiceWeb'), ctx);
const urls = { backend: 'http://10.0.0.5:8022/', rs_server: 'http://10.0.0.5:9098/' };
const rsSvc = (state, extra) => Object.assign({ name: 'rs_server', state, enabled: true }, extra || {});
let links = ctx.plantUiLinks({ urls, services: [rsSvc('ok')] });
eq('plantUiLinks rs-server 起好了：plant-ui 指它', links.plantUi, 'http://10.0.0.5:9098/');
eq('plantUiLinks rs-server 起好了：后端另列', links.backend, 'http://10.0.0.5:8022/');
eq('plantUiLinks rs-server 起好了：不带原因', links.why, '');
links = ctx.plantUiLinks({ urls, services: [rsSvc('waiting', { reason_code: 'waiting_storage_version' })] });
eq('plantUiLinks rs-server 没起好：plant-ui 置灰', links.plantUi, '');
eq('plantUiLinks rs-server 等库版本：说原因', /在等库版本一致/.test(links.why), true);
eq('plantUiLinks rs-server 没起好：后端界面照样给', links.backend, 'http://10.0.0.5:8022/');
eq('plantUiLinks rs-server 没在跑：说原因', /没在跑/.test(ctx.plantUiLinks({ urls, services: [rsSvc('stopped')] }).why), true);
eq('plantUiLinks rs-server 异常：说原因', /异常（进程不在）/.test(ctx.plantUiLinks({ urls, services: [rsSvc('bad', { reason_code: 'not_running' })] }).why), true);
eq('plantUiLinks rs-server 没启用：plant-ui 指后端', ctx.plantUiLinks({ urls, services: [rsSvc('ok', { enabled: false })] }).plantUi, 'http://10.0.0.5:8022/');
eq('plantUiLinks rs-server 地址不安全：退回后端', ctx.plantUiLinks({ urls: { backend: urls.backend, rs_server: 'javascript:alert(1)' }, services: [rsSvc('ok')] }).plantUi, 'http://10.0.0.5:8022/');
eq('plantUiLinks 没有状态', ctx.plantUiLinks(null).plantUi, '');

ctx.lastStatus = { urls, services: [rsSvc('ok')] };
eq('startedPlantUiAct 全部启动做成：给按钮', (ctx.startedPlantUiAct({ kind: 'up' }) || {}).actionLabel, '打开 plant-ui');
eq('startedPlantUiAct 单独起 rs-server：给按钮', (ctx.startedPlantUiAct({ kind: 'start', service: 'rs_server' }) || {}).actionLabel, '打开 plant-ui');
eq('startedPlantUiAct 单独起后端：不给', ctx.startedPlantUiAct({ kind: 'start', service: 'backend' }), undefined);
eq('startedPlantUiAct 停止：不给', ctx.startedPlantUiAct({ kind: 'down' }), undefined);
ctx.lastStatus = { urls, services: [rsSvc('disabled', { enabled: false })] };
eq('startedPlantUiAct 没启用 rs-server：不给', ctx.startedPlantUiAct({ kind: 'up' }), undefined);

// ── 单击「启动 rs-server」自动打开 plant-ui ──
for (const name of ['isLoopbackHost', 'plantUiAutoOpenBlocker', 'plantUiAfterStart', 'withPlantUiNote', 'settlePlantUiOpen', 'dropPlantUiOpens']) {
  vm.runInContext(grab(read('c2-status.js'), name), ctx);
}
vm.runInContext(grab(read('c3-actions.js'), 'jobIdOf'), ctx);
eq('plantUiAutoOpenBlocker 本机打开、看本机', ctx.plantUiAutoOpenBlocker('127.0.0.1', ''), '');
eq('plantUiAutoOpenBlocker localhost 也算本机', ctx.plantUiAutoOpenBlocker('localhost', ''), '');
eq('plantUiAutoOpenBlocker IPv6 回环也算本机', ctx.plantUiAutoOpenBlocker('[::1]', 'http://[::1]:8601'), '');
eq('plantUiAutoOpenBlocker 看的是本机另一个代理', ctx.plantUiAutoOpenBlocker('127.0.0.1', 'http://localhost:8601'), '');
eq('plantUiAutoOpenBlocker 从别的机器上打开的面板', /别的机器/.test(ctx.plantUiAutoOpenBlocker('10.0.0.5', '')), true);
eq('plantUiAutoOpenBlocker 看的是另一台服务器', /另一台服务器/.test(ctx.plantUiAutoOpenBlocker('127.0.0.1', 'http://10.0.0.9:8600')), true);
eq('plantUiAutoOpenBlocker 服务器地址读不懂', /另一台服务器/.test(ctx.plantUiAutoOpenBlocker('127.0.0.1', 'not a url')), true);
const rsUp = { urls, services: [rsSvc('ok')] };
eq('plantUiAfterStart 做成了：导到 rs-server', ctx.plantUiAfterStart({ state: 'done', exit_code: 0 }, rsUp).href, 'http://10.0.0.5:9098/');
eq('plantUiAfterStart 没做成：不导', ctx.plantUiAfterStart({ state: 'done', exit_code: 4 }, rsUp).href, '');
eq('plantUiAfterStart 没做成：说原因', /没起好/.test(ctx.plantUiAfterStart({ state: 'done', exit_code: 4 }, rsUp).why), true);
eq('plantUiAfterStart 被拒：说原因', /没执行/.test(ctx.plantUiAfterStart({ state: 'rejected' }, rsUp).why), true);
eq('plantUiAfterStart 已取消：说原因', /已取消/.test(ctx.plantUiAfterStart({ state: 'cancelled' }, rsUp).why), true);
eq('plantUiAfterStart 地址不安全：不导', ctx.plantUiAfterStart({ state: 'done', exit_code: 0 }, { urls: { rs_server: 'javascript:alert(1)' } }).href, '');
eq('withPlantUiNote 没有说明：原样', ctx.withPlantUiNote('启动 rs-server 完成', ''), '启动 rs-server 完成');
eq('withPlantUiNote 接上说明', ctx.withPlantUiNote('rs-server 已启动。', '没有自动打开'), 'rs-server 已启动。没有自动打开');
eq('jobIdOf job_id', ctx.jobIdOf({ job_id: 7 }), 7);
eq('jobIdOf job.id', ctx.jobIdOf({ job: { id: 8 } }), 8);
eq('jobIdOf 没有回应', ctx.jobIdOf(null), null);

function fakeTab() {
  const tab = { closed: false, opener: {}, href: '', document: { body: { textContent: '等待' } } };
  tab.location = { replace: (href) => { tab.href = href; } };
  return tab;
}
ctx.lastStatus = rsUp;
ctx.plantUiPending = new Map();
let tab = fakeTab();
ctx.plantUiPending.set('11', { tab, blocker: '' });
ctx.settlePlantUiOpen({ id: 11, state: 'done', exit_code: 0 });
eq('settlePlantUiOpen 做成了：等待页导到 plant-ui', tab.href, 'http://10.0.0.5:9098/');
eq('settlePlantUiOpen 做成了：断开 opener', tab.opener, null);
eq('settlePlantUiOpen 只收一次', ctx.plantUiPending.size, 0);
tab = fakeTab();
ctx.plantUiPending.set('12', { tab, blocker: '' });
ctx.settlePlantUiOpen({ id: 12, state: 'done', exit_code: 4 });
eq('settlePlantUiOpen 没做成：等待页不导', tab.href, '');
eq('settlePlantUiOpen 没做成：等待页说原因', /没起好/.test(tab.document.body.textContent), true);
ctx.plantUiPending.set('13', { tab: null, blocker: '面板是从别的机器上打开的' });
eq('settlePlantUiOpen 别的机器：提示里说原因', /别的机器/.test(ctx.settlePlantUiOpen({ id: 13, state: 'done', exit_code: 0 })), true);
ctx.plantUiPending.set('14', { tab: null, blocker: '面板是从别的机器上打开的' });
eq('settlePlantUiOpen 别的机器且没做成：不多说', ctx.settlePlantUiOpen({ id: 14, state: 'done', exit_code: 4 }), '');
eq('settlePlantUiOpen 不是等着的任务', ctx.settlePlantUiOpen({ id: 99, state: 'done', exit_code: 0 }), '');
tab = fakeTab();
ctx.plantUiPending.set('15', { tab, blocker: '' });
ctx.dropPlantUiOpens();
eq('dropPlantUiOpens 等待页说原因', /换到了别的服务器/.test(tab.document.body.textContent), true);
eq('dropPlantUiOpens 清空', ctx.plantUiPending.size, 0);

// ── 服务行直达 rs-plant（使用 rs-server 自身地址，而非外层/后端） ──
ctx.activeBase = '';
eq('serviceWebUrl rs_server 优先用 urls.rs_server', ctx.serviceWebUrl(rsSvc('ok', { port: 9098 }), { urls }), 'http://10.0.0.5:9098/');
eq('serviceWebUrl rs_server 缺 urls.rs_server 时按端口兜底', ctx.serviceWebUrl(rsSvc('ok', { port: 9098 }), { urls: { backend: urls.backend } }), 'http://10.0.0.5:9098/');
const opened = [], toasts = [], logs = [];
ctx.window = { open: (u, t, f) => opened.push({ u, t, f }) };
ctx.toast = (m, k) => toasts.push({ m, k });
ctx.setLogSource = (s) => logs.push(s);
ctx.lastStatus = { urls, services: [rsSvc('ok', { port: 9098 })] };
ctx.openServiceWeb('rs_server', true);
eq('openServiceWeb rs_server 正常：直接打开 rs-server 地址', opened.length === 1 && opened[0].u === 'http://10.0.0.5:9098/', true);
eq('openServiceWeb rs_server 正常：同步切到 rs_server 日志', logs.join(','), 'rs_server');
ctx.lastStatus = { urls, services: [rsSvc('stopped', { port: 9098 })] };
ctx.openServiceWeb('rs_server', true);
eq('openServiceWeb rs_server 停止：不打开窗口并提示原因', opened.length === 1 && toasts.length === 1 && /没在跑/.test(toasts[0].m), true);

// ── 服务菜单「设置…」→ 设置页里对应的服务分组 ──
{
  const body = read('b-body.html');
  const f2 = read('f2-config.js');
  const groupsLine = f2.match(/^const CFG_GROUPS = (\[[^\]]*\]);$/m);
  eq('CFG_GROUPS 定义存在', !!groupsLine, true);
  const groups = groupsLine ? JSON.parse(groupsLine[1].replace(/'/g, '"')) : [];
  const svcOrder = JSON.parse(read('c2-status.js').match(/^const SVC_ORDER = (\[[^\]]*\]);$/m)[1].replace(/'/g, '"'));
  for (const name of svcOrder) {
    eq(`设置页有 ${name} 的分组`, groups.includes(name) && body.includes(`id="cfg-grp-${name}"`), true);
  }
  for (const g of groups) {
    eq(`分组导航能跳到 ${g}`, body.includes(`data-cfg-goto="${g}"`) && body.includes(`id="cfg-grp-${g}"`), true);
  }
  // 原有的设置项一个不少，只是挪进了分组
  for (const id of ['cfg-e3d-root', 'cfg-name', 'cfg-dir', 'cfg-code', 'cfg-version', 'cfg-mdb', 'cfg-db-host', 'cfg-port-db', 'cfg-db-user', 'cfg-db-pass', 'cfg-port-be', 'cfg-port-rs', 'cfg-port-fe', 'cfg-loopback', 'cfg-guard-box', 'cfg-drift-box']) {
    eq(`设置项 ${id} 只出现一次`, body.split(`id="${id}"`).length - 1, 1);
  }

  // 菜单里有「设置…」，并指向本服务
  let popHtml = '';
  Object.assign(ctx, {
    esc: s => String(s),
    icon: n => `<i:${n}>`,
    connState: () => 'ok',
    activeJob: () => null,
    canStopSingleService: () => true,
    singleStopDisabledTip: () => '',
    hasProc: s => s.pid > 0,
    rsServerDownReason: () => '',
    Pop: { open: (_a, html) => { popHtml = html; } }
  });
  vm.runInContext(grab(read('c2-status.js'), 'openSvcMenu'), ctx);
  ctx.lastStatus = { urls, services: [{ name: 'backend', title: '后端', state: 'stopped', enabled: true, port: 8022, pid: 0 }] };
  ctx.openSvcMenu('backend', {});
  eq('openSvcMenu 有「设置…」并指向本服务', /data-pop-act="config" data-svc="backend">[^<]*<i:gear>设置…/.test(popHtml), true);
  eq('openSvcMenu「设置…」在「版本与升级…」前面', popHtml.indexOf('设置…') < popHtml.indexOf('版本与升级…'), true);

  // 跳转：切到设置页、滚到对应组、高亮、聚焦、导航跟着亮
  const fakeEl = (id) => {
    const cls = new Set();
    return {
      id, scrolled: null, focused: false,
      classList: { add: c => cls.add(c), remove: c => cls.delete(c), contains: c => cls.has(c), toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)) },
      scrollIntoView(o) { this.scrolled = o; },
      querySelector() { const self = this; return { focus(o) { self.focused = o; } }; },
      setAttribute() {}
    };
  };
  const els = {};
  for (const g of groups) els['cfg-grp-' + g] = fakeEl('cfg-grp-' + g);
  const navBtns = groups.map(g => Object.assign(fakeEl('nav-' + g), { dataset: { cfgGoto: g } }));
  const views = [];
  Object.assign(ctx, {
    byId: id => els[id] || null,
    document: { querySelectorAll: sel => (sel.startsWith('#cfg-nav') ? navBtns : []) },
    window: { matchMedia: () => ({ matches: false }) },
    setTimeout: () => 1,
    clearTimeout: () => {},
    requestAnimationFrame: fn => fn(),
    curView: 'overview',
    switchView: v => { views.push(v); ctx.curView = v; }
  });
  vm.runInContext(groupsLine[0].replace(/^const /, 'var ') + '\nvar cfgFlashTimer = 0, cfgSpyLockUntil = 0, cfgLoading = null;', ctx);
  for (const fn of ['setCfgNavActive', 'scrollToConfigGroup', 'gotoConfigGroup', 'openServiceConfig']) vm.runInContext(grab(f2, fn), ctx);
  ctx.openServiceConfig('rs_server');
  const rs = els['cfg-grp-rs_server'];
  eq('openServiceConfig 切到设置页', views.join(','), 'config');
  eq('openServiceConfig 滚到 rs-server 分组', !!(rs.scrolled && rs.scrolled.block === 'start'), true);
  eq('openServiceConfig 高亮 rs-server 分组', rs.classList.contains('flash'), true);
  eq('openServiceConfig 聚焦组里第一个输入框且不再滚动', !!(rs.focused && rs.focused.preventScroll), true);
  eq('openServiceConfig 导航亮在 rs-server', navBtns.filter(b => b.classList.contains('active')).map(b => b.dataset.cfgGoto).join(','), 'rs_server');
  ctx.openServiceConfig('backend');
  eq('已在设置页时不再切页', views.length, 1);
  eq('已在设置页时直接跳到后端分组', !!els['cfg-grp-backend'].scrolled, true);
  ctx.gotoConfigGroup('nope');
  eq('不认识的分组落到通用', !!els['cfg-grp-general'].scrolled, true);

  // 设置还在读的时候先不滚（读完才摆出来的提示框会把落点顶偏）：读完才滚，最多等 1.5 秒，只滚一次
  const timers = [];
  ctx.setTimeout = (fn, ms) => { timers.push({ fn, ms }); return timers.length; };
  const pend = () => ({ then(fn) { this.settle = fn; } });
  const dbGrp = els['cfg-grp-database'];
  const firstLoad = pend();
  ctx.cfgLoading = firstLoad;
  ctx.gotoConfigGroup('database');
  eq('gotoConfigGroup 设置还在读时先不滚', dbGrp.scrolled, null);
  eq('gotoConfigGroup 等读取最多等 1.5 秒', timers.map(t => t.ms).join(','), '1500');
  const secondLoad = pend();
  ctx.cfgLoading = secondLoad;
  firstLoad.settle();
  eq('gotoConfigGroup 读完时又有一次读取在进行，接着等', dbGrp.scrolled, null);
  ctx.cfgLoading = null;
  secondLoad.settle();
  eq('gotoConfigGroup 读完以后才滚', !!(dbGrp.scrolled && dbGrp.scrolled.block === 'start'), true);
  dbGrp.scrolled = null;
  timers[0].fn();
  eq('gotoConfigGroup 已经滚过，1.5 秒到时不再滚一次', dbGrp.scrolled, null);
  const feGrp = els['cfg-grp-frontend'];
  timers.length = 0;
  const stuckLoad = pend();
  ctx.cfgLoading = stuckLoad;
  ctx.gotoConfigGroup('frontend');
  timers[0].fn();
  eq('gotoConfigGroup 等过 1.5 秒还没读完也照样滚', !!feGrp.scrolled, true);
  feGrp.scrolled = null;
  ctx.cfgLoading = null;
  stuckLoad.settle();
  eq('gotoConfigGroup 超时滚过以后，读完不再滚一次', feGrp.scrolled, null);
  ctx.setTimeout = () => 1;

  // 分组按钮条：整条吸顶带底色，跳转落点按它算；窄屏时让开吸顶的顶栏（--cfg-top）
  const css = read('a2-extra.css');
  eq('分组按钮包在按钮条里', /<div class="cfg-nav-bar" id="cfg-nav-bar">\s*<nav class="pill-group cfg-nav" id="cfg-nav"/.test(body), true);
  eq('按钮条吸顶、带底色、让开 --cfg-top', /\.cfg-nav-bar\{[^}]*position:sticky;[^}]*top:var\(--cfg-top,0px\)[^}]*background:var\(--page\)/.test(css), true);
  eq('跳转落点让开 --cfg-top 和按钮条', /\.cfg-group\{[^}]*scroll-margin-top:calc\(var\(--cfg-top,0px\) \+ var\(--cfg-bar,\d+px\) \+ \d+px\)/.test(css), true);
  eq('设置页底下垫了空白（宽屏、窄屏各一条）', (css.match(/#view-config\{margin-bottom:max\(0px,calc\(100vh - \d+px\)\)\}/g) || []).length, 2);
  eq('进设置页时先量偏移、再按当前位置亮按钮', /async function loadConfig\([^)]*\) \{[^}]*?\n  syncCfgOffsets\(\);\n  spyConfigGroups\(\);\n/.test(f2), true);

  const view = { vars: {}, style: { setProperty(k, v) { view.vars[k] = v; } } };
  const topbar = { pos: 'static', getBoundingClientRect: () => ({ height: 89 }) };
  const navBar = { h: 0, getBoundingClientRect() { return { height: this.h, bottom: 92 }; } };
  els['view-config'] = view;
  els['cfg-nav-bar'] = navBar;
  ctx.document.querySelector = sel => (sel === '.topbar' ? topbar : null);
  ctx.getComputedStyle = el => ({ position: el.pos });
  vm.runInContext(grab(f2, 'syncCfgOffsets'), ctx);
  ctx.syncCfgOffsets();
  eq('syncCfgOffsets 顶栏不吸顶（宽屏）--cfg-top 写 0', view.vars['--cfg-top'], '0px');
  eq('syncCfgOffsets 设置页没显示、量不到按钮条时不写 --cfg-bar', '--cfg-bar' in view.vars, false);
  topbar.pos = 'sticky';
  navBar.h = 70;
  ctx.syncCfgOffsets();
  eq('syncCfgOffsets 顶栏吸顶（窄屏）--cfg-top 写它的高度', view.vars['--cfg-top'], '89px');
  eq('syncCfgOffsets 按钮折成两行时 --cfg-bar 写按钮条的实际高度', view.vars['--cfg-bar'], '70px');

  // 滚动时哪个按钮亮：顶边到了「按钮条下沿 + 12px」的最后一组（这里按钮条下沿在 92，线在 104）
  const tops = {};
  for (const g of groups) els['cfg-grp-' + g].getBoundingClientRect = () => ({ top: tops[g] });
  const activeNav = () => navBtns.filter(b => b.classList.contains('active')).map(b => b.dataset.cfgGoto).join(',');
  const place = list => groups.forEach((g, i) => { tops[g] = list[i]; });
  vm.runInContext(grab(f2, 'spyConfigGroups'), ctx);
  ctx.curView = 'config';
  ctx.cfgSpyLockUntil = 0;
  place([-400, 100, 351, 947, 1072]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 刚跳到数据库（落点在线内）亮数据库', activeNav(), 'database');
  place([-395, 105, 356, 952, 1077]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 数据库还差 1px 没到线，亮通用', activeNav(), 'general');
  place([255, 463, 714, 1310, 1435]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 谁都没到线时亮第一组', activeNav(), 'general');
  place([-894, -686, -435, 161, 286]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 后端还占着按钮条下面时亮后端', activeNav(), 'backend');
  place([-1067, -859, -608, -12, 88]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 滚到底亮最后一组', activeNav(), 'frontend');
  ctx.cfgSpyLockUntil = Date.now() + 60000;
  place([255, 463, 714, 1310, 1435]);
  ctx.spyConfigGroups();
  eq('spyConfigGroups 跳转刚发生的那一会儿不改按钮', activeNav(), 'frontend');
  ctx.cfgSpyLockUntil = 0;
  ctx.curView = 'overview';
  ctx.spyConfigGroups();
  eq('spyConfigGroups 不在设置页时不动', activeNav(), 'frontend');

  // loadConfig 一开始记下「正在读」，读完（成、败都算）清掉并放行等着的跳转；跳转排在提示框摆好之后
  asyncCases.push(async () => {
    const log = [];
    let settle = null;
    Object.assign(ctx, {
      byId: id => els[id] || (els[id] = fakeEl(id)),
      activeBase: 'http://10.0.0.5:8600',
      switchEpoch: 1,
      lastConfigGuard: null,
      api: () => new Promise((resolve, reject) => { settle = { resolve, reject }; }),
      setSelectValueWithFallback: () => {},
      renderConfigExtras: () => { log.push('摆提示'); },
      renderConfigGroupStates: () => {},
      errWhy: e => String(e && e.message)
    });
    vm.runInContext(grab(f2, 'loadConfig'), ctx);
    els['cfg-grp-backend'].scrollIntoView = () => { log.push('滚'); };
    const cfgRes = { project: {}, services: [], database: {}, listen: {} };

    const p1 = ctx.loadConfig();
    eq('loadConfig 一开始就记下「正在读」', !!ctx.cfgLoading && typeof ctx.cfgLoading.then === 'function', true);
    ctx.gotoConfigGroup('backend');
    await tick();
    eq('loadConfig 没读回来时跳转等着', log.join(','), '');
    settle.resolve(cfgRes);
    await p1;
    await tick();
    eq('loadConfig 读回来以后先摆提示框、再滚', log.join(','), '摆提示,滚');
    eq('loadConfig 读完清掉「正在读」', ctx.cfgLoading, null);

    log.length = 0;
    const p2 = ctx.loadConfig();
    ctx.gotoConfigGroup('backend');
    settle.reject(Object.assign(new Error('boom'), { status: 500 }));
    await p2;
    await tick();
    eq('loadConfig 读取失败也放行等着的跳转', log.join(','), '滚');
    eq('loadConfig 读取失败也清掉「正在读」', ctx.cfgLoading, null);
    eq('loadConfig 读取失败照旧报错', els['cfg-msg'].textContent, '读取失败: boom');

    log.length = 0;
    const p3 = ctx.loadConfig();
    const settle3 = settle;
    ctx.gotoConfigGroup('backend');
    const p4 = ctx.loadConfig();
    const settle4 = settle;
    settle3.resolve(cfgRes);
    await p3;
    await tick();
    eq('loadConfig 前一次读完、后一次还在读：记着的是后一次，跳转接着等', (ctx.cfgLoading ? '在读' : '没在读') + '|' + log.join(','), '在读|摆提示');
    settle4.resolve(cfgRes);
    await p4;
    await tick();
    eq('loadConfig 最后一次读完才滚', log.join(','), '摆提示,摆提示,滚');
    eq('loadConfig 都读完以后「正在读」清掉', ctx.cfgLoading, null);

    // 只保存成功后紧接着的重新读取留着「已保存」的提示；平时读取（进设置页、点「重新读取」）照旧清掉；且先写 services 再写 project（跑 Doctor）
    const saveOrder = [];
    Object.assign(ctx, {
      cfgSaving: false,
      api: path => {
        saveOrder.push(path);
        return Promise.resolve(path === '/v1/config' ? cfgRes : {});
      },
      readConfigForm: () => ({}),
      readServicesForm: () => ({}),
      validateProjectAndPorts: () => '',
      askConfirm: () => Promise.resolve(true),
      refreshNow: () => {}
    });
    vm.runInContext(grab(f2, 'isLocalServiceRunning'), ctx);
    vm.runInContext(grab(f2, 'saveConfigOnly'), ctx);
    await ctx.saveConfigOnly();
    await tick();
    eq('saveConfigOnly 先写端口与库配置再写工程参数并跑自检', saveOrder.slice(0, 2).join(' -> '), '/v1/config/services -> /v1/config/project');
    eq('只保存成功、重新读取完以后，「已保存」的提示还在', els['cfg-msg'].className + '|' + els['cfg-msg'].textContent, 'form-msg field-msg ok|设置已保存并同步到底层配置');
    eq('只保存后的那次重新读取读完了（「正在读」已清掉）', ctx.cfgLoading, null);
    await ctx.loadConfig();
    eq('平时读取成功照旧清掉提示', els['cfg-msg'].textContent, '');

    // 远程数据库 pid=0,state=ok 不算本机运行服务
    eq('isLocalServiceRunning 远程数据库 pid=0 不算本机运行', ctx.isLocalServiceRunning({ name: 'database', pid: 0, state: 'ok' }), false);
    eq('isLocalServiceRunning 本机数据库 pid>0 算运行', ctx.isLocalServiceRunning({ name: 'database', pid: 4321, state: 'ok' }), true);
    eq('isLocalServiceRunning 本机后端 state=ok 算运行', ctx.isLocalServiceRunning({ name: 'backend', pid: 0, state: 'ok' }), true);

    // URL #token=... 提取并立即从地址栏擦除
    vm.runInContext('const TOKEN_KEY = "aios_agent_token";\n' + grab(read('c0-servers.js'), 'consumeUrlHashToken'), ctx);
    const storeMap = {};
    let replacedUrl = null;
    const tokGot = ctx.consumeUrlHashToken(
      { pathname: '/', search: '?x=1', hash: '#token=sec%2B123&view=cfg' },
      { replaceState: (_s, _t, u) => { replacedUrl = u; } },
      { setItem: (k, v) => { storeMap[k] = v; } }
    );
    eq('consumeUrlHashToken 解码并保存令牌', tokGot === 'sec+123' && storeMap.aios_agent_token === 'sec+123', true);
    eq('consumeUrlHashToken 擦除地址栏 token 并保留其他 hash 参数', replacedUrl, '/?x=1#view=cfg');

    // 无 release.json（managed=false）且免密钥时 buildSvcPushHeaders 不误索升级密钥；managed=true 且 require_key=true 缺 key 时报错
    ctx.upgradeKeys = {};
    ctx.upgradeInventory = { '': { managed: false, enabled: false, key_id: '' } };
    ctx.activeBase = '';
    ctx.switchEpoch = 1;
    vm.runInContext(grab(read('g3-upgrade-exec.js'), 'buildUpgradeUseHeaders'), ctx);
    vm.runInContext(grab(read('g3-upgrade-exec.js'), 'buildSvcPushHeaders'), ctx);
    const hdrUnmanaged = await ctx.buildSvcPushHeaders(new Uint8Array(0), '', 1, 'POST', '/v1/services/upgrade');
    eq('buildSvcPushHeaders 无 release.json 且免密钥时直接放行不索要密钥', Object.keys(hdrUnmanaged).length, 0);
    ctx.upgradeInventory = { '': { managed: true, enabled: false, key_id: '' } };
    let policyErr = '';
    try {
      await ctx.buildSvcPushHeaders(new Uint8Array(0), '', 1, 'POST', '/v1/services/upgrade');
    } catch (e) {
      policyErr = e.message;
    }
    eq('buildSvcPushHeaders managed=true 且缺 upgrade.key 时明确提示原因', /require_key = true/.test(policyErr), true);

    // 复杂数据库密码允许反斜杠与双引号（服务端转义），拒绝控制字符
    vm.runInContext(grab(f2, 'validateProjectAndPorts'), ctx);
    const validProj = { e3d_root: 'D:/AVEVA', name: 'AMS', dir: 'AMS_SUB', code: '1516', mdb: 'ALL', e3d_version: 'e3d31' };
    const validSvcs = { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100, database_host: '10.0.0.8', database_user: 'dom\\svc', database_password: 'P@ss\\word"2026!' };
    eq('validateProjectAndPorts 允许含反斜杠与双引号的数据库口令', ctx.validateProjectAndPorts(validProj, validSvcs, true, null), '');
    eq('validateProjectAndPorts 拒绝含控制字符的数据库口令', /控制字符/.test(ctx.validateProjectAndPorts(validProj, Object.assign({}, validSvcs, { database_password: 'bad\npass' }), true, null)), true);

    // 整包升级历史渲染
    ctx.fmtDateTime = s => String(s || '');
    vm.runInContext(grab(read('g-upgrade-open.js'), 'renderReleaseHistoryHtml'), ctx);
    const histHtml = ctx.renderReleaseHistoryHtml([{ outcome: 'ok', started_at: '2026-11-18 08:00:00', from: { version: 'v1' }, to: { version: 'v2' }, message: '换了 3 个文件' }]);
    eq('renderReleaseHistoryHtml 展示版本变迁与结果', /成功/.test(histHtml) && /v1 → v2/.test(histHtml) && /换了 3 个文件/.test(histHtml), true);

    // ── Spec 039：服务表「版本」列规范化去重、行内升级图标与状态联动 ──
    const headCss = read('a-head.html');
    const c2Src = read('c2-status.js');
    const initSrc = read('i-init.js');
    eq('b-body.html 提供 #i-upgrade 升级图标符号', /<symbol id="i-upgrade"/.test(body), true);
    eq('a-head.html 定义 .ver-up-btn 与单行省略 .ver-sub', /\.icon-btn\.sm\.ver-up-btn\{/.test(headCss) && /\.ver-sub\{[^}]*white-space:nowrap;overflow:hidden;text-overflow:ellipsis/.test(headCss), true);

    Object.assign(ctx, {
      esc: s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
      icon: (n, sz) => `<i:${n}${sz ? ':' + sz : ''}>`,
      hasProc: s => s.pid > 0 || s.state === 'ok' || s.state === 'waiting'
    });
    for (const fn of ['splitCleanServiceVersion', 'compactServiceBuildTag', 'normalizeServiceVersionCell', 'describeCandidateComparison', 'renderServiceVersionCell']) {
      vm.runInContext(grab(c2Src, fn), ctx);
    }

    // 四类真实线上返回：主副行零重复、主版本干净提纯
    const dbVm = ctx.normalizeServiceVersionCell(
      { name: 'database', title: '数据库', pid: 73424, state: 'ok', version: 'surrealdb-2.1.4+20250317.45013fc9' },
      { installed: { exists: true, version: '2.1.4', build_id: null, short_sha: 'b3ed7518', bytes: Math.round(43.9 * 1048576) } }
    );
    eq('database 版本提纯：主版本 2.1.4 + 构建号归副行', dbVm.main + ' | ' + dbVm.sub, '2.1.4 | 20250317.45013fc9 · #b3ed7518 · 43.9 MB');
    eq('database 悬停提示保留完整原始版本串', /surrealdb-2.1.4\+20250317\.45013fc9/.test(dbVm.tip), true);

    const beVm = ctx.normalizeServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' },
      { installed: { exists: true, version: '0.1.46', build_id: '0.1.46+gd2806fde20d5.1794904792.dirty', short_sha: '8ae74f53', bytes: Math.round(229.1 * 1048576) } }
    );
    eq('backend 版本去重：不重复 0.1.46+ 且收敛超长构建串', beVm.main + ' | ' + beVm.sub, '0.1.46 | gd2806fd·dirty · #8ae74f53 · 229.1 MB');
    eq('backend 悬停提示保留完整 build_id', /0\.1\.46\+gd2806fde20d5\.1794904792\.dirty/.test(beVm.tip), true);

    const rsVm = ctx.normalizeServiceVersionCell(
      { name: 'rs_server', title: 'rs-server', pid: 43332, state: 'ok', version: 'rs-server 7a07673-dirty' },
      { installed: { exists: true, version: 'rs-server 7a07673-dirty', build_id: 'rs-server 7a07673-dirty', short_sha: '8764d775', bytes: Math.round(41.2 * 1048576) } }
    );
    eq('rs_server 版本去重：主副行不再重复 7a07673-dirty', rsVm.main + ' | ' + rsVm.sub, '7a07673-dirty | #8764d775 · 41.2 MB');

    const feVm = ctx.normalizeServiceVersionCell(
      { name: 'frontend', title: '前端', pid: 32604, state: 'ok', version: 'plant3d-web 0.2.11（nginx）' },
      { installed: { exists: true, version: '0.2.11', build_id: '0.2.11 (be2b5b92)', short_sha: '6e9c6994', bytes: 40 * 1048576 } }
    );
    eq('frontend 版本提纯：剥离中文/英文括号（nginx）且不重复 0.2.11', feVm.main + ' | ' + feVm.sub, '0.2.11 | be2b5b92 · #6e9c6994 · 40.0 MB');

    // 常态、对比新版本、版本一致、较旧候选包、可回滚、换包待重启、未安装、离线禁用态渲染
    const normalCell = ctx.renderServiceVersionCell(
      { name: 'rs_server', title: 'rs-server', pid: 43332, state: 'ok', version: 'rs-server 7a07673-dirty' },
      { installed: { exists: true, version: 'rs-server 7a07673-dirty', build_id: 'rs-server 7a07673-dirty', short_sha: '8764d775', bytes: 42 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }
    );
    eq('常态（已安装且无差异）不展示升级图标，保持干净版本号', !/ver-up-btn|<i:upgrade/.test(normalCell) && /7a07673-dirty/.test(normalCell), true);

    const upCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' },
      { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: true } },
      { diff: { status: 'update_available', label: '可升级 → 0.1.47', summary: '检测到新版本 0.1.47' } },
      null, { down: false, cs: 'ok' }
    );
    eq('可升级差异态渲染带升级图标的胶囊且不重复并排两个升级按钮', /class="ver-badge upgrade" data-up="backend"[^>]*><i:upgrade:sm><span>本地包：可升级 → 0\.1\.47<\/span><\/button>/.test(upCell) && !/ver-up-btn/.test(upCell), true);

    const sameCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' },
      { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: false } },
      { diff: { status: 'up_to_date', label: '版本一致', summary: 'SHA-256 完全一致' } },
      null, { down: false, cs: 'ok' }
    );
    eq('版本一致态仅渲染安静「一致」胶囊，不展示升级图标', /ver-badge same[^>]*>一致<\/button>/.test(sameCell) && !/ver-up-btn|<i:upgrade/.test(sameCell), true);

    const olderCandCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.48' },
      { installed: { exists: true, version: '0.1.48', sha256: 'aaaa1111', short_sha: 'aaaa1111', bytes: 200 * 1048576 }, backup: { exists: false } },
      { artifact: { exists: true, version: '0.1.46', sha256: 'bbbb2222', short_sha: 'bbbb2222', bytes: 198 * 1048576 } },
      null, { down: false, cs: 'ok' }
    );
    eq('候选包版本低于当前线上时不展示向上升级图标', /ver-badge changed/.test(olderCandCell) && !/<i:upgrade/.test(olderCandCell), true);

    const rbCell = ctx.renderServiceVersionCell(
      { name: 'frontend', title: '前端', pid: 32604, state: 'ok', version: '0.2.11' },
      { installed: { exists: true, version: '0.2.11', short_sha: '6e9c6994', bytes: 40 * 1048576 }, backup: { exists: true } },
      null, null, { down: false, cs: 'ok' }
    );
    eq('仅有备份时展示「可回滚」胶囊，不额外展示升级图标', />可回滚<\/button>/.test(rbCell) && !/ver-up-btn|<i:upgrade/.test(rbCell), true);

    const mismatchCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.45' },
      { installed: { exists: true, version: '0.1.46', short_sha: '8ae74f53', bytes: 200 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }
    );
    eq('本机运行版本与磁盘版本不一致时显示「待重启」胶囊且不挂升级图标', /ver-badge changed[^>]*>待重启<\/button>/.test(mismatchCell) && /磁盘 0\.1\.46/.test(mismatchCell) && !/ver-up-btn|<i:upgrade/.test(mismatchCell), true);

    const remoteDbCell = ctx.renderServiceVersionCell(
      { name: 'database', title: '数据库', pid: 0, state: 'ok', version: 'surrealdb-2.1.5' },
      { installed: { exists: true, version: '2.1.4', short_sha: 'b3ed7518', bytes: 44 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }
    );
    eq('远程数据库 pid=0 时不误报本机「待重启」', !/待重启/.test(remoteDbCell), true);

    const uninstCell = ctx.renderServiceVersionCell(
      { name: 'rs_server', title: 'rs-server', pid: 0, state: 'stopped', version: '' },
      { installed: { exists: false, version: '' }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }
    );
    eq('未安装需要首次部署时显示 —、未安装及带 #i-upgrade 的首次部署按钮', /<span class="ver-main"[^>]*>—<\/span>/.test(uninstCell) && />未安装<\/div>/.test(uninstCell) && /ver-up-btn[^>]*首次部署推送[^>]*><i:upgrade:sm><\/button>/.test(uninstCell), true);

    const downCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 0, state: 'stopped', version: '' },
      { installed: { exists: false, version: '' }, backup: { exists: false } },
      null, null, { down: true, cs: 'token' }
    );
    eq('缺令牌/离线态时未安装行的升级图标置 aria-disabled 且提示需要访问令牌', /ver-up-btn" data-up="backend" aria-disabled="true"[^>]*data-tip="需要访问令牌"/.test(downCell), true);
    eq('i-init.js 对 aria-disabled="true" 的 [data-up] 点击做拦截', /if \(up\.getAttribute\('aria-disabled'\) === 'true'\) return;/.test(initSrc), true);

    // ── Spec 039 Iteration 2：对比待升级服务器版本号与双端详情直显 ──
    ctx.hostOf = u => String(u || '').replace(/^https?:\/\//i, '').replace(/\/+$/, '');
    vm.runInContext(grab(read('g2-upgrade-cmp.js'), 'resolveEffectivePeerServer'), ctx);
    const effSingle = ctx.resolveEffectivePeerServer('', '', [{ base: 'http://10.0.0.12:8600' }], 'http://10.0.0.5:8600');
    eq('本机视角仅有 1 台远端服务器时自动配对为待升级服', effSingle && effSingle.base + '|' + effSingle.role + '|' + effSingle.host, 'http://10.0.0.12:8600|target|10.0.0.12:8600');
    const effRemote = ctx.resolveEffectivePeerServer('http://10.0.0.12:8600', '', [{ base: 'http://10.0.0.12:8600' }], 'http://10.0.0.5:8600');
    eq('远端待升级服务器视角默认自动对比本机面板', effRemote && effRemote.base + '|' + effRemote.selectVal + '|' + effRemote.role + '|' + effRemote.host, '|__local__|ref|10.0.0.5:8600');
    eq('显式选不对比时返回 null', ctx.resolveEffectivePeerServer('http://10.0.0.12:8600', '__none__', [{ base: 'http://10.0.0.12:8600' }], 'http://10.0.0.5:8600'), null);

    // 1) 本机视角（0.1.46）对比远端待升级服务器（10.0.0.12:8600，0.1.44）：两行锁定，主行不重复 0.1.46
    const peerTargetCtx = {
      base: 'http://10.0.0.12:8600',
      host: '10.0.0.12:8600',
      role: 'target',
      loading: false,
      err: '',
      services: {
        backend: { installed: { exists: true, version: '0.1.44', build_id: '0.1.44+g91ab02c', sha256: '3f91a02caaaa', short_sha: '3f91a02c', bytes: 220 * 1048576 } }
      },
      runServices: {
        backend: { name: 'backend', pid: 1200, state: 'ok', version: '0.1.44' }
      }
    };
    const peerTargetCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' },
      { installed: { exists: true, version: '0.1.46', build_id: '0.1.46+gd2806fde20d5.1794904792.dirty', sha256: '8ae74f53bbbb', short_sha: '8ae74f53', bytes: 229 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }, peerTargetCtx
    );
    eq('本机对比待升级服：主行显示 0.1.46 + 胶囊「待升级服 0.1.44」不重复自身版本', /<span>待升级服 0\.1\.44<\/span>/.test(peerTargetCell) && !/ver-cmp/.test(peerTargetCell), true);
    eq('本机对比待升级服：第二行单行内嵌目标服地址、版本号、构建号与短哈希', /#8ae74f53 · <span class="cmp-seg">待升级服 10\.0\.0\.12:8600: 0\.1\.44 · g91ab02c · #3f91a02c · 220\.0 MB<\/span>/.test(peerTargetCell), true);

    // 2) 远端待升级服视角（0.1.44）自动对比本机面板（0.1.46）
    const peerRefCtx = {
      base: '',
      host: '127.0.0.1:8600',
      role: 'ref',
      loading: false,
      err: '',
      services: {
        backend: { installed: { exists: true, version: '0.1.46', build_id: '0.1.46+gd2806fde20d5.1794904792.dirty', sha256: '8ae74f53bbbb', short_sha: '8ae74f53', bytes: 229 * 1048576 } }
      },
      runServices: {
        backend: { name: 'backend', pid: 64860, state: 'ok', version: '0.1.46' }
      }
    };
    const peerRefCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 1200, state: 'ok', version: '0.1.44' },
      { installed: { exists: true, version: '0.1.44', sha256: '3f91a02caaaa', short_sha: '3f91a02c', bytes: 220 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }, peerRefCtx
    );
    eq('远端服对比本机：主行显示 0.1.44 + 胶囊「本机 → 0.1.46」', /<span>本机 → 0\.1\.46<\/span>/.test(peerRefCell), true);
    eq('远端服对比本机：第二行内嵌本机版本号与构建摘要', /#3f91a02c · <span class="cmp-seg">本机 127\.0\.0\.1:8600: 0\.1\.46 · gd2806fd·dirty · #8ae74f53 · 229\.0 MB<\/span>/.test(peerRefCell), true);

    // 3) 同主版本号但构建哈希不同时显式展示对端短哈希
    const sameVerDiffShaCtx = {
      base: 'http://10.0.0.12:8600',
      host: '10.0.0.12:8600',
      role: 'target',
      loading: false,
      err: '',
      services: {
        backend: { installed: { exists: true, version: '0.1.46', sha256: '11112222aaaa', short_sha: '11112222', bytes: 229 * 1048576 } }
      },
      runServices: {}
    };
    const sameVerDiffShaCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 64860, state: 'ok', version: '0.1.46' },
      { installed: { exists: true, version: '0.1.46', sha256: '8ae74f53bbbb', short_sha: '8ae74f53', bytes: 229 * 1048576 }, backup: { exists: false } },
      null, null, { down: false, cs: 'ok' }, sameVerDiffShaCtx
    );
    eq('同版本号不同哈希时胶囊显式列出目标服短哈希', /<span>待升级服 #11112222<\/span>/.test(sameVerDiffShaCell), true);

    // 4) 服务端已暂存 staged（Rust VersionDiff 不含 label 字段）显式展示目标版本号
    const stagedCell = ctx.renderServiceVersionCell(
      { name: 'frontend', title: '前端', pid: 59856, state: 'ok', version: 'plant3d-web 0.2.11（nginx）' },
      {
        installed: { exists: true, version: '0.2.11', sha256: '6e9c6994aaaa', short_sha: '6e9c6994', bytes: 40 * 1048576 },
        staged: { exists: true, version: '0.2.12', build_id: '0.2.12 (c99102ab)', sha256: 'c99102abbbbb', short_sha: 'c99102ab', bytes: 41 * 1048576 },
        diff: { status: 'update_available', version_changed: true, summary: '检测到版本变化' },
        backup: { exists: false }
      },
      null, null, { down: false, cs: 'ok' }
    );
    eq('服务端暂存包无 label 时胶囊显示「待推 → 0.2.12」且单行合并详情', /<span>待推 → 0\.2\.12<\/span>/.test(stagedCell) && /已暂存: 0\.2\.12 · c99102ab · #c99102ab · 41\.0 MB/.test(stagedCell), true);

    // 5) 升级弹窗顶部对称服务器确认栏与体积差值格式化
    vm.runInContext(grab(read('g-upgrade-open.js'), 'fmtBytesWithDelta'), ctx);
    eq('升级弹窗顶部包含目标服务器与对比参考对称确认栏', /id="up-srv-bar"/.test(body) && /id="up-target-srv-select"/.test(body) && /id="up-peer-select"/.test(body), true);
    eq('fmtBytesWithDelta 显式标注正负体积差值', /\+2\.00 MB/.test(ctx.fmtBytesWithDelta(42 * 1048576, 40 * 1048576)) && /大小一致/.test(ctx.fmtBytesWithDelta(40 * 1048576, 40 * 1048576)), true);

    // ── Spec 040：服务器站点配置分享链接生成与客户机快速导入同步 ──
    Object.assign(ctx, { TextEncoder, TextDecoder, URL, URLSearchParams });
    const c0Src = read('c0-servers.js');
    vm.runInContext('const B64URL_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";', ctx);
    for (const fn of [
      'normalizeServerBase', 'utf8ToBase64Url', 'base64UrlToUtf8',
      'isLoopbackOriginOrHost', 'maskTokenPreview', 'sanitizeStrictShareOrigin',
      'encodeSiteSharePayload', 'normalizeParsedShareObject',
      'parseSiteShareInput', 'planSiteShareMerge', 'consumeUrlHashImport'
    ]) {
      vm.runInContext(grab(c0Src, fn), ctx);
    }

    const shareEnc = ctx.encodeSiteSharePayload([
      { base: '192.168.1.20', name: '二号车间生产服', note: 'E3D 3.1 主库', token: 'sec+tok/123=abc9876' },
      { base: 'http://10.0.0.12:8601/', name: '测试预发服', token: 'beta_token_5566' }
    ], { withToken: true, clientOrigin: 'http://127.0.0.1:8600', active: '192.168.1.20:8600' });
    eq('encodeSiteSharePayload 生成客户机 #import= 链接与 aios-site:// 口令', shareEnc.ok && shareEnc.link.startsWith('http://127.0.0.1:8600/#import=') && shareEnc.code.startsWith('aios-site://'), true);

    const fromLink = ctx.parseSiteShareInput(shareEnc.link);
    eq('parseSiteShareInput 往返无损还原多站点中文名称、备注与特殊字符令牌',
      fromLink.ok && fromLink.sites.length === 2
      && fromLink.sites[0].base === 'http://192.168.1.20:8600'
      && fromLink.sites[0].name === '二号车间生产服'
      && fromLink.sites[0].note === 'E3D 3.1 主库'
      && fromLink.sites[0].token === 'sec+tok/123=abc9876'
      && fromLink.sites[1].base === 'http://10.0.0.12:8601',
      true
    );

    const fromCode = ctx.parseSiteShareInput(shareEnc.code);
    eq('parseSiteShareInput 支持 aios-site:// 通用分享口令', fromCode.ok && fromCode.sites.length === 2 && fromCode.active === 'http://192.168.1.20:8600', true);

    const shareNoTok = ctx.encodeSiteSharePayload([{ base: '192.168.1.20:8600', name: '二号车间', token: 'secret_9999' }], { withToken: false });
    const parsedNoTok = ctx.parseSiteShareInput(shareNoTok.link);
    eq('取消勾选包含令牌时导出串完全剥离 token', parsedNoTok.ok && parsedNoTok.sites[0].token === '' && !/secret_9999/.test(JSON.stringify(shareNoTok.payload)), true);

    const fromSingleHash = ctx.parseSiteShareInput('http://192.168.1.33:8600/#token=my_tok_42&name=%E4%B8%89%E5%8F%B7%E6%9C%8D');
    eq('parseSiteShareInput 兼容单台服务器直连 #token= 链接', fromSingleHash.ok && fromSingleHash.sites.length === 1 && fromSingleHash.sites[0].base === 'http://192.168.1.33:8600' && fromSingleHash.sites[0].token === 'my_tok_42' && fromSingleHash.sites[0].name === '三号服', true);

    const fromPlainLines = ctx.parseSiteShareInput('192.168.1.50 tok_a 五十号服\n192.168.1.51:8602');
    eq('parseSiteShareInput 兼容多行 IP:端口 [令牌] [别名] 快捷输入', fromPlainLines.ok && fromPlainLines.sites.length === 2 && fromPlainLines.sites[0].base === 'http://192.168.1.50:8600' && fromPlainLines.sites[0].name === '五十号服' && fromPlainLines.sites[1].base === 'http://192.168.1.51:8602', true);

    eq('parseSiteShareInput 严格拒绝非 http(s) 与双斜杠伪造地址',
      !ctx.parseSiteShareInput('javascript:alert(1)').ok
      && !ctx.parseSiteShareInput('//evil.example.com/#token=123').ok
      && !ctx.parseSiteShareInput('{"v":1,"sites":[{"base":"data:text/html,hi"}]}').ok,
      true
    );

    let impCleanedUrl = '';
    const hashImpRes = ctx.consumeUrlHashImport(
      { pathname: '/', search: '', hash: '#import=' + shareEnc.b64 + '&view=overview' },
      { replaceState: (_s, _t, u) => { impCleanedUrl = u; } }
    );
    eq('consumeUrlHashImport 提取分享站点并第一时间擦除地址栏 #import 保留其余参数', hashImpRes && hashImpRes.ok && hashImpRes.sites.length === 2 && impCleanedUrl === '/#view=overview', true);

    eq('maskTokenPreview 脱敏展示令牌尾号不裸露完整明文', ctx.maskTokenPreview('abcdef1234567890') === '已含令牌（••••7890）' && ctx.maskTokenPreview('') === '不含令牌', true);
    eq('isLoopbackOriginOrHost 准确识别回环地址与局域网地址', ctx.isLoopbackOriginOrHost('127.0.0.1:8600') && ctx.isLoopbackOriginOrHost('http://localhost:8600') && !ctx.isLoopbackOriginOrHost('http://192.168.1.20:8600'), true);

    const mergePlan = ctx.planSiteShareMerge(
      [
        { base: 'http://127.0.0.1:8600', name: '本机', token: 'same_local' },
        { base: 'http://192.168.1.20:8600', name: '新备注名', token: '' },
        { base: 'http://192.168.1.99:8600', name: '全新服', token: 'new_tok' }
      ],
      [{ base: 'http://192.168.1.20:8600', name: '旧名', token: 'existing_keep_tok', note: '' }],
      'http://127.0.0.1:8600',
      'same_local'
    );
    eq('planSiteShareMerge 识别本机自身、保留本地已有令牌且标记新增站点',
      mergePlan[0].action === 'self-same' && !mergePlan[0].defaultChecked
      && mergePlan[1].action === 'update' && mergePlan[1].keptLocalToken && mergePlan[1].effectiveToken === 'existing_keep_tok'
      && mergePlan[2].action === 'add' && mergePlan[2].defaultChecked,
      true
    );
  });
}

// ── 房间卡片（c2-status.js 的 room* 一组）：和桌面版 deploy-dash/src/model.rs 里 room_tests 是同一组期望值 ──
{
  const src = read('c2-status.js');
  const els = {};
  const offs = {};
  let job = null;
  const mkEl = () => {
    const cls = new Set();
    const e = { textContent: '', checked: false };
    Object.defineProperty(e, 'className', {
      get: () => [...cls].join(' '),
      set: v => { cls.clear(); String(v).split(/\s+/).filter(Boolean).forEach(c => cls.add(c)); }
    });
    e.classList = { toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)), contains: c => cls.has(c) };
    return e;
  };
  const el = id => els[id] || (els[id] = mkEl());
  const hidden = id => el(id).classList.contains('hidden');
  const rc = vm.createContext({
    byId: el,
    setText: (id, text) => { el(id).textContent = text; },
    setHidden: (id, hide) => { el(id).classList.toggle('hidden', !!hide); },
    setOff: (id, off, tip) => { offs[id] = (off ? '关：' : '开：') + (tip || ''); },
    activeJob: () => job,
    lastStatus: null
  });
  for (const name of ['roomWord', 'roomPhaseWord', 'roomReinitCompleting', 'roomBusy', 'roomNum', 'roomClock', 'roomDur', 'roomTook', 'roomProgressText',
    'roomReinitResult', 'roomReinitHeadline', 'roomReinitHint', 'roomFunnelText', 'roomRuleText', 'roomView', 'setRoomLines', 'renderRoom',
    'cjkSpace', 'jobFailText']) {
    vm.runInContext(grab(src, name), rc);
  }
  vm.runInContext(grab(read('d-dbnums.js'), 'roomGateText'), rc);

  const ready = (rooms, panels) => ({ room_status: 'ready', room_rooms: rooms, room_panels_ready: panels, room_panels_total: panels });
  // 代理给的 JSON 里空的格子不写出：这里用 undefined 表示「没有这一格」
  const receipt = (state, more) => Object.assign({
    state,
    stage: 'done',
    started_at: '2026-11-18T14:58:39.647022500+08:00',
    finished_at: '2026-11-18T15:01:21.489487900+08:00',
    duration_ms: 161842,
    cleared: true,
    clear: '房间关系 63,632 行',
    generate: '215 间房、230 块面板',
    recompute: '29 个库：成功 29、失败 0',
    rooms: 215,
    panels: 230,
    libraries: 29
  }, more || {});

  // 阶段词、时刻、用时、进度
  eq('roomPhaseWord 清理旧数据', rc.roomPhaseWord('clear'), '清理旧数据');
  eq('roomPhaseWord 重新生成面板', rc.roomPhaseWord('panel-generate'), '重新生成面板');
  eq('roomPhaseWord 原有的阶段词不变', ['startup-pending', 'spatial-tree', 'source-snapshot', 'mesh-warm', 'edge-recompute'].map(p => rc.roomPhaseWord(p)).join('、'), '等待启动、空间树、读取房间数据、预热网格、重算房间关系');
  eq('roomPhaseWord 不认识的照原样、空的是空', rc.roomPhaseWord('later-stage') + '|' + rc.roomPhaseWord(''), 'later-stage|');
  eq('roomClock 回执里的时刻', rc.roomClock('2026-11-18T15:01:21.489487900+08:00'), '11-18 15:01');
  eq('roomClock 认不出来就原样', rc.roomClock('不是时刻') + '|' + rc.roomClock('') + '|' + rc.roomClock(undefined), '不是时刻||');
  eq('roomTook 不到一秒', rc.roomTook('用时', 348), '用时不到 1 秒');
  eq('roomTook 分秒', rc.roomTook('用时', 161842), '用时 2 分 41 秒');
  eq('roomDur 秒 / 小时 / 天', [45000, 8040000, 97200000].map(ms => rc.roomDur(ms)).join('、'), '45 秒、2 小时 14 分、1 天 3 小时');
  eq('roomNum 千分位', [0, 215, 7339, 63632, 1234567].map(n => rc.roomNum(n)).join(' '), '0 215 7,339 63,632 1,234,567');
  eq('roomProgressText 库', rc.roomProgressText('edge-recompute', 24, 29), '24 / 29 个库');
  eq('roomProgressText 块', rc.roomProgressText('panel-generate', 3, 230), '3 / 230 块');
  eq('roomProgressText 网格', rc.roomProgressText('mesh-warm', 5, 230), '5 / 230 个网格');
  eq('roomProgressText 清理阶段不报数、还没有总数是空', rc.roomProgressText('clear', 1, 2) + '|' + rc.roomProgressText('edge-recompute', 0, 0), '|');

  // 回执的标题行与提示跟着结局走
  const ok = receipt('succeeded');
  eq('roomReinitResult 做成的一句', rc.roomReinitResult(ok), '215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒');
  eq('roomReinitHeadline 做成', rc.roomReinitHeadline(ok), '上次重新初始化：11-18 15:01 完成，215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒');
  eq('roomReinitHint 做成的没有提示', rc.roomReinitHint(ok), '');
  const done = receipt('completed_at_startup', { duration_ms: undefined, startup_action: 'recompute', startup_duration_ms: 155479 });
  eq('roomReinitResult 重启后补齐：用时取补齐那一节', rc.roomReinitResult(done), '215 间房、230 块面板、重算 29 个库、重启后补齐用时 2 分 35 秒');
  eq('roomReinitHeadline 重启后补齐', rc.roomReinitHeadline(done), '上次重新初始化：中途被中断，后端重启后已补齐（11-18 15:01 完成），215 间房、230 块面板、重算 29 个库、重启后补齐用时 2 分 35 秒');
  const finishOnly = receipt('completed_at_startup', { duration_ms: undefined, startup_action: 'finish-only', startup_duration_ms: 348, libraries: 0 });
  eq('roomReinitResult 只补收尾的不写「重算 0 个库」', rc.roomReinitResult(finishOnly), '215 间房、230 块面板、逐库重算在中断前已做完、重启后补齐用时不到 1 秒');
  const failedR = receipt('failed', { stage: 'source-snapshot', error: '读文件侧房间分组失败' });
  eq('roomReinitHeadline 失败写停在哪一步', rc.roomReinitHeadline(failedR), '上次重新初始化失败（11-18 14:58 开始，停在「读取房间数据」）');
  eq('roomReinitHint 失败：清掉了没补齐', rc.roomReinitHint(failedR), '房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。');
  eq('roomReinitHint 清掉旧数据之前就停了', rc.roomReinitHint(receipt('failed', { stage: 'source-snapshot', cleared: undefined })), '这一次在清掉旧数据之前就停了，原有的房间数据没有动。');
  eq('roomReinitHint 停在清理这一步、没清成', rc.roomReinitHint(receipt('failed', { stage: 'clear', cleared: undefined })), '这一次在清掉旧数据之前就停了，原有的房间数据没有动。');
  const cut = receipt('interrupted', { stage: 'clear', duration_ms: undefined });
  eq('roomReinitHeadline 被中断的不写停在哪一步', rc.roomReinitHeadline(cut), '上次重新初始化被中断（11-18 14:58 开始）');
  eq('roomReinitHint 被中断', rc.roomReinitHint(cut), '房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。');
  const completing = Object.assign({}, cut, { startup_action: 'recompute' });
  eq('roomReinitHeadline 正在补齐', rc.roomReinitHeadline(completing), '上次重新初始化被中断（11-18 14:58 开始），后端重启后正在补齐');
  eq('roomReinitHint 正在补齐时不提示再执行一次', rc.roomReinitHint(completing), '');
  const completionFailed = Object.assign({}, completing, { startup_error: '7997 没算成', startup_duration_ms: 900 });
  eq('roomReinitHint 补齐没做成点名原因', rc.roomReinitHint(completionFailed), '后端重启后的补齐没做成：7997 没算成。房间数据还没补齐，请再执行一次「重新初始化房间模型」。');
  eq('roomReinitCompleting 没开张 / 开了张没结果 / 没做成 / 做成了', [cut, completing, completionFailed, done].map(r => rc.roomReinitCompleting(r)).join(','), 'false,true,false,false');

  // 在忙：装载中、逐库重算在飞、回执还在做、重启后补齐中
  const withR = r => Object.assign(ready(215, 230), { room_reinit: r });
  eq(
    'roomBusy 各种情形',
    [null, ready(215, 230), { room_status: 'loading' }, Object.assign(ready(215, 230), { room_edge_recompute_in_flight: true }), withR({ state: 'running' }), withR(cut), withR(completing), withR(completionFailed), withR(ok)]
      .map(b => (rc.roomBusy(b) ? '忙' : '闲')).join(''),
    '闲闲忙忙忙闲忙闲闲'
  );

  // 在飞优先于就绪
  let v = rc.roomView(Object.assign(ready(215, 230), { room_edge_recompute_in_flight: true, room_phase: 'edge-recompute', room_progress_done: 24, room_progress_total: 29 }));
  eq('roomView 逐库重算在飞：状态写着 ready 也按初始化中', v.tone + '|' + v.badge, 'busy|初始化中');
  eq('roomView 逐库重算在飞：标题带 x / y', v.headline, '初始化中 · 重算房间关系 24 / 29');
  eq('roomView 逐库重算在飞：当前阶段带单位', v.phase, '当前阶段：重算房间关系，24 / 29 个库');
  v = rc.roomView(Object.assign(ready(215, 230), { room_phase: 'mesh-warm', room_reinit: { state: 'running', stage: 'mesh-warm', started_at: '2026-11-18T15:59:28.867+08:00' } }));
  eq('roomView 回执还在进行中：模型刚装好的那一下也不显示已就绪', [v.tone, v.badge, v.headline].join('|'), 'busy|初始化中|初始化中 · 预热网格');
  eq('roomView 回执进行中的那一行', v.receipt.join('\n'), '重新初始化进行中（11-18 15:59 开始）');
  v = rc.roomView({ room_status: 'loading', room_phase: 'clear' });
  eq('roomView 清理阶段没有数', v.headline + '|' + v.phase, '初始化中 · 清理旧数据|当前阶段：清理旧数据');
  v = rc.roomView({ room_status: 'loading', room_phase: 'panel-generate', room_progress_done: 57, room_progress_total: 230 });
  eq('roomView 重新生成面板带块数', v.headline + '|' + v.phase, '初始化中 · 重新生成面板 57 / 230|当前阶段：重新生成面板，57 / 230 块');
  v = rc.roomView(withR(completing));
  eq('roomView 重启后补齐中：按初始化中、不提示', v.tone + '|' + v.badge + '|' + v.hint, 'busy|初始化中|');
  eq('roomView 重启后补齐中：回执标题', v.receipt[0], '上次重新初始化被中断（11-18 14:58 开始），后端重启后正在补齐');

  // 0 间房要说原因；读不到三个数、读不到回执（老后端）时退回原来的显示
  const rule = { room_noun: 'FRMW', panel_depth: 2, key_words: ['-ZZ'], name_rule_text: '房间号须为 1 位大写字母加 3 位数字，如 R972' };
  const zero = Object.assign(ready(0, 0), { room_funnel: { candidates: 7339, keyword_hits: 0, compliant: 0 }, room_rule: rule });
  v = rc.roomView(zero);
  eq('roomView 0 间房：不写「就绪 0 间房」', [v.tone, v.badge, v.headline].join('|'), 'off|无房间|没有符合规则的房间');
  eq(
    'roomView 0 间房：三个数和现行规则',
    v.empty.join('\n'),
    '候选 FRMW 节点 7,339 个 → 名称含关键字 0 个 → 房间号合规 0 个\n现行规则：节点类型 FRMW；名称含 -ZZ；房间号须为 1 位大写字母加 3 位数字，如 R972；面板取房间节点下第 2 层'
  );
  eq('roomFunnelText 没有规则时不写节点类型', rc.roomFunnelText({ candidates: 12, keyword_hits: 3, compliant: 0 }, undefined), '候选节点 12 个 → 名称含关键字 3 个 → 房间号合规 0 个');
  eq('roomRuleText 多个关键字', rc.roomRuleText({ room_noun: 'FRMW', panel_depth: 0, key_words: ['-RM', '-ROOM'], name_rule_text: '' }), '现行规则：节点类型 FRMW；名称含 -RM 或 -ROOM');
  v = rc.roomView(ready(0, 0));
  eq('roomView 老后端 0 间房照原样', [v.tone, v.badge, v.headline, v.counts].join('|'), 'ok|已就绪|就绪 0 间房|0 间房 · 0/0 块面板');
  eq('roomView 老后端没有说明、回执、提示', [v.empty.length, v.receipt.length, v.hint, v.phase, v.error].join('|'), '0|0|||');
  v = rc.roomView(ready(12, 40));
  eq('roomView 就绪', [v.tone, v.badge, v.headline, v.counts].join('|'), 'ok|已就绪|就绪 12 间房|12 间房 · 40/40 块面板');
  v = rc.roomView({ room_status: 'loading', room_phase: 'source-snapshot' });
  eq('roomView 老后端装载中（不报数）照原样', [v.tone, v.badge, v.headline, v.phase].join('|'), 'busy|初始化中|初始化中 · 读取房间数据|当前阶段：读取房间数据');
  v = rc.roomView({ room_status: 'degraded', room_rooms: 215, room_panels_ready: 229, room_panels_total: 230, room_problems: ['1 块面板没有网格'] });
  eq('roomView 有缺口照原样', [v.tone, v.badge, v.headline, v.error].join('|'), 'warn|有缺口|有缺口|1 块面板没有网格');
  v = rc.roomView({ room_status: 'blocked', room_error: '空间树写失败', room_problems: ['别的'] });
  eq('roomView 未通过照原样', [v.tone, v.badge, v.headline, v.error].join('|'), 'bad|未通过|未通过|空间树写失败');

  // 失败的回执：原因只说一次，带「该怎么办」
  const failedView = {
    room_status: 'blocked',
    room_error: '读文件侧房间分组失败',
    room_reinit: receipt('failed', { stage: 'source-snapshot', generate: undefined, recompute: undefined, error: '重新生成房间模型失败：读文件侧房间分组失败' })
  };
  v = rc.roomView(failedView);
  eq('roomView 失败回执：未通过', v.tone + '|' + v.badge, 'bad|未通过');
  eq('roomView 失败回执：回执那句已经含着这个原因，不重复', v.error, '');
  eq(
    'roomView 失败回执：标题、清理、原因',
    v.receipt.join('\n'),
    '上次重新初始化失败（11-18 14:58 开始，停在「读取房间数据」）\n清理：房间关系 63,632 行\n原因：重新生成房间模型失败：读文件侧房间分组失败'
  );
  eq('roomView 失败回执：红色提示', v.hintBad + '|' + v.hint, 'true|房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。');
  eq('roomView 原因不是一回事：两句都留', rc.roomView(Object.assign({}, failedView, { room_error: '空间树写失败' })).error, '空间树写失败');
  v = rc.roomView(withR(cut));
  eq('roomView 被中断：黄色提示', v.hintBad + '|' + v.hint, 'false|房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。');
  v = rc.roomView(withR(ok));
  eq(
    'roomView 做成的回执：摘要四行、没有提示',
    v.receipt.join('\n') + '|' + v.hint,
    '上次重新初始化：11-18 15:01 完成，215 间房、230 块面板、重算 29 个库、用时 2 分 41 秒\n清理：房间关系 63,632 行\n重新生成：215 间房、230 块面板\n重算：29 个库：成功 29、失败 0|'
  );

  // 卡片上真正写出来的东西
  const up = [{ name: 'backend', state: 'ok' }];
  const runningBackend = Object.assign(ready(215, 230), {
    room_edge_recompute_in_flight: true,
    room_phase: 'edge-recompute',
    room_progress_done: 2,
    room_progress_total: 29,
    room_reinit: { state: 'running', stage: 'edge-recompute', started_at: '2026-11-18T15:59:28.867+08:00', cleared: true, clear: '房间关系 63,632 行', generate: '215 间房、230 块面板' }
  });
  rc.renderRoom({ services: up, backend: runningBackend });
  eq('renderRoom 进行中：状态词与色调', el('room-badge').textContent + '|' + el('room-badge').className, '初始化中|st-pill busy');
  eq('renderRoom 进行中：标题与当前阶段', el('room-line').textContent + '|' + el('room-phase').textContent, '初始化中 · 重算房间关系 2 / 29|当前阶段：重算房间关系，2 / 29 个库');
  eq('renderRoom 进行中：回执那几行露出来', hidden('room-receipt') + '|' + el('room-receipt').textContent, 'false|重新初始化进行中（11-18 15:59 开始）\n清理：房间关系 63,632 行\n重新生成：215 间房、230 块面板');
  eq('renderRoom 进行中：没有提示、没有 0 间房说明', hidden('room-hint') + '|' + hidden('room-empty'), 'true|true');
  eq('renderRoom 进行中：别处发起的一趟在做，按钮置灰', offs['btn-room-rebuild'], '关：重新初始化正在进行，做完才能再点');
  job = { kind: 'rebuild_rooms' };
  rc.renderRoom({ services: up, backend: runningBackend });
  eq('renderRoom 进行中：本面板的任务在跑', offs['btn-room-rebuild'], '关：有任务在跑');
  job = null;
  rc.renderRoom({ services: up, backend: withR(cut) });
  eq('renderRoom 被中断：黄色提示露出来', el('room-hint').className + '|' + el('room-hint').textContent, 'room-err warn|房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。');
  eq('renderRoom 被中断：状态照健康接口、按钮可点', el('room-badge').textContent + '|' + offs['btn-room-rebuild'], '已就绪|开：');
  rc.renderRoom({ services: up, backend: failedView });
  eq('renderRoom 失败：红色提示、原因在回执里', el('room-hint').className + '|' + el('room-error').textContent + '|' + hidden('room-receipt'), 'room-err||false');
  rc.renderRoom({ services: up, backend: zero });
  eq('renderRoom 0 间房：状态词、标题、说明两行', [el('room-badge').textContent, el('room-badge').className, el('room-line').textContent, hidden('room-empty'), el('room-empty').textContent.split('\n').length].join('|'), '无房间|st-pill off|没有符合规则的房间|false|2');
  eq('renderRoom 0 间房：上一次的提示和回执收起来', hidden('room-hint') + '|' + hidden('room-receipt'), 'true|true');
  rc.renderRoom({ services: up, backend: ready(12, 40) });
  eq('renderRoom 读不到回执（老后端）：和以前一样', [el('room-badge').textContent, el('room-badge').className, el('room-line').textContent, el('room-counts').textContent, el('room-phase').textContent, el('room-error').textContent].join('|'), '已就绪|st-pill ok|就绪 12 间房|12 间房 · 40/40 块面板||');
  eq('renderRoom 读不到回执（老后端）：新加的三行都收着', ['room-empty', 'room-receipt', 'room-hint'].map(hidden).join('|'), 'true|true|true');
  rc.renderRoom({ services: [], backend: ready(12, 40) });
  eq('renderRoom 后端没在跑：按钮置灰', offs['btn-room-rebuild'], '关：后端没在跑');
  rc.renderRoom({ services: up, backend: withR(cut) });
  rc.renderRoom({ services: up, backend: {} });
  eq('renderRoom 健康接口没报房间模型', [el('room-badge').textContent, el('room-line').textContent, offs['btn-room-rebuild']].join('|'), '未知|健康接口没有房间模型状态|关：后端没有报告房间模型');
  eq('renderRoom 健康接口没报房间模型：上一次的回执和提示收起来', ['room-empty', 'room-receipt', 'room-hint'].map(hidden).join('|'), 'true|true|true');
  rc.renderRoom(null);
  eq('renderRoom 还没有状态', el('room-line').textContent + '|' + offs['btn-room-rebuild'], '还没有房间模型状态|关：');

  // 生成模型前的门禁：在忙就挡，不论 room_status 写的是什么
  const gateBusy = '房间参照模型正在初始化中，请等待完成后再生成模型';
  rc.lastStatus = { backend: withR({ state: 'running', stage: 'mesh-warm' }) };
  eq('roomGateText 回执进行中、状态写着 ready：挡', rc.roomGateText(), gateBusy);
  rc.lastStatus = { backend: { room_status: 'degraded', room_reinit: completing } };
  eq('roomGateText 重启后补齐中盖过有缺口', rc.roomGateText(), gateBusy);
  rc.lastStatus = { backend: { room_status: 'blocked', room_reinit: { state: 'running', stage: 'clear' } } };
  eq('roomGateText 回执进行中盖过未通过', rc.roomGateText(), gateBusy);
  rc.lastStatus = { backend: { room_status: 'degraded', room_reinit: cut } };
  eq('roomGateText 有缺口没勾确认', rc.roomGateText(), '房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续');
  el('room-allow-degraded').checked = true;
  eq('roomGateText 有缺口勾了确认', rc.roomGateText(), '');
  rc.lastStatus = { backend: withR(ok) };
  eq('roomGateText 就绪、回执做成：放行', rc.roomGateText(), '');
  rc.lastStatus = { backend: {} };
  eq('roomGateText 老后端没报房间状态：放行', rc.roomGateText(), '');
  rc.lastStatus = null;
  eq('roomGateText 还没有状态：放行', rc.roomGateText(), '');

  // 设计库页上的门禁跟着状态走：停在那一页等初始化做完时，状态变了页面要自己变
  rc.selectedDbnums = new Set([7997]);
  rc.dbnumRows = () => [];
  for (const name of ['syncDbnumSel', 'syncRoomGate']) vm.runInContext(grab(read('d-dbnums.js'), name), rc);
  el('room-allow-degraded').checked = false;
  const gateBlocked = '房间参照模型初始化未通过，请先执行「重新初始化房间模型」';
  const gateLook = () => [hidden('dbnum-room-gate'), el('dbnum-room-gate').classList.contains('bad'), el('dbnum-room-gate-text').textContent, hidden('room-allow-wrap'), hidden('btn-dbnum-rebuild'), offs['btn-dbnums-run']].join('|');
  rc.lastStatus = { backend: withR({ state: 'running', stage: 'mesh-warm' }) };
  rc.syncRoomGate();
  eq('syncRoomGate 回执进行中：门禁露出、不标红、没有忽略缺口的勾、两个按钮都收住', gateLook(), `false|false|${gateBusy}|true|true|关：${gateBusy}`);
  rc.lastStatus = { backend: withR(ok) };
  rc.syncRoomGate();
  eq('syncRoomGate 做完了：门禁自己收起、生成按钮恢复', gateLook(), 'true|false||true|false|开：');
  el('dbnum-room-gate-text').textContent = '没有被重写';
  rc.lastStatus = { backend: withR(ok) };
  rc.syncRoomGate();
  eq('syncRoomGate 房间这几样没变：不动页面', el('dbnum-room-gate-text').textContent, '没有被重写');
  rc.lastStatus = { backend: { room_status: 'blocked' } };
  rc.syncRoomGate();
  eq('syncRoomGate 变成未通过：标红', gateLook(), `false|true|${gateBlocked}|true|false|关：${gateBlocked}`);
  rc.lastStatus = { backend: { room_status: 'degraded' } };
  rc.syncRoomGate();
  eq('syncRoomGate 变成有缺口：给出忽略缺口的勾', [hidden('dbnum-room-gate'), el('dbnum-room-gate').classList.contains('warn'), hidden('room-allow-wrap')].join('|'), 'false|true|false');
  rc.lastStatus = null;
  rc.syncRoomGate();
  eq('syncRoomGate 没有状态了：门禁收起', gateLook(), 'true|false||true|false|开：');

  // 任务没做成时的提示：重新初始化的结果句自己是完整的一句，不再套「…没做成：」
  const roomJob = { kind: 'rebuild_rooms' };
  const failLine = '重新初始化失败：重新生成房间模型失败：读文件侧房间分组失败。房间数据已经清掉、没有补齐。处理好原因后再执行一次「重新初始化房间模型」；后端重启时也会自动补齐。';
  eq('jobFailText 重新初始化失败：直接用结果句', rc.jobFailText(roomJob, '重新初始化房间模型', failLine), failLine);
  const cutLine = '重新初始化被中断。房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再执行一次「重新初始化房间模型」。';
  eq('jobFailText 重新初始化被中断：直接用结果句', rc.jobFailText(roomJob, '重新初始化房间模型', cutLine), cutLine);
  const shortLine = '重新初始化没有做全：2 个库的房间关系没算成';
  eq('jobFailText 重新初始化没做全：直接用结果句', rc.jobFailText(roomJob, '重新初始化房间模型', shortLine), shortLine);
  eq('jobFailText 重新初始化的别的结果句：照旧套一层', rc.jobFailText(roomJob, '重新初始化房间模型', '后端 5 分钟没有动静'), '重新初始化房间模型没做成：后端 5 分钟没有动静');
  eq('jobFailText 重新初始化没有结果句', rc.jobFailText(roomJob, '重新初始化房间模型', ''), '重新初始化房间模型没做成');
  eq('jobFailText 别的任务照旧', rc.jobFailText({ kind: 'init' }, '生成模型', '重新初始化失败：不相干'), '生成模型没做成：重新初始化失败：不相干');
}

(async () => {
  for (const run of asyncCases) await run();
})().catch(e => {
  failed++;
  console.log('FAIL 异步用例出错：' + (e && e.stack ? e.stack : e));
}).then(() => {
  console.log(failed ? `== ${failed} 条不对` : '== 全部通过');
  process.exit(failed ? 1 : 0);
});
