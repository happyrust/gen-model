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
  });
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
