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
vm.runInContext(grab(read('c2-status.js'), 'backendNoDb'), ctx);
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

// ── 后端有应答、只是连不上数据库（Spec 043）：原因短语，以及该写「后端连不上数据库」的判断 ──
eq('reasonPhrase 连不上数据库', ctx.reasonPhrase({ name: 'backend', state: 'bad', pid: 12, reason_code: 'db_disconnected' }), '连不上数据库');
eq('backendNoDb 后端连不上数据库', ctx.backendNoDb({ services: [{ name: 'backend', state: 'bad', reason_code: 'db_disconnected' }] }), true);
eq('backendNoDb 别的检查没通过不算', ctx.backendNoDb({ services: [{ name: 'backend', state: 'bad', pid: 12, reason_code: 'health_failed' }] }), false);
eq('backendNoDb 没有状态', ctx.backendNoDb(null), false);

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
    upgradeOffWhy: () => '',
    Pop: { open: (_a, html) => { popHtml = html; } }
  });
  vm.runInContext(grab(read('c2-status.js'), 'openSvcMenu'), ctx);
  ctx.lastStatus = { urls, services: [{ name: 'backend', title: '后端', state: 'stopped', enabled: true, port: 8022, pid: 0 }] };
  ctx.openSvcMenu('backend', {});
  eq('openSvcMenu 有「设置…」并指向本服务', /data-pop-act="config" data-svc="backend">[^<]*<i:gear>设置…/.test(popHtml), true);
  eq('openSvcMenu「设置…」在「版本与升级…」前面', popHtml.indexOf('设置…') < popHtml.indexOf('版本与升级…'), true);
  eq('openSvcMenu 看着默认站点：「版本与升级…」能点', /role="menuitem" data-pop-act="upgrade"/.test(popHtml), true);
  // 看着默认站点以外的站点（Spec 042）：升级只对默认站点，这一项置灰并说明原因，别的项不受影响
  ctx.upgradeOffWhy = () => '升级目前只对默认站点开放';
  ctx.openSvcMenu('backend', {});
  eq('openSvcMenu 看着别的站点：「版本与升级…」置灰并说明原因，「设置…」照常',
    [/role="menuitem" aria-disabled="true" data-tip="升级目前只对默认站点开放" data-pop-act="upgrade"/.test(popHtml), /role="menuitem" data-pop-act="config"/.test(popHtml)].join('|'), 'true|true');
  ctx.upgradeOffWhy = () => '';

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
      renderRoomsConfig: () => {},
      errWhy: e => String(e && e.message)
    });
    vm.runInContext(grab(f2, 'renderConfigNameLock'), ctx);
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
      readRoomsForm: () => ({ body: {}, err: '', changed: false }),
      askConfirm: () => Promise.resolve(true),
      refreshNow: () => {}
    });
    vm.runInContext(grab(f2, 'isLocalServiceRunning'), ctx);
    // 这里的服务器不认多站点：保存前不读站点清单，请求和以前一样（多站点的用例在后面「设置页（Spec 042）」那一段）
    Object.assign(ctx, { hasSitesCap: () => false, siteRows: null, curSite: '' });
    for (const fn of ['svcWord', 'portsClashWithSites', 'sitePortsClashNow', 'saveClashNote']) vm.runInContext(grab(f2, fn), ctx);
    vm.runInContext(grab(f2, 'saveConfigOnly'), ctx);
    await ctx.saveConfigOnly();
    await tick();
    eq('saveConfigOnly 先写端口与库配置再写工程参数并跑自检', saveOrder.slice(0, 2).join(' -> '), '/v1/config/services -> /v1/config/project');
    eq('只保存成功、重新读取完以后，「已保存」的提示还在', els['cfg-msg'].className + '|' + els['cfg-msg'].textContent, 'form-msg field-msg ok|设置已保存并同步到底层配置');
    eq('只保存后的那次重新读取读完了（「正在读」已清掉）', ctx.cfgLoading, null);

    // 房间那一块并进写 services 的请求体；改了房间设置，「已保存」后面说清什么时候生效；填错了不写
    let svcBody = null;
    Object.assign(ctx, {
      api: (path, opts) => {
        if (path === '/v1/config/services') svcBody = JSON.parse(opts.body);
        return Promise.resolve(path === '/v1/config' ? cfgRes : {});
      },
      readRoomsForm: () => ({ body: { room_enabled: false }, err: '', changed: true })
    });
    await ctx.saveConfigOnly();
    await tick();
    eq('saveConfigOnly 房间开关并进 services 请求体', svcBody && svcBody.room_enabled, false);
    eq('saveConfigOnly 改了房间设置：说清什么时候生效', els['cfg-msg'].textContent, '设置已保存并同步到底层配置；房间设置在后端下次启动时生效');
    svcBody = null;
    ctx.readRoomsForm = () => ({ body: {}, err: '房间名称关键字至少要填一个（如 -RM）', changed: false });
    await ctx.saveConfigOnly();
    eq('saveConfigOnly 房间填错：报错、不写', els['cfg-msg'].textContent + '|' + svcBody, '房间名称关键字至少要填一个（如 -RM）|null');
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
    for (const fn of ['svcWord', 'validateProjectAndPorts']) vm.runInContext(grab(f2, fn), ctx);
    const validProj = { e3d_root: 'D:/AVEVA', name: 'AMS', dir: 'AMS_SUB', code: '1516', mdb: 'ALL', e3d_version: 'e3d31' };
    const validSvcs = { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100, database_host: '10.0.0.8', database_user: 'dom\\svc', database_password: 'P@ss\\word"2026!' };
    eq('validateProjectAndPorts 允许含反斜杠与双引号的数据库口令', ctx.validateProjectAndPorts(validProj, validSvcs, true, null), '');
    eq('validateProjectAndPorts 拒绝含控制字符的数据库口令', /控制字符/.test(ctx.validateProjectAndPorts(validProj, Object.assign({}, validSvcs, { database_password: 'bad\npass' }), true, null)), true);

    // 端口那几句：英文的服务名（rs-server）和汉字之间空一格（句首只空后面），和表单上的标签「rs-server 端口」一样；汉字的名字照旧贴着写
    const portSay = (o, guard) => ctx.validateProjectAndPorts(validProj, Object.assign({}, validSvcs, o), true, guard || null);
    eq('validateProjectAndPorts 端口不在 1 到 65535：rs-server 后面空一格', portSay({ rs_server: 0 }), 'rs-server 端口必须是 1 到 65535 之间的整数');
    eq('validateProjectAndPorts 端口不在 1 到 65535：汉字的名字贴着写', portSay({ backend: 70000 }), '后端端口必须是 1 到 65535 之间的整数');
    eq('validateProjectAndPorts 两个服务同一个端口：rs-server 在句中，两边都空', portSay({ rs_server: 8009 }), '数据库端口与 rs-server 端口不能重复（8009）');
    eq('validateProjectAndPorts 两个服务同一个端口：rs-server 在句首，只空后面', portSay({ frontend: 9098 }), 'rs-server 端口与前端端口不能重复（9098）');
    eq('validateProjectAndPorts 两个服务同一个端口：都是汉字的名字', portSay({ backend: 8009 }), '数据库端口与后端端口不能重复（8009）');
    eq('validateProjectAndPorts 在保护名单里：rs-server', portSay({}, { protect_ports: [9098] }), 'rs-server 端口 9098 在保护名单 protect_ports 中，不能使用');
    eq('validateProjectAndPorts 在保护名单里：汉字的名字', portSay({}, { protect_ports: [3100] }), '前端端口 3100 在保护名单 protect_ports 中，不能使用');

    // 设置页「房间」一块：关键字与房间规则校验、请求体构造、下面那行说明
    for (const fn of ['roomKeywordsParse', 'roomKeywordsError', 'roomNounError', 'roomPanelDepthError', 'roomNameRuleError', 'roomsUpdate', 'roomsConfigNote']) vm.runInContext(grab(f2, fn), ctx);
    eq('roomKeywordsParse 逗号分号空白都算分隔、去空去重', JSON.stringify(ctx.roomKeywordsParse(' -RM，ROOM; -RM  房间 ')), '["-RM","ROOM","房间"]');
    eq('roomKeywordsError 合规是空串', ctx.roomKeywordsError(['-RM', '房间']), '');
    eq('roomKeywordsError 一个不填 / 太长 / 带引号 / 带反斜杠', [[], ['x'.repeat(33)], ['a"b'], ['a\\b']].map(w => ctx.roomKeywordsError(w) ? '错' : '对').join(''), '错错错错');
    eq('roomNounError 合法与非法节点类型', ['', 'FRMW', 'sbfr', 'BAD-NOUN'].map(v => ctx.roomNounError(v) ? '错' : '对').join(''), '对对对错');
    eq('roomPanelDepthError 合法与非法面板层数', ['', '1', '2', '8', '0', '9', '1.5'].map(v => ctx.roomPanelDepthError(v) ? '错' : '对').join(''), '对对对对错错错');
    eq('roomNameRuleError 合法与非法正则', ['', '^[A-Z]\\d{3}$', '[unclosed'].map(v => ctx.roomNameRuleError(v) ? '错' : '对').join(''), '对对错');
    const loadedRooms = { enabled: true, key_words: ['-RM'] };
    const pickBody = r => JSON.stringify({ body: r.body, err: r.err, changed: r.changed });
    eq('roomsUpdate 没改：开关照写、关键字不写', pickBody(ctx.roomsUpdate(loadedRooms, true, ['-RM'])), '{"body":{"room_enabled":true},"err":"","changed":false}');
    eq('roomsUpdate 关掉房间', pickBody(ctx.roomsUpdate(loadedRooms, false, ['-RM'])), '{"body":{"room_enabled":false},"err":"","changed":true}');
    eq('roomsUpdate 改了关键字', pickBody(ctx.roomsUpdate(loadedRooms, true, ['-RM', 'ROOM'])), '{"body":{"room_enabled":true,"room_key_words":["-RM","ROOM"]},"err":"","changed":true}');
    eq('roomsUpdate 开着却清空关键字：报错、什么都不写', pickBody(ctx.roomsUpdate(loadedRooms, true, [])), '{"body":{},"err":"房间名称关键字至少要填一个（如 -RM）","changed":false}');
    eq('roomsUpdate 关着清空关键字：关键字不写、不算错', pickBody(ctx.roomsUpdate(loadedRooms, false, [])), '{"body":{"room_enabled":false},"err":"","changed":true}');
    eq('roomsUpdate 本来就不知道关键字、也没填：不算错', pickBody(ctx.roomsUpdate({ enabled: true, key_words: [] }, true, [])), '{"body":{"room_enabled":true},"err":"","changed":false}');
    const customUpd = ctx.roomsUpdate(loadedRooms, true, ['-R-'], { room_noun: 'sbfr', panel_depth: '1', extract_rule: '-R-(.+)$', name_rule: '^[A-Z0-9]+·\\d+$' });
    eq('roomsUpdate 携带自定义房间规则与提取正则', JSON.stringify(customUpd.apiBody), '{"enabled":true,"key_words":["-R-"],"room_noun":"SBFR","panel_depth":1,"extract_rule":"-R-(.+)$","name_rule":"^[A-Z0-9]+·\\\\d+$"}');
    eq('roomsUpdate 携带自定义房间规则 changed=true', customUpd.changed, true);
    eq('b-body.html 房间页与设置页均提供两种预设模式按钮', /applyRoomRulePreset\('std_rm', 'rm'\)/.test(body) && /applyRoomRulePreset\('dash_r_code', 'rm'\)/.test(body) && /applyRoomRulePreset\('std_rm', 'cfg'\)/.test(body) && /applyRoomRulePreset\('dash_r_code', 'cfg'\)/.test(body), true);
    eq('roomsConfigNote 关着', ctx.roomsConfigNote(false, null), '关掉后后端不建房间模型、不算房间归属，房间清单为空；点「保存房间规则」即可生效。');
    eq('roomsConfigNote 开着、后端报了现行规则', ctx.roomsConfigNote(true, { room_noun: 'FRMW', key_words: ['-RM'], name_rule_text: '房间号形如 R972', panel_depth: 2 }), '后端当前生效：节点类型 FRMW；房间号形如 R972；面板取房间节点下第 2 层。修改房间规则无需重新部署，保存后点「保存并重新初始化房间模型」即可按新规则重建。');
    eq('roomsConfigNote 开着、后端没报', ctx.roomsConfigNote(true, null), '修改房间规则无需重新部署，保存后点「保存并重新初始化房间模型」即可按新规则重建。');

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
    for (const fn of ['splitCleanServiceVersion', 'compactServiceBuildTag', 'sameServiceVersion', 'normalizeServiceVersionCell', 'describeCandidateComparison', 'renderServiceVersionCell']) {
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

    // rs-server 0.2 起运行中只报两段，磁盘上的版本标记是三段
    const rs02Vm = ctx.normalizeServiceVersionCell(
      { name: 'rs_server', title: 'rs-server', pid: 43332, state: 'ok', version: 'rs-server 0.2' },
      { installed: { exists: true, version: '0.2.0', build_id: '', short_sha: '5e01d6c1', bytes: Math.round(41.2 * 1048576) } }
    );
    eq('rs_server 运行中 0.2 对磁盘 0.2.0 算同一版：不报待重启，主版本显示 0.2.0', [rs02Vm.restartNeeded, rs02Vm.main, rs02Vm.sub].join(' | '), 'false | 0.2.0 | #5e01d6c1 · 41.2 MB');
    const rs03Vm = ctx.normalizeServiceVersionCell(
      { name: 'rs_server', title: 'rs-server', pid: 43332, state: 'ok', version: 'rs-server 0.2' },
      { installed: { exists: true, version: '0.3.0', short_sha: '5e01d6c1', bytes: Math.round(41.2 * 1048576) } }
    );
    eq('rs_server 磁盘换成 0.3.0 仍报待重启', rs03Vm.restartNeeded && /磁盘 0\.3\.0/.test(rs03Vm.sub), true);
    eq('sameServiceVersion 只对纯数字版本按共有段数比',
      [['0.2', '0.2.0'], ['0.2.0', '0.2.1'], ['0.2', '0.2.0-rc.1'], ['7a07673-dirty', '7a07673-dirty']].map(([a, b]) => ctx.sameServiceVersion(a, b)).join(','),
      'true,false,false,true');

    ctx.TextDecoder = TextDecoder;
    const latin1 = s => Uint8Array.from(Buffer.from(s, 'latin1'));
    const markerState = { rsMarkerVer: '', rsVer: '' };
    ctx.extractExeMetaFromChunk('rs_server', latin1('\0\0rs-server-version=0.2'), markerState);
    eq('extractExeMetaFromChunk 标记在块尾被截断时不认', markerState.rsMarkerVer, '');
    ctx.extractExeMetaFromChunk('rs_server', latin1('\0rs-server-version=0.2.0\0\0'), markerState);
    eq('extractExeMetaFromChunk 认出 rs-server-version=0.2.0', markerState.rsMarkerVer, '0.2.0');
    asyncCases.push(async () => {
      if (typeof ctx.sleep !== 'function') ctx.sleep = () => Promise.resolve();
      const CHUNK = 2 * 1024 * 1024;
      const bytes = new Uint8Array(CHUNK + 64);
      bytes.set(latin1('rs-server-version=0.2.0\0'), CHUNK - 8);
      const blob = new Blob([bytes]);
      const file = { name: 'rs-server.exe', size: blob.size, lastModified: 0, slice: (a, b) => blob.slice(a, b) };
      const got = await ctx.analyzeLocalSingleFile('rs_server', file, null);
      eq('analyzeLocalSingleFile 标记跨 2 MB 分块也认出来', got.version + ' | ' + got.build_id, '0.2.0 | null');
    });

    const commitState = { rsMarkerVer: '', rsCommit: '', rsVer: '' };
    ctx.extractExeMetaFromChunk('rs_server', latin1('\0rs-server-version=0.2.1\0rs-server-commit=40555b1\0'), commitState);
    eq('extractExeMetaFromChunk 认出 rs-server-commit=40555b1', commitState.rsMarkerVer + ' | ' + commitState.rsCommit, '0.2.1 | 40555b1');
    eq('extractExeMetaFromChunk 不认空的、截断的、大写的、带别的后缀的提交号',
      ['\0rs-server-commit=\0', '\0rs-server-commit=cf373', '\0rs-server-commit=CF373FC\0', '\0rs-server-commit=cf373fc-wip\0'].map(s => {
        const st = { rsMarkerVer: '', rsCommit: '', rsVer: '' };
        ctx.extractExeMetaFromChunk('rs_server', latin1(s), st);
        return st.rsCommit;
      }).join(','),
      ',,,');
    // 前两条的字节照抄 AMS 那两份 0.1.49 后端（e61bc35e、6dda1df9）
    eq('extractExeMetaFromChunk 后端构建号不挑形状：build.rs 缺省、旧发版脚本的 +release.、旧补丁脚本的 +patch.、隔 NUL 的',
      [
        'dbnum_consistencymodel_scope_regen0.1.49+g8df956e00cee.1795086598.dirtye3d_model_build_id0.1.0@gee984ad3ccf2',
        'dbnum_consistencymodel_scope_regen0.1.49+release.20261119105018.g8df956e00cee.dirtye3d_model_build_id0.1.0@gee984ad3ccf2',
        'model_scope_regen0.1.48+patch.20261118093000e3d_model_build_id',
        '(built 2026-11-13 12:00:00 +08:00)\x000.1.45+g2222222.200\x00e3d_model_build_id',
        'model_scope_regen0.1.49e3d_model_build_id'
      ].map(s => {
        const st = { beVer: '', beBuildId: '', beBuiltAt: '' };
        ctx.extractExeMetaFromChunk('backend', latin1(s), st);
        return st.beVer + ' ' + st.beBuildId;
      }).join(' | '),
      '0.1.49 0.1.49+g8df956e00cee.1795086598.dirty | 0.1.49 0.1.49+release.20261119105018.g8df956e00cee.dirty | 0.1.48 0.1.48+patch.20261118093000 | 0.1.45 0.1.45+g2222222.200 |  ');
    eq('compactServiceBuildTag 旧发版脚本的 +release. 也收成提交号，+patch. 没有提交号照原样',
      ['0.1.49+release.20261119105018.g8df956e00cee.dirty', '0.1.49+release.20261119105018.g8df956e00cee', '0.1.48+patch.20261118093000']
        .map(b => ctx.compactServiceBuildTag(b, b.split('+')[0])).join(' | '),
      'g8df956e·dirty | g8df956e | patch.20261118093000');
    asyncCases.push(async () => {
      const CHUNK = 2 * 1024 * 1024;
      const bytes = new Uint8Array(CHUNK + 64);
      bytes.set(latin1('rs-server-version=0.2.1\0rs-server-commit=40555b1-dirty\0'), CHUNK - 30);
      const blob = new Blob([bytes]);
      const file = { name: 'rs-server.exe', size: blob.size, lastModified: Date.UTC(2026, 10, 19, 7, 5, 9), slice: (a, b) => blob.slice(a, b) };
      const got = await ctx.analyzeLocalSingleFile('rs_server', file, null);
      eq('analyzeLocalSingleFile 提交号标记跨分块也认出，构建一栏给 rs-server <提交号>', got.version + ' | ' + got.build_id, '0.2.1 | rs-server 40555b1-dirty');
      eq('analyzeLocalSingleFile 本地文件时间留带时区的 ISO，显示时再换成本地时间', got.modified_at, '2026-11-19T07:05:09.000Z');
    });

    // 升级弹窗：「构建 / Commit」没有构建号时给提交号，两栏时间都换成本地时间；
    // 线上版本一格跟着状态轮询重画（回滚刚做完那一拍服务还没起来）。
    {
      const up = vm.createContext({ fmtDateTime: s => '本地(' + s + ')' });
      const upOpen = read('g-upgrade-open.js');
      for (const fn of ['artifactBuildText', 'artifactTimeText', 'runStateSig', 'syncUpgradeModalRunState']) vm.runInContext(grab(upOpen, fn), up);
      eq('artifactBuildText 构建号优先，没有给提交号，都没有给 --',
        [{ build_id: 'rs-server 40555b1', commit: '40555b1' }, { build_id: null, commit: '40555b1' }, { build_id: '' }, null].map(a => up.artifactBuildText(a)).join(' | '),
        'rs-server 40555b1 | 40555b1 | -- | --');
      eq('artifactTimeText 编译时间优先，都过 fmtDateTime',
        [{ built_at: '2026-11-19T07:00:00Z', modified_at: 'x' }, { modified_at: '2026-11-19T07:05:09.000Z' }, {}, null].map(a => up.artifactTimeText(a)).join(' | '),
        '本地(2026-11-19T07:00:00Z) | 本地(2026-11-19T07:05:09.000Z) | -- | --');

      let hidden = false;
      Object.assign(up, { upgradeRunSig: '', upgradeModalSvc: 'rs_server', redraws: 0, byId: () => ({ classList: { contains: c => c === 'hidden' && hidden } }) });
      vm.runInContext('function renderUpgradeModal() { redraws++; upgradeRunSig = runStateSig(lastStatus.services.find(x => x.name === upgradeModalSvc)); }', up);
      const poll = (state, pid, version) => {
        up.lastStatus = { services: [{ name: 'rs_server', state, pid, version }] };
        up.syncUpgradeModalRunState();
        return up.redraws;
      };
      up.lastStatus = { services: [{ name: 'rs_server', state: 'stopped', pid: 0, version: '' }] };
      up.renderUpgradeModal();
      const seen = [
        poll('stopped', 0, ''),
        poll('ok', 4242, 'rs-server 0.2'),
        poll('ok', 4242, 'rs-server 0.2'),
        (hidden = true, poll('stopped', 0, '')),
        (hidden = false, up.upgradeModalSvc = 'release', poll('ok', 1, 'x'))
      ];
      eq('syncUpgradeModalRunState 服务起来了重画一次；状态没变、弹窗关着、整包页签都不重画', seen.join(','), '1,2,2,2,2');
    }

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

    // 默认站点以外的站点（Spec 042）：服务行不给版本信息和对比，这一格只有状态里报的运行版本，没有点了去升级的东西
    const plainCell = ctx.renderServiceVersionCell(
      { name: 'backend', title: '后端', pid: 70336, state: 'ok', version: '0.1.46' },
      null, null, null, { down: false, cs: 'ok' }, null
    );
    eq('不给版本信息和对比（看着别的站点）：只写运行版本，没有升级、回滚、对比的标签', /<span class="ver-main"[^>]*>0\.1\.46<\/span>/.test(plainCell) && !/data-up=|ver-badge|ver-up-btn/.test(plainCell), true);
    eq('c2-status.js 的服务行在别的站点上这样画版本格',
      /const c6 = upgradeOffWhy\(\)\s*\? renderServiceVersionCell\(s, null, null, null, ctx, null\)\s*: renderServiceVersionCell\(s, svcVersions\[s\.name\]/.test(c2Src), true);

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
  v = rc.roomView({ room_status: 'disabled', room_error: '本站点关了房间（DbOption.toml 里 room_enabled = false）' });
  eq('roomView 站点关了房间：灰色「已关闭」，写出原因', [v.tone, v.badge, v.headline, v.error].join('|'), 'off|已关闭|已关闭|本站点关了房间（DbOption.toml 里 room_enabled = false）');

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
  rc.renderRoom({ services: up, backend: { room_status: 'disabled', room_error: '本站点关了房间' } });
  eq('renderRoom 站点关了房间：原因灰字、按钮置灰并说去哪儿打开', [el('room-badge').className, el('room-error').className, el('room-error').textContent, offs['btn-room-rebuild']].join('|'), 'st-pill off|room-err off|本站点关了房间|关：房间已关闭，在「设置 → 后端 → 房间」里可以打开');
  rc.renderRoom({ services: up, backend: { room_status: 'unsupported', room_error: 'project_hd/project_hh feature is absent' } });
  eq('renderRoom 后端不支持房间：按钮置灰', offs['btn-room-rebuild'], '关：这个后端不支持房间计算');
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
  for (const name of ['isDesignDb', 'syncDbnumSel', 'syncRoomGate']) vm.runInContext(grab(read('d-dbnums.js'), name), rc);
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
  rc.lastStatus = { backend: { room_status: 'disabled', room_error: '本站点关了房间' } };
  rc.syncRoomGate();
  eq('syncRoomGate 站点关了房间：不挡生成、说明改成不算房间', [hidden('dbnum-room-gate'), offs['btn-dbnums-run'], el('dbnum-room-note').textContent].join('|'), 'true|开：|本站点没有启用房间计算，生成模型时不算房间关系。');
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

// ── 「房间」页（d2-rooms.js，Spec 038）：整份文件载进来。纯函数直接测；取数、过期与自动重读用假的请求和假的页面元素测 ──
{
  // 答复的样例就是协议夹具里那一份（和 Rust 那边的测试同一份）：5 间房，含同号不同库、没有名称、库号读不出、构件数读不出
  const sample = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'deploy-dash-proto', 'tests', 'fixtures', 'rooms.json'), 'utf8'));
  const els = {};
  // 表里的行是分批写的：innerHTML 和 insertAdjacentHTML 都落在 html 上
  const mkEl = () => {
    const e = { textContent: '', html: '', value: '', checked: false, disabled: false, hidden: false, off: false, children: [], querySelectorAll: () => [], insertAdjacentHTML: (where, more) => { e.html += more; } };
    Object.defineProperty(e, 'innerHTML', { get: () => e.html, set: v => { e.html = v; } });
    return e;
  };
  const el = id => els[id] || (els[id] = mkEl());
  const timers = [];  // 排在后面的活（分批补画）：用例自己一个个放行
  const asked = [];   // 发出去的请求（路径）
  let waiting = [];   // 每次请求的把手：什么时候回、回什么由用例定
  const rp = vm.createContext({
    byId: el,
    setText: (id, text) => { el(id).textContent = text; },
    setHtml: (id, html) => { el(id).html = html; },
    setHidden: (id, hide) => { el(id).hidden = !!hide; },
    setOff: (id, off) => { el(id).off = !!off; },
    setTip: () => {},
    requestAnimationFrame: fn => fn(),
    setTimeout: fn => { timers.push(fn); return timers.length; },
    window: { innerHeight: 900 },
    api: (url, opts, base) => new Promise((resolve, reject) => { asked.push(url); waiting.push({ base, resolve, reject }); }),
    lastStatus: null,
    agentInfo: null,
    activeBase: '',
    switchEpoch: 0,
    curView: 'rooms',
    location: { host: '10.0.0.5:8600' }
  });
  const core = read('c1-core.js');
  const oneLine = (src, name) => {
    const line = src.split('\n').find(l => l.startsWith('function ' + name + '('));
    if (!line) throw new Error('源码里没找到函数 ' + name);
    return line;
  };
  for (const name of ['esc', 'icon']) vm.runInContext(grab(core, name), rp);
  for (const name of ['pad2', 'fmtClock', 'hostOf']) vm.runInContext(oneLine(core, name), rp);
  for (const name of ['roomReinitCompleting', 'roomBusy', 'roomNum', 'roomFunnelText', 'roomRuleText']) vm.runInContext(grab(read('c2-status.js'), name), rp);
  vm.runInContext(grab(read('c3-actions.js'), 'errWhy'), rp);
  vm.runInContext(read('d2-rooms.js'), rp);
  const S = code => vm.runInContext(code, rp);   // 读写页面状态（顶层的 const 不挂在上下文对象上）

  const raw = (refno, room_num, name, dbnum, panel_count, member_count) => ({ refno, room_num, name, dbnum, panel_count, member_count });
  const nums = list => list.map(r => r.room_num).join(' ');
  const refs = list => list.map(r => r.refno).join(' ');
  const cond = (term, libs, onlyEmpty) => ({ term, libs: new Set(libs || []), onlyEmpty: !!onlyEmpty });
  const rows = rp.roomsRows(sample.rooms);
  const clock = rp.fmtClock(Date.parse(sample.at));

  // 搜索：房间号 / 名称 / 编号 / 库号的子串，不分大小写，空词全中
  eq('房间搜索 房间号，不分大小写', refs(rp.roomsFilter(rows, cond('r101'))), '24381_100 24382_100');
  eq('房间搜索 名称的子串', refs(rp.roomsFilter(rows, cond('rm01-r10'))), '24381_100 24382_100 24381_355');
  eq('房间搜索 编号的子串', refs(rp.roomsFilter(rows, cond('24382'))), '24382_100');
  eq('房间搜索 库号', refs(rp.roomsFilter(rows, cond('8000'))), '24382_100');
  eq('房间搜索 空词和只有空白都全中', rp.roomsFilter(rows, cond('')).length + '|' + rp.roomsFilter(rows, cond('   ')).length, '5|5');
  eq('房间搜索 两头的空白不算', refs(rp.roomsFilter(rows, cond('  24382 '))), '24382_100');
  eq('房间搜索 对不上的词一行不剩', rp.roomsFilter(rows, cond('zzz')).length, 0);
  eq('房间搜索 读不出库号的行不会被「未知」「null」搜中', rp.roomsFilter(rows, cond('未知')).length + '|' + rp.roomsFilter(rows, cond('null')).length, '0|0');

  // 按库筛（多选、「未知」一项）、只看无构件、三样叠加
  eq('按库筛 一个库', refs(rp.roomsFilter(rows, cond('', ['7997']))), '24381_100 24381_230 24381_410');
  eq('按库筛 多选，含「未知」一项', refs(rp.roomsFilter(rows, cond('', ['8000', '?']))), '24382_100 24381_355');
  eq('按库筛 一项不选就是不筛', rp.roomsFilter(rows, cond('', [])).length, 5);
  eq('只看无构件 只留构件数是 0 的，读不出的不算', refs(rp.roomsFilter(rows, cond('', [], true))), '24381_230');
  eq('三样叠加 搜索 + 按库', refs(rp.roomsFilter(rows, cond('r10', ['7997']))), '24381_100 24381_230');
  eq('三样叠加 搜索 + 按库 + 只看无构件', refs(rp.roomsFilter(rows, cond('r10', ['7997'], true))), '24381_230');

  // 房间号自然序（plan.md D7）：两个前端自己测试里的那组例子
  const web = rp.roomsRows([raw('24381_35580', 'R432', '/1RX-RM04-R432', 7997, 4, 10), raw('24381_1407', 'R143', '/1RX-RM01-R143', 7997, 6, 3), raw('24381_9', 'R43', null, 7997, 1, 0), raw('24381_5062', 'L505', '/1LR-RM05-L505', 7997, 2, 5)]);
  eq('房间号自然序 plant3d-web 那组例子：R43 < R143 < R432，字母段字典序', nums(rp.roomsSort(web, 'num', false)), 'L505 R43 R143 R432');
  const desk = rp.roomsRows([raw('1_200', 'R432', '泵房', 1, 1, 1), raw('1_100', 'R101', '控制室', 1, 1, 1), raw('1_300', 'R43', null, 1, 1, 1)]);
  eq('房间号自然序 plant-ui 那组例子', nums(rp.roomsSort(desk, 'num', false)), 'R43 R101 R432');
  eq('房间号自然序 R2 < R10，字母不分大小写', nums(rp.roomsSort(rp.roomsRows([raw('a', 'r10', '', 1, 1, 1), raw('b', 'R2', '', 1, 1, 1), raw('c', 'R1', '', 1, 1, 1), raw('d', 'r3', '', 1, 1, 1)]), 'num', false)), 'R1 R2 r3 r10');
  eq('房间号自然序 同号按名称、再按编号，没有名称的在前', refs(rp.roomsSort(rp.roomsRows([raw('b', 'R101', '/2RX', 1, 1, 1), raw('c', 'R101', '/1RX', 1, 1, 1), raw('a', 'R101', '/1RX', 1, 1, 1), raw('z', 'r101', null, 1, 1, 1)]), 'num', false)), 'z a c b');
  const natural = ['A1', 'A2', 'A10', 'B1', 'L505', 'R2', 'R10', 'R43', 'R101', 'R143', 'R432', 'R1000'];
  const shuffled = [natural.slice().reverse(), natural.slice(5).concat(natural.slice(0, 5)), [7, 2, 11, 0, 9, 4, 6, 1, 10, 3, 8, 5].map(i => natural[i])];
  const mk = order => rp.roomsRows(order.map(n => raw('x_' + n, n, '/' + n, 1, 1, 1)));
  eq('房间号自然序 后端给的次序打乱了也排得回来', shuffled.map(o => nums(rp.roomsSort(mk(o), 'num', false))).join('|'), [natural, natural, natural].map(o => o.join(' ')).join('|'));
  eq('房间清单 收到时行的次序不动（还是后端给的次序），名次记在行上', nums(mk(shuffled[2])) + '|' + mk(shuffled[0]).map(r => r.rank).join(' '), shuffled[2].join(' ') + '|11 10 9 8 7 6 5 4 3 2 1 0');

  // 四种排序正反：读不出的恒在最后，相等的按自然序名次（恒为正向）
  eq('排序 房间号正向', refs(rp.roomsSort(rows, 'num', false)), '24381_410 24381_355 24381_100 24382_100 24381_230');
  eq('排序 房间号反向', refs(rp.roomsSort(rows, 'num', true)), '24381_230 24382_100 24381_100 24381_355 24381_410');
  eq('排序 所在库正向：读不出库号的在最后，同库按房间号', refs(rp.roomsSort(rows, 'lib', false)), '24381_410 24381_100 24381_230 24382_100 24381_355');
  eq('排序 所在库反向：读不出的仍在最后，同库仍按房间号正向', refs(rp.roomsSort(rows, 'lib', true)), '24382_100 24381_410 24381_100 24381_230 24381_355');
  eq('排序 面板数正向', refs(rp.roomsSort(rows, 'panels', false)), '24381_410 24381_355 24381_230 24382_100 24381_100');
  eq('排序 面板数反向', refs(rp.roomsSort(rows, 'panels', true)), '24381_100 24382_100 24381_230 24381_355 24381_410');
  eq('排序 构件数正向：读不出的在最后', refs(rp.roomsSort(rows, 'members', false)), '24381_230 24381_355 24382_100 24381_100 24381_410');
  eq('排序 构件数反向：读不出的仍在最后', refs(rp.roomsSort(rows, 'members', true)), '24381_100 24382_100 24381_355 24381_230 24381_410');
  const tie = rp.roomsRows([raw('t3', 'R30', '', 2, 5, 9), raw('t1', 'R10', '', 2, 5, 9), raw('t2', 'R20', '', 1, 5, 9), raw('t4', 'R5', '', 1, 7, null)]);
  eq('排序 相等的按房间号自然序，反向时这一段也不倒', ['panels', 'members'].map(k => refs(rp.roomsSort(tie, k, false)) + '|' + refs(rp.roomsSort(tie, k, true))).join(' ; '), 't1 t2 t3 t4|t4 t1 t2 t3 ; t1 t2 t3 t4|t1 t2 t3 t4');
  eq('排序 不改动原来的数组', refs(rows), '24381_100 24382_100 24381_230 24381_355 24381_410');

  // 摘要、库选项、构件数一格
  const sum = rp.roomsSummary(rows);
  eq('摘要 四个数（共 / 有构件 / 无构件 / 未知）', [sum.n, sum.has, sum.none, sum.unknown].join(' '), '5 3 1 1');
  eq('摘要 一句话', rp.roomsSummaryText(sum, '10:15:42'), '共 5 间 · 有构件 3 间 · 无构件 1 间 · 构件数未知 1 间 · 读取于 10:15:42');
  eq('摘要 没有读不出的就不写那一段', rp.roomsSummaryText({ n: 215, has: 173, none: 42, unknown: 0 }, '10:15:42'), '共 215 间 · 有构件 173 间 · 无构件 42 间 · 读取于 10:15:42');
  eq('摘要 一间都读不出时不写「有构件 0 间 · 无构件 0 间」', rp.roomsSummaryText({ n: 3, has: 0, none: 0, unknown: 3 }, '10:15:42'), '共 3 间 · 构件数未知 3 间 · 读取于 10:15:42');
  eq('摘要 0 间房', rp.roomsSummaryText({ n: 0, has: 0, none: 0, unknown: 0 }, '10:15:42'), '共 0 间 · 读取于 10:15:42');
  const opt = list => list.map(o => `${o.key}:${o.label}:${o.n}`).join(' ');
  eq('库选项 去重、带间数、「未知」在最后', opt(rp.roomsLibOptions(rows)), '7997:7997:3 8000:8000:1 ?:未知:1');
  eq('库选项 按库号的数值升序（不是按字面）', opt(rp.roomsLibOptions(rp.roomsRows([raw('a', 'R1', '', 12000, 1, 1), raw('b', 'R2', '', null, 1, 1), raw('c', 'R3', '', 900, 1, 1), raw('d', 'R4', '', 7997, 1, 1), raw('e', 'R5', '', 900, 1, 1)]))), '900:900:2 7997:7997:1 12000:12000:1 ?:未知:1');
  eq('库选项 清单是空的就没有选项', rp.roomsLibOptions([]).length, 0);
  eq('构件数一格 数 / 0 / 读不出 / 没数出来 / 后端不给', [rp.roomsCountCell(rows[0], 'ready'), rp.roomsCountCell(rows[2], 'ready'), rp.roomsCountCell(rows[4], 'ready'), rp.roomsCountCell(rows[4], 'failed'), rp.roomsCountCell(rows[0], 'unsupported')].join(' '), '482 0 未知 未知 —');
  const odd = rp.roomsRows([{ refno: 'q_1', room_num: 'R9', name: null, dbnum: null, panel_count: 3, member_count: 1.5 }, { refno: 'q_2', room_num: 'R8', panel_count: 0, member_count: -1 }, { refno: 'q_3', room_num: 'R7', name: 'x', dbnum: '7997', panel_count: 2, member_count: '12' }]);
  eq('房间行 读不出的库号、构件数是 null，不拿 0 顶', odd.map(r => `${r.name}|${r.dbnum}|${r.member_count}`).join(' ; '), '|null|null ; |null|null ; x|null|null');

  // 答复的规整
  const got = rp.roomsNorm(sample, 111);
  eq('清单答复 规整后的几样', [got.state, got.counts, got.owed.join('+'), got.rows.length, got.generation.slice(0, 8), got.at === Date.parse(sample.at)].join(' '), 'ok ready 8000 5 5c1d0e7a true');
  const later = rp.roomsNorm({ state: 'something_new', reason: '新的原因', rooms: sample.rooms, counts: 'ready', owed_dbnums: [1] }, 111);
  eq('清单答复 不认识的 state 记成 other，不带清单，时刻用网页收到的时刻', [later.state, later.reason, later.rows.length, later.counts, later.owed, later.at].join(' '), 'other 新的原因 0 unknown  111');
  const downRes = rp.roomsNorm({ state: 'backend_down', reason: '后端没有运行', at: null, rooms: [], counts: 'unknown', owed_dbnums: null }, 222);
  eq('清单答复 读不出时没有清单、欠账是「不知道」', [downRes.state, downRes.rows.length, downRes.owed, downRes.at].join(' '), 'backend_down 0  222');
  eq('清单答复 不认识的 counts 当 unknown', rp.roomsNorm(Object.assign({}, sample, { counts: 'later' }), 1).counts, 'unknown');
  eq('清单答复 欠账是 null 就照实记成「不知道」，不当成「没有」', rp.roomsNorm(Object.assign({}, sample, { owed_dbnums: null }), 1).owed, null);

  // 说明文字（plan.md 设计 §6 的表逐行）
  const note = (kase, why) => { const n = rp.roomsNote(kase, why || ''); return n ? [n.tone, n.text, n.more.join('/'), n.retry].join('|') : 'null'; };
  eq('说明 后端没有运行', note('down'), '|后端没有运行，读不到房间清单||false');
  eq('说明 一趟重新初始化在跑', note('reinit'), '|正在重新初始化，完成后自动更新||false');
  eq('说明 其它初始化中，带后端给的原因', note('init', '正在预热 230 块面板的网格'), '|房间模型正在初始化，完成后自动更新|正在预热 230 块面板的网格|false');
  eq('说明 初始化中，原因就是主句的前半句时不重复写', note('init', '房间模型正在初始化'), '|房间模型正在初始化，完成后自动更新||false');
  eq('说明 未通过，带原因', note('blocked', '重新生成房间模型失败：读文件侧房间分组失败'), 'bad|房间模型初始化未通过|重新生成房间模型失败：读文件侧房间分组失败|false');
  eq('说明 不支持房间计算，带原因', note('unsupported', '这种部署形态不提供房间模型'), 'warn|这个后端不支持房间计算|这种部署形态不提供房间模型|false');
  eq('说明 房间计算没有启用，带原因', note('disabled', '房间模型没有启用'), 'warn|这个后端没有启用房间计算|房间模型没有启用|false');
  eq('说明 读取出错，给「重试」', note('error', '连不上后端') + ' ; ' + note('error'), 'bad|读取出错：连不上后端||true ; bad|读取出错||true');
  eq('说明 后端太旧', note('backend_too_old', '后端版本较旧，没有房间清单接口'), '|这个版本的后端不提供房间清单||false');
  eq('说明 面板服务太旧', note('agent_old'), '|那台服务器上的面板服务版本较旧，不提供房间清单||false');
  eq('说明 数据来源不提供，带原因', note('not_provided', '远程连接不提供房间清单'), '|当前数据来源不提供房间清单|远程连接不提供房间清单|false');
  eq('说明 不认识的结果：读不到房间清单 + 原因', note('other', '新的原因') + ' ; ' + note('other'), 'bad|读不到房间清单：新的原因||true ; bad|读不到房间清单||true');
  eq('说明 有清单 / 还没读：没有这一条', note('ok') + ' ' + note('none'), 'null null');

  // 旧清单留不留、过期判定
  eq('旧清单 读取出错 / 请求没成 / 不认识的结果 / 后端没有运行 / 初始化中：留', ['error', 'fetch', 'other', 'backend_down', 'initializing'].map(s => rp.roomsKeepOld(s)).join(' '), 'true true true true true');
  eq('旧清单 未通过 / 不支持 / 没启用 / 后端太旧 / 面板服务太旧 / 数据来源不提供：不留', ['blocked', 'unsupported', 'disabled', 'backend_too_old', 'agent_old', 'not_provided'].map(s => rp.roomsKeepOld(s)).join(' '), 'false false false false false false');
  eq('过期判定 两个代号都有又不一样才算', [rp.roomsStale('a', 'b'), rp.roomsStale('a', 'a'), rp.roomsStale('', 'b'), rp.roomsStale('a', '')].join(' '), 'true false false false');

  // 当前状态的摘要、这一页此刻是哪种情形
  const svcs = up => [{ name: 'database', state: 'ok', pid: 11 }, { name: 'backend', state: up ? 'ok' : 'stopped', pid: up ? 4242 : 0 }];
  const stat = (b, up) => ({ services: svcs(up !== false), backend: b });
  const liveOf = st => { const l = rp.roomsLive(st); return [l.known, l.up, l.busy, l.reinit, l.gen].join(' '); };
  eq('当前状态 还没有状态', liveOf(null), 'false false false false ');
  eq('当前状态 就绪', liveOf(stat({ room_status: 'ready', room_generation: 'g1' })), 'true true false false g1');
  eq('当前状态 后端没在跑', liveOf(stat(null, false)), 'true false false false ');
  eq('当前状态 进程在、检查还没通过也算在跑（和面板服务同一个判据）', liveOf({ services: [{ name: 'backend', state: 'waiting', pid: 4242 }], backend: null }), 'true true false false ');
  eq('当前状态 装载中', liveOf(stat({ room_status: 'loading' })), 'true true true false ');
  eq('当前状态 一趟重新初始化在跑', liveOf(stat({ room_status: 'ready', room_generation: 'g1', room_reinit: { state: 'running', stage: 'clear' } })), 'true true true true g1');
  eq('当前状态 后端重启后在补齐', liveOf(stat({ room_status: 'ready', room_reinit: { state: 'interrupted', startup_action: 'full' } })), 'true true true true ');
  const calm = stat({ room_status: 'ready', room_generation: sample.generation });
  const kaseOf = (last, st) => { const c = rp.roomsCase(last, rp.roomsLive(st)); return c.kase + (c.reason ? '(' + c.reason + ')' : ''); };
  eq('情形 还没读 / 有清单', kaseOf(null, calm) + ' ' + kaseOf({ state: 'ok', reason: '' }, calm), 'none ok');
  eq('情形 状态说后端没在跑：不管上次读到什么', kaseOf({ state: 'ok', reason: '' }, stat(null, false)) + ' ' + kaseOf({ state: 'blocked', reason: 'x' }, stat(null, false)), 'down down');
  eq('情形 状态说在重新初始化：盖过上次读到的清单', kaseOf({ state: 'ok', reason: '' }, stat({ room_status: 'ready', room_reinit: { state: 'running' } })), 'reinit');
  eq('情形 状态说在装载：原因只在上次读到的也是初始化中时带上', kaseOf({ state: 'initializing', reason: '在读房间数据' }, stat({ room_status: 'loading' })) + ' ' + kaseOf({ state: 'error', reason: '连不上后端' }, stat({ room_status: 'loading' })), 'init(在读房间数据) init');
  eq('情形 没有状态时照上次读到的', ['backend_down', 'initializing', 'fetch', 'blocked', 'other'].map(s => kaseOf({ state: s, reason: 'r' }, null)).join(' '), 'down init(r) error(r) blocked(r) other(r)');
  eq('情形 面板服务太旧盖过别的', kaseOf({ state: 'agent_old', reason: '' }, stat(null, false)), 'agent_old');

  // 整页画成什么样（roomsView）
  const list = rp.roomsNorm(sample, 0);
  const page = more => Object.assign({ list, last: { state: 'ok', reason: '' }, loading: false, libs: new Set(), onlyEmpty: false, sort: 'num', desc: false }, more || {});
  const view = (s, term, st) => rp.roomsView(s, term || '', rp.roomsLive(st === undefined ? calm : st), rp.roomsEmptyWhy(st === undefined ? calm : st));
  const said = x => x.notes.map(n => [n.tone, n.text].concat(n.more).join('|') + (n.retry ? '|重试' : '')).join(' ; ');
  const owedNote = 'warn|有 1 个库的房间归属还没重算，下面的构件数可能不全|库号 8000';
  let v = view(page());
  eq('房间页 就绪：行按房间号排、摘要、欠账提示，不标过期、不写「匹配」', [v.kase, refs(v.rows), v.summary, said(v), v.stale, v.table, v.match].join(' # '), `ok # 24381_410 24381_355 24381_100 24382_100 24381_230 # 共 5 间 · 有构件 3 间 · 无构件 1 间 · 构件数未知 1 间 · 读取于 ${clock} # ${owedNote} # false # true # `);
  v = view(page(), 'r101');
  eq('房间页 搜索：收窄并写「匹配 x / N 间」', refs(v.rows) + ' # ' + v.match, '24381_100 24382_100 # 匹配 2 / 5 间');
  v = view(page(), 'zzz');
  eq('房间页 搜索后一行不剩：表还在（里面写「没有符合的房间」）', [v.rows.length, v.table, v.match].join(' # '), '0 # true # 匹配 0 / 5 间');
  v = view(page({ libs: new Set(['7997']), onlyEmpty: true }));
  eq('房间页 按库 + 只看无构件', refs(v.rows) + ' # ' + v.match, '24381_230 # 匹配 1 / 5 间');
  v = view(page({ libs: new Set(['9999']) }));
  eq('房间页 选中的库不在这份清单里：不算数', [v.rows.length, v.match, v.libs.size].join(' # '), '5 #  # 0');
  v = view(page({ sort: 'members', desc: true }));
  eq('房间页 按构件数反向', refs(v.rows), '24381_100 24382_100 24381_355 24381_230 24381_410');

  // 后端不给构件数（FR-041）：两项功能停用，其余照常
  const noCounts = rp.roomsNorm(Object.assign({}, sample, { counts: 'unsupported', counts_reason: '后端版本较旧，不提供构件数', owed_dbnums: null, rooms: sample.rooms.map(r => Object.assign({}, r, { member_count: null })) }), 0);
  v = view(page({ list: noCounts, onlyEmpty: true, sort: 'members', desc: true }));
  eq('后端不给构件数 「只看无构件」不算数、按构件数排序退回按房间号，清单照常', [v.countsOff, v.onlyEmpty, v.sort, v.desc, refs(v.rows), v.match, said(v), v.summary].join(' # '), `true # false # num # false # 24381_410 24381_355 24381_100 24382_100 24381_230 #  #  # 共 5 间 · 构件数未知 5 间 · 读取于 ${clock}`);
  v = view(page({ list: noCounts, sort: 'lib', desc: true }), '7997');
  eq('后端不给构件数 搜索、按库排序照常，构件数一格写「—」', [refs(v.rows), v.match, rp.roomsCountCell(v.rows[0], v.counts)].join(' # '), '24381_410 24381_100 24381_230 # 匹配 3 / 5 间 # —');

  // 跟着清单走的说明：构件数没数出来、欠账、有缺口
  const unknownAll = sample.rooms.map(r => Object.assign({}, r, { member_count: null }));
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { counts: 'failed', counts_reason: '这次数构件数时出错', owed_dbnums: [], rooms: unknownAll }), 0) }));
  eq('构件数没数出来：说明区写原因，那一格写「未知」', said(v) + ' # ' + rp.roomsCountCell(v.rows[0], v.counts), 'warn|构件数未知：这次数构件数时出错 # 未知');
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { counts: 'unknown', counts_reason: '', owed_dbnums: [], rooms: unknownAll }), 0) }));
  eq('构件数未知又没给原因', said(v), 'warn|这次没有读出构件数');
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { owed_dbnums: null }), 0) }));
  eq('欠账读不出来', said(v), 'warn|这次没读出哪些库还欠着重算，构件数是否齐全不确定');
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { owed_dbnums: [8000, 7997] }), 0) }));
  eq('欠账 库号升序列出', said(v), 'warn|有 2 个库的房间归属还没重算，下面的构件数可能不全|库号 7997、8000');
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { owed_dbnums: [] }), 0) }));
  eq('没有欠账：没有这一条', said(v), '');
  v = view(page({ list: rp.roomsNorm(Object.assign({}, sample, { reason: '3 块面板没有网格', owed_dbnums: [] }), 0) }));
  eq('房间模型有缺口：清单照常，带上后端给的那句', said(v) + ' # ' + v.rows.length, 'warn|房间模型有缺口|3 块面板没有网格 # 5');

  // 0 间房、旧清单、过期
  const zero = rp.roomsNorm(Object.assign({}, sample, { rooms: [], owed_dbnums: [] }), 0);
  const zeroSt = stat({ room_status: 'ready', room_rooms: 0, room_generation: sample.generation, room_funnel: { candidates: 7339, keyword_hits: 0, compliant: 0 }, room_rule: { room_noun: 'FRMW', key_words: ['-RM'], name_rule_text: '房间号是名称里 -RM 之后的一段', panel_depth: 1 } });
  v = view(page({ list: zero }), '', zeroSt);
  eq('0 间房：写「没有符合规则的房间」和三个数、现行规则，不画空表', [said(v), v.table, v.summary].join(' # '), `|没有符合规则的房间|候选 FRMW 节点 7,339 个 → 名称含关键字 0 个 → 房间号合规 0 个|现行规则：节点类型 FRMW；名称含 -RM；房间号是名称里 -RM 之后的一段；面板取房间节点下第 1 层 # false # 共 0 间 · 读取于 ${clock}`);
  v = view(page({ list: zero }));
  eq('0 间房：状态里没有三个数就只写那一句', said(v), '|没有符合规则的房间');
  v = view(page({ last: { state: 'fetch', reason: '连不上 10.0.0.5:8600' } }));
  eq('读取出错：旧清单留着并写明读取时间，给「重试」，不标过期', [said(v), v.rows.length, v.stale].join(' # '), `bad|读取出错：连不上 10.0.0.5:8600|下面是 ${clock} 读到的清单|重试 ; ${owedNote} # 5 # false`);
  v = view(page(), '', stat({ room_status: 'ready', room_generation: sample.generation, room_reinit: { state: 'running', stage: 'clear' } }));
  eq('重新初始化在跑：那句话，旧清单留着并标「已过期」', [v.kase, said(v), v.stale, v.rows.length].join(' # '), `reinit # |正在重新初始化，完成后自动更新|下面是 ${clock} 读到的清单 ; ${owedNote} # true # 5`);
  v = view(page({ last: { state: 'initializing', reason: '正在读取房间数据' } }), '', stat({ room_status: 'loading' }));
  eq('其它初始化中：带后端给的原因，旧清单标「已过期」', [v.kase, said(v), v.stale].join(' # '), `init # |房间模型正在初始化，完成后自动更新|正在读取房间数据|下面是 ${clock} 读到的清单 ; ${owedNote} # true`);
  v = view(page(), '', stat(null, false));
  eq('后端没有运行：那句话，旧清单留着（不标过期）', [v.kase, said(v), v.stale, v.rows.length].join(' # '), `down # |后端没有运行，读不到房间清单|下面是 ${clock} 读到的清单 ; ${owedNote} # false # 5`);
  v = view(page({ list: zero }), '', stat({ room_status: 'ready', room_generation: sample.generation, room_reinit: { state: 'running', stage: 'clear' } }));
  eq('重新初始化在跑、手里那份是 0 间：下面没有表，不写「下面是…读到的清单」，读取时间在摘要里', [v.kase, said(v), v.stale, v.table, v.summary].join(' # '), `reinit # |正在重新初始化，完成后自动更新 # true # false # 共 0 间 · 读取于 ${clock}`);
  v = view(page(), '', stat({ room_status: 'ready', room_generation: 'another-generation' }));
  eq('房间模型换代了：清单标「已过期」', v.kase + ' # ' + v.stale, 'ok # true');
  v = view(page(), '', stat({ room_status: 'ready' }));
  eq('状态里没有代号（老后端）：不比，不标过期', v.stale, false);
  v = view(page({ list: null, last: { state: 'blocked', reason: '重新生成房间模型失败' } }));
  eq('未通过：只写原因，没有清单、没有表', [said(v), v.table, v.summary, v.rows.length].join(' # '), 'bad|房间模型初始化未通过|重新生成房间模型失败 # false #  # 0');
  v = view(page({ list: null, last: null, loading: true }), '', null);
  eq('头一次在读：写「正在读取…」', said(v) + ' # ' + v.summary, '|正在读取… # 正在读取…');
  v = view(page({ loading: true }));
  eq('有清单时再读：清单还在，摘要后面写「正在读取…」', v.rows.length + ' # ' + v.summary.endsWith(' · 正在读取…'), '5 # true');
  v = view(page({ list: null, last: null }), '', null);
  eq('还没读过：什么都不写', [said(v), v.table, v.summary].join(' # '), ' # false # ');
  const four = [
    view(page({ list: null, last: { state: 'backend_down', reason: '后端没有运行' } }), '', stat(null, false)),
    view(page({ list: null, last: { state: 'initializing', reason: '房间模型正在初始化' } }), '', stat({ room_status: 'loading' })),
    view(page({ list: null, last: { state: 'blocked', reason: '房间模型没有通过' } }), '', stat({ room_status: 'blocked' })),
    view(page({ list: zero }), '', zeroSt)
  ];
  eq('SC-005 后端停止 / 初始化中 / 未通过 / 0 间房：四句各是各的', four.map(x => x.notes[0].text).join(' # '), '后端没有运行，读不到房间清单 # 房间模型正在初始化，完成后自动更新 # 房间模型初始化未通过 # 没有符合规则的房间');
  eq('SC-005 四句都不空、两两不同，四种情形都不画空表', [four.every(x => !!x.notes[0].text), new Set(four.map(x => x.notes[0].text)).size, four.every(x => !x.table)].join(' '), 'true 4 true');

  // 画出来的标记
  eq('房间行 名称为空、库号读不出写「—」', rp.roomsRowHtml(rows[2], 'ready').includes('<td><span class="cell-muted">—</span></td>') + '|' + rp.roomsRowHtml(rows[3], 'ready').includes('<td class="cell-mono"><span class="cell-muted">—</span></td>'), 'true|true');
  eq('房间行 构件数读不出写「未知」、是 0 就写 0', /class="num cell-muted">未知<\/td><\/tr>$/.test(rp.roomsRowHtml(rows[4], 'ready')) + '|' + /<td class="num">0<\/td><\/tr>$/.test(rp.roomsRowHtml(rows[2], 'ready')), 'true|true');
  eq('房间行 文字要转义', rp.roomsRowHtml(rp.roomsRows([raw('1_<i>', 'R<1>', 'a&b', 1, 1, 1)])[0], 'ready').includes('R&lt;1&gt; ↗</button></td><td>a&amp;b</td><td class="cell-mono cell-muted">1_&lt;i&gt;</td>'), true);
  const noteHtml = rp.roomsNoteHtml({ tone: 'bad', text: '读取出错：<x>', more: ['下面是 10:15:42 读到的清单'], retry: true });
  eq('说明区的一条 色调、转义、「重试」、另起一行的话', [noteHtml.startsWith('<div class="rooms-note bad"><div>读取出错：&lt;x&gt; <button type="button" class="link-btn" onclick="loadRooms(true)">重试</button></div>'), noteHtml.endsWith('<div class="rooms-note-sub">下面是 10:15:42 读到的清单</div></div>')].join('|'), 'true|true');
  const markup = read('b-body.html');
  eq('房间页 构件数的口径写在页面上（列头的注）', markup.includes('按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径'), true);
  eq('房间页 页签排在「设计库」后面', /data-view="dbnums"[^\n]*\n\s*<button class="seg-btn" data-view="rooms" onclick="switchView\('rooms'\)">房间<\/button>/.test(markup), true);
  eq('房间卡片 房间数那一段是按钮，点了到「房间」页', /<button[^>]*id="room-counts"[^>]*onclick="switchView\('rooms'\)"/.test(markup), true);

  // 5000 行的计时守护（#465：先热身、单次尖峰重测取最小，CI 忙机抖动带仅告警，量级退化仍硬红）
  const isCiEnv = !!(process.env.CI || process.env.GITHUB_ACTIONS);
  function judgeTimingBudget(measureOnce, opts) {
    const budgetMs = opts.budgetMs;
    const hardLimitMs = opts.hardLimitMs;
    const retries = opts.retries || 3;
    const ci = !!opts.ci;
    let best = Infinity;
    for (let attempt = 0; attempt < retries; attempt++) {
      const elapsed = measureOnce(attempt);
      if (elapsed < best) best = elapsed;
      if (best <= budgetMs) return { outcome: 'ok', bestMs: best };
    }
    if (ci && best <= hardLimitMs) return { outcome: 'warn', bestMs: best };
    return { outcome: 'fail', bestMs: best };
  }
  eq('计时守护 单次尖峰重测通过', judgeTimingBudget((i) => [339, 18, 15][i], { budgetMs: 200, hardLimitMs: 1000, retries: 3, ci: false }).outcome, 'ok');
  eq('计时守护 CI 忙机抖动带仅告警不阻断', judgeTimingBudget((i) => [339, 310, 290][i], { budgetMs: 200, hardLimitMs: 1000, retries: 3, ci: true }).outcome, 'warn');
  eq('计时守护 CI 慢一个量级仍判失败', judgeTimingBudget((i) => [1500, 1420, 1480][i], { budgetMs: 200, hardLimitMs: 1000, retries: 3, ci: true }).outcome, 'fail');
  eq('计时守护 本机持续超预算判失败', judgeTimingBudget((i) => [339, 310, 290][i], { budgetMs: 200, hardLimitMs: 1000, retries: 3, ci: false }).outcome, 'fail');

  const big = [];
  for (let i = 0; i < 5000; i++) big.push(raw('9' + (i % 7) + '_' + i, 'R' + ((i * 7919) % 5000), i % 9 ? '/BLD-' + (i % 40) + '-RM' + i : null, i % 11 ? 7000 + (i % 29) : null, i % 5, i % 13 ? i % 300 : null));
  let bigList = null;
  const rankVerdict = judgeTimingBudget(() => {
    const t0 = performance.now();
    bigList = rp.roomsNorm(Object.assign({}, sample, { rooms: big }), 0);
    return performance.now() - t0;
  }, { budgetMs: 1000, hardLimitMs: 5000, retries: 3, ci: isCiEnv });
  // 预热一次，避免 V8 首次 JIT/GC 尖峰落入首条样本
  view(page({ list: bigList, sort: 'num', desc: false, libs: new Set(), onlyEmpty: false }), '');
  let all5000Ok = true;
  let worst = 0;
  let worstOutcome = 'ok';
  for (const key of ['num', 'lib', 'panels', 'members']) {
    for (const desc of [false, true]) {
      for (const term of ['', 'r12', 'bld-7', '70']) {
        const verdict = judgeTimingBudget(() => {
          const t0 = performance.now();
          const x = view(page({ list: bigList, sort: key, desc, libs: new Set(key === 'lib' ? ['7001', '7002', '?'] : []), onlyEmpty: key === 'members' && desc }), term);
          const elapsed = performance.now() - t0;
          if (!term && key === 'num' && !desc && x.rows.length !== 5000) all5000Ok = false;
          return elapsed;
        }, { budgetMs: 200, hardLimitMs: 1000, retries: 3, ci: isCiEnv });
        if (verdict.bestMs > worst) worst = verdict.bestMs;
        if (verdict.outcome === 'fail') worstOutcome = 'fail';
        else if (verdict.outcome === 'warn' && worstOutcome === 'ok') worstOutcome = 'warn';
      }
    }
  }
  function emitCiTimingWarn(label, bestMs, budgetMs, hardLimitMs) {
    const line = 'WARN ' + label + ' CI 忙机抖动：最优 ' + Math.round(bestMs) + ' 毫秒（预算 ' + budgetMs + ' 毫秒，硬上限 ' + hardLimitMs + ' 毫秒）';
    console.log(line);
    if (process.env.GITHUB_STEP_SUMMARY) {
      try { fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, '- ' + line + '\n', 'utf8'); } catch (_) {}
    }
  }
  eq('5000 行 空条件筛选返回全部 5000 条', all5000Ok, true);
  if (worstOutcome === 'warn') emitCiTimingWarn('5000 行 筛选加排序（整页算一遍）', worst, 200, 1000);
  eq('5000 行 筛选加排序（整页算一遍）最慢的一次不超过 200 毫秒', worstOutcome !== 'fail' ? '没超' : Math.round(worst) + ' 毫秒', '没超');
  if (rankVerdict.outcome === 'warn') emitCiTimingWarn('5000 行 收到清单时规整并排名次', rankVerdict.bestMs, 1000, 5000);
  eq('5000 行 收到清单时规整并排名次不超过 1000 毫秒', rankVerdict.outcome !== 'fail' ? '没超' : Math.round(rankVerdict.bestMs) + ' 毫秒', '没超');

  // 取数：进页读一次、刷新带 fresh、出错留旧清单、老面板服务的两条路、401、切换服务器不串
  asyncCases.push(async () => {
    const trs = () => (el('rooms-body').html.match(/<tr>/g) || []).length;
    const notesText = () => el('rooms-notes').html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    const req = () => waiting[waiting.length - 1];   // 最近发出的那次请求
    const ok = async (r, res) => { r.resolve(res); await tick(); };
    const no = async (r, err) => { r.reject(err); await tick(); };
    const httpErr = n => Object.assign(new Error('HTTP ' + n), { status: n });

    rp.enterRooms();
    eq('loadRooms 进页：发一次请求、不带 fresh，页面先写「正在读取…」', [asked.join(' '), el('rooms-summary').textContent, notesText()].join('|'), '/v1/rooms|正在读取…|正在读取…');
    await ok(req(), sample);
    eq('loadRooms 读成：5 行、摘要、欠账提示，表露出来', [trs(), el('rooms-summary').textContent, notesText(), el('rooms-table').hidden].join('|'), `5|共 5 间 · 有构件 3 间 · 无构件 1 间 · 构件数未知 1 间 · 读取于 ${clock}|有 1 个库的房间归属还没重算，下面的构件数可能不全 库号 8000|false`);
    eq('loadRooms 读成：表上方写着构件数的口径', el('rooms-count-note').hidden, false);
    el('rooms-filter').value = 'zzz';
    rp.renderRooms();
    eq('搜索后没有行：表里写「没有符合的房间」，旁边写「匹配 0 / 5 间」', [el('rooms-body').html.includes('没有符合的房间'), el('rooms-match').textContent].join('|'), 'true|匹配 0 / 5 间');
    el('rooms-filter').value = '';

    rp.loadRooms(true);
    eq('loadRooms 刷新：带 fresh=1；读的时候旧清单还在，摘要后面写「正在读取…」', [asked[1], trs(), el('rooms-summary').textContent.endsWith(' · 正在读取…')].join('|'), '/v1/rooms?fresh=1|5|true');
    await no(req(), httpErr(500));
    eq('loadRooms 读取出错：写原因、给「重试」，旧清单留着并写明读取时间', [notesText().startsWith(`读取出错：服务器返回 HTTP 500 重试 下面是 ${clock} 读到的清单`), el('rooms-notes').html.includes('onclick="loadRooms(true)"'), trs()].join('|'), 'true|true|5');
    rp.loadRooms(true);
    await no(req(), new TypeError('Failed to fetch'));
    eq('loadRooms 连不上面板服务：照实写，旧清单还在', notesText().startsWith('读取出错：连不上 10.0.0.5:8600 重试') + '|' + trs(), 'true|5');

    rp.loadRooms(true);
    await ok(req(), Object.assign({}, sample, { counts: 'unsupported', counts_reason: '后端版本较旧，不提供构件数', owed_dbnums: null, rooms: unknownAll }));
    S('roomsSt.onlyEmpty = true; roomsSt.sort = "members"; roomsSt.desc = true');
    rp.renderRooms();
    eq('后端不给构件数：列头旁的说明露出，两项功能停用，行照常、按房间号排，构件数一列全是「—」', [el('rooms-counts-off').hidden, el('rooms-only-empty').disabled, el('rooms-only-empty').checked, el('rooms-sort-members').off, el('rooms-body').html.match(/2438\d_\d+/g).join(' '), (el('rooms-body').html.match(/>—<\/td><\/tr>/g) || []).length].join('|'), 'false|true|false|true|24381_410 24381_355 24381_100 24382_100 24381_230|5');
    eq('后端不给构件数：表上方不写构件数的口径（没有数可说）', el('rooms-count-note').hidden, true);
    S('roomsSt.onlyEmpty = false; roomsSt.sort = "num"; roomsSt.desc = false');

    rp.loadRooms(true);
    await ok(req(), { schema: 1, state: 'blocked', reason: '重新生成房间模型失败', rooms: [], counts: 'unknown', owed_dbnums: null, at: sample.at });
    eq('loadRooms 未通过：只写原因，旧清单不留、表收起来、表里没有行', [notesText(), el('rooms-table').hidden, el('rooms-body').html, el('rooms-summary').textContent].join('|'), '房间模型初始化未通过 重新生成房间模型失败|true||');
    rp.loadRooms(true);
    await ok(req(), { schema: 1, state: 'backend_too_old', reason: '后端版本较旧，没有房间清单接口', rooms: [] });
    eq('loadRooms 后端没有房间清单接口', notesText(), '这个版本的后端不提供房间清单');

    rp.loadRooms(false);
    await no(req(), httpErr(404));
    eq('loadRooms 老的面板服务没有这个端点（404）', notesText(), '那台服务器上的面板服务版本较旧，不提供房间清单');
    rp.resetRooms();
    rp.agentInfo = { schema: 1, caps: ['status.long_poll', 'dbnums'] };
    let before = asked.length;
    rp.loadRooms(false);
    eq('loadRooms 能力表里没有 rooms：不发请求，直接写那句话', (asked.length - before) + '|' + notesText(), '0|那台服务器上的面板服务版本较旧，不提供房间清单');
    rp.agentInfo = { schema: 1, caps: ['dbnums', 'rooms'] };
    rp.resetRooms();
    rp.loadRooms(false);
    await no(req(), httpErr(401));
    eq('loadRooms 401：这一页不改口（令牌的事由现有逻辑管）', [S('roomsSt.last'), S('roomsSt.loading'), notesText()].join('|'), '|false|');

    rp.loadRooms(false);
    const first = req();
    rp.loadRooms(true);
    const second = req();
    await ok(second, Object.assign({}, sample, { rooms: sample.rooms.slice(0, 3) }));
    await ok(first, sample);
    eq('loadRooms 连着发两次：只认后发的那次，先发的晚到也不盖', trs(), 3);
    rp.loadRooms(true);
    await ok(req(), { schema: 1, state: 'something_new', reason: '新的原因', rooms: [] });
    eq('loadRooms 不认识的结果：读不到房间清单 + 原因 + 重试，旧清单留着', notesText().startsWith('读不到房间清单：新的原因 重试 下面是') + '|' + trs(), 'true|3');
    rp.loadRooms(true);
    await ok(req(), Object.assign({}, sample, { rooms: [{ refno: 'x_1' }, null] }));
    eq('loadRooms 答复读不懂：照实写，不卡在「正在读取」', notesText().startsWith('读取出错：面板服务的答复读不懂 重试') + '|' + S('roomsSt.loading'), 'true|false');

    // 切换服务器（FR-034、SC-006）：请求没回来就切了，上一台的结果丢掉
    rp.loadRooms(false);
    const stale = req();
    S('roomsSt.libs.add("7997"); roomsSt.onlyEmpty = true; roomsSt.sort = "members"; roomsSt.desc = true');
    rp.switchEpoch++;
    rp.activeBase = 'http://10.0.0.9:8600';
    rp.resetRooms();
    eq('resetRooms 清单、按库筛选、只看无构件清掉，页面上没有上一台的行，排序留着', [S('roomsSt.list'), S('roomsSt.last'), S('roomsSt.libs.size'), S('roomsSt.onlyEmpty'), trs(), el('rooms-summary').textContent, S('roomsSt.sort'), S('roomsSt.desc')].join('|'), '||0|false|0||members|true');
    S('roomsSt.sort = "num"; roomsSt.desc = false');
    rp.loadRooms(false);
    const current = req();
    await ok(stale, sample);
    eq('切换服务器 上一台的答复晚到：丢掉，页面上没有它的行，这一台的读取还在等', [trs(), S('roomsSt.list'), S('roomsSt.loading')].join('|'), '0||true');
    await ok(current, Object.assign({}, sample, { rooms: sample.rooms.slice(0, 2), owed_dbnums: [] }));
    eq('切换服务器 这一台的答复：照常显示，请求发给的是这一台', trs() + '|' + current.base, '2|http://10.0.0.9:8600');
  });

  // 过期与自动重读（syncRoomsView）：喂一串状态，看什么时候读、读几次
  asyncCases.push(async () => {
    const trs = () => (el('rooms-body').html.match(/<tr>/g) || []).length;
    const notesText = () => el('rooms-notes').html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    const req = () => waiting[waiting.length - 1];
    const ok = async (r, res) => { r.resolve(res); await tick(); };
    const no = async (r, err) => { r.reject(err); await tick(); };
    const gen = (g, rooms) => Object.assign({}, sample, { generation: g }, rooms ? { rooms } : {});
    const idleAt = g => ({ room_status: 'ready', room_generation: g });
    const running = g => ({ room_status: 'ready', room_generation: g, room_reinit: { state: 'running', stage: 'mesh-warm' } });
    const push = (b, up) => { rp.lastStatus = b === undefined ? null : stat(b, up); rp.syncRoomsView(); };   // 喂一次状态；不给就是「状态没了」
    rp.switchEpoch++;
    rp.activeBase = '';
    rp.lastStatus = null;
    rp.resetRooms();
    asked.length = 0;
    waiting = [];

    rp.curView = 'overview';
    push(idleAt('g1'));
    eq('syncRoomsView 还没读过这一页：状态来了不读、也不记标记', asked.length + '|' + S('roomsSt.want'), '0|false');
    rp.curView = 'rooms';
    rp.enterRooms();
    await ok(req(), gen('g1'));
    eq('syncRoomsView 进页读到的代号和状态一致：就读这一次（不带 fresh），不标过期', [asked.join(' '), el('rooms-stale').hidden].join('|'), '/v1/rooms|true');
    el('rooms-summary').textContent = '没有被重写';
    push(idleAt('g1'));
    eq('syncRoomsView 和这一页有关的几样没变：不读、不动页面', asked.length + '|' + el('rooms-summary').textContent, '1|没有被重写');

    push(running('g1'));
    eq('syncRoomsView 一趟重新初始化在跑：不读，写「完成后自动更新」，旧清单留着并标「已过期」', [asked.length, notesText().startsWith(`正在重新初始化，完成后自动更新 下面是 ${clock} 读到的清单`), el('rooms-stale').hidden, trs()].join('|'), '1|true|false|5');
    push(running('g2'));
    eq('syncRoomsView 在忙期间代号变了也不读', asked.length, 1);
    push(idleAt('g2'));
    eq('syncRoomsView 忙转闲：读一次，要新的（fresh=1）', asked.length + '|' + asked[1], '2|/v1/rooms?fresh=1');
    await ok(req(), gen('g2', sample.rooms.slice(0, 4)));
    eq('syncRoomsView 读回来代号对上了：不再读，过期标记收起，行换成新的', [asked.length, el('rooms-stale').hidden, trs()].join('|'), '2|true|4');

    push(idleAt('g3'));
    eq('syncRoomsView 换代了（没看到忙的那一段）：标「已过期」并读一次', asked.length + '|' + el('rooms-stale').hidden, '3|false');
    await ok(req(), gen('g2'));
    eq('syncRoomsView 读回来代号还不等：不再自动读（不打转），过期标记留着', asked.length + '|' + el('rooms-stale').hidden, '3|false');
    push(Object.assign(idleAt('g3'), { room_funnel: { candidates: 1, keyword_hits: 1, compliant: 1 } }));
    push(idleAt('g3'));
    eq('syncRoomsView 同一个代号只自动读一次：状态再变也不读', asked.length, 3);
    push(idleAt('g4'));
    eq('syncRoomsView 代号又变了：再读一次', asked.length, 4);
    await ok(req(), gen('g4'));

    rp.curView = 'overview';
    push(running('g4'));
    push(idleAt('g5'));
    eq('syncRoomsView 不在这一页：不读，只记「该重读」', asked.length + '|' + S('roomsSt.want'), '4|true');
    rp.curView = 'rooms';
    rp.enterRooms();
    eq('syncRoomsView 进页：读一份新的（fresh=1），标记放下', asked[4] + '|' + S('roomsSt.want'), '/v1/rooms?fresh=1|false');
    await ok(req(), gen('g5'));

    push(null, false);
    eq('syncRoomsView 后端停了：不读，写「后端没有运行」，旧清单留着、不标过期', [asked.length, notesText().startsWith(`后端没有运行，读不到房间清单 下面是 ${clock} 读到的清单`), el('rooms-stale').hidden, trs()].join('|'), '5|true|true|5');
    push({ room_status: 'loading' });
    eq('syncRoomsView 后端起来了、房间模型在装载：不读，写「房间模型正在初始化」', asked.length + '|' + notesText().startsWith('房间模型正在初始化，完成后自动更新 下面是'), '5|true');
    push(idleAt('g5'));
    eq('syncRoomsView 装载完（代号没变）：也读一次', asked.length, 6);
    await ok(req(), gen('g5'));
    push();
    eq('syncRoomsView 状态没了：不读，照上次读到的显示', asked.length + '|' + trs(), '6|5');

    rp.loadRooms(true);
    await ok(req(), { schema: 1, state: 'backend_down', reason: '后端没有运行', rooms: [], counts: 'unknown', owed_dbnums: null, at: null });
    eq('读到「后端没有运行」：旧清单留着', notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + trs(), 'true|5');
    push(idleAt('g6'));
    eq('syncRoomsView 上次读到「后端没有运行」，状态说它起来了：读一次', asked.length, 8);
    await ok(req(), gen('g6'));
    rp.loadRooms(true);
    await no(req(), new TypeError('Failed to fetch'));
    push(idleAt('g6'));
    eq('syncRoomsView 读取出错之后状态没变：不自动重试，等手动「重试」', asked.length + '|' + notesText().startsWith('读取出错：连不上 10.0.0.5:8600 重试'), '9|true');
    rp.loadRooms(true);
    await ok(req(), gen('g6'));

    // 自动重读发出去还没回来就切了服务器：结果被丢，新服务器上不串、也不多读
    push(idleAt('g7'));
    const late = req();
    rp.switchEpoch++;
    rp.activeBase = 'http://10.0.0.9:8600';
    rp.lastStatus = null;
    rp.resetRooms();
    rp.loadRooms(false);
    const mine = req();
    await ok(late, gen('g7'));
    eq('切换服务器 自动重读的答复晚到：丢掉', [asked.length, trs(), S('roomsSt.list')].join('|'), '12|0|');
    push(idleAt('other-1'));
    eq('切换服务器 新服务器的状态来了、进页那次还在读：不另发', asked.length, 12);
    await ok(mine, gen('other-1', sample.rooms.slice(0, 1)));
    eq('切换服务器 新服务器的清单：一行，不标过期，没有多读', [trs(), el('rooms-stale').hidden, asked.length].join('|'), '1|true|12');

    rp.lastStatus = null;
    rp.resetRooms();
    rp.loadRooms(false);
    await no(req(), Object.assign(new Error('需要目标服务器访问令牌 (401)'), { status: 401 }));
    push(idleAt('other-1'));
    eq('syncRoomsView 进页那次停在 401：状态通了补读一次（不带 fresh）', asked.length + '|' + asked[13], '14|/v1/rooms');
    await ok(req(), gen('other-1'));
    eq('syncRoomsView 补读回来：照常显示', trs(), 5);

    // 上千行分批画：头一批 300 行立刻写进去，其余每批 400 行排在后面补；补到一半又要画别的，旧的那一轮自己停下
    eq('分批画 几行的清单一次写完，不排后面的活', timers.length, 0);
    const many = Array.from({ length: 1000 }, (_, i) => raw('9_' + i, 'R' + (i + 1), '/N' + i, i % 2 ? 7997 : 8000, 1, i % 3));
    rp.loadRooms(true);
    await ok(req(), gen('other-1', many));
    eq('分批画 1000 行：先写进去 300 行，排了一次补画；摘要按整份清单算', [trs(), timers.length, el('rooms-summary').textContent.startsWith('共 1000 间 · ')].join('|'), '300|1|true');
    timers.shift()();
    eq('分批画 补一批：700 行，接着排下一批', trs() + '|' + timers.length, '700|1');
    rp.renderRooms();
    eq('分批画 补到一半、内容没变又画一次：不动，不重新排', trs() + '|' + timers.length, '700|1');
    timers.shift()();
    eq('分批画 补完：1000 行，不再排', trs() + '|' + timers.length, '1000|0');
    S('roomsSt.desc = true');
    rp.renderRooms();
    eq('分批画 换了排序：又从头一批 300 行起，排在最前的是 R1000', [trs(), timers.length, el('rooms-body').html.slice(0, 300).includes('9_999')].join('|'), '300|1|true');
    el('rooms-filter').value = 'r10';
    rp.renderRooms();
    const stale = timers.shift();
    eq('分批画 补到一半换了搜索词：表里只有新的 12 行，不另排', [trs(), timers.length, el('rooms-match').textContent].join('|'), '12|0|匹配 12 / 1000 间');
    stale();
    eq('分批画 旧的那一轮轮到了：不再往表里补', trs() + '|' + timers.length, '12|0');

    // 滚动位置：条件变了回到表顶上从头看；条件没变、只是清单读了新的，头一批一直写到眼下看着的那一行
    el('rooms-table').scrollTop = 4000;
    rp.renderRooms();
    eq('分批画 内容和条件都没变又画一次：滚动位置不动', el('rooms-table').scrollTop, 4000);
    el('rooms-filter').value = '';
    rp.renderRooms();
    eq('分批画 换了条件（清掉搜索词）：表滚回顶上，头一批还是 300 行', [el('rooms-table').scrollTop, trs(), timers.length].join('|'), '0|300|1');
    timers.shift()();
    timers.shift()();
    eq('分批画 补完 1000 行', trs() + '|' + timers.length, '1000|0');
    // 人滚到了表的深处：表身顶上在窗口上方 23000 px，1000 行共高 40000（平均行高 40），窗口高 900 → 眼下看到第 598 行，头一批写 599 行
    el('rooms-table').scrollTop = 23200;
    el('rooms-body').children = { length: 1000 };
    el('rooms-body').offsetHeight = 40000;
    el('rooms-body').getBoundingClientRect = () => ({ top: -23000 });
    rp.loadRooms(true);
    await ok(req(), gen('other-1', many.map(r => Object.assign({}, r, { member_count: 7 }))));
    eq('分批画 条件没变、清单读了新的：滚动位置不动，头一批写到眼下看着的那一行', [el('rooms-table').scrollTop, trs(), timers.length].join('|'), '23200|599|1');
    timers.shift()();
    eq('分批画 接着补一批：999 行，还排着一批', trs() + '|' + timers.length, '999|1');
    el('rooms-body').children = [];
    delete el('rooms-body').offsetHeight;
    delete el('rooms-body').getBoundingClientRect;

    S('roomsSt.desc = false');
    rp.switchEpoch++;
    rp.resetRooms();
    eq('分批画 切换服务器：表清空', trs(), 0);
    timers.shift()();
    eq('分批画 切换服务器：排着的那一批轮到了也不往表里写', trs() + '|' + timers.length, '0|0');
  });

  // 后端停过又起来（T504 终测时查出的一处）：停着的时候读到的「后端没有运行」不能一直留在页面上。
  // 要害是第一组：这个代号已经自动读过一次、装载得快没看到「在忙」、代号也没变——「忙转闲」和「换代」两条都不触发。
  asyncCases.push(async () => {
    const trs = () => (el('rooms-body').html.match(/<tr>/g) || []).length;
    const notesText = () => el('rooms-notes').html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    const req = () => waiting[waiting.length - 1];
    const ok = async (r, res) => { r.resolve(res); await tick(); };
    const gen = g => Object.assign({}, sample, { generation: g });
    const idleAt = g => ({ room_status: 'ready', room_generation: g });
    const none = (state, reason) => ({ schema: 1, state, reason, rooms: [], counts: 'unknown', owed_dbnums: null, at: null });
    const push = (b, up) => { rp.lastStatus = stat(b, up); rp.syncRoomsView(); };
    rp.switchEpoch++;
    rp.activeBase = '';
    rp.lastStatus = null;
    rp.resetRooms();
    asked.length = 0;
    waiting = [];
    rp.curView = 'rooms';

    // 铺垫：读到 h1；忙一段再闲下来，自动读一次——此后「h1 已经自动读过」
    rp.enterRooms();
    await ok(req(), gen('h1'));
    push(idleAt('h1'));
    push({ room_status: 'loading' });
    push(idleAt('h1'));
    await ok(req(), gen('h1'));
    eq('停过又起来 铺垫：进页读一次、忙转闲自动读一次，这个代号记成自动读过', asked.join(' ') + '|' + S('roomsSt.autoGen'), '/v1/rooms /v1/rooms?fresh=1|h1');

    push(null, false);
    rp.loadRooms(true);
    await ok(req(), none('backend_down', '后端没有运行'));
    eq('停过又起来 停着的时候点刷新：写「后端没有运行」，旧清单留着', notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + trs(), 'true|5');
    push(null, true);
    eq('停过又起来 进程起来了、还没报房间状态：先不读（读了也是「没有运行」）', asked.length, 3);
    push(idleAt('h1'));
    eq('停过又起来 报出房间状态（没看到忙的那一段、代号没变、这个代号自动读过）：读一次，要新的', asked.length + '|' + asked[3], '4|/v1/rooms?fresh=1');
    await ok(req(), gen('h1'));
    eq('停过又起来 读回来：「后端没有运行」那句话没有了，清单照常，不标过期', [notesText().includes('后端没有运行'), trs(), el('rooms-stale').hidden].join('|'), 'false|5|true');
    push(idleAt('h1'));
    eq('停过又起来 之后状态不变：不再读', asked.length, 4);

    push(null, false);
    push({ room_status: 'loading' });
    eq('停过又起来 起来以后在装载：不读，写「房间模型正在初始化」', asked.length + '|' + notesText().startsWith('房间模型正在初始化，完成后自动更新 下面是'), '4|true');
    push(idleAt('h1'));
    eq('停过又起来 中间看到了在忙：闲下来时一共只读一次（两个记号一起放下）', [asked.length, S('roomsSt.wasBusy'), S('roomsSt.wasDown')].join('|'), '5|false|false');
    await ok(req(), gen('h1'));

    push(null, false);
    push(idleAt('h1'));
    eq('停过又起来 停着的时候没读过、代号没变：后端重启过，也读一份新的', asked.length + '|' + asked[5], '6|/v1/rooms?fresh=1');
    await ok(req(), gen('h1'));

    rp.curView = 'overview';
    push(null, false);
    push(idleAt('h1'));
    eq('停过又起来 不在这一页：不读，只记「该重读」', asked.length + '|' + S('roomsSt.want'), '6|true');
    rp.curView = 'rooms';
    rp.enterRooms();
    eq('停过又起来 进页：读一份新的（fresh=1）', asked.length + '|' + asked[6], '7|/v1/rooms?fresh=1');
    await ok(req(), gen('h1'));

    push(null, false);
    rp.loadRooms(true);
    await ok(req(), none('backend_down', '后端没有运行'));
    push({ room_status: 'disabled' });
    eq('停过又起来 起来以后房间是「已关闭」（报不出代号）：也读一次', asked.length, 9);
    await ok(req(), none('disabled', '房间计算已关闭'));
    eq('停过又起来 读回来写的是房间没有启用，不是「后端没有运行」', notesText().startsWith('这个后端没有启用房间计算') + '|' + notesText().includes('后端没有运行'), 'true|false');
    push({ room_status: 'disabled' });
    eq('停过又起来 状态不变：不再读', asked.length, 9);

    rp.switchEpoch++;
    rp.resetRooms();
    eq('停过又起来 切换服务器：「停过」的记号清掉', S('roomsSt.wasDown'), false);
  });

  // 欠着重算的库由有变无（T504 终测时查出的另一处）：后台把房间归属补算完，代号不变、补算期间状态也不报「在忙」，
  // 清单上那句「构件数可能不全」和没补全的数不能一直留着。只在「清完」那一下读一次，欠账数一点点变少的过程不读。
  asyncCases.push(async () => {
    const notesText = () => el('rooms-notes').html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    const req = () => waiting[waiting.length - 1];
    const ok = async (r, res) => { r.resolve(res); await tick(); };
    const list = (g, owed) => Object.assign({}, sample, { generation: g, owed_dbnums: owed });
    const at = (g, owed) => Object.assign({ room_status: 'ready', room_generation: g }, owed ? { room_owed_dbnums: owed } : {});
    const push = (b, up) => { rp.lastStatus = stat(b, up); rp.syncRoomsView(); };
    rp.switchEpoch++;
    rp.activeBase = '';
    rp.lastStatus = null;
    rp.resetRooms();
    asked.length = 0;
    waiting = [];
    rp.curView = 'rooms';

    rp.enterRooms();
    await ok(req(), list('k1', [7997, 8000]));
    push(at('k1', 2));
    eq('欠账清了 读到的清单带着欠账提示，只读了进页那一次', notesText().includes('有 2 个库的房间归属还没重算') + '|' + asked.join(' '), 'true|/v1/rooms');
    push(at('k1', 1));
    eq('欠账清了 欠着的库少了一个、还没清完：不读', asked.length, 1);
    push(at('k1', 0));
    eq('欠账清了 清完了（代号没变、没看到在忙）：读一次，要新的', asked.length + '|' + asked[1], '2|/v1/rooms?fresh=1');
    await ok(req(), list('k1', []));
    eq('欠账清了 读回来：那句提示没有了，记号放下', notesText().includes('还没重算') + '|' + S('roomsSt.wasOwed'), 'false|false');
    push(at('k1', 0));
    eq('欠账清了 之后状态不变：不再读', asked.length, 2);

    push(at('k1', 3));
    eq('欠账清了 清单读完以后才欠上（比如有库重新生成了模型）：不读', asked.length, 2);
    push(at('k1', 0));
    eq('欠账清了 这批欠账也清完：读一次（构件数可能变了）', asked.length + '|' + asked[2], '3|/v1/rooms?fresh=1');
    await ok(req(), list('k1', []));

    push(at('k1', 2));
    push(Object.assign(at('k1', 2), { room_edge_recompute_in_flight: true }));
    push(at('k1', 0));
    eq('欠账清了 欠着的时候房间忙过一段、闲下来时也清完了：一共只读一次', [asked.length, S('roomsSt.wasBusy'), S('roomsSt.wasOwed')].join('|'), '4|false|false');
    await ok(req(), list('k1', []));

    push(at('k1', 2));
    push(null, false);
    push(at('k1', 0));
    eq('欠账清了 欠着的时候后端停了、起来以后不欠了：一共只读一次', [asked.length, S('roomsSt.wasDown'), S('roomsSt.wasOwed')].join('|'), '5|false|false');
    await ok(req(), list('k1', []));

    push(at('k1', 2));
    push(null, true);
    eq('欠账清了 状态里暂时没有后端的健康信息（欠账数读成 0）：不当成清完了，不读', asked.length + '|' + S('roomsSt.wasOwed'), '5|true');
    push(at('k1', 2));
    eq('欠账清了 健康信息回来、还欠着：不读', asked.length, 5);
    push(at('k1', 0));
    eq('欠账清了 这才清完：读一次', asked.length, 6);
    await ok(req(), list('k1', []));

    rp.curView = 'overview';
    push(at('k1', 1));
    push(at('k1', 0));
    eq('欠账清了 不在这一页：不读，只记「该重读」', asked.length + '|' + S('roomsSt.want'), '6|true');
    rp.curView = 'rooms';
    rp.enterRooms();
    eq('欠账清了 进页：读一份新的', asked.length + '|' + asked[6], '7|/v1/rooms?fresh=1');
    await ok(req(), list('k1', []));

    push(at('k1', 4));
    rp.switchEpoch++;
    rp.resetRooms();
    eq('欠账清了 切换服务器：「欠过」的记号清掉', S('roomsSt.wasOwed'), false);
  });

  // 上次的答复是「初始化中」或「后端没有运行」，而状态说后端在跑、房间不在忙：那句话被更新的状态推翻了。
  // 状态里没看到忙、没看到停的时候（初始化很短，正好落在两次状态之间），「忙转闲」「停转起」都不触发，靠这一条。
  // 同一份状态只为它读一次：面板服务的答复和状态一直对不上时不会来回读。
  asyncCases.push(async () => {
    const trs = () => (el('rooms-body').html.match(/<tr>/g) || []).length;
    const notesText = () => el('rooms-notes').html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    const req = () => waiting[waiting.length - 1];
    const ok = async (r, res) => { r.resolve(res); await tick(); };
    const gen = g => Object.assign({}, sample, { generation: g });
    const idleAt = g => ({ room_status: 'ready', room_generation: g });
    const none = (state, reason) => ({ schema: 1, state, reason, rooms: [], counts: 'unknown', owed_dbnums: null, at: null });
    const push = (b, up) => { rp.lastStatus = stat(b, up); rp.syncRoomsView(); };
    rp.switchEpoch++;
    rp.activeBase = '';
    rp.lastStatus = null;
    rp.resetRooms();
    asked.length = 0;
    waiting = [];
    rp.curView = 'rooms';

    rp.enterRooms();
    await ok(req(), none('initializing', '房间模型正在装载（clear），稍后重试'));
    eq('被状态推翻 读的那一下正赶上初始化（状态里没看到忙）：写「正在初始化」，不马上再读', notesText().startsWith('房间模型正在初始化，完成后自动更新') + '|' + asked.length, 'true|1');
    push(idleAt('m1'));
    eq('被状态推翻 下一次状态说后端在跑、房间不在忙：那句话过时了，读一次，要新的', asked.length + '|' + asked[1], '2|/v1/rooms?fresh=1');
    await ok(req(), none('initializing', '房间模型正在装载（clear），稍后重试'));
    push(idleAt('m1'));
    eq('被状态推翻 读回来还是「初始化中」、状态也没变：不再读（同一份状态只读一次）', asked.length, 2);
    push(Object.assign(idleAt('m1'), { room_status: 'degraded' }));
    eq('被状态推翻 状态变了一下（房间状态不同了）：再读一次', asked.length, 3);
    await ok(req(), gen('m1'));
    eq('被状态推翻 读成了：清单出来，那句话没有了，记号放下', [trs(), notesText().includes('正在初始化'), S('roomsSt.autoSig')].join('|'), '5|false|');

    rp.loadRooms(true);
    await ok(req(), none('backend_down', '后端没有运行'));
    eq('被状态推翻 刷新时面板服务答「后端没有运行」（状态里没看到它停）：照写，旧清单留着', notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + asked.length, 'true|4');
    push(Object.assign(idleAt('m1'), { room_status: 'degraded' }));
    eq('被状态推翻 下一次状态说后端在跑、房间不在忙：读一次', asked.length + '|' + asked[4], '5|/v1/rooms?fresh=1');
    await ok(req(), none('backend_down', '后端没有运行'));
    push(Object.assign(idleAt('m1'), { room_status: 'degraded' }));
    push(idleAt('m1'));
    eq('被状态推翻 两边一直对不上：状态每变一次最多读一次，不来回读', asked.length, 6);
    await ok(req(), none('backend_down', '后端没有运行'));
    push(idleAt('m1'));
    eq('被状态推翻 状态不再变：停下', asked.length, 6);

    rp.loadRooms(true);
    await ok(req(), none('blocked', '缺房间树'));
    push(idleAt('m1'));
    eq('被状态推翻 别的答复（未通过）不算被推翻：不读，记号放下', asked.length + '|' + S('roomsSt.autoSig'), '7|');

    rp.curView = 'overview';
    rp.loadRooms(true);
    await ok(req(), none('initializing', '房间模型正在装载（clear），稍后重试'));
    push(idleAt('m1'));
    eq('被状态推翻 不在这一页：不读，只记「该重读」', asked.length + '|' + S('roomsSt.want'), '8|true');
    rp.curView = 'rooms';

    rp.switchEpoch++;
    rp.resetRooms();
    eq('被状态推翻 切换服务器：记号清掉', S('roomsSt.autoSig') + '|' + S('roomsSt.want'), '|false');
  });
}

// ── 创建站点：「工程名称」「MDB 名称」右边的下拉框（GET /v1/e3d/projects、/v1/e3d/mdbs） ──
{
  const src = read('f3-site.js');
  const els = {};
  const mkEl = () => {
    const cls = new Set();
    let text = '';
    const e = { value: '', options: [] };
    Object.defineProperty(e, 'className', {
      get: () => [...cls].join(' '),
      set: v => { cls.clear(); String(v).split(/\s+/).filter(Boolean).forEach(c => cls.add(c)); }
    });
    Object.defineProperty(e, 'textContent', { get: () => text, set: v => { text = String(v); e.options = []; } });
    e.classList = { toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)), contains: c => cls.has(c) };
    e.appendChild = o => { e.options.push(o); };
    return e;
  };
  const el = id => els[id] || (els[id] = mkEl());
  const hidden = id => el(id).classList.contains('hidden');
  const opts = id => el(id).options.map(o => o.value + '=' + o.textContent).join(',');
  const msg = id => el(id).className + '|' + el(id).textContent;
  const calls = [], askedSites = [];
  let reply = () => ({});
  const sc = vm.createContext({
    byId: el,
    setHidden: (id, hide) => { el(id).classList.toggle('hidden', !!hide); },
    document: { createElement: () => ({ value: '', textContent: '' }) },
    getSiteTarget: () => ({ base: '', tok: 't', raw: el('site-target-host').value.trim() }),
    api: async (p, o) => { calls.push(p); askedSites.push(o && o.site); return reply(p); },
    switchEpoch: 0,
    siteProjSeq: 0,
    siteMdbSeq: 0,
    siteProjects: [],
    siteMdbs: []
  });
  for (const name of ['setSiteFieldMsg', 'fillSitePick', 'siteProjectFolder', 'clearSiteMdbs', 'resetSitePicks', 'loadSiteProjects', 'syncSiteProjectPick',
    'onSiteProjectEdited', 'pickSiteProject', 'loadSiteMdbs', 'syncSiteMdbPick', 'pickSiteMdb', 'siteMdbProblem']) {
    vm.runInContext(grab(src, name), sc);
  }
  const fail = (status, message) => { const e = new Error(message); e.status = status; throw e; };
  const projects = { schema: 1, root: 'D:\\E3D', projects: [{ name: 'AvevaMarineSample', code: 'AMS' }, { name: 'YCYK-E3D', code: 'ACW' }] };

  asyncCases.push(async () => {
    el('site-target-host').value = '';
    el('site-e3d-root').value = 'D:\\E3D';
    el('site-name').value = 'YCYK';
    el('site-dir').value = 'YCYK-E3D';
    el('site-mdb').value = 'all';
    reply = p => (p.startsWith('/v1/e3d/projects') ? projects : { schema: 1, project: 'YCYK-E3D', mdbs: ['ALL', 'PIPE'] });
    sc.resetSitePicks();
    eq('e3d 下拉 一开始不出', hidden('site-name-pick-wrap') + '|' + hidden('site-mdb-pick-wrap'), 'true|true');
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 先列工程、再按工程子目录列 MDB', calls.join(' '), '/v1/e3d/projects?root=D%3A%5CE3D /v1/e3d/mdbs?root=D%3A%5CE3D&project=YCYK-E3D');
    eq('e3d 下拉 工程选项带代码，子目录那个选中', opts('site-name-pick') + '|' + el('site-name-pick').value + '|' + hidden('site-name-pick-wrap'),
      '=选工程（2 个）,AvevaMarineSample=AvevaMarineSample（AMS）,YCYK-E3D=YCYK-E3D（ACW）|YCYK-E3D|false');
    eq('e3d 下拉 根目录那行报找到几个', msg('site-probe-msg'), 'field-msg ok|✓ 找到 2 个 E3D 工程，可在「工程名称」右边下拉选');
    eq('e3d 下拉 MDB 不分大小写对上 all', opts('site-mdb-pick') + '|' + el('site-mdb-pick').value + '|' + msg('site-mdb-msg'),
      '=选 MDB（2 个）,ALL=ALL,PIPE=PIPE|ALL|field-msg ok|✓ YCYK-E3D 里有 2 个 MDB，可在右边下拉选');

    calls.length = 0;
    reply = () => ({ schema: 1, project: 'AvevaMarineSample', mdbs: ['HULL'] });
    sc.pickSiteProject('AvevaMarineSample');
    await tick();
    eq('e3d 下拉 选工程：填工程名称、清掉子目录、重列 MDB', [el('site-name').value, el('site-dir').value, calls.join(' ')].join('|'),
      'AvevaMarineSample||/v1/e3d/mdbs?root=D%3A%5CE3D&project=AvevaMarineSample');
    eq('e3d 下拉 手填的 MDB 这个工程里没有：提示', msg('site-mdb-msg') + '|' + el('site-mdb-pick').value,
      'field-msg warn|AvevaMarineSample 的系统库里没有叫 all 的 MDB，请从右边下拉选|');
    eq('e3d 下拉 清单里没有所填的 MDB：提交时算问题，说的是同一句；空着按 ALL 算', sc.siteMdbProblem('all') + '|' + sc.siteMdbProblem(''),
      'AvevaMarineSample 的系统库里没有叫 all 的 MDB，请从右边下拉选|AvevaMarineSample 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
    sc.pickSiteMdb('HULL');
    eq('e3d 下拉 选 MDB：填进输入框、提示变好', el('site-mdb').value + '|' + el('site-mdb-msg').className, 'HULL|field-msg ok');
    eq('e3d 下拉 清单里有（不分大小写；到清单里对的时候不计前导斜杠）：不算问题', [sc.siteMdbProblem('HULL'), sc.siteMdbProblem('hull'), sc.siteMdbProblem(' /Hull ')].join('|'), '||');
    // 名称里带斜杠的提交时不收（validateProjectAndPorts）：填完当场就说，不显示 ✓
    const mdbSay = v => { el('site-mdb').value = v; sc.syncSiteMdbPick(); return msg('site-mdb-msg') + '|' + el('site-mdb-pick').value; };
    eq('e3d 下拉 MDB 多写了前导斜杠、去掉以后清单里有：当场报错、说出该写成什么；下拉框不跟着选中，留着给人点', mdbSay(' /hull '),
      'field-msg err|✕ MDB 名称不能包含斜杠，请写成 HULL|');
    sc.pickSiteMdb('HULL');
    eq('e3d 下拉 MDB 带斜杠时从下拉里点名字：填进输入框、提示变好', [el('site-mdb').value, msg('site-mdb-msg'), el('site-mdb-pick').value].join('|'),
      'HULL|field-msg ok|✓ AvevaMarineSample 里有 1 个 MDB，可在右边下拉选|HULL');
    eq('e3d 下拉 MDB 带斜杠、去掉以后清单里也没有：当场报错，请从下拉选', mdbSay('/all'), 'field-msg err|✕ MDB 名称不能包含斜杠，请从右边下拉选|');
    eq('e3d 下拉 MDB 中间带反斜杠：一样报错', mdbSay('HU\\LL'), 'field-msg err|✕ MDB 名称不能包含斜杠，请从右边下拉选|');
    eq('e3d 下拉 MDB 把斜杠去掉：提示变好', mdbSay('HULL'), 'field-msg ok|✓ AvevaMarineSample 里有 1 个 MDB，可在右边下拉选|HULL');

    let release = null;
    reply = () => new Promise(r => { release = () => r({ schema: 1, project: 'YCYK-E3D', mdbs: ['OLD'] }); });
    el('site-dir').value = 'YCYK-E3D';
    sc.onSiteProjectEdited();
    eq('e3d 下拉 改了子目录：工程下拉跟着选中', el('site-name-pick').value, 'YCYK-E3D');
    const late = release;
    reply = () => ({ schema: 1, project: 'YCYK-E3D', mdbs: ['NEW'] });
    sc.onSiteProjectEdited();
    await tick();
    late();
    await tick();
    eq('e3d 下拉 晚到的旧答复不覆盖新的', opts('site-mdb-pick'), '=选 MDB（1 个）,NEW=NEW');

    el('site-probe-msg').className = 'field-msg ok';
    el('site-probe-msg').textContent = '✓ 目标服务器目录存在且可读';
    reply = () => fail(404, 'HTTP 404');
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 老代理（404）：下拉框不出、不报错', [hidden('site-name-pick-wrap'), hidden('site-mdb-pick-wrap'), el('site-probe-msg').textContent, el('site-mdb-msg').textContent].join('|'),
      'true|true|✓ 目标服务器目录存在且可读|');
    eq('e3d 下拉 老代理（404）：没有清单，核对不了，提交时不算问题', sc.siteMdbProblem('ALL'), '');
    // 没有清单时 MDB 那一行只管斜杠这一件事：带斜杠当场说，改掉了把这句话收走
    eq('e3d 下拉 没有清单 MDB 多写了前导斜杠：当场报错、说出该写成什么', mdbSay('/ALL'), 'field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL|');
    eq('e3d 下拉 没有清单 MDB 中间带斜杠：只说不能带', mdbSay('A/B'), 'field-msg err|✕ MDB 名称不能包含斜杠|');
    sc.onSiteProjectEdited();
    await tick();
    eq('e3d 下拉 没有清单 改了工程、还是读不到清单（404）：斜杠那句话还在', msg('site-mdb-msg'), 'field-msg err|✕ MDB 名称不能包含斜杠');
    eq('e3d 下拉 没有清单 把斜杠去掉：那句话收走', mdbSay('ALL'), 'field-msg||');

    reply = p => (p.startsWith('/v1/e3d/projects') ? { schema: 1, root: 'D:\\E3D', projects: [] } : fail(400, 'YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）'));
    el('site-dir').value = '';
    el('site-name').value = 'YCYK';
    calls.length = 0;
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 根目录下没工程：提示填上一级', el('site-probe-msg').className + '|' + el('site-probe-msg').textContent.startsWith('这个目录下没找到 E3D 工程'), 'field-msg warn|true');
    eq('e3d 下拉 根目录下没工程：不再读 MDB、MDB 那行不重复报错', [calls.length, hidden('site-mdb-pick-wrap'), msg('site-mdb-msg')].join('|'), '1|true|field-msg|');
    el('site-mdb').value = '/ALL';
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 根目录下没工程、MDB 带斜杠：MDB 那行只说斜杠', msg('site-mdb-msg'), 'field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL');
    el('site-mdb').value = 'ALL';
    sc.onSiteProjectEdited();
    await tick();
    eq('e3d 下拉 读 MDB 出错：照实报', msg('site-mdb-msg'), 'field-msg err|✕ 读 MDB 失败: YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）');
    eq('e3d 下拉 读 MDB 出错：核对不了，提交时不算问题', sc.siteMdbProblem('ALL'), '');
    sc.syncSiteMdbPick();
    eq('e3d 下拉 读 MDB 出错后改了 MDB（不带斜杠）：报错那句话不动', msg('site-mdb-msg'), 'field-msg err|✕ 读 MDB 失败: YCYK 里没找到 E3D 系统库（xxx000\\xxxsys）');

    calls.length = 0;
    reply = p => (p.startsWith('/v1/e3d/projects') ? fail(400, '读不了这个目录：系统找不到指定的路径。 (os error 3)') : { schema: 1, project: 'YCYK', mdbs: ['ALL'] });
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 根目录不对（4xx）：根目录那行报错、不再读 MDB', [msg('site-probe-msg'), calls.length, hidden('site-mdb-pick-wrap'), el('site-mdb-msg').textContent].join('|'),
      'field-msg err|✕ 列工程失败: 读不了这个目录：系统找不到指定的路径。 (os error 3)|1|true|');

    calls.length = 0;
    reply = p => (p.startsWith('/v1/e3d/projects') ? fail(504, '10 秒内没列完（可能是掉线的网络盘）') : { schema: 1, project: 'YCYK', mdbs: ['ALL'] });
    await sc.loadSiteProjects();
    await tick();
    eq('e3d 下拉 列工程超时：照样读所填工程的 MDB', [calls.length, opts('site-mdb-pick')].join('|'), '2|=选 MDB（1 个）,ALL=ALL');

    calls.length = 0;
    el('site-e3d-root').value = '';
    await sc.loadSiteProjects();
    eq('e3d 下拉 根目录空着：不问、不出', calls.length + '|' + hidden('site-name-pick-wrap') + '|' + hidden('site-mdb-pick-wrap') + '|' + el('site-mdb-msg').textContent, '0|true|true|');
    el('site-mdb').value = '/ALL';
    await sc.loadSiteProjects();
    eq('e3d 下拉 根目录空着、MDB 带斜杠：不问，MDB 那行说斜杠', calls.length + '|' + msg('site-mdb-msg'), '0|field-msg err|✕ MDB 名称不能包含斜杠，请写成 ALL');
    el('site-mdb').value = 'ALL';
    el('site-e3d-root').value = 'D:\\E3D';
    el('site-target-host').value = '不是地址';
    await sc.loadSiteProjects();
    eq('e3d 下拉 目标服务器地址不对：不问', calls.length, 0);
    eq('e3d 下拉 每个请求都指明默认站点（面板看着别的站点时也不改道）', askedSites.length > 0 && askedSites.every(s => s === ''), true);
  });
}

// ── 创建站点向导的闸门：还没配置过 → 首次配置；已有站点、那台的代理会管多个站点 → 新建站点；其余一律拦下 ──
{
  const gc = vm.createContext({});
  vm.runInContext(grab(read('f3-site.js'), 'siteCreateGate'), gc);
  vm.runInContext(grab(read('c2-status.js'), 'siteNameOf'), gc);
  const gate = (st, info) => JSON.stringify(gc.siteCreateGate(st, info));
  const unknown = '{"ok":false,"reason":"unknown"}';
  const multi = { schema: 1, caps: ['rooms', 'sites.v1'] };
  eq('站点闸门 还没配置过：放行，做首次配置', gate({ schema: 1, stack: { name: 'local-site', first_run: true } }), '{"ok":true,"mode":"first"}');
  eq('站点闸门 还没配置过、代理会管多个站点：还是先做首次配置', gate({ stack: { name: '', first_run: true } }, multi), '{"ok":true,"mode":"first"}');
  eq('站点闸门 已有站点、代理会管多个站点：放行，新建站点', gate({ stack: { name: 'YCYK', first_run: false, config_valid: true } }, multi), '{"ok":true,"mode":"new"}');
  eq('站点闸门 已有站点、能力表里没有 sites.v1：拦下', gate({ stack: { name: 'YCYK', first_run: false } }, { schema: 1, caps: ['rooms'] }),
    '{"ok":false,"reason":"configured","siteName":"YCYK"}');
  eq('站点闸门 已有站点、能力表不是数组：拦下', gate({ stack: { name: 'YCYK', first_run: false } }, { schema: 1, caps: 'sites.v1' }),
    '{"ok":false,"reason":"configured","siteName":"YCYK"}');
  eq('站点闸门 状态读不懂、代理会管多个站点：照样不放行', gate({ stack: { name: 'YCYK' } }, multi), unknown);
  eq('站点闸门 已有站点：拦下，带出现有站点的名字', gate({ stack: { name: 'YCYK', first_run: false, config_valid: true } }),
    '{"ok":false,"reason":"configured","siteName":"YCYK"}');
  eq('站点闸门 已有站点、工程名和 [stack] name 不同：名字用工程名（和顶栏、站点清单一致）',
    gate({ stack: { name: 'plant-stack', first_run: false }, project: { name: 'AvevaMarineSample' } }), '{"ok":false,"reason":"configured","siteName":"AvevaMarineSample"}');
  eq('站点闸门 已有站点但配置不合法：照样拦下', gate({ stack: { name: 'YCYK', first_run: false, config_valid: false } }),
    '{"ok":false,"reason":"configured","siteName":"YCYK"}');
  eq('站点闸门 已有站点、没报名字：名字给空串', gate({ stack: { first_run: false } }), '{"ok":false,"reason":"configured","siteName":""}');
  eq('站点闸门 没取到状态', gate(null), unknown);
  eq('站点闸门 状态里没有 stack', gate({ schema: 1, services: [] }), unknown);
  eq('站点闸门 stack 不是对象', gate({ stack: 'local-site' }), unknown);
  eq('站点闸门 first_run 缺失', gate({ stack: { name: 'local-site' } }), unknown);
  eq('站点闸门 first_run 是 null', gate({ stack: { name: 'local-site', first_run: null } }), unknown);
  eq('站点闸门 first_run 是字符串 "true"：不当成布尔值', gate({ stack: { name: 'local-site', first_run: 'true' } }), unknown);
  eq('站点闸门 first_run 是数字 1：不当成布尔值', gate({ stack: { name: 'local-site', first_run: 1 } }), unknown);
}

// ── 创建站点向导按闸门分流：已有站点、代理又不会管多个站点的服务器，一个写请求都不发；会管的走新建站点（api 是假的，每个请求都记下来） ──
{
  const src = read('f3-site.js');
  const els = {};
  const mkEl = () => {
    const cls = new Set();
    const e = { value: '', checked: true, textContent: '', placeholder: '', disabled: false, off: false, tip: '', style: {}, focus: () => {}, select: () => {} };
    Object.defineProperty(e, 'className', {
      get: () => [...cls].join(' '),
      set: v => { cls.clear(); String(v).split(/\s+/).filter(Boolean).forEach(c => cls.add(c)); }
    });
    e.classList = { toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)), contains: c => cls.has(c) };
    return e;
  };
  const el = id => els[id] || (els[id] = mkEl());
  const OTHER = 'http://10.0.0.9:8600';
  const firstRun = running => ({ schema: 1, stack: { name: '', first_run: true }, services: running ? [{ name: 'backend', state: 'ok' }] : [] });
  const hasSite = name => ({ schema: 1, stack: { name, first_run: false, config_valid: true }, services: [] });
  const cfgOf = name => ({
    project: { e3d_root: 'D:\\E3D', name, dir: '', code: '9002', e3d_version: 'e3d31', mdb: 'ALL' },
    services: [{ name: 'backend', port: 8022 }],
    listen: { loopback_only: true },
    database: { host: '127.0.0.1', user: 'root', password_set: true },
    rooms: { enabled: true }
  });
  let servers = {};
  let confirmAnswer = true;
  let jobFail = '';
  let asked = null;
  let copyOk = true;
  const reqs = [], bodies = [], did = [], sitesSeen = [], snaps = [], msgSeen = [];
  const fail = (status, code, message) => { const e = new Error(message || 'HTTP ' + status); e.status = status; e.code = code || ''; throw e; };
  const sc = vm.createContext({
    byId: el,
    location: { origin: 'http://10.0.0.5:8600', host: '10.0.0.5:8600' },
    performance: { now: () => 0 },
    activeBase: '',
    switchEpoch: 0,
    siteGateSeq: 0,
    sitePassedBase: null,
    siteMode: '',
    siteRun: null,
    SITE_JOB_NOTE: '（关掉窗口不影响新建）',
    curSite: '',
    agentInfo: null,
    lastStatus: null,
    lastConfigGuard: null,
    siteMdbs: [],
    sleep: async () => {},
    toast: (m, k) => { did.push('提示[' + k + '] ' + m); },
    copyTextWithFallback: async () => copyOk,
    hideModal: () => { did.push('关向导'); },
    hostOf: b => String(b || '').replace(/^https?:\/\//, ''),
    normalizeServerBase: raw => (raw ? 'http://' + raw : ''),
    getTokenForBase: () => 't',
    getActiveToken: () => 't',
    setHidden: (id, hide) => { el(id).classList.toggle('hidden', !!hide); },
    setText: (id, text) => { el(id).textContent = text; },
    setOff: (id, off, tip) => { el(id).off = !!off; if (tip !== undefined) el(id).tip = tip; },
    setSelectValueWithFallback: (id, v, d) => { el(id).value = String(v || d || ''); },
    resetSitePicks: () => {},
    loadSiteProjects: () => { did.push('读工程下拉'); },
    showModal: id => { did.push('开 ' + id); },
    switchView: v => { did.push('到 ' + v); },
    openImportSitesModal: () => { did.push('开导入'); },
    saveServerEntry: b => { did.push('记下 ' + b); },
    switchTargetServer: (b, t, s) => { did.push('切到 ' + (b || '本机') + (s ? ' 的站点 ' + s : '')); },
    validateProjectAndPorts: () => '',
    askConfirm: async o => { did.push('问确认'); asked = o; return confirmAnswer; },
    waitJobDone: async () => { if (jobFail) throw new Error(jobFail); },
    api: async (p, o, base) => {
      const method = (o && o.method) || 'GET';
      const who = base || '本机';
      const site = o ? o.site : undefined;
      sitesSeen.push(site);
      reqs.push(method + ' ' + who + ' ' + p + (site ? ' @' + site : ''));
      const s = servers[who];
      if (!s) throw new Error('连不上');
      if (method === 'GET') {
        if (p === '/v1/ping') return { schema: 1, agent_version: '0.1.5' };
        if (p === '/v1/info') return s.info || { schema: 1, backend: 'mock' };
        if (p === '/v1/config') return site ? (s.siteConfig || fail(404, 'site_not_found')) : s.config;
        if (p === '/v1/sites/new-defaults') return s.defaults || fail(500, 'internal', '读不到缺省值');
        if (p.startsWith('/v1/jobs/')) {
          // 每问一次任务，先记下这时向导里摆着的进度，再答下一步
          snaps.push([el('site-job-text').textContent, el('site-job-count').textContent, el('site-job-fill').style.width, el('btn-cancel-site-job').off ? '不能取消' : '能取消'].join('|'));
          msgSeen.push(el('site-msg').textContent);
          let step = s.jobSteps.shift();
          if (step && step.hold) { await new Promise(r => { s.release = r; }); step = s.jobSteps.shift(); }
          if (!step || step.err) fail(502, '', (step && step.err) || '任务没有下一步了');
          return { schema: 1, job: step };
        }
        if (p !== '/v1/status') throw new Error('没想到的请求 ' + p);
        if (s.hold) { s.hold = false; await new Promise(r => { s.release = r; }); }
        if (s.statusErr) throw new Error(s.statusErr);
        return s.status;
      }
      if (p.endsWith('/cancel')) return s.cancelErr ? fail(s.cancelErr, 'not_supported', '这一步不能取消') : { ok: true };
      const body = JSON.parse(o.body);
      bodies.push(body);
      if (p === '/v1/sites') {
        if (s.checkErr) fail(409, s.checkErr[0], s.checkErr[1]);
        return body.check_only ? s.check : s.accept;
      }
      // 真代理也是这样：服务端口一写进去，这台服务器就算配置过了
      if (p === '/v1/config/services') s.status = hasSite(body.stack_name || '');
      return { job_id: bodies.length };
    }
  });
  vm.runInContext(grab(read('f2-config.js'), 'isLocalServiceRunning'), sc);
  vm.runInContext(grab(read('c1-core.js'), 'fmtFileSize'), sc);
  vm.runInContext(grab(read('c2-status.js'), 'siteNameOf'), sc);
  for (const name of ['getSiteTarget', 'siteCreateGate', 'siteGateNow', 'readSiteGate', 'renderSiteGate', 'renderSiteStage', 'siteGateGoConfig', 'siteGateGoImport', 'setSiteRooms',
    'fillSiteFormFromConfig', 'fillSiteFormFromDefaults', 'renderSiteDefaults', 'readSiteDefaults', 'connectSiteTarget', 'openSiteModal', 'closeSiteModal', 'readSiteServices',
    'createAndStartSite', 'siteCreateSummary', 'createNewSite', 'siteJobActive', 'renderSiteJob', 'followSiteJob', 'resumeSiteJob', 'cancelSiteCreate', 'finishSiteJob',
    'siteFwRuleName', 'siteFwCommand', 'renderSiteDone', 'copySiteFwCommand', 'setSiteFieldMsg', 'siteProjectFolder', 'siteMdbProblem']) {
    vm.runInContext(grab(src, name), sc);
  }
  const writes = () => reqs.filter(r => !r.startsWith('GET ')).length;
  const view = () => [
    el('site-modal').classList.contains('gated') ? '表单不显示' : '表单照常',
    el('site-gate').classList.contains('hidden') ? '没有说明' : el('site-gate-title').textContent,
    el('btn-create-site').off ? '不能提交' : '能提交'
  ].join('|');
  const note = () => el('site-gate-text').textContent;
  const fresh = () => { reqs.length = 0; bodies.length = 0; did.length = 0; snaps.length = 0; msgSeen.length = 0; asked = null; };
  const stage = () => (!el('site-job').classList.contains('hidden') ? '进度' : !el('site-done').classList.contains('hidden') ? '建好了' : '表单');
  const formMsg = () => el('site-msg').className + '|' + el('site-msg').textContent;

  asyncCases.push(async () => {
    // 当前服务器已经有站点：顶栏入口打开的是说明，不是一张预填好的表单
    servers = { '本机': { status: hasSite('YCYK'), config: cfgOf('YCYK') } };
    sc.lastStatus = servers['本机'].status;
    await sc.openSiteModal();
    eq('站点向导 已有站点 打开：只读状态和能力表，不读它的配置', reqs.join(' '), 'GET 本机 /v1/status GET 本机 /v1/info');
    eq('站点向导 已有站点 打开：出说明，表单不显示，不能提交', view(), '表单不显示|这台服务器已经有站点了|不能提交');
    eq('站点向导 已有站点 打开：说明写明哪台服务器、现有站点叫什么', note().startsWith('10.0.0.5:8600 上已经有站点「YCYK」。'), true);
    eq('站点向导 已有站点 打开：说的是那台的代理版本旧、升级后能再建，不说只能有一个',
      [note().includes('它上面的面板服务还不能在同一台机器上管几个站点（版本较旧）'), note().includes('升级到新版本以后，就能从这里再建站点'), note().includes('只能有一个'), note().includes('还没上线')].join('|'),
      'true|true|false|false');
    eq('站点向导 已有站点 打开：标题和按钮还是原来的字', el('site-modal-title').textContent + '|' + el('btn-create-site').textContent, '创建站点|创建站点并启动');
    eq('站点向导 已有站点 打开：是当前服务器，给「去设置」', el('site-gate-config').classList.contains('hidden'), false);
    eq('站点向导 已有站点 打开：现有站点的值不进表单', el('site-name').value + '|' + did.join(' '), '|开 site-modal');

    fresh();
    await sc.createAndStartSite();
    eq('站点向导 已有站点 硬提交：只读一次状态和能力表，写请求 0 次', reqs.join(' ') + '|' + writes(), 'GET 本机 /v1/status GET 本机 /v1/info|0');
    eq('站点向导 已有站点 硬提交：还是说明', view(), '表单不显示|这台服务器已经有站点了|不能提交');

    fresh();
    sc.siteGateGoConfig();
    sc.siteGateGoImport();
    eq('站点向导 说明里的两个去处：设置页、连接或导入', did.join(' '), '关向导 到 config 关向导 开导入');

    // 当前服务器还没配置过：向导照常
    servers = { '本机': { status: firstRun(false), config: cfgOf('') }, [OTHER]: { status: hasSite('PLANT-B'), config: cfgOf('PLANT-B') } };
    sc.lastStatus = servers['本机'].status;
    fresh();
    await sc.openSiteModal();
    eq('站点向导 还没配置过 打开：读状态、读配置', reqs.join(' '), 'GET 本机 /v1/status GET 本机 /v1/config');
    eq('站点向导 还没配置过 打开：数据库地址的占位提示是本机', el('site-db-host').placeholder + '|' + el('site-db-user').placeholder, '默认本机 IP（如 127.0.0.1）|如 root');
    eq('站点向导 还没配置过 打开：表单照常、能提交，按配置填好', [view(), el('site-e3d-root').value, el('site-port-be').value, did.join(' ')].join('|'),
      '表单照常|没有说明|能提交|D:\\E3D|8022|开 site-modal 读工程下拉');

    // 目标换成另一台已有站点的服务器，不点「连接并读取」直接提交
    el('site-target-host').value = '10.0.0.9:8600';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 换了目标直接提交：按那一台刚取到的状态判，写请求 0 次', reqs.join(' ') + '|' + writes(), 'GET ' + OTHER + ' /v1/status GET ' + OTHER + ' /v1/info|0');
    eq('站点向导 换了目标直接提交：说明写的是那一台，不给「去设置」',
      [note().startsWith('10.0.0.9:8600 上已经有站点「PLANT-B」。'), el('site-gate-config').classList.contains('hidden'), view()].join('|'),
      'true|true|表单不显示|这台服务器已经有站点了|不能提交');

    // 对已有站点的服务器点「连接并读取」
    el('site-name').value = '手填的';
    fresh();
    await sc.connectSiteTarget();
    eq('站点向导 连接已有站点的服务器：读到状态为止，不读配置', reqs.join(' '), ['ping', 'info', 'status'].map(x => 'GET ' + OTHER + ' /v1/' + x).join(' '));
    eq('站点向导 连接已有站点的服务器：表单不回填、不能提交', el('site-name').value + '|' + view(), '手填的|表单不显示|这台服务器已经有站点了|不能提交');
    eq('站点向导 连接已有站点的服务器：那一行写明没有读取配置', el('site-target-msg').className + '|' + el('site-target-msg').textContent,
      'field-msg|已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，没有读取配置');

    // 换一台还没配置过的再连：放行
    servers[OTHER] = { status: firstRun(false), config: cfgOf('NEW') };
    fresh();
    await sc.connectSiteTarget();
    eq('站点向导 连接还没配置过的服务器：读配置、填表单、能提交', [reqs.length, reqs[3], el('site-name').value, view()].join('|'),
      '4|GET ' + OTHER + ' /v1/config|NEW|表单照常|没有说明|能提交');
    eq('站点向导 连接还没配置过的服务器：那一行照旧', el('site-target-msg').className + '|' + el('site-target-msg').textContent,
      'field-msg ok|✓ 已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，已读取配置');

    // 状态取不到、不完整：一律不写
    servers[OTHER] = { statusErr: 'HTTP 500' };
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 状态取不到 提交：写请求 0 次，说明带原因', [writes(), view(), note().includes('没读到 10.0.0.9:8600 的配置状态（HTTP 500）')].join('|'),
      '0|表单不显示|没能确认这台服务器的配置状态|不能提交|true');
    servers[OTHER] = { status: { schema: 1, services: [] } };
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 状态里没有 stack 提交：写请求 0 次', writes() + '|' + view(), '0|表单不显示|没能确认这台服务器的配置状态|不能提交');

    // 所填的 MDB 这个工程里没有（清单读到了）：不往下走，连状态都不读；那一栏和表单底下都报错
    sc.siteMdbs = ['MASTER', 'PIPE'];
    el('site-mdb').value = 'ALL';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 MDB 不在清单里 提交：一个请求都不发，那一栏和表单底下都报错', [reqs.length, el('site-mdb-msg').className, el('site-mdb-msg').textContent, formMsg()].join('|'),
      '0|field-msg err|✕ NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|form-msg field-msg err|NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
    el('site-mdb').value = '';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 MDB 空着按 ALL 算：一样不发请求', reqs.length + '|' + el('site-msg').textContent, '0|NEW 的系统库里没有叫 ALL 的 MDB，请从右边下拉选');
    // 清单里有的、清单没读到的（旧版代理、读失败）照常往下走：去读那台服务器这一刻的状态
    el('site-mdb').value = 'master';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 MDB 在清单里（不分大小写）：照常往下走', reqs[0], 'GET ' + OTHER + ' /v1/status');
    sc.siteMdbs = [];
    el('site-mdb').value = 'ALL';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 MDB 清单没读到：核对不了，照常往下走', reqs[0] + '|' + writes(), 'GET ' + OTHER + ' /v1/status|0');
    delete servers[OTHER];
    fresh();
    await sc.connectSiteTarget();
    eq('站点向导 连接失败：不能提交，那一行照旧报连接失败', view() + '|' + el('site-target-msg').textContent,
      '表单不显示|没能确认这台服务器的配置状态|不能提交|✕ 连接失败: 连不上');

    // 晚到的旧判定不盖掉新的
    servers = { '本机': { status: firstRun(false), config: cfgOf(''), hold: true }, [OTHER]: { status: hasSite('PLANT-B') } };
    sc.lastStatus = null;
    fresh();
    const opening = sc.openSiteModal();
    eq('站点向导 面板手上还没有状态时打开：先不让提交', view() + '|' + el('site-target-msg').textContent, '表单不显示|没有说明|不能提交|正在确认这台服务器的配置状态…');
    el('site-target-host').value = '10.0.0.9:8600';
    await sc.connectSiteTarget();
    servers['本机'].release();
    await opening;
    eq('站点向导 晚到的打开结果不盖掉后来的判定', view() + '|' + reqs.filter(r => r.endsWith('/v1/config')).length, '表单不显示|这台服务器已经有站点了|不能提交|0');

    // 首次配置：写请求的顺序和原来一样
    servers = { '本机': { status: firstRun(false), config: cfgOf('') } };
    sc.lastStatus = servers['本机'].status;
    await sc.openSiteModal();
    el('site-name').value = 'YCYK';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 首次配置：写请求的顺序和原来一样', reqs.join(' '), 'GET 本机 /v1/status PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs');
    eq('站点向导 首次配置：写服务端口的请求不带 reset_work，房间开关照带，站点名用工程名', [reqs[1], 'reset_work' in bodies[0], bodies[0].room_enabled, bodies[0].stack_name, bodies[0].database_host].join('|'),
      'PUT 本机 /v1/config/services|false|true|YCYK|127.0.0.1');
    eq('站点向导 首次配置：写工程参数的请求里工程名就是这个名字', bodies[1].name + '|' + bodies[1].confirm, 'YCYK|true');
    eq('站点向导 首次配置：没有服务在跑就不弹确认', did.includes('问确认'), false);
    eq('站点向导 首次配置：最后是启动任务', JSON.stringify(bodies[2]), '{"kind":"up","args":{},"confirm":false,"note":"create-site"}');
    eq('站点向导 首次配置：做完切到这台服务器、关向导、回总览', did.join(' '), '切到 本机 关向导 到 overview');

    // 还没配置过、却有服务在跑：照旧先问，同意了先停再写
    servers = { '本机': { status: firstRun(true), config: cfgOf('') } };
    sc.lastStatus = servers['本机'].status;
    await sc.openSiteModal();
    confirmAnswer = false;
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 首次配置 有服务在跑：先问，不同意就不写', did.join(' ') + '|' + writes(), '问确认|0');
    confirmAnswer = true;
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 首次配置 有服务在跑：同意后先停再写', reqs.slice(1).join(' ') + '|' + JSON.stringify(bodies[0]),
      'POST 本机 /v1/jobs PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs|{"kind":"down","args":{"force":false},"confirm":true,"note":"create-site"}');

    // 首次配置写到一半失败：同一次打开里对同一台服务器再提交，可以接着做
    servers = { '本机': { status: firstRun(false), config: cfgOf('') }, [OTHER]: { status: hasSite('PLANT-B') } };
    sc.lastStatus = servers['本机'].status;
    await sc.openSiteModal();
    jobFail = '工程目录自检没过';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 写到一半失败：报错留在向导里，表单还在', [reqs.length, el('site-msg').textContent, view()].join('|'), '3|创建站点失败: 工程目录自检没过|表单照常|没有说明|能提交');
    eq('站点向导 写到一半失败：这台服务器这时已经算配置过了', servers['本机'].status.stack.first_run, false);
    jobFail = '';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 写到一半失败 同一次打开里再提交：不拦，接着写完', reqs.join(' ') + '|' + did.join(' '),
      'GET 本机 /v1/status PUT 本机 /v1/config/services PUT 本机 /v1/config/project POST 本机 /v1/jobs|切到 本机 关向导 到 overview');

    // 放行过一台，不等于别的已有站点的服务器也放行
    el('site-target-host').value = '10.0.0.9:8600';
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 放行过一台：别的已有站点的服务器照样拦', writes() + '|' + view(), '0|表单不显示|这台服务器已经有站点了|不能提交');
    el('site-target-host').value = '';
    fresh();
    await sc.connectSiteTarget();
    eq('站点向导 放行过的那台再点连接：照常读配置，表单能用', reqs.length + '|' + view(), '4|表单照常|没有说明|能提交');

    // 关掉向导再打开：按已有站点处理（面板手上的状态还是旧的，以刚取到的为准）
    fresh();
    await sc.openSiteModal();
    eq('站点向导 关掉再打开：按已有站点处理', reqs.join(' ') + '|' + view(), 'GET 本机 /v1/status GET 本机 /v1/info|表单不显示|这台服务器已经有站点了|不能提交');
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 关掉再打开 硬提交：写请求 0 次', writes(), 0);

    // 闸门关着（表单没摆出来）时那台服务器变成了「还没配置过」：硬提交也不写，先按现在的情况把表单读出来
    servers['本机'] = { status: firstRun(false), config: cfgOf('') };
    fresh();
    await sc.createAndStartSite();
    eq('站点向导 表单没摆出来就提交：不写，重新读一遍让人核对', [writes(), view(), formMsg()].join('|'),
      '0|表单照常|没有说明|能提交|form-msg field-msg warn|目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。');
  });

  // ── 新建站点（Spec 042）：已经有站点、代理会管多个站点的服务器 ──
  asyncCases.push(async () => {
    const multi = { schema: 1, backend: 'mock', caps: ['rooms', 'sites.v1'] };
    const MB = 1048576, GB = 1073741824;
    const defaults = {
      schema: 1, can_create: true, reason: '', message: '', ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 },
      loopback_only: true, e3d_version: 'e3d210', mdb: 'ALL', room_enabled: false, disk_needed_bytes: 851 * MB, disk_free_bytes: 120 * GB, version: '1.4.0'
    };
    const checked = { schema: 1, site: 'PLANT-B', dir: 'PLANT-B', disk_needed_bytes: 851 * MB, disk_free_bytes: 120 * GB };
    const accept = id => ({ schema: 1, job_id: id, job: { id, kind: 'create_site', state: 'running', label: '新建站点「PLANT-B」' }, site: 'PLANT-B', dir: 'PLANT-B' });
    const copying = id => ({ id, kind: 'create_site', state: 'running', progress: { done: 3, total: 10, step: '正在拷 bin\\aios-database.exe' } });
    const writing = id => ({ id, kind: 'create_site', state: 'running', progress: { done: 10, total: 10, step: '正在生成配置、登记' } });
    const built = id => ({ id, kind: 'create_site', state: 'done', exit_code: 0, message: '站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它' });
    const local = extra => Object.assign({ status: hasSite('PLANT-A'), info: multi, config: cfgOf('PLANT-A'), defaults, check: checked, accept: accept(7), jobSteps: [] }, extra);
    const fill = () => { el('site-e3d-root').value = 'D:\\E3D'; el('site-name').value = 'PLANT-B'; el('site-code').value = '9003'; };
    sitesSeen.length = 0;
    el('site-target-host').value = '';

    // 打开：表单只用那台服务器给的缺省值，上一次留下的、现有站点的都不带
    servers = { '本机': local() };
    sc.lastStatus = servers['本机'].status;
    sc.agentInfo = multi;
    for (const id of ['site-e3d-root', 'site-name', 'site-dir', 'site-code', 'site-db-host', 'site-db-user', 'site-db-pass']) el(id).value = '上次留下的';
    fresh();
    await sc.openSiteModal();
    eq('新建站点 打开：读状态、能力表、新站点的缺省值，不读现有站点的配置', reqs.join(' '), 'GET 本机 /v1/status GET 本机 /v1/info GET 本机 /v1/sites/new-defaults');
    eq('新建站点 打开：表单照常、能提交，标题和按钮换成新建', [view(), stage(), el('site-modal-title').textContent, el('btn-create-site').textContent, el('site-modal').classList.contains('mode-new')].join('|'),
      '表单照常|没有说明|能提交|表单|新建站点|新建站点并启动|true');
    eq('新建站点 打开：端口用那台服务器给的一组，别的取发布包的缺省',
      [el('site-port-db').value, el('site-port-be').value, el('site-port-rs').value, el('site-port-fe').value, el('site-loopback').value, el('site-version').value, el('site-mdb').value, el('site-room-enabled').checked].join('|'),
      '8109|8122|9198|3200|true|e3d210|ALL|false');
    eq('新建站点 打开：工程那几项和数据库登录信息留空',
      ['site-e3d-root', 'site-name', 'site-dir', 'site-code', 'site-db-host', 'site-db-user', 'site-db-pass'].map(id => el(id).value).join('|'), '||||||');
    eq('新建站点 打开：写明站点名就是工程名、在哪台服务器上建', el('site-name-msg').textContent + '|' + el('site-modal-desc').textContent.startsWith('在 10.0.0.5:8600 上再建一个站点：'),
      '站点就用这个名字，建好以后不能改。|true');
    eq('新建站点 打开：说一句新建前要空出多少磁盘（含余量，不叫「程序约占」）', formMsg(), 'form-msg field-msg|新站点要拷一份程序，连余量要空出 851.0 MB，磁盘还剩 120.0 GB。');
    eq('新建站点 打开：数据库三项的占位提示写明留空用发布包里的默认', ['site-db-host', 'site-db-user', 'site-db-pass'].map(id => el(id).placeholder).join('|'),
      '留空默认本机 IP（如 127.0.0.1）|留空用发布包里的默认|留空用发布包里的默认');

    // 提交前核对不过：把那台服务器的话摆出来，不问确认，不真提交
    fill();
    servers['本机'].checkErr = ['site_port_conflict', '后端端口 8122 已经被站点「PLANT-A」用着'];
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 核对不过：只发了一次只核对的请求', reqs.join(' ') + '|' + JSON.stringify(bodies.map(b => b.check_only)),
      'GET 本机 /v1/status GET 本机 /v1/info POST 本机 /v1/sites|[true]');
    eq('新建站点 核对不过：那台服务器的话摆在表单下面，没有问确认，表单还在', [formMsg(), did.join(' '), stage(), el('site-name').value].join('|'),
      'form-msg field-msg err|没有新建：后端端口 8122 已经被站点「PLANT-A」用着||表单|PLANT-B');

    // 所填的 MDB 这个工程里没有（清单读到了）：连只核对的请求都不发
    sc.siteMdbs = ['MASTER', 'PIPE'];
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 MDB 不在清单里：一个请求都不发，那一栏和表单下面都报错，表单还在', [reqs.length, el('site-mdb-msg').className, el('site-mdb-msg').textContent, formMsg(), stage()].join('|'),
      '0|field-msg err|✕ PLANT-B 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|form-msg field-msg err|PLANT-B 的系统库里没有叫 ALL 的 MDB，请从右边下拉选|表单');
    sc.siteMdbs = [];

    // 核对过了先问一次；不同意就不提交
    servers['本机'].checkErr = null;
    confirmAnswer = false;
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 核对过了先问一次，不同意就不提交', [bodies.length, bodies[0].check_only, did.join(' '), stage()].join('|'), '1|true|问确认|表单');
    eq('新建站点 确认框：写着哪台服务器、站点名、文件夹、磁盘、端口和访问范围', [asked.title, asked.okLabel, !!asked.danger, asked.body].join('\n'),
      ['在 10.0.0.5:8600 上新建站点「PLANT-B」？', '新建并启动', 'false', '文件夹：sites\\PLANT-B', '程序从现有安装里拷一份，连余量要空出 851.0 MB，磁盘还剩 120.0 GB',
        '端口：数据库 8109 · 后端 8122 · rs-server 9198 · 前端 3200', '访问范围：只有本机', '建好后启动它的全套服务。已有的站点不受影响。'].join('\n'));

    // 同意：真提交，跟着任务走到结束。只让本机访问的，建好后切到新站点、收起向导
    confirmAnswer = true;
    servers['本机'].jobSteps = [copying(7), writing(7), built(7)];
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 提交：先核对、再真提交、然后跟任务', reqs.join(' '),
      'GET 本机 /v1/status GET 本机 /v1/info POST 本机 /v1/sites POST 本机 /v1/sites GET 本机 /v1/jobs/7 GET 本机 /v1/jobs/7 GET 本机 /v1/jobs/7');
    eq('新建站点 提交的内容：工程参数、四个端口、访问范围、房间开关；没填的数据库三项不带，也不带站点名', JSON.stringify(bodies[1]),
      '{"project":{"e3d_root":"D:\\\\E3D","name":"PLANT-B","dir":"","code":"9003","e3d_version":"e3d210","mdb":"ALL"},'
      + '"services":{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200,"loopback_only":true,"room_enabled":false},"start":true,"note":"create-site"}');
    eq('新建站点 只核对的那一次和真提交的只差 check_only', JSON.stringify(Object.assign({}, bodies[0], { check_only: undefined })) + '|' + bodies[0].check_only, JSON.stringify(bodies[1]) + '|true');
    eq('新建站点 进度：拷到第几个、正在做哪一步；程序拷完以后不能取消', snaps.join('\n'),
      ['正在新建站点「PLANT-B」…||0%|能取消', '正在新建站点「PLANT-B」：正在拷 bin\\aios-database.exe|3/10|30%|能取消', '正在新建站点「PLANT-B」：正在生成配置、登记|10/10|100%|不能取消'].join('\n'));
    eq('新建站点 只让本机访问：建好后切到新站点、回总览、收起向导，提示用那台服务器的话', did.join(' '),
      '问确认 切到 本机 的站点 PLANT-B 到 overview 关向导 提示[ok] 站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它');
    eq('新建站点 做完：不再跟任务，主按钮恢复', (sc.siteRun === null) + '|' + el('btn-create-site').disabled, 'true|false');

    // 要让别的机器访问的：建好后向导留一页，列出要放行的三个端口和一条现成的命令；填了的数据库三项照带
    servers = { '本机': local({ accept: accept(8), jobSteps: [built(8)] }) };
    await sc.openSiteModal();
    fill();
    el('site-loopback').value = 'false';
    el('site-db-host').value = '10.0.0.7';
    el('site-db-user').value = 'plant';
    el('site-db-pass').value = 'pw-for-test';
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 填了的数据库地址、用户名、密码照带', JSON.stringify(bodies[1].services),
      '{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200,"loopback_only":false,"database_host":"10.0.0.7","database_user":"plant","room_enabled":false,"database_password":"pw-for-test"}');
    eq('新建站点 确认框：全部网卡的说明要放行防火墙', asked.body.includes('访问范围：全部网卡（别的机器要访问，还得在防火墙里放行端口，建好后会列出来）'), true);
    eq('新建站点 全部网卡：建好后切到新站点、回总览，向导不收起', did.join(' ') + '|' + stage(), '问确认 切到 本机 的站点 PLANT-B 到 overview|建好了');
    eq('新建站点 全部网卡：列出要放行的三个端口和命令（数据库端口不在里面）',
      [el('site-done-title').textContent, el('site-done-ports').textContent, el('site-done-cmd').value].join('\n'),
      ['站点「PLANT-B」建好了（文件夹 sites\\PLANT-B），启动任务已经提交给它', '后端 8122 · rs-server 9198 · 前端 3200',
        'netsh advfirewall firewall add rule name="AIOS 站点 PLANT-B" dir=in action=allow protocol=TCP localport=8122,9198,3200'].join('\n'));
    eq('新建站点 建好了的那一页：只留「完成」，顶上「再建一个站点」的说明收起',
      ['btn-site-done', 'btn-close-site', 'btn-create-site', 'btn-cancel-site-job'].map(id => el(id).classList.contains('hidden')).join('|') + '|' + el('site-modal').classList.contains('busy') + '|' + el('site-modal-desc').classList.contains('hidden'),
      'false|true|true|true|true|true');
    fresh();
    await sc.copySiteFwCommand();
    copyOk = false;
    await sc.copySiteFwCommand();
    copyOk = true;
    eq('新建站点 复制命令：复制成了说一声，浏览器不让复制就全选让人自己按', did.join(' '), '提示[ok] 已复制放行端口的命令 提示[info] 浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制');
    sc.closeSiteModal();

    // 任务没建成：回到表单，那台服务器的话摆出来，填的值还在，不切站点
    servers = { '本机': local({ accept: accept(9), jobSteps: [copying(9), { id: 9, state: 'done', exit_code: 1, message: '新建站点「PLANT-B」没建成：拷程序时出错（磁盘满了）。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动' }] }) };
    await sc.openSiteModal();
    eq('新建站点 建好以后再打开：回到表单，顶上的说明又出来', stage() + '|' + el('site-modal-desc').classList.contains('hidden'), '表单|false');
    fill();
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 没建成：回到表单，摆出那台服务器的话，填的值还在，没有切站点', [stage(), formMsg(), el('site-name').value, did.join(' ')].join('|'),
      '表单|form-msg field-msg err|新建站点「PLANT-B」没建成：拷程序时出错（磁盘满了）。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动|PLANT-B|问确认');

    // 拷程序时取消：发取消请求，等任务自己结束，再回到表单
    servers['本机'] = local({ accept: accept(10), jobSteps: [copying(10), { hold: true }, { id: 10, state: 'cancelled', message: '新建站点「PLANT-B」已取消。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动' }] });
    fresh();
    let going = sc.createAndStartSite();
    await tick();
    await tick();
    eq('新建站点 任务在跑：向导摆进度，表单收起，左边的按钮改叫「关闭」', [stage(), el('site-modal').classList.contains('busy'), el('btn-close-site').textContent, el('btn-cancel-site-job').classList.contains('hidden'), el('btn-create-site').classList.contains('hidden'), el('site-job-note').textContent].join('|'),
      '进度|true|关闭|false|true|（关掉窗口不影响新建）');
    await sc.cancelSiteCreate();
    eq('新建站点 取消：发的是不带站点的取消请求，按钮置灰，说明改成在等它停下', [reqs[reqs.length - 1], el('btn-cancel-site-job').off, el('site-job-note').textContent].join('|'),
      'POST 本机 /v1/jobs/10/cancel|true|已经请它停下：它会把这次建的文件夹删掉，已有的站点不受影响。');
    await sc.cancelSiteCreate();
    eq('新建站点 取消：再点不会重复发', reqs.filter(r => r.endsWith('/cancel')).length, 1);
    servers['本机'].release();
    await going;
    eq('新建站点 取消：任务结束后回到表单，摆出那台服务器的话（不算出错），没有切站点', [stage(), formMsg(), el('btn-close-site').textContent, did.join(' ')].join('|'),
      '表单|form-msg field-msg|新建站点「PLANT-B」已取消。这次建的文件夹 sites\\PLANT-B 已经删掉，别的站点没有动|取消|问确认');

    // 那台服务器说现在不能取消（501）：说明原因，任务接着跟
    servers['本机'] = local({ accept: accept(11), cancelErr: 501, jobSteps: [copying(11), { hold: true }, built(11)] });
    fresh();
    going = sc.createAndStartSite();
    await tick();
    await tick();
    await sc.cancelSiteCreate();
    eq('新建站点 这一步不能取消：说明原因，按钮恢复，还在跟进度', [el('site-job-note').textContent, el('btn-cancel-site-job').off, stage()].join('|'),
      '现在这一步不能取消：只有拷程序的那一段可以取消。|false|进度');
    servers['本机'].release();
    await going;
    eq('新建站点 这一步不能取消：任务照样跑完、切到新站点', did.filter(d => d.startsWith('切到')).join(' '), '切到 本机 的站点 PLANT-B');

    // 任务在跑时关掉向导：不再跟，任务结束了也不切站点；不发取消
    servers['本机'] = local({ accept: accept(12), jobSteps: [copying(12), { hold: true }, built(12)] });
    await sc.openSiteModal();
    fill();
    fresh();
    going = sc.createAndStartSite();
    await tick();
    await tick();
    sc.closeSiteModal();
    const before = reqs.length;
    servers['本机'].release();
    await going;
    await tick();
    eq('新建站点 任务在跑时关掉向导：不再问进度、不取消、不切站点', [reqs.length - before, reqs.filter(r => r.endsWith('/cancel')).length, did.join(' '), sc.siteRun === null].join('|'), '0|0|问确认 关向导|true');

    // 再打开向导时那个任务还在跑：接着摆进度；建好后端口和访问范围从新站点自己的配置里读
    const running = { id: 12, kind: 'create_site', state: 'running', args: { project: { name: 'PLANT-B' } }, label: '新建站点「PLANT-B」', progress: { done: 5, total: 10, step: '正在拷 web\\index.html' } };
    servers['本机'] = local({
      status: Object.assign(hasSite('PLANT-A'), { job: running }),
      jobSteps: [built(12)],
      siteConfig: { services: [{ name: 'database', port: 8209 }, { name: 'backend', port: 8222 }, { name: 'rs_server', port: 9298 }, { name: 'frontend', port: 3300 }], listen: { loopback_only: false } }
    });
    fresh();
    await sc.openSiteModal();
    await tick();
    await tick();
    eq('新建站点 再打开时任务还在跑：接着跟它，建好后读新站点自己的配置', reqs.join(' '),
      'GET 本机 /v1/status GET 本机 /v1/info GET 本机 /v1/sites/new-defaults GET 本机 /v1/jobs/12 GET 本机 /v1/config @PLANT-B');
    eq('新建站点 再打开时任务还在跑：一打开就是进度', snaps.join('\n'), '正在新建站点「PLANT-B」：正在拷 web\\index.html|5/10|50%|能取消');
    eq('新建站点 再打开时任务还在跑：跟进度时表单下面那句「要空出多少磁盘」不留着', msgSeen.join('|'), '');
    eq('新建站点 接着跟的任务建好了：切到新站点，端口用新站点配置里的', [did.filter(d => d.startsWith('切到')).join(' '), stage(), el('site-done-ports').textContent, el('site-done-cmd').value.split('localport=')[1]].join('|'),
      '切到 本机 的站点 PLANT-B|建好了|后端 8222 · rs-server 9298 · 前端 3300|8222,9298,3300');
    sc.closeSiteModal();

    // 连着几次问不到进度：不跟了，说明任务不受影响
    servers['本机'] = local({ accept: accept(13), jobSteps: [copying(13), { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, { err: '网关超时' }, built(13)] });
    await sc.openSiteModal();
    fill();
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 连着五次问不到进度：不跟了，回到表单，说明任务不受影响', [reqs.filter(r => r.includes('/v1/jobs/13')).length, stage(), formMsg(), did.join(' ')].join('|'),
      '6|表单|form-msg field-msg warn|连着几次没问到任务 #13 的进度（网关超时）。新建不受影响，还在那台服务器上做；稍后再点「创建站点」回来看。|问确认');

    // 那台服务器现在不能新建：把它的话摆出来，主按钮不可用
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'not_managed', message: '不能新建站点：安装文件夹里没有发布清单', ports: null }) });
    fresh();
    await sc.openSiteModal();
    eq('新建站点 那台服务器现在不能新建：摆出它的话，不能提交', [formMsg(), el('btn-create-site').off, el('btn-create-site').tip, el('site-port-db').value].join('|'),
      'form-msg field-msg err|不能新建站点：安装文件夹里没有发布清单|true|那台服务器现在不能新建站点|');
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'disk_full', message: '磁盘空间不够：新站点要拷一份程序，连余量要 900 MB，现在只剩 100 MB' }) });
    await sc.openSiteModal();
    eq('新建站点 不能新建、它的话没带「不能新建站点」：补上这半句', [formMsg(), el('btn-create-site').off].join('|'),
      'form-msg field-msg err|那台服务器现在不能新建站点：磁盘空间不够：新站点要拷一份程序，连余量要 900 MB，现在只剩 100 MB|true');
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { can_create: false, reason: 'registry', message: '' }) });
    await sc.openSiteModal();
    eq('新建站点 不能新建、它没说原因：只说不能', [formMsg(), el('btn-create-site').off].join('|'), 'form-msg field-msg err|那台服务器现在不能新建站点|true');

    // 没找到一组空闲端口、缺省值没读到：表单照样能填能提交，端口留空让人自己填
    servers['本机'] = local({ defaults: Object.assign({}, defaults, { ports: null, disk_needed_bytes: 0 }) });
    await sc.openSiteModal();
    eq('新建站点 没找到空闲端口：端口留空，说一声，还能提交', [formMsg(), el('site-port-be').value, el('btn-create-site').off].join('|'), 'form-msg field-msg|没找到一组空闲端口，四个端口请自己填。||false');
    servers['本机'] = local({ defaults: null });
    await sc.openSiteModal();
    eq('新建站点 缺省值没读到：说明原因，表单是空的，还能提交', [formMsg(), el('site-port-be').value, el('site-mdb').value, view()].join('|'),
      'form-msg field-msg warn|没读到新站点的默认值（读不到缺省值），四个端口请自己填。||ALL|表单照常|没有说明|能提交');

    // 表单是给这台（新建站点）摆的，目标换成另一台还没配置过的、没点「连接并读取」就提交：不写，按那一台重新读
    servers = { '本机': local(), [OTHER]: { status: firstRun(false), config: cfgOf('NEW') } };
    await sc.openSiteModal();
    fill();
    el('site-target-host').value = '10.0.0.9:8600';
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 表单和目标对不上（这边是新建，那台要首次配置）：写请求 0 次，按那一台重新读', [writes(), reqs.join(' '), el('site-modal-title').textContent, el('site-name').value].join('|'),
      '0|GET ' + OTHER + ' /v1/status ' + ['ping', 'info', 'status', 'config'].map(x => 'GET ' + OTHER + ' /v1/' + x).join(' ') + '|创建站点|NEW');
    eq('新建站点 表单和目标对不上：说明已经重新读过', formMsg(), 'form-msg field-msg warn|目标服务器现在的情况和刚才的表单对不上，已经重新读过，请核对后再提交。');

    // 反过来：连接另一台已经有站点、会管多个站点的服务器，按新建站点读；建好后记下那台服务器、切过去
    servers[OTHER] = local({ status: hasSite('PLANT-X'), accept: accept(21), jobSteps: [built(21)] });
    fresh();
    await sc.connectSiteTarget();
    eq('新建站点 连接另一台会管多个站点的服务器：读新站点的缺省值，不读它现有站点的配置', reqs.join(' '), ['ping', 'info', 'status', 'sites/new-defaults'].map(x => 'GET ' + OTHER + ' /v1/' + x).join(' '));
    eq('新建站点 连接另一台：那一行写明读的是新站点的默认值，标题换成新建，表单清空', [el('site-target-msg').textContent, el('site-modal-title').textContent, el('site-name').value, el('site-port-fe').value].join('|'),
      '✓ 已连接 (' + OTHER + ' · agent 0.1.5 · mock · 1 ms)，已读取新站点的默认值|新建站点||3200');
    fill();
    fresh();
    await sc.createAndStartSite();
    eq('新建站点 建在另一台服务器上：确认框写的是那一台，建好后记下它、切到它上面的新站点', asked.title + '|' + did.slice(1, 4).join(' '),
      '在 10.0.0.9:8600 上新建站点「PLANT-B」？|记下 ' + OTHER + ' 切到 ' + OTHER + ' 的站点 PLANT-B 到 overview');
    el('site-target-host').value = '';

    eq('站点向导 发出去的每个请求都指明了站点：读新站点配置的那一次指新站点，其余都指默认站点', [...new Set(sitesSeen.map(s => (typeof s === 'string' ? s || '默认' : '没写')))].sort().join(','), 'PLANT-B,默认');
  });

  // ── 新建站点用到的几个纯函数 ──
  {
    const ports = { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 };
    eq('防火墙规则名 带站点名', sc.siteFwRuleName('二期 试验_1.0-b', ports), 'AIOS 站点 二期 试验_1.0-b');
    eq('防火墙规则名 站点名里有命令行会另作解释的字符：不带站点名，改写后端端口',
      ['A%PATH%', 'A&B', 'A^B', 'A|B', 'A<B', 'A!B', 'A(B)', "A'B", ''].map(n => sc.siteFwRuleName(n, ports)).join('|'), Array(9).fill('AIOS 站点 8122').join('|'));
    eq('防火墙命令 放行后端、rs-server、前端三个端口，数据库端口不在里面', sc.siteFwCommand('A%PATH%', ports),
      'netsh advfirewall firewall add rule name="AIOS 站点 8122" dir=in action=allow protocol=TCP localport=8122,9198,3200');
    eq('新建前的那段话 那台服务器没答文件夹和磁盘：只写端口、访问范围和结尾那句', sc.siteCreateSummary(null, Object.assign({ loopback_only: true }, ports)).split('\n').length, 3);
    for (const id of ['site-port-db', 'site-port-be', 'site-port-rs', 'site-port-fe']) el(id).value = '81';
    el('site-loopback').value = 'true';
    el('site-room-enabled').checked = true;
    for (const id of ['site-db-host', 'site-db-user', 'site-db-pass']) el(id).value = '';
    eq('表单里的服务设置 首次配置：数据库地址补成本机，站点名用工程名', JSON.stringify(sc.readSiteServices(false, 'YCYK')),
      '{"database":81,"backend":81,"rs_server":81,"frontend":81,"loopback_only":true,"database_host":"127.0.0.1","database_user":"","stack_name":"YCYK","room_enabled":true}');
    eq('表单里的服务设置 新建站点：没填的数据库三项不带，站点名不带', JSON.stringify(sc.readSiteServices(true, 'YCYK')),
      '{"database":81,"backend":81,"rs_server":81,"frontend":81,"loopback_only":true,"room_enabled":true}');
  }

  eq('站点向导 网页片段里不再有 reset_work 和那个勾选框', fs.readdirSync(build).filter(n => /reset[-_]work/.test(read(n))).join(','), '');
  eq('站点向导 网页片段里不再有「站点名称」那一栏', fs.readdirSync(build).filter(n => /site-stack-name/.test(read(n))).join(','), '');
}

// ── 站点维度（Spec 042）：sitePath 怎么改写路径，api() 什么时候改写（fetch 是假的，发出去的地址都记下来） ──
{
  const core = read('c1-core.js');
  const OTHER = 'http://10.0.0.9:8600';
  const sent = [];
  let answer = () => ({ status: 200, ok: true, text: async () => '{"schema":1}' });
  const sx = vm.createContext({
    location: { origin: 'http://10.0.0.5:8600' },
    URL,
    activeBase: '',
    curSite: '',
    needsToken: false,
    getTokenForBase: b => (b ? 'tok-other' : 'tok-here'),
    renderConn: () => {},
    openTokenModal: () => {},
    fetch: async (url, o) => { sent.push({ url, o }); return answer(); }
  });
  vm.runInContext(grab(read('c0-servers.js'), 'normalizeServerBase'), sx);
  vm.runInContext(grab(core, 'sitePath'), sx);
  vm.runInContext(grab(core, 'authFailText'), sx);
  vm.runInContext(grab(core, 'api'), sx);
  const sp = sx.sitePath;
  const odd = '二期 A%?#';

  eq('sitePath 默认站点（名字是空的）：路径原样', sp('/v1/status?since=3', ''), '/v1/status?since=3');
  eq('sitePath 没给站点：路径原样', sp('/v1/status', undefined), '/v1/status');
  eq('sitePath 带站点：插在 /v1/ 后面', sp('/v1/status', 'PLANT-B'), '/v1/sites/PLANT-B/status');
  eq('sitePath 查询串原样', sp('/v1/status?since=3&summary=1', 'PLANT-B'), '/v1/sites/PLANT-B/status?since=3&summary=1');
  eq('sitePath 多段的路径', sp('/v1/jobs/7/output?after=0&max=20', 'PLANT-B'), '/v1/sites/PLANT-B/jobs/7/output?after=0&max=20');
  eq('sitePath 名字里的中文、空格、百分号、问号、井号：编码后只占一段', sp('/v1/config', odd), '/v1/sites/%E4%BA%8C%E6%9C%9F%20A%25%3F%23/config');
  eq('sitePath 名字里就算有斜杠也只占一段', sp('/v1/config', 'a/b'), '/v1/sites/a%2Fb/config');
  eq('sitePath ping 没有带站点的写法', sp('/v1/ping', 'PLANT-B'), '/v1/ping');
  eq('sitePath 站点清单没有带站点的写法', sp('/v1/sites', 'PLANT-B'), '/v1/sites');
  eq('sitePath 新建站点的缺省值没有带站点的写法', sp('/v1/sites/new-defaults', 'PLANT-B'), '/v1/sites/new-defaults');
  eq('sitePath 登录没有带站点的写法', sp('/v1/auth/login', 'PLANT-B'), '/v1/auth/login');
  eq('sitePath broker 没有带站点的写法', sp('/v1/broker/status?port=1883', 'PLANT-B'), '/v1/broker/status?port=1883');
  eq('sitePath 已经带着站点的路径不再套一层', sp('/v1/sites/A/status?since=3', 'PLANT-B'), '/v1/sites/A/status?since=3');
  eq('sitePath 只是名字以 ping、sites 开头的接口照样改写', sp('/v1/pingx', 'B') + ' ' + sp('/v1/sitesx/1', 'B'), '/v1/sites/B/pingx /v1/sites/B/sitesx/1');
  eq('sitePath 升级那一组也改写（漏写 site 的会被代理拒绝，不会悄悄落到默认站点上）', sp('/v1/upgrade/inventory', 'B') + ' ' + sp('/v1/services/versions', 'B'),
    '/v1/sites/B/upgrade/inventory /v1/sites/B/services/versions');
  eq('sitePath 不是 /v1/ 下的路径不动', sp('/setup.html', 'B') + ' ' + sp('/v10/status', 'B'), '/setup.html /v10/status');

  asyncCases.push(async () => {
    const last = () => sent[sent.length - 1];
    await sx.api('/v1/status');
    eq('api 默认站点：路径原样', last().url, '/v1/status');
    sx.curSite = 'PLANT-B';
    await sx.api('/v1/status?since=3');
    eq('api 发往当前服务器：按当前站点改写', last().url, '/v1/sites/PLANT-B/status?since=3');
    await sx.api('/v1/config', {}, '');
    eq('api 调用处把当前服务器原样传回来：照样改写', last().url, '/v1/sites/PLANT-B/config');
    await sx.api('/v1/config', {}, 'http://10.0.0.5:8600');
    eq('api 传的是本页自己的地址：也是当前服务器', last().url, '/v1/sites/PLANT-B/config');
    await sx.api('/v1/status', {}, OTHER);
    eq('api 发往别的服务器：不改写', last().url, OTHER + '/v1/status');
    await sx.api('/v1/status', { site: 'C' }, OTHER);
    eq('api 发往别的服务器、调用处写明了站点：按写明的', last().url, OTHER + '/v1/sites/C/status');
    await sx.api('/v1/jobs', { method: 'POST', body: '{}', site: '', silentAuth: true });
    eq('api 调用处写明默认站点：发往当前服务器也不改写', last().url, '/v1/jobs');
    eq('api site、silentAuth 不传给 fetch，别的原样', ['site' in last().o, 'silentAuth' in last().o, last().o.method, last().o.body].join('|'), 'false|false|POST|{}');
    await sx.api('/v1/config', { site: 'C' });
    eq('api 调用处写明另一个站点：按写明的，不按当前站点', last().url, '/v1/sites/C/config');
    await sx.api('/v1/ping');
    await sx.api('/v1/sites');
    eq('api ping 和站点清单不带站点', sent.slice(-2).map(s => s.url).join(' '), '/v1/ping /v1/sites');
    eq('api 令牌按服务器取', sent.map(s => s.o.headers.Authorization).filter((v, i, a) => a.indexOf(v) === i).join('|'), 'Bearer tok-here|Bearer tok-other');

    sx.activeBase = OTHER;
    await sx.api('/v1/status');
    eq('api 当前服务器是另一台：带那台的地址和当前站点', last().url, OTHER + '/v1/sites/PLANT-B/status');
    await sx.api('/v1/status', {}, OTHER + '/');
    eq('api 地址写法不同（结尾多个斜杠）也认得是当前服务器', last().url, OTHER + '/v1/sites/PLANT-B/status');
    await sx.api('/v1/status', {}, '');
    eq('api 这时发往本页所在的服务器：算别的服务器，不改写', last().url, '/v1/status');

    answer = () => ({ status: 404, ok: false, text: async () => '{"schema":1,"error":"site_not_found","message":"没有这个站点"}' });
    let caught = null;
    try { await sx.api('/v1/status'); } catch (e) { caught = e; }
    eq('api 站点不在：错误里带着状态码和错误码', caught && [caught.status, caught.code, caught.message].join('|'), '404|site_not_found|没有这个站点');

    answer = () => ({ status: 401, ok: false, text: async () => '' });
    const modal = [];
    sx.openTokenModal = msg => modal.push(msg);
    caught = null;
    try { await sx.api('/v1/jobs', { method: 'POST', body: '{}' }); } catch (e) { caught = e; }
    eq('api 401、带了令牌：错误里记着带了令牌，弹框说登录失效', caught && [caught.status, caught.hadToken, modal.pop()].join('|'), '401|true|登录已失效或凭据无效，请重新登录');
    caught = null;
    try { await sx.api('/v1/jobs', { method: 'POST', body: '{}' }, null, ''); } catch (e) { caught = e; }
    eq('api 401、没带令牌：弹框说还没登录，不说登录失效', caught && [caught.status, caught.hadToken, modal.pop()].join('|'), '401|false|请先使用账号密码登录（默认 admin / admin）');
    caught = null;
    try { await sx.api('/v1/status', { silentAuth: true }); } catch (e) { caught = e; }
    eq('api 401、silentAuth：不弹框，错误照样带着', caught && [caught.status, caught.hadToken, modal.length].join('|'), '401|true|0');
  });
}

// ── 下任务收到 401：带了令牌是令牌不对，没带是没填令牌（免令牌模式下的写操作），两种说法不混 ──
{
  const acts = read('c3-actions.js');
  const toasts = [];
  let fail = null;
  const rj = vm.createContext({
    activeBase: '',
    switchEpoch: 0,
    myJobs: new Set(),
    svcLabel: s => ({ label: s }),
    toast: (msg, tone) => toasts.push(tone + '|' + msg),
    api: async () => { throw fail; }
  });
  vm.runInContext(acts.match(/^const JOB_NAME = \{[\s\S]*?\};$/m)[0], rj);
  vm.runInContext(grab(acts, 'runJob'), rj);
  const e401 = hadToken => Object.assign(new Error('需要目标服务器访问令牌 (401)'), { status: 401, hadToken });
  asyncCases.push(async () => {
    fail = e401(true);
    eq('下任务 401、带了令牌：不当成功', await rj.runJob('init', {}), null);
    eq('下任务 401、带了令牌：说令牌不对，不说没带令牌', toasts.pop(), 'bad|生成模型没做成：令牌无效或已过期，请重新输入令牌');
    fail = e401(false);
    await rj.runJob('rebuild_rooms', {});
    eq('下任务 401、没带令牌：说写操作要带令牌、令牌在哪', /^bad\|重新初始化房间模型没做成：没有填令牌，写操作要带令牌（run\\gui\\agent\.token/.test(toasts.pop() || ''), true);
  });
}

// ── 站点叫什么（Spec 042）：站点名就是工程名，顶栏、侧栏和站点清单一个口径；还没有工程名才用 [stack] name ──
{
  const sn = vm.createContext({});
  vm.runInContext(grab(read('c2-status.js'), 'siteNameOf'), sn);
  eq('站点名 换了工程：跟着工程名，不用还没改的 [stack] name', sn.siteNameOf({ stack: { name: 'AvevaMarineSample' }, project: { name: 'TEST' } }), 'TEST');
  eq('站点名 还没有工程名：用 [stack] name', sn.siteNameOf({ stack: { name: 'AvevaMarineSample' }, project: null }), 'AvevaMarineSample');
  eq('站点名 都没有：空串', sn.siteNameOf({}), '');
}

// ── 站点这一层（Spec 042）：每台服务器记住当前站点、读站点清单、侧栏和下拉框怎么画、站点打不开了回到默认站点 ──
{
  const srv = read('c0-servers.js'), core = read('c1-core.js'), stat = read('c2-status.js');
  const OTHER = 'http://10.0.0.9:8600';
  const KEY = 'aios_dash_cur_sites';
  const fakeStorage = bag => ({
    getItem: k => (Object.prototype.hasOwnProperty.call(bag, k) ? bag[k] : null),
    setItem: (k, v) => { bag[k] = String(v); },
    removeItem: k => { delete bag[k]; }
  });
  const store = {};
  const tipOf = {};
  const selWrap = {
    getAttribute: k => (k in tipOf ? tipOf[k] : null),
    setAttribute: (k, v) => { tipOf[k] = String(v); },
    hasAttribute: k => k in tipOf,
    removeAttribute: k => { delete tipOf[k]; }
  };
  const els = {
    'target-site-select': { innerHTML: '', value: '', parentElement: selWrap },
    'site-select-wrap': { hidden: false },
    'cfg-target-label': { textContent: '' }
  };
  const calls = [], toasts = [], switches = [];
  let painted = 0, entryPaints = 0;
  let answer = async () => ({ schema: 1, sites: [] });
  const sv = vm.createContext({
    console,
    location: { origin: 'http://10.0.0.5:8600', host: '10.0.0.5:8600' },
    localStorage: fakeStorage(store),
    CUR_SITES_KEY: KEY,
    HIST_KEY_PREFIX: 'aios_dash_hist:',
    activeBase: '',
    curSite: '',
    siteRows: null,
    sitesSeq: 0,
    switchEpoch: 0,
    agentInfo: null,
    activeSiteInfo: null,
    fleetCache: {},
    byId: id => els[id] || null,
    setHidden: (id, hide) => { if (els[id]) els[id].hidden = !!hide; },
    hostOf: b => String(b || '').replace(/^https?:\/\//, ''),
    toast: (msg, kind) => { toasts.push(kind + '|' + msg); },
    renderFleetSidebar: () => { painted++; },
    renderUpgradeEntries: () => { entryPaints++; },
    switchTargetServer: (base, tok, site) => { switches.push([base, tok === undefined ? '-' : tok, site].join('|')); },
    api: async (p, o, base) => { calls.push({ p, o, base }); return answer(p); }
  });
  for (const name of ['isSiteName', 'loadCurSites', 'rememberedSite', 'rememberSite', 'siteMarkHtml', 'hasSitesCap', 'shownSites', 'siteKey', 'siteTitle',
    'curSiteName', 'siteRowInfo', 'siteKidsHtml', 'renderSiteSelect', 'cfgTargetText', 'renderSiteLevel', 'loadSites', 'settleCurSite', 'leaveLostSite', 'switchSite']) {
    vm.runInContext(grab(srv, name), sv);
  }
  for (const name of ['esc', 'icon', 'setTip']) vm.runInContext(grab(core, name), sv);
  for (const name of ['siteGone', 'siteGoneWhy', 'histKey']) vm.runInContext(grab(stat, name), sv);

  const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 3100, rs_server: 3200, frontend: 3101 }, version: '1.4.0', services: { enabled: 4, ok: 4 } };
  const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8019, backend: 3110, rs_server: 3210, frontend: 3111 }, version: '1.4.0', services: { enabled: 4, ok: 2 } };
  const GONE = { name: '旧站', is_default: false, state: 'missing', dir: '旧站', ports: null, version: '', services: null };
  const BLANK = { name: '', is_default: true, state: 'unconfigured', dir: '', ports: null, version: '', services: null };

  // 名字：. 和 .. 要挡掉，浏览器会把路径里的这两段化简掉，请求就落到默认站点上了
  const names = ['PLANT-B', '二期 A', 'a.b', 'x'.repeat(64), '库'.repeat(64), '', ' x', 'x ', '.', '..', 'a/b', 'a\\b', 'a"b', 'a\nb', 'x'.repeat(65), '库'.repeat(65), null, 5];
  eq('站点名 哪些像、哪些不像', names.map(n => (sv.isSiteName(n) ? 1 : 0)).join(''), '111110000000000000');

  eq('当前站点的记忆 什么都没存：默认站点', sv.rememberedSite('') + '|' + sv.rememberedSite(OTHER), '|');
  sv.rememberSite('', 'PLANT-B');
  sv.rememberSite(OTHER, '二期 A');
  eq('当前站点的记忆 每台服务器各记各的', sv.rememberedSite('') + '|' + sv.rememberedSite(OTHER), 'PLANT-B|二期 A');
  eq('当前站点的记忆 存的是一份 JSON，本页所在的服务器记在 local 下', store[KEY], JSON.stringify({ local: 'PLANT-B', [OTHER]: '二期 A' }));
  sv.rememberSite('', '');
  eq('当前站点的记忆 回到默认站点就是不记', store[KEY], JSON.stringify({ [OTHER]: '二期 A' }));
  sv.rememberSite(OTHER, '..');
  eq('当前站点的记忆 不像站点名的不记，原来记着的也清掉', store[KEY], '{}');
  for (const [raw, what] of [['不是 JSON', '不是 JSON'], ['[1,2]', '是个数组'], ['{"local":"a/b"}', '名字带斜杠'], ['{"local":5}', '名字不是字符串'], ['null', '是 null']]) {
    store[KEY] = raw;
    eq('当前站点的记忆 存的东西坏了（' + what + '）：当默认站点', sv.rememberedSite(''), '');
  }
  store[KEY] = '{"local":"PLANT-B"}';
  eq('当前站点的记忆 不拿对象自带的属性当记忆', sv.rememberedSite('constructor') + '|' + sv.rememberedSite('__proto__'), '|');
  delete store[KEY];

  const count = rows => { sv.siteRows = rows; return sv.shownSites().length; };
  eq('站点清单 显示几条：没有清单、空清单、只有一个没配置的默认站点都不显示', [count(null), count([]), count([BLANK]), count([A]), count([A, B]), count([BLANK, B])].join(','), '0,0,0,1,2,2');
  eq('站点清单 一行对应的当前站点取值：默认站点是空串', [sv.siteKey(A), sv.siteKey(B), sv.siteKey(BLANK), sv.siteKey(null)].join('|'), '|PLANT-B||');
  sv.siteRows = [A, B];
  eq('当前站点的名字 默认站点从清单里取', sv.curSiteName(), 'PLANT-A');
  sv.curSite = 'PLANT-B';
  eq('当前站点的名字 别的站点就是它的名字', sv.curSiteName(), 'PLANT-B');
  sv.curSite = '';
  sv.siteRows = null;
  eq('当前站点的名字 没有清单：不知道', sv.curSiteName(), '');

  const info = row => { const i = sv.siteRowInfo(row); return i.health + '|' + i.word; };
  sv.siteRows = [A, B, GONE];
  sv.curSite = 'PLANT-B';
  sv.activeSiteInfo = { name: 'PLANT-B', health: 'busy', word: '启动中', full: '正在启动' };
  eq('站点行 当前站点用眼前这份状态', info(B), 'busy|启动中');
  sv.fleetCache = { '': { name: 'PLANT-A', health: 'warn', word: '3/4', full: '部分正常 3/4' } };
  eq('站点行 默认站点用探测到的（和服务器那一行一致）', info(A), 'warn|3/4');
  sv.fleetCache = {};
  eq('站点行 默认站点还没探测到：用清单里的数', info(A), 'ok|4/4');
  sv.activeSiteInfo = null;
  eq('站点行 别的站点：部分正常', info(B), 'warn|2/4');
  eq('站点行 一个都不正常', info(Object.assign({}, B, { services: { enabled: 4, ok: 0 } })), 'stopped|0/4');
  eq('站点行 没有启用的服务', info(Object.assign({}, B, { services: { enabled: 0, ok: 0 } })), 'idle|—');
  eq('站点行 还没采到状态', info(Object.assign({}, B, { services: null })), 'idle|—');
  eq('站点行 文件夹不在了', info(GONE), 'bad|目录丢失');
  eq('站点行 未配置', info(BLANK), 'idle|未配置');
  sv.activeBase = OTHER;
  sv.fleetCache = { [OTHER]: { health: 'ok', word: '4/4' }, '': { health: 'bad', word: '离线' } };
  eq('站点行 当前服务器是另一台：默认站点取那一台探测到的', info(A), 'ok|4/4');
  sv.activeBase = '';
  sv.fleetCache = {};

  sv.siteRows = null;
  eq('侧栏站点行 代理没有多站点能力：不画', sv.siteKidsHtml(), '');
  sv.siteRows = [BLANK];
  eq('侧栏站点行 只有一个还没配置的默认站点：不画', sv.siteKidsHtml(), '');
  sv.siteRows = [A];
  sv.curSite = '';
  let kh = sv.siteKidsHtml();
  eq('侧栏站点行 只有一个站点：一条，是当前站点，不标「默认」',
    [kh.split('<button').length - 1, kh.includes('class="site-kid active"'), kh.includes('aria-current="true"'), kh.includes('>PLANT-A<'), kh.includes('默认')].join('|'), '1|true|true|true|false');
  sv.siteRows = [A, B, GONE];
  sv.curSite = 'PLANT-B';
  kh = sv.siteKidsHtml();
  const cut = kh.split('<button').slice(1);
  eq('侧栏站点行 三个站点：三条，默认站点排第一并标「默认」', [cut.length, cut[0].includes('data-site=""'), cut[0].includes('>默认</span>'), cut[1].includes('>默认</span>')].join('|'), '3|true|true|false');
  eq('侧栏站点行 当前站点高亮，别的不高亮',
    [cut[0].includes('aria-current'), cut[1].includes('class="site-kid active" data-site="PLANT-B" aria-current="true"'), cut[2].includes('aria-current')].join('|'), 'false|true|false');
  eq('侧栏站点行 文件夹不在了的：置灰、点不了，提示里说怎么办',
    [cut[2].includes('class="site-kid gone" data-site="旧站" aria-disabled="true"'), cut[2].includes('>目录丢失</span>'), cut[2].includes('放回原处')].join('|'), 'true|true|true');
  eq('侧栏站点行 提示里有四个端口', cut[1].includes('数据库 8019 · 后端 3110 · rs-server 3210 · 前端 3111'), true);
  eq('侧栏站点行 提示里有这个站点自己的程序版本；不知道版本的不写这一行', [cut[1].includes('程序版本 1.4.0'), cut[2].includes('程序版本')].join('|'), 'true|false');
  sv.siteRows = [A, Object.assign({}, B, { name: "<b>&'x" })];
  kh = sv.siteKidsHtml();
  eq('侧栏站点行 名字里的尖括号、引号都转义', [kh.includes('<b>'), kh.includes('data-site="&lt;b&gt;&amp;&#39;x"'), kh.includes('>&lt;b&gt;&amp;&#39;x<')].join('|'), 'false|true|true');

  const sel = els['target-site-select'];
  sv.siteRows = [A];
  sv.curSite = '';
  sv.renderSiteSelect();
  eq('站点下拉框 只有一个站点：不出现', [els['site-select-wrap'].hidden, sel.innerHTML, selWrap.hasAttribute('data-tip')].join('|'), 'true||false');
  sv.siteRows = [A, B, GONE];
  sv.curSite = 'PLANT-B';
  sv.renderSiteSelect();
  eq('站点下拉框 两个以上站点：出现，选着当前站点', [els['site-select-wrap'].hidden, sel.value, selWrap.getAttribute('data-tip')].join('|'), 'false|PLANT-B|现在看的是站点 PLANT-B');
  eq('站点下拉框 各项的写法：默认站点标出来，文件夹不在了的选不了', sel.innerHTML,
    '<option value="">PLANT-A（默认）</option><option value="PLANT-B">PLANT-B</option><option value="旧站" disabled>旧站（目录丢失）</option>');
  sv.curSite = '';
  sv.renderSiteSelect();
  eq('站点下拉框 看着默认站点：选着空值那一项，提示里是它的工程名', [sel.value, selWrap.getAttribute('data-tip')].join('|'), '|现在看的是站点 PLANT-A');

  sv.siteRows = [A];
  eq('设置页的目标 只有一个站点：只写服务器，和以前一样', sv.cfgTargetText(), '当前面板 (10.0.0.5:8600)');
  sv.siteRows = [A, B];
  eq('设置页的目标 两个以上站点：接着写明站点', sv.cfgTargetText(), '当前面板 (10.0.0.5:8600) · 站点 PLANT-A');
  sv.activeBase = OTHER;
  sv.curSite = 'PLANT-B';
  eq('设置页的目标 另一台服务器上的另一个站点', sv.cfgTargetText(), '10.0.0.9:8600 · 站点 PLANT-B');
  sv.activeBase = '';
  sv.curSite = '';

  const gone = (site, e) => { sv.curSite = site; const r = sv.siteGone(e); sv.curSite = ''; return r; };
  eq('站点打不开 看着默认站点时不算', gone('', { status: 404, code: 'site_not_found' }), false);
  eq('站点打不开 site_not_found', gone('B', { status: 404, code: 'site_not_found' }), true);
  eq('站点打不开 老代理不认带站点的路径（not_found）', gone('B', { status: 404, code: 'not_found' }), true);
  eq('站点打不开 别的情况都不算',
    [gone('B', { status: 404 }), gone('B', { status: 500, code: 'internal' }), gone('B', { status: 409, code: 'site_exists' }), gone('B', null), gone('B', new Error('网络断了'))].join('|'),
    'false|false|false|false|false');
  eq('站点打不开 site_not_found：照用代理说的原因', sv.siteGoneWhy({ status: 404, code: 'site_not_found', message: '这台机器上没有叫「B」的站点' }), '这台机器上没有叫「B」的站点');
  eq('站点打不开 老代理：说它只有默认站点', sv.siteGoneWhy({ status: 404, code: 'not_found', message: '没有这个接口' }), '这台服务器上的面板服务版本较旧，只有默认站点');
  sv.curSite = 'PLANT-B';
  sv.leaveLostSite('这台机器上没有叫「PLANT-B」的站点');
  eq('站点打不开 提示是原因加一句「已回到默认站点」，然后换到默认站点', toasts.join() + ' / ' + switches.join(), 'warn|这台机器上没有叫「PLANT-B」的站点。已回到默认站点 / |-|');
  toasts.length = 0;
  switches.length = 0;
  sv.curSite = '';
  sv.leaveLostSite('x');
  eq('站点打不开 本来就在默认站点：不提示也不换', toasts.length + switches.length, 0);

  const hk = (base, site) => { sv.activeBase = base; sv.curSite = site; const k = sv.histKey(); sv.activeBase = ''; sv.curSite = ''; return k; };
  eq('历史曲线的键 默认站点和以前一样', hk('', '') + ' ' + hk(OTHER, ''), 'aios_dash_hist:local aios_dash_hist:' + OTHER);
  eq('历史曲线的键 别的站点各存各的，不分大小写', hk('', 'PLANT-B') + ' ' + hk(OTHER, 'Plant-B'), 'aios_dash_hist:local|plant-b aios_dash_hist:' + OTHER + '|plant-b');

  sv.curSite = 'PLANT-B';
  sv.switchSite('PLANT-B');
  eq('切换站点 已经是它：什么都不做', switches.length, 0);
  sv.switchSite('PLANT-C');
  sv.switchSite('');
  sv.switchSite('..');
  eq('切换站点 走换服务器那条路，服务器不变；不像站点名的当默认站点', switches.join(' '), '|-|PLANT-C |-| |-|');
  switches.length = 0;
  sv.curSite = '';
  sv.switchSite('..');
  eq('切换站点 看着默认站点时给了个不像站点名的：不动', switches.length, 0);

  asyncCases.push(async () => {
    const reset = (site, rows) => {
      sv.curSite = site;
      sv.siteRows = rows;
      calls.length = 0;
      toasts.length = 0;
      switches.length = 0;
      painted = 0;
      entryPaints = 0;
      delete store[KEY];
    };
    reset('', null);
    sv.agentInfo = null;
    await sv.loadSites();
    eq('读站点清单 代理信息还没到：不发请求', calls.length, 0);

    sv.agentInfo = { schema: 1, caps: ['jobs', 'config'] };
    await sv.loadSites();
    eq('读站点清单 老代理（没有 sites.v1）：不发请求，不重画', [calls.length, painted, sv.siteRows].join('|'), '0|0|');
    sv.siteRows = [A, B];
    await sv.loadSites();
    eq('读站点清单 这个地址上换成了老代理：清单收掉，站点这一层不再显示', [calls.length, painted, sv.siteRows].join('|'), '0|1|');

    reset('', null);
    sv.agentInfo = { schema: 1, caps: ['jobs', 'sites.v1'] };
    answer = async () => ({ schema: 1, agent_version: '1.4.0', sites: [A, B] });
    await sv.loadSites();
    eq('读站点清单 有 sites.v1：问 /v1/sites，不弹令牌框', [calls.length, calls[0].p, calls[0].o.silentAuth, calls[0].base].join('|'), '1|/v1/sites|true|');
    eq('读站点清单 读到了：记下来并重画', [sv.siteRows.map(r => r.name).join(','), painted, els['cfg-target-label'].textContent].join('|'),
      'PLANT-A,PLANT-B|1|当前面板 (10.0.0.5:8600) · 站点 PLANT-A');
    eq('读站点清单 读到了：版本、升级那几个入口也跟着重画', entryPaints, 1);

    let release = null;
    answer = () => new Promise(r => { release = () => r({ schema: 1, sites: [A] }); });
    const late = sv.loadSites();
    sv.switchEpoch++;
    release();
    await late;
    eq('读站点清单 等的时候换了服务器或站点：这份答复不要', sv.siteRows.length, 2);

    const gates = [];
    answer = () => new Promise(r => gates.push(r));
    const first = sv.loadSites(), second = sv.loadSites();
    gates[1]({ schema: 1, sites: [A, B, GONE] });
    await second;
    gates[0]({ schema: 1, sites: [A] });
    await first;
    eq('读站点清单 先发的后到：以后发的那次为准', sv.siteRows.length, 3);

    answer = async () => ({ schema: 2, sites: [A] });
    await sv.loadSites();
    answer = async () => ({ schema: 1, sites: 'x' });
    await sv.loadSites();
    answer = async () => { throw new Error('网络断了'); };
    await sv.loadSites();
    eq('读站点清单 答复不认识或者没读到：清单保持原样', sv.siteRows.length, 3);

    reset('plant-b', null);
    sv.rememberSite('', 'plant-b');
    answer = async () => ({ schema: 1, sites: [A, B] });
    await sv.loadSites();
    eq('读站点清单 记着的名字大小写不同：照清单里的写法，不算换站点', [sv.curSite, sv.rememberedSite(''), switches.length, toasts.length, painted].join('|'), 'PLANT-B|PLANT-B|0|0|1');

    reset('PLANT-C', null);
    await sv.loadSites();
    eq('读站点清单 记着的站点不在清单里：说一声，回到默认站点', toasts.join() + ' / ' + switches.join(), 'warn|站点「PLANT-C」已经不在这台服务器上了。已回到默认站点 / |-|');

    reset('旧站', null);
    answer = async () => ({ schema: 1, sites: [A, GONE] });
    await sv.loadSites();
    eq('读站点清单 记着的站点文件夹不在了：说一声，回到默认站点', toasts.join() + ' / ' + switches.join(), 'warn|站点「旧站」的文件夹不在了。已回到默认站点 / |-|');

    reset('plant-a', null);
    answer = async () => ({ schema: 1, sites: [A, B] });
    await sv.loadSites();
    eq('读站点清单 记着的名字现在是默认站点的：不提示，改走不带站点的路径', toasts.length + ' / ' + switches.join(), '0 / |-|');
    reset('', null);
  });

  // 换服务器、换站点走的是同一个函数。别的都是空壳，只看和站点有关的几样
  const log = [];
  const bag = {};
  let modalOpen = false;
  const sw = vm.createContext({
    console,
    URL,
    location: { origin: 'http://10.0.0.5:8600', host: '10.0.0.5:8600' },
    localStorage: fakeStorage(bag),
    CUR_SITES_KEY: KEY,
    ACTIVE_SERVER_KEY: 'aios_dash_active_server',
    activeBase: '',
    curSite: '',
    siteRows: null,
    switchEpoch: 0,
    lastSeq: 5,
    lastInstance: 'i',
    lastNoticeSeq: 3,
    noticeReady: true,
    recentNotices: [1],
    lastStatus: {},
    agentInfo: {},
    svcVersions: null,
    svcCompareMap: null,
    localComparisons: null,
    pkgCmpArts: 1,
    releaseSelection: 1,
    needsToken: true,
    conn: null,
    myJobs: new Set(['1']),
    jobWatchReady: true,
    lastJobId: '9',
    doctorFinding: {},
    stateSince: null,
    selectedDbnums: null,
    dbnumsList: null,
    curView: 'overview',
    newConn: () => ({}),
    histSave: () => { log.push('histSave@' + sw.curSite); },
    histLoad: () => { log.push('histLoad@' + sw.curSite); },
    loadAgentInfo: () => { log.push('loadAgentInfo@' + sw.curSite); },
    upgradeModalOpen: () => modalOpen
  });
  for (const name of ['saveServerEntry', 'resetLogs', 'setText', 'dropPlantUiOpens', 'resetRooms', 'renderServerSelect', 'renderAll', 'renderLogs', 'restartStatusPoll', 'refreshNow',
    'loadConfig', 'loadServiceVersions', 'loadPeerServerVersions', 'loadDbnums', 'loadRooms', 'loadJobs']) {
    sw[name] = () => { log.push(name); };
  }
  for (const name of ['normalizeServerBase', 'isSiteName', 'loadCurSites', 'rememberedSite', 'rememberSite', 'switchTargetServer']) vm.runInContext(grab(srv, name), sw);

  sw.siteRows = [A, B];
  sw.switchTargetServer('', undefined, 'PLANT-B');
  eq('换站点 同一台服务器：清单留着，当前站点换过去并记下来，在路上的请求作废', [sw.siteRows.length, sw.curSite, sw.rememberedSite(''), sw.switchEpoch, sw.activeBase].join('|'), '2|PLANT-B|PLANT-B|1|');
  eq('换站点 旧站点的历史曲线先存好再换，新站点的在换了以后读', [log[0], log.find(l => l.startsWith('histLoad')), log.find(l => l.startsWith('loadAgentInfo'))].join(' '),
    'histSave@ histLoad@PLANT-B loadAgentInfo@PLANT-B');
  eq('换站点 页面上原来那个站点的东西都清掉', [sw.lastSeq, sw.lastStatus, sw.agentInfo, sw.myJobs.size, sw.needsToken].join('|'), '0|||0|false');
  log.length = 0;
  sw.switchTargetServer(OTHER);
  eq('换服务器 站点清单清掉，看那台上次看的站点（没记过就是默认站点）', [sw.siteRows, sw.curSite, sw.activeBase, bag.aios_dash_active_server].join('|'), '||' + OTHER + '|' + OTHER);
  eq('换服务器 先存的是原来那个站点的历史曲线', log[0], 'histSave@PLANT-B');
  sw.switchTargetServer('');
  eq('换回来 接着看上次那个站点', sw.curSite, 'PLANT-B');
  sw.switchTargetServer('http://10.0.0.5:8600/', undefined, '');
  eq('换站点 指明回默认站点（地址写成本页自己的也一样）：不再记着', [sw.curSite, sw.rememberedSite(''), sw.activeBase].join('|'), '||');
  sw.switchTargetServer(OTHER, 'tok', '不/行');
  eq('换站点 给的站点不像站点名：当默认站点', sw.curSite + '|' + sw.rememberedSite(OTHER), '|');

  // 升级弹窗开着的时候换服务器：升级只对默认站点，不看那台上次看的站点
  sw.switchTargetServer('');
  sw.rememberSite(OTHER, 'PLANT-B');
  modalOpen = true;
  sw.switchTargetServer(OTHER);
  eq('换服务器 升级弹窗开着：看那台的默认站点，不看它上次看的那个', [sw.curSite, sw.rememberedSite(OTHER), sw.activeBase].join('|'), '||' + OTHER);
  sw.switchTargetServer(OTHER, undefined, 'PLANT-B');
  eq('换站点 升级弹窗开着但指明了站点：照指明的来', sw.curSite, 'PLANT-B');
  modalOpen = false;
  sw.switchTargetServer('');
  sw.switchTargetServer(OTHER);
  eq('换服务器 升级弹窗关着：照旧看那台上次看的站点', sw.curSite, 'PLANT-B');
}

// ── 设置页（Spec 042）：工程名锁着时只读；保存前对照别的站点的端口；被别的站点挡住时说清这次做到了哪一步 ──
{
  const f2 = read('f2-config.js');
  eq('设置页 工程名称的说明紧跟在输入框后面，没有字的时候不占位置', [/id="cfg-name"[^\n]*\n\s*<div id="cfg-name-msg" class="field-msg"><\/div>/.test(read('b-body.html')),
    read('a-head.html').includes('.field-msg:empty{display:none}')].join(), 'true,true');
  eq('设置页 只读的工程名称有自己的样子', read('a2-extra.css').includes('#cfg-name[readonly]{'), true);

  const els = {};
  const calls = [];
  let answer = () => ({});
  const cf = vm.createContext({
    console,
    byId: id => els[id] || (els[id] = { id, value: '', textContent: '', className: '', placeholder: '', readOnly: false, disabled: false }),
    activeBase: '',
    switchEpoch: 1,
    curSite: 'PLANT-B',
    siteRows: null,
    agentInfo: { caps: ['sites.v1'] },
    lastConfigGuard: null,
    cfgLoading: null,
    cfgSaving: false,
    myJobs: new Set(),
    api: async (path, opts) => {
      calls.push(((opts && opts.method) || 'GET') + ' ' + path);
      return answer(path, opts || {});
    },
    askConfirm: async () => true,
    waitJobDone: async id => { calls.push('等任务 #' + id); return { id, state: 'done', exit_code: 0 }; },
    refreshNow: () => {},
    switchView: v => { calls.push('切到 ' + v); },
    syncCfgOffsets: () => {},
    spyConfigGroups: () => {},
    setSelectValueWithFallback: (id, v, d) => { cf.byId(id).value = v || d; },
    renderConfigExtras: () => {},
    renderConfigGroupStates: () => {},
    renderRoomsConfig: () => {},
    errWhy: e => String(e && e.message),
    readRoomsForm: () => ({ body: {}, err: '', changed: false })
  });
  for (const name of ['hasSitesCap', 'siteKey']) vm.runInContext(grab(read('c0-servers.js'), name), cf);
  for (const name of ['renderConfigNameLock', 'loadConfig', 'readConfigForm', 'readServicesForm', 'svcWord', 'validateProjectAndPorts', 'isLocalServiceRunning',
    'portsClashWithSites', 'sitePortsClashNow', 'saveClashNote', 'saveConfigOnly', 'saveAndRedeploy']) vm.runInContext(grab(f2, name), cf);

  const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100 } };
  const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 } };
  const GONE = { name: '旧站', is_default: false, state: 'missing', dir: '旧站', ports: null };
  const mine = B.ports;
  const moved = o => Object.assign({}, mine, o);
  const clashSay = hits => `端口和别的站点冲突：${hits}。换别的端口再保存`;

  // 对照的规矩和面板服务的一样：别的站点的四个服务端口都算占着，自己的不算；说的话也一样
  eq('对照别的站点 自己现在的端口不算冲突', cf.portsClashWithSites(mine, [A, B, GONE], 'PLANT-B'), '');
  eq('对照别的站点 撞了别的站点的同一个服务', cf.portsClashWithSites(moved({ backend: 8022 }), [A, B, GONE], 'PLANT-B'), clashSay('后端端口 8022 已经是站点「PLANT-A」的后端端口'));
  eq('对照别的站点 撞了别的站点的另一个服务也算', cf.portsClashWithSites(moved({ frontend: 8009 }), [A, B], 'PLANT-B'), clashSay('前端端口 8009 已经是站点「PLANT-A」的数据库端口'));
  eq('对照别的站点 撞了几个：按服务的顺序一个一条', cf.portsClashWithSites(moved({ frontend: 8009, database: 3100 }), [A, B], 'PLANT-B'),
    clashSay('数据库端口 3100 已经是站点「PLANT-A」的前端端口；前端端口 8009 已经是站点「PLANT-A」的数据库端口'));
  eq('对照别的站点 默认站点改端口：它自己的不算，别的站点的算', [cf.portsClashWithSites(A.ports, [A, B], ''), cf.portsClashWithSites(Object.assign({}, A.ports, { rs_server: 9198 }), [A, B], '')].join(' | '),
    ' | ' + clashSay('rs-server 端口 9198 已经是站点「PLANT-B」的 rs-server 端口'));
  eq('对照别的站点 英文的服务名和汉字之间空一格：句首只空后面，句中两边都空', [cf.portsClashWithSites(moved({ rs_server: 8022 }), [A, B], 'PLANT-B'), cf.portsClashWithSites(moved({ backend: 9098 }), [A, B], 'PLANT-B')].join(' | '),
    clashSay('rs-server 端口 8022 已经是站点「PLANT-A」的后端端口') + ' | ' + clashSay('后端端口 9098 已经是站点「PLANT-A」的 rs-server 端口'));
  eq('对照别的站点 当前站点的名字大小写不同也认得是自己', cf.portsClashWithSites(mine, [A, B], 'plant-b'), '');
  eq('对照别的站点 还没配置的默认站点也占着端口', cf.portsClashWithSites(moved({ database: 8009 }), [Object.assign({}, A, { name: '', state: 'unconfigured' }), B], 'PLANT-B'),
    clashSay('数据库端口 8009 已经是默认站点（还没配置）的数据库端口'));
  eq('对照别的站点 文件夹不在了的站点没有端口，不算；没有清单不拦', [cf.portsClashWithSites(mine, [GONE, B], 'PLANT-B'), cf.portsClashWithSites(mine, null, 'PLANT-B')].join('|'), '|');

  const refused = (code, message) => Object.assign(new Error(message), { status: 409, code });
  const PORT_SAID = '端口和别的站点冲突：后端端口 8022 已经是站点「PLANT-A」的后端端口。换别的端口再保存';
  const CODE_SAID = '工程代号 1001 已经被站点「PLANT-A」用了。一台机器上各站点的工程代号不能重复';
  const STOPPED_SAID = '；服务这次已经先停了：改好后再点「保存并重新部署」，或者先点「一键启动」把服务起回来';
  eq('被别的站点挡住 什么都没写：说设置没有改动', cf.saveClashNote(refused('site_port_conflict', PORT_SAID), false, false), '。设置没有改动。');
  eq('被别的站点挡住 端口那一步已经写了：说清哪些存了、哪些没改', cf.saveClashNote(refused('site_code_taken', CODE_SAID), true, false), '。服务端口与数据库设置已经保存，工程参数没有改。');
  eq('被别的站点挡住 服务已经被这次操作停了：说怎么起回来', cf.saveClashNote(refused('site_exists', 'x'), false, true), '。设置没有改动' + STOPPED_SAID + '。');
  eq('被别的站点挡住 四个错误码都认', ['site_port_conflict', 'site_code_taken', 'site_exists', 'site_name_readonly'].map(c => cf.saveClashNote(refused(c, 'x'), false, false) ? 1 : 0).join(''), '1111');
  eq('被别的站点挡住 别的失败不接话（和以前一样）', [cf.saveClashNote(refused('services_running', 'x'), false, true), cf.saveClashNote(new Error('boom'), true, true), cf.saveClashNote(null, false, false)].join('|'), '||');

  asyncCases.push(async () => {
    const cfgRes = extra => Object.assign({
      project: { e3d_root: 'D:/AVEVA', name: 'PLANT-B', dir: '', code: '2002', e3d_version: 'e3d31', mdb: 'ALL' },
      services: [{ name: 'database', port: 8109 }, { name: 'backend', port: 8122 }, { name: 'rs_server', port: 9198 }, { name: 'frontend', port: 3200 }],
      database: { host: '127.0.0.1', user: 'root', password_set: true },
      listen: { loopback_only: false }
    }, extra);
    const NOTE = '站点的名字就是工程名，建好以后不能改。要用别的工程，请新建一个站点。';
    const lock = () => els['cfg-name'].readOnly + '|' + els['cfg-name-msg'].textContent;

    // 工程名锁没锁听面板服务的：锁着只读并说明；没锁、或者老版本不报这一项，和以前一样能改
    answer = () => cfgRes({ project_name_locked: true });
    await cf.loadConfig();
    eq('工程名锁 锁着：输入框只读，下面说明原因；名字照样填在里面', lock() + '|' + els['cfg-name'].value, 'true|' + NOTE + '|PLANT-B');
    answer = () => cfgRes({ project_name_locked: false });
    await cf.loadConfig();
    eq('工程名锁 没锁：能改，没有说明', lock(), 'false|');
    answer = () => cfgRes({ project_name_locked: true });
    await cf.loadConfig();
    answer = () => cfgRes({});
    await cf.loadConfig();
    eq('工程名锁 老版本的面板服务不报这一项：按没锁（从锁着的站点换过来也解开）', lock(), 'false|');
    answer = () => cfgRes({ project_name_locked: 'true' });
    await cf.loadConfig();
    eq('工程名锁 不是 true 的值不当锁', lock(), 'false|');
    answer = () => cfgRes({ project_name_locked: true });
    await cf.loadConfig();
    eq('工程名锁 锁着的名字保存时原样带回去', cf.readConfigForm().name, 'PLANT-B');

    // 保存前的对照：只有不止一个站点时才现读清单；以现读到的为准，不用手头那份；读不到就不拦
    const ask = async (rows, fresh, svcs) => {
      calls.length = 0;
      cf.siteRows = rows;
      answer = fresh;
      const said = await cf.sitePortsClashNow(svcs || moved({ backend: 8022 }), '');
      return calls.join(',') + ' → ' + said;
    };
    const list = rows => async () => ({ schema: 1, sites: rows });
    cf.agentInfo = { caps: [] };
    eq('保存前对照 面板服务不认多站点：什么都不发', await ask([A, B], list([A, B])), ' → ');
    cf.agentInfo = { caps: ['sites.v1'] };
    eq('保存前对照 没有清单、或者只有一个站点：什么都不发', [await ask(null, list([A, B])), await ask([A], list([A, B]))].join(' / '), ' →  /  → ');
    eq('保存前对照 不止一个站点：现读一次清单，撞了就说', await ask([A, B], list([A, B])), 'GET /v1/sites → ' + PORT_SAID);
    eq('保存前对照 手头那份说撞、现读的说不撞（那个站点刚换了端口）：不拦',
      await ask([A, B], list([Object.assign({}, A, { ports: { database: 8209, backend: 8222, rs_server: 9298, frontend: 3300 } }), B])), 'GET /v1/sites → ');
    eq('保存前对照 手头那份说不撞、现读的说撞（刚多了一个站点）：拦',
      await ask([A, B], list([A, B, { name: '新站', is_default: false, state: 'configured', dir: '新站', ports: { database: 8209, backend: 8222, rs_server: 9298, frontend: 3300 } }]), moved({ frontend: 3300 })),
      'GET /v1/sites → ' + clashSay('前端端口 3300 已经是站点「新站」的前端端口'));
    eq('保存前对照 清单没读到、答复不认识：不拦，留给面板服务在写入时对照',
      [await ask([A, B], async () => { throw new Error('offline'); }), await ask([A, B], async () => ({ schema: 2, sites: [A, B] })), await ask([A, B], async () => ({ schema: 1 }))].join(' / '),
      'GET /v1/sites →  / GET /v1/sites →  / GET /v1/sites → ');

    // 两个保存按钮。表单里是刚读回来的 PLANT-B 的设置，每次按需要改一两个端口
    let reloads = 0;
    cf.loadConfig = () => { reloads++; };
    const msg = () => els['cfg-msg'].className + '|' + els['cfg-msg'].textContent;
    const setPorts = o => {
      const p = moved(o || {});
      els['cfg-port-db'].value = String(p.database);
      els['cfg-port-be'].value = String(p.backend);
      els['cfg-port-rs'].value = String(p.rs_server);
      els['cfg-port-fe'].value = String(p.frontend);
    };
    // script：路径 → 答复（函数就调用，可以抛错）；没写的路径答空对象
    const run = async (which, rows, ports, script) => {
      calls.length = 0;
      reloads = 0;
      cf.siteRows = rows;
      setPorts(ports);
      els['cfg-msg'].className = '';
      els['cfg-msg'].textContent = '';
      answer = (path, opts) => {
        const key = (opts.method || 'GET') + ' ' + path;
        const a = Object.prototype.hasOwnProperty.call(script, key) ? script[key] : {};
        return typeof a === 'function' ? a(opts) : a;
      };
      await cf[which]();
      return calls.join(', ');
    };
    const SITES = 'GET /v1/sites';
    const SAVE2 = 'PUT /v1/config/services, PUT /v1/config/project';
    const REDEPLOY = 'GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services, PUT /v1/config/project, 等任务 #7, POST /v1/jobs, 切到 overview';
    const running = { 'GET /v1/status': { services: [{ name: 'backend', pid: 4321, state: 'ok' }] }, 'POST /v1/jobs': { job_id: 7 }, 'PUT /v1/config/project': { job_id: 7 } };
    const idle = Object.assign({}, running, { 'GET /v1/status': { services: [{ name: 'backend', pid: 0, state: 'stopped' }] } });
    const fresh = rows => ({ 'GET /v1/sites': { schema: 1, sites: rows } });
    const throws = (code, said) => () => { throw refused(code, said); };

    eq('只保存 只有一个站点：不读站点清单，请求和以前一样', await run('saveConfigOnly', [A], null, {}), SAVE2);
    eq('只保存 不止一个站点、没撞：先读清单再照常保存', [await run('saveConfigOnly', [A, B], null, fresh([A, B])), msg(), reloads].join(' / '),
      SITES + ', ' + SAVE2 + ' / form-msg field-msg ok|设置已保存并同步到底层配置 / 1');
    eq('只保存 新端口撞了别的站点：说出来，什么都不写', [await run('saveConfigOnly', [A, B], { backend: 8022 }, fresh([A, B])), msg(), cf.cfgSaving, els['btn-save-redeploy'].disabled].join(' / '),
      SITES + ' / form-msg field-msg err|' + PORT_SAID + ' / false / false');
    eq('只保存 页面没查出来、面板服务在写端口时拒绝：原话后面说设置没有改动',
      [await run('saveConfigOnly', [A, B], { backend: 8022 }, Object.assign(fresh([B]), { 'PUT /v1/config/services': throws('site_port_conflict', PORT_SAID) })), msg()].join(' / '),
      SITES + ', PUT /v1/config/services / form-msg field-msg err|保存失败: ' + PORT_SAID + '。设置没有改动。');
    eq('只保存 工程代号和别的站点重了：原话后面说清端口那一步已经存了',
      [await run('saveConfigOnly', [A, B], null, Object.assign(fresh([A, B]), { 'PUT /v1/config/project': throws('site_code_taken', CODE_SAID) })), msg(), reloads].join(' / '),
      SITES + ', ' + SAVE2 + ' / form-msg field-msg err|保存失败: ' + CODE_SAID + '。服务端口与数据库设置已经保存，工程参数没有改。 / 0');
    eq('只保存 别的失败（服务还在运行）：话和以前一样',
      [await run('saveConfigOnly', [A], null, { 'PUT /v1/config/services': throws('services_running', '有服务在运行：先全部停止，才能修改服务端口') }), msg()].join(' / '),
      'PUT /v1/config/services / form-msg field-msg err|保存失败: 有服务在运行：先全部停止，才能修改服务端口');

    eq('保存并重新部署 只有一个站点：不读站点清单，步骤和以前一样', await run('saveAndRedeploy', [A], null, running), REDEPLOY);
    eq('保存并重新部署 不止一个站点、没撞：先读清单再照常做', await run('saveAndRedeploy', [A, B], null, Object.assign(fresh([A, B]), running)), SITES + ', ' + REDEPLOY);
    eq('保存并重新部署 新端口撞了别的站点：说出来，服务不停、什么都不写',
      [await run('saveAndRedeploy', [A, B], { frontend: 8009 }, Object.assign(fresh([A, B]), running)), msg(), cf.cfgSaving, els['btn-save-redeploy'].disabled].join(' / '),
      SITES + ' / form-msg field-msg err|' + clashSay('前端端口 8009 已经是站点「PLANT-A」的数据库端口') + ' / false / false');
    eq('保存并重新部署 停了服务以后写端口被拒绝：说设置没有改动、服务已经停了、怎么起回来',
      [await run('saveAndRedeploy', [A, B], { backend: 8022 }, Object.assign(fresh([B]), running, { 'PUT /v1/config/services': throws('site_port_conflict', PORT_SAID) })), msg()].join(' / '),
      SITES + ', GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services / form-msg field-msg err|重新部署失败: ' + PORT_SAID + '。设置没有改动' + STOPPED_SAID + '。');
    eq('保存并重新部署 服务本来就停着：不说「这次已经先停了」',
      [await run('saveAndRedeploy', [A, B], { backend: 8022 }, Object.assign(fresh([B]), idle, { 'PUT /v1/config/services': throws('site_port_conflict', PORT_SAID) })), msg()].join(' / '),
      SITES + ', GET /v1/status, PUT /v1/config/services / form-msg field-msg err|重新部署失败: ' + PORT_SAID + '。设置没有改动。');
    eq('保存并重新部署 工程代号重了：说清端口那一步已经存了、服务已经停了',
      [await run('saveAndRedeploy', [A, B], null, Object.assign(fresh([A, B]), running, { 'PUT /v1/config/project': throws('site_code_taken', CODE_SAID) })), msg()].join(' / '),
      SITES + ', GET /v1/status, POST /v1/jobs, 等任务 #7, ' + SAVE2 + ' / form-msg field-msg err|重新部署失败: ' + CODE_SAID + '。服务端口与数据库设置已经保存，工程参数没有改' + STOPPED_SAID + '。');
    eq('保存并重新部署 别的失败：话和以前一样',
      [await run('saveAndRedeploy', [A], null, Object.assign({}, running, { 'PUT /v1/config/services': throws('bad_request', '数据库 IP 不能为空') })), msg()].join(' / '),
      'GET /v1/status, POST /v1/jobs, 等任务 #7, PUT /v1/config/services / form-msg field-msg err|重新部署失败: 数据库 IP 不能为空');

    // 核对的时候换了站点：这次保存作废，什么都不写，也不往别的站点的页面上写提示
    const left = await run('saveAndRedeploy', [A, B], null, Object.assign({}, running, { 'GET /v1/sites': () => { cf.switchEpoch++; return { schema: 1, sites: [A, B] }; } }));
    eq('保存并重新部署 核对的时候换了站点：不往下做，也不写提示', [left, msg(), cf.cfgSaving].join(' / '), SITES + ' / | / false');
  });
}

// ── 升级只对默认站点（Spec 042）：版本对比和升级的请求不带站点；看着别的站点时入口置灰、不去读读不到的版本；弹窗里写明换的是谁的程序 ──
{
  const srv = read('c0-servers.js'), core = read('c1-core.js'), cmp = read('g2-upgrade-cmp.js'), exe = read('g3-upgrade-exec.js');
  const open = read('g-upgrade-open.js'), acts = read('c3-actions.js'), body = read('b-body.html');
  const lineOf = (src, name) => src.split('\n').find(l => l.startsWith('function ' + name + '('));
  const frags = fs.readdirSync(build).filter(f => /^[a-z]\d?-[\w-]+\.js$/.test(f));

  // 换站点时服务器不变：只拿服务器判断「这份答复还作不作数」，会把上一个站点的答复当成这个站点的。下面两处不是这种判断
  const NOT_STALE = ['if (nextBase !== activeBase) siteRows = null;', 'if (b !== activeBase) html +='];
  const loose = [];
  for (const f of frags) {
    read(f).split('\n').forEach((line, i) => {
      if (!/!==\s*activeBase\b/.test(line) || line.includes('switchEpoch')) return;
      if (!NOT_STALE.some(s => line.includes(s))) loose.push(f + ':' + (i + 1));
    });
  }
  eq('过期判断 比服务器的地方都同时比切换序号（换站点也要作废）', frags.length > 10 ? loose.join(' ') : '片段没读全', '');

  // 源码里所有 api(...) 调用的原文，按括号配对截出来
  const apiCalls = src => {
    const out = [];
    for (let at = 0; ;) {
      const i = src.indexOf('api(', at);
      if (i < 0) break;
      at = i + 4;
      if (i > 0 && /[\w$.]/.test(src[i - 1])) continue;
      let depth = 0, j = i + 3;
      for (; j < src.length; j++) {
        if (src[j] === '(') depth++;
        else if (src[j] === ')' && --depth === 0) break;
      }
      out.push(src.slice(i, j + 1));
    }
    return out;
  };
  const pinned = c => /\bsite: ''/.test(c);
  const upCalls = [];
  for (const f of frags) for (const c of apiCalls(read(f))) if (/^api\(\s*['"`]\/v1\/(?:upgrade|services)\//.test(c)) upCalls.push(c);
  eq('升级这一组 写着路径的请求一共 7 处，都指明默认站点', upCalls.length + '|' + upCalls.filter(c => !pinned(c)).length, '7|0');
  const jobCalls = apiCalls(exe).filter(c => /^api\(\s*['"`]\/v1\/jobs/.test(c));
  eq('升级这一组 提交和跟踪升级任务的请求一共 6 处，都指明默认站点', jobCalls.length + '|' + jobCalls.filter(c => !pinned(c)).length, '6|0');
  eq('升级这一组 带签名的请求（postSvcSigned）指明默认站点', apiCalls(grab(exe, 'postSvcSigned')).map(pinned).join(), 'true');
  eq('升级这一组 不经过 api() 的两个上传函数不改写路径', [grab(exe, 'uploadChunkRaw'), grab(exe, 'uploadReleaseBlob')].some(s => s.includes('sitePath(')), false);

  const OTHER = 'http://10.0.0.9:8600';
  const WHY = '升级目前只对默认站点开放。这个站点用的是新建时拷过来的那份程序，暂时不能在这里升级。';
  const ENTRY_IDS = ['btn-pkg-compare', 'btn-open-upgrade', 'btn-refresh-versions'];
  const mkEl = extra => {
    const attrs = {}, cls = new Set();
    return Object.assign({
      textContent: '', innerHTML: '', value: '', disabled: false,
      getAttribute: k => (k in attrs ? attrs[k] : null),
      setAttribute: (k, v) => { attrs[k] = String(v); },
      hasAttribute: k => k in attrs,
      removeAttribute: k => { delete attrs[k]; },
      classList: { add: c => cls.add(c), remove: c => cls.delete(c), contains: c => cls.has(c), toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)) }
    }, extra || {});
  };
  const els = {};
  for (const id of [...ENTRY_IDS, 'up-site-note', 'svc-upgrade-modal', 'up-key-input']) els[id] = mkEl();
  for (const id of ['cmp-server-select', 'up-peer-select']) els[id] = mkEl({ parentElement: mkEl() });
  els['svc-upgrade-modal'].classList.add('hidden');
  els['up-site-note'].classList.add('hidden');
  const calls = [], toasts = [], did = [];
  let answer = async () => ({});
  const ux = vm.createContext({
    console,
    location: { origin: 'http://10.0.0.5:8600', host: '10.0.0.5:8600' },
    activeBase: '',
    curSite: '',
    siteRows: null,
    switchEpoch: 0,
    cmpServerPref: OTHER,
    peerCompare: { base: null },
    svcVersions: {},
    lastStatus: null,
    upgradeModalSvc: 'backend',
    upgradeKeys: {},
    byId: id => els[id] || null,
    toast: (msg, kind) => { toasts.push(kind + '|' + msg); },
    loadSavedServers: () => [{ base: OTHER }],
    api: async (p, o, base) => { calls.push(p + ' site=' + JSON.stringify(o ? o.site : undefined) + ' @' + (base || '本机')); return answer(p); },
    updatePkgCompareSummary: () => {},
    updatePeerCompareSummary: () => {},
    renderStatus: () => {},
    renderUpgradeModal: () => { did.push('renderUpgradeModal'); },
    syncUpgradeTabs: () => {},
    showModal: id => { did.push('showModal ' + id); els[id].classList.remove('hidden'); },
    renderServerSelect: () => { did.push('renderServerSelect'); },
    loadUpgradeInventory: () => { did.push('loadUpgradeInventory'); },
    loadUpgradeHistory: () => { did.push('loadUpgradeHistory'); }
  });
  vm.runInContext(srv.match(/^const UPGRADE_ENTRY_TIPS = \{[\s\S]*?\n\};\n/m)[0], ux);
  for (const name of ['shownSites', 'upgradeOffWhy', 'upgradeModalOpen', 'renderUpgradeEntries']) vm.runInContext(grab(srv, name), ux);
  for (const name of ['esc', 'setTip', 'setOff']) vm.runInContext(grab(core, name), ux);
  for (const name of ['hostOf', 'setText', 'setHidden']) vm.runInContext(lineOf(core, name), ux);
  for (const name of ['resolveEffectivePeerServer', 'renderCompareServerSelects', 'loadPeerServerVersions', 'loadServiceVersions']) vm.runInContext(grab(cmp, name), ux);
  for (const name of ['upgradeSiteNoteText', 'renderUpgradeSiteNote', 'openUpgradeModal']) vm.runInContext(grab(open, name), ux);

  const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: null, version: '1.4.0', services: null };
  const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: null, version: '1.3.0', services: null };
  const BLANK = { name: '', is_default: true, state: 'unconfigured', dir: '', ports: null, version: '', services: null };

  eq('升级只对默认站点 看着默认站点（只有一个站点、老代理也是）：没有原因，什么都不拦', ux.upgradeOffWhy(), '');
  ux.curSite = 'PLANT-B';
  eq('升级只对默认站点 看着别的站点：给一句原因', ux.upgradeOffWhy(), WHY);

  // 「服务」卡片上和版本、升级有关的三个按钮
  const btns = () => ENTRY_IDS.map(id => [els[id].getAttribute('aria-disabled'), els[id].getAttribute('data-tip')].join('~')).join(' / ');
  ux.siteRows = [A, B];
  ux.renderUpgradeEntries();
  eq('升级入口 看着别的站点：三个按钮都置灰，提示换成原因', btns(), ENTRY_IDS.map(() => 'true~' + WHY).join(' / '));
  ux.curSite = '';
  ux.renderUpgradeEntries();
  eq('升级入口 回到默认站点：都能点，提示换回原来的（「版本推送」本来就没有提示）', btns(), '~选一个本地发布包目录，和服务器上装的版本逐个对比 / ~ / ~刷新当前与对比服务器的版本信息');
  const tipInBody = id => {
    const tag = body.match(new RegExp('<button[^>]*\\bid="' + id + '"[^>]*>'));
    return tag ? ((tag[0].match(/data-tip="([^"]*)"/) || [])[1] || '') : null;
  };
  eq('升级入口 换回去的提示和页面骨架里写的是同一句', JSON.stringify(Object.fromEntries(ENTRY_IDS.map(id => [id, tipInBody(id)]))), vm.runInContext('JSON.stringify(UPGRADE_ENTRY_TIPS)', ux));

  // 对比服务器下拉框：卡片上一个，升级弹窗里一个
  const selState = id => [els[id].disabled, els[id].parentElement.getAttribute('data-tip')].join('~');
  const CMP_TIP = '正在对比待升级服务器 10.0.0.9:8600 的四个服务版本';
  ux.curSite = 'PLANT-B';
  ux.renderCompareServerSelects();
  eq('对比服务器下拉框 看着别的站点：卡片上那个停用并说明原因，弹窗里那个不动', selState('cmp-server-select') + ' / ' + selState('up-peer-select'), 'true~' + WHY + ' / false~' + CMP_TIP);
  ux.curSite = '';
  ux.renderCompareServerSelects();
  eq('对比服务器下拉框 回到默认站点：能选，提示换回来', selState('cmp-server-select'), 'false~' + CMP_TIP);
  eq('对比服务器下拉框 停用时鼠标停在外面那层上能看到原因', read('a2-extra.css').includes('#cmp-server-select:disabled{pointer-events:none;'), true);

  // 升级弹窗里「这次换的是谁的程序」那一行
  const note = rows => { ux.siteRows = rows; ux.renderUpgradeSiteNote(); return els['up-site-note'].textContent + '~' + els['up-site-note'].classList.contains('hidden'); };
  eq('升级弹窗的说明 没有站点清单（老代理）、只有一个站点：不写，不占位置', [note(null), note([A])].join(' / '), '~true / ~true');
  eq('升级弹窗的说明 两个以上站点：写明换的是默认站点的程序，别的站点不跟着变', note([A, B]), '升级换的是默认站点「PLANT-A」的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。~false');
  eq('升级弹窗的说明 默认站点还没配置（没有名字）：不写名字', note([BLANK, B]), '升级换的是默认站点的程序。这台服务器上别的站点各有一份自己的程序，不跟着变。~false');
  eq('升级弹窗的说明 又只剩一个站点：收掉', note([A]), '~true');
  eq('升级弹窗的说明 画弹窗时重写这一行', /function renderUpgradeModal\(\) \{\n  const svc = upgradeModalSvc;\n  renderUpgradeSiteNote\(\);/.test(open), true);
  eq('升级弹窗的说明 页面骨架里有这一行：在目标服务器那一栏后面、对比结论前面，起初不显示',
    [body.split('id="up-site-note"').length - 1, body.indexOf('id="up-srv-bar"') < body.indexOf('id="up-site-note"') && body.indexOf('id="up-site-note"') < body.indexOf('id="up-diff-banner"'),
      body.includes('<div id="up-site-note" class="field-msg hidden" role="note"></div>')].join('|'), '1|true|true');

  // 日志：代理自己的日志（页面上叫「面板」）只有一份，记在默认站点上；别的站点这个来源是空的
  const logView = { innerHTML: '', querySelectorAll: () => [] };
  const lx = vm.createContext({
    console,
    curSite: '', logEpoch: 1, logSource: 'agent', logLevel: 'all', logLines: [], logErr: '', logLoaded: true, logCleared: false,
    logDom: { key: '', upto: 0, rows: false }, logUid: 0, logFollow: true, logUnseen: 0, logFile: '', LOG_KEEP: 800,
    byId: id => (id === 'log-view' ? logView : id === 'log-search' ? { value: '' } : null),
    setText: () => {}, setTip: () => {}, renderLogJump: () => {}, logLv: () => 'info'
  });
  vm.runInContext(acts.match(/^const LOG_SRC_NAME = \{[^\n]*\};$/m)[0], lx);
  vm.runInContext(acts.match(/^const LOG_LV_WORD = \{[^\n]*\};$/m)[0], lx);
  vm.runInContext(acts.match(/^const LOG_LV_SAME = \{[^\n]*\};$/m)[0], lx);
  vm.runInContext(grab(core, 'esc'), lx);
  vm.runInContext(grab(acts, 'logText'), lx);
  vm.runInContext(grab(acts, 'logMatchesFilter'), lx);
  vm.runInContext(grab(acts, 'renderLogs'), lx);
  vm.runInContext(grab(acts, 'copyLogs'), lx);
  let copiedText = '', copiedToast = '';
  lx.navigator = { clipboard: { writeText: async t => { copiedText = t; } } };
  lx.toast = (m, k) => { copiedToast = `${k}:${m}`; };
  const emptyLog = (site, src, patch) => {
    Object.assign(lx, { curSite: site, logSource: src, logLoaded: true, logCleared: false, logErr: '' }, patch || {});
    lx.renderLogs();
    return logView.innerHTML.replace(/<[^>]+>/g, '');
  };
  eq('日志 别的站点上选「面板」：说明这份日志记在默认站点上', emptyLog('PLANT-B', 'agent'), '面板日志只有一份，记在默认站点上。切到默认站点看。');
  eq('日志 别的站点上选「面板」刚清空过：还是这句（不会有新日志接着出现）', emptyLog('PLANT-B', 'agent', { logCleared: true }), '面板日志只有一份，记在默认站点上。切到默认站点看。');
  eq('日志 默认站点上选「面板」、别的站点上选别的来源：和以前一样', [emptyLog('', 'agent'), emptyLog('PLANT-B', 'backend'), emptyLog('PLANT-B', 'job')].join(' / '), '面板还没有日志。 / 后端还没有日志。 / 还没有任务输出。');
  eq('日志 别的站点上选「面板」还在读、读不到：照实说', [emptyLog('PLANT-B', 'agent', { logLoaded: false }), emptyLog('PLANT-B', 'agent', { logErr: '连不上' })].join(' / '), '正在读取面板日志… / 读不到面板日志：连不上');

  asyncCases.push(async () => {
    lx.curSite = '';
    lx.logSource = 'rs_server';
    lx.logLevel = 'warn';
    lx.logLv = ln => (String(ln.level).toLowerCase() === 'warn' ? 'warn' : 'info');
    lx.logLines = [
      { t: '16:00:00', level: 'info', text: 'INFO 普通信息' },
      { t: '16:00:01', level: 'warn', text: 'WARN 未提取出可发布实例' },
      { gap: 3 }
    ];
    await lx.copyLogs();
    eq('日志 复制当前筛选后的非 gap 日志行', copiedText + '|' + copiedToast, '16:00:01 WARN 未提取出可发布实例|ok:已复制 1 行日志');
  });

  asyncCases.push(async () => {
    const reset = site => { ux.curSite = site; calls.length = 0; toasts.length = 0; did.length = 0; };
    ux.siteRows = [A, B];

    // 读本机装的版本：别的站点读不到（代理回 501），不发
    reset('PLANT-B');
    await ux.loadServiceVersions(false);
    eq('读版本信息 看着别的站点：不发请求，也不报错', calls.length + '|' + toasts.length, '0|0');
    reset('');
    answer = async () => ({ services: [{ service: 'backend', installed: { version: '0.1.46' } }] });
    await ux.loadServiceVersions(false);
    eq('读版本信息 看着默认站点：照常读，请求指明默认站点', calls.join(', ') + ' → ' + Object.keys(ux.svcVersions).join(), '/v1/services/versions site="" @本机 → backend');

    // 和另一台服务器比版本：比的是两边的默认站点
    reset('PLANT-B');
    ux.peerCompare = { base: OTHER, host: '10.0.0.9:8600', role: 'target', loading: false, err: '', services: { backend: {} }, runServices: {} };
    await ux.loadPeerServerVersions(true);
    eq('读对比服务器的版本 看着别的站点：不发请求，原来的对比结果收掉', calls.length + '|' + ux.peerCompare.base + '|' + Object.keys(ux.peerCompare.services).length, '0|null|0');
    reset('');
    answer = async p => (p.startsWith('/v1/status') ? { services: [{ name: 'backend', state: 'ok' }] } : { services: [{ service: 'backend', installed: { version: '0.1.47' } }] });
    await ux.loadPeerServerVersions(true);
    eq('读对比服务器的版本 看着默认站点：问的是对方的默认站点', calls.join(', ') + ' → ' + ux.peerCompare.base + '|' + Object.keys(ux.peerCompare.services).join(),
      '/v1/services/versions site="" @' + OTHER + ', /v1/status?summary=1 site="" @' + OTHER + ' → ' + OTHER + '|backend');

    // 打开升级弹窗：入口已经置灰，这里再挡一道
    reset('PLANT-B');
    ux.upgradeModalSvc = 'backend';
    ux.openUpgradeModal('frontend');
    await tick();
    eq('打开升级弹窗 看着别的站点：只说原因，不开窗，什么都不读',
      [toasts.join(), did.length, calls.length, ux.upgradeModalSvc, ux.upgradeModalOpen()].join(' / '), 'info|' + WHY + ' / 0 / 0 / backend / false');
    reset('');
    ux.openUpgradeModal('frontend');
    for (let i = 0; i < 4; i++) await tick();
    eq('打开升级弹窗 看着默认站点：照常打开，读的都是默认站点',
      [toasts.length, did.includes('showModal svc-upgrade-modal'), ux.upgradeModalSvc, ux.upgradeModalOpen(), calls.every(c => c.includes(' site="" ')), calls.length].join(' / '), '0 / true / frontend / true / true / 3');
    els['svc-upgrade-modal'].classList.add('hidden');
  });
}

// ── 增量任务页（Spec 041）：样例就是 deploy-dash-proto 的 jobs-summary-progress.json，代理发什么网页就读什么 ──
{
  const qx = { console };
  vm.createContext(qx);
  const core = read('c1-core.js');
  const lineOf = name => core.split('\n').find(l => l.startsWith('function ' + name + '('));
  for (const name of ['esc', 'icon']) vm.runInContext(grab(core, name), qx);
  for (const name of ['pad2', 'fmtClock', 'parseTs']) vm.runInContext(lineOf(name), qx);
  vm.runInContext(grab(read('c2-status.js'), 'fmtShortTime'), qx);
  vm.runInContext(grab(read('c2-status.js'), 'recentFails'), qx);
  vm.runInContext(read('e2-queue.js'), qx);
  const fx = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'deploy-dash-proto', 'tests', 'fixtures', 'jobs-summary-progress.json'), 'utf8'));
  const now = Date.parse('2026-11-19T15:49:38+08:00');
  const run = fx.rows[0];
  const line = r => `${r.pos} ${r.dbnum} ${r.status.word}${r.status.sub ? ' ' + r.status.sub : ''}`;

  let b = qx.qBars(run.progress);
  eq('增量任务 两组数：解析保存', [b.data.text, b.data.pct, b.data.note].join('|'), '127,564 / 170,086 元素|74|');
  eq('增量任务 两组数：生成模型带失败数', [b.units.text, b.units.pct, b.units.failed].join('|'), '4,131 / 6,772 根|61|2');
  b = qx.qBars({ stage: 'model_generate', units_done: 30, units_total: 412 });
  eq('增量任务 只有一组：另一条不画', [b.data, b.units.text, b.units.pct].join('|'), '|30 / 412 根|7');
  b = qx.qBars({ stage: 'ingest_and_generate', data_done: 52310, units_done: 1204 });
  eq('增量任务 没有总数：只写已完成的数，不给百分比', [b.data.text, b.data.pct, b.data.vague, b.units.text, b.units.pct].join('|'),
    '已存 52,310 元素 · 总数统计中||true|已完成 1,204 根 · 总数统计中|');
  eq('增量任务 没有总数：卡片底下说不估剩余', qx.qRunHtml(Object.assign({}, run, { progress: { stage: 'ingest_and_generate', data_done: 52310 } }), false, now).includes('总数出来前只显示已完成的数和已用时间'), true);
  b = qx.qBars({ stage: 'ingest_and_generate', data_total: 170086, units_done: 12 });
  eq('增量任务 解析中：数据还是 0 时写说明', [b.data.text, b.data.pct, b.data.note].join('|'), '0 / 170,086 元素|0|解析中，解析完才开始写库');
  b = qx.qBars({ stage: 'ingest_and_generate' });
  eq('增量任务 解析中：一个数都还没有也画数据条', [b.data.text, b.data.fill, b.data.note, b.units].join('|'), '—|0|解析中，解析完才开始写库|');
  eq('增量任务 不在解析那一步：不写解析中', qx.qBars({ stage: 'drain_lanes', data_done: 0, data_total: 10 }).data.note, '');
  b = qx.qBars(undefined);
  eq('增量任务 没有进度格子：两条都不画', [b.data, b.units].join('|'), '|');
  eq('增量任务 没有进度格子：概览卡片照旧画曲线', qx.qMiniBars(undefined), '');
  eq('增量任务 没有进度格子：正在跑卡片不画条、不画步骤', /q-bar-row|q-steps/.test(qx.qRunHtml(Object.assign({}, run, { progress: undefined }), false, now)), false);
  eq('增量任务 百分比向下取整', qx.qPct(127564, 170086), 74);
  eq('增量任务 已完成比总数多：封顶 100', qx.qPct(7000, 6772), 100);
  eq('增量任务 总数是 0：不给百分比', qx.qPct(0, 0), null);
  eq('增量任务 一个没完成：0%', qx.qPct(0, 6772), 0);
  eq('增量任务 概览卡片的两根小条', /解析.*width:74%.*<b>74%<\/b>.*模型.*width:61%.*<b>61%<\/b>/.test(qx.qMiniBars(run.progress)), true);
  eq('增量任务 概览卡片 超过总数也不超过 100%', /width:100%.*<b>100%<\/b>/.test(qx.qMiniBars({ units_done: 9, units_total: 8 })), true);
  b = qx.qBars({ stage: 'dependency_write', data_done: 42252, data_total: 42252, dependency_done: 3, dependency_total: 1068, units_done: 2784, units_total: 6217 });
  eq('增量任务 目录依赖：有总数画一条，按笔数', [b.dep.text, b.dep.pct, b.dep.fill, b.dep.vague].join('|'), '3 / 1,068 笔|0|0|false');
  eq('增量任务 目录依赖：解析保存那条照旧', [b.data.text, b.data.pct].join('|'), '42,252 / 42,252 元素|100');
  eq('增量任务 目录依赖：分子超过分母也封顶', qx.qBars({ dependency_done: 70, dependency_total: 68 }).dep.text, '68 / 68 笔');
  eq('增量任务 目录依赖：没有总数、总数是 0、老后端，都不画',
    [qx.qBars({ stage: 'dependency_write', dependency_done: 3 }).dep, qx.qBars({ dependency_done: 0, dependency_total: 0 }).dep, qx.qBars(run.progress).dep].join('|'), '||');
  const depCard = qx.qRunHtml(Object.assign({}, run, { progress: { stage: 'dependency_write', data_done: 42252, data_total: 42252, dependency_done: 534, dependency_total: 1068, units_done: 2784, units_total: 6217 } }), false, now);
  eq('增量任务 目录依赖：在跑卡片三条，解析保存、目录依赖、生成模型依次排', /q-bar-label">解析保存<[\s\S]*q-bar-label">目录依赖<[\s\S]*q-bar-label">生成模型</.test(depCard), true);
  eq('增量任务 目录依赖：条上写笔数与百分比', /534 \/ 1,068 笔<\/span><span class="q-bar-pct">50%/.test(depCard), true);
  eq('增量任务 目录依赖：概览卡片还是两根小条', /依赖/.test(qx.qMiniBars({ data_done: 1, data_total: 2, dependency_done: 1, dependency_total: 2 })), false);

  const card = qx.qRunHtml(run, true, now);
  eq('增量任务 节点带出：写节点号', card.includes('节点 24381/535 带出'), true);
  eq('增量任务 节点带出：系统库进度', card.includes('节点带出：系统库 5 / 5 已完成 → 库 7997 在跑'), true);
  eq('增量任务 系统库有失败的也写出来', qx.qRunHtml(Object.assign({}, run, { prerequisites: { total: 5, done: 3, failed: 1 } }), false, now).includes('系统库 3 / 5 已完成，失败 1'), true);
  eq('增量任务 暂停中照样跑的库：标「暂停中放行」', [card.includes('暂停中放行'), qx.qRunHtml(run, false, now).includes('暂停中放行')].join(), 'true,false');
  eq('增量任务 开始时刻与已用时间', card.includes(`开始 ${qx.fmtClock(Date.parse(run.progress.started_at))} · 已用 3:12`), true);
  eq('增量任务 不估剩余时间', /还要|预计|剩下/.test(card), false);
  eq('增量任务 首次导入的步骤条', qx.qSteps('初始化', 'ingest_and_generate').map(s => s.label + ':' + s.state).join(' '),
    '复核:done 解析保存:now 生成模型:now 目录依赖:todo 等待写入完成:todo 核对:todo 收尾提交:todo');
  eq('增量任务 目录依赖那一步：模型根数没满，生成模型还在走', qx.qSteps('增量', 'dependency_closure', { data_done: 42252, data_total: 42252, units_done: 2784, units_total: 6217 }).map(s => s.label + ':' + s.state).join(' '),
    '复核:done 解析保存:done 生成模型:now 目录依赖:now 等待写入完成:todo 核对:todo 收尾提交:todo');
  eq('增量任务 目录依赖那一步：元素还没写完，解析保存也不打勾', qx.qSteps('增量', 'dependency_index', { data_done: 0, data_total: 6643, units_done: 656, units_total: 954 }).slice(0, 4).map(s => s.label + ':' + s.state).join(' '),
    '复核:done 解析保存:now 生成模型:now 目录依赖:now');
  eq('增量任务 目录依赖那一步：根数满了才打勾', qx.qSteps('初始化', 'dependency_index', { units_done: 6772, units_total: 6772 }).filter(s => s.state === 'now').map(s => s.label).join(), '目录依赖');
  eq('增量任务 增量那一路的目录依赖：按增量画', qx.qSteps('增量', 'dependency_closure').map(s => s.label + ':' + s.state).join(' '),
    '复核:done 定会话窗口:done 收集变更:done 暂存应用:done 目录依赖:now 提交对账:todo 模型增量:todo 等待写入完成:todo 收尾提交:todo');
  const dep = qx.qRunHtml(Object.assign({}, run, { progress: Object.assign({}, run.progress, { stage: 'dependency_closure' }) }), false, now);
  eq('增量任务 目录依赖那一步：画步骤条、不露后端的名字', [/q-steps/.test(dep), dep.includes('步骤：目录依赖'), dep.includes('dependency_closure')].join(), 'true,true,false');
  eq('增量任务 后端会报的步骤名都给中文', ['dependency_closure', 'write_marker', 'durable_pending', 'room_calculator'].map(s => qx.qStageWord(s)).join(' '), '目录依赖 开始 等待写入完成 算房间');
  eq('增量任务 批次模型半边与收尾前那几步也给中文（不再露出「步骤：units」）',
    ['units', 'side_actions', 'pre_generation', 'generation', 'post_generation_aabb', 'equip_derived', 'mdb_reload', 'commit'].map(s => qx.qStageWord(s)).join(' | '),
    '生成模型 | 位姿 / 删除 / 级联 | 准备生成模型 | 生成模型 | 更新包围盒 | 算设备派生量 | 重读 MDB 声明 | 写回');
  eq('增量任务 增量批次走了首次导入的路：按实际步骤画', qx.qSteps('增量', 'drain_lanes', { data_done: 10, data_total: 10 }).map(s => s.label + ':' + s.state).join(' '),
    '复核:done 解析保存:done 生成模型:done 目录依赖:done 等待写入完成:now 核对:todo 收尾提交:todo');
  eq('增量任务 durable_pending 映射到等待写入完成，步骤条不消失', qx.qSteps('初始化', 'durable_pending').filter(s => s.state === 'now').map(s => s.label).join(), '等待写入完成');
  eq('增量任务 增量流程的 generation / rooms 子阶段不让步骤条消失',
    [qx.qSteps('增量', 'generation').filter(s => s.state === 'now').map(s => s.label).join(),
     qx.qSteps('增量', 'rooms').filter(s => s.state === 'now').map(s => s.label).join(),
     qx.qSteps('补模型', 'units').filter(s => s.state === 'now').map(s => s.label).join()].join(' | '),
    '模型增量 | 模型增量 | 生成模型');
  eq('增量任务 整库重建先清库', qx.qSteps('重新解析', 'wipe_reinit').map(s => s.label + ':' + s.state).slice(0, 3).join(' '), '复核:done 清库:now 解析保存:todo');
  eq('增量任务 只生成模型的步骤条', qx.qSteps('补模型', 'model_generate').map(s => s.label + ':' + s.state).join(' '), '排模型:done 生成模型:now 等待写入完成:todo 收尾提交:todo');
  eq('增量任务 刚开始的批次停在复核', qx.qSteps('增量', 'data_parse')[0].state, 'now');
  eq('增量任务 认不出的步骤：不画步骤条', qx.qSteps('增量', 'something_new'), null);
  const stepLabels = (intent, stage, p) => { const s = qx.qSteps(intent, stage, p); return s ? s.map(x => x.label).join(' ') : ''; };
  const incFlow = '复核 定会话窗口 收集变更 暂存应用 目录依赖 提交对账 模型增量 等待写入完成 收尾提交';
  const modelFlow = '排模型 生成模型 等待写入完成 收尾提交';
  eq('增量 durable_pending / task_end 留在增量步骤条，不串到首次导入', [stepLabels('增量', 'durable_pending'), stepLabels('增量', 'task_end')].join(' || '), incFlow + ' || ' + incFlow);
  eq('补模型 durable_pending / task_end / write_marker 留在补模型步骤条', [stepLabels('补模型', 'durable_pending'), stepLabels('补模型', 'task_end'), stepLabels('补模型', 'write_marker')].join(' || '), modelFlow + ' || ' + modelFlow + ' || ' + modelFlow);
  eq('增量 durable_pending 停在等待写入完成，步骤里没有解析保存和核对', qx.qSteps('增量', 'durable_pending').filter(s => s.state === 'now').map(s => s.label).join() + '|' + stepLabels('增量', 'durable_pending').includes('解析保存') + '|' + stepLabels('增量', 'task_end').includes('核对'), '等待写入完成|false|false');
  eq('补模型 write_marker 与 data_parse 停在排模型', [qx.qSteps('补模型', 'write_marker'), qx.qSteps('补模型', 'data_parse')].map(s => s.filter(x => x.state === 'now').map(x => x.label).join()).join(' | '), '排模型 | 排模型');
  eq('增量 commit 停在提交对账，不提前点亮模型增量', qx.qSteps('增量', 'commit').filter(s => s.state === 'now').map(s => s.label).join() + '|' + qx.qSteps('增量', 'commit').filter(s => s.label === '模型增量').map(s => s.state).join(), '提交对账|todo');
  eq('增量带解析数字时 commit 与 rooms 落在首次导入的收尾提交', [qx.qSteps('增量', 'commit', { data_done: 10, data_total: 10 }), qx.qSteps('增量', 'rooms', { data_done: 3, data_total: 3 })].map(s => s.map(x => x.label).join(' ') + '#' + s.filter(x => x.label === '收尾提交').map(x => x.state).join()).join(' | '),
    '复核 解析保存 生成模型 目录依赖 等待写入完成 核对 收尾提交#now | 复核 解析保存 生成模型 目录依赖 等待写入完成 核对 收尾提交#now');
  eq('增量 stage_apply 在目录依赖之前', qx.qSteps('增量', 'stage_apply').map(s => s.label + ':' + s.state).slice(2, 5).join(' '), '收集变更:done 暂存应用:now 目录依赖:todo');
  eq('不认识的意图或没收录的阶段不借用别的步骤条', [qx.qSteps('其他', 'task_end'), qx.qSteps('增量', 'verify'), qx.qSteps('补模型', 'identity_check')].every(s => s === null), true);
  eq('增量任务 认不出的步骤：照原样写步骤名', qx.qStageWord('something_new'), 'something_new');

  eq('增量任务 五种来源', ['node_generate', 'manual', 'rollback', 'rescan', 'trigger'].map(s => qx.qSourceWord(s)).join(' '), '节点带出 人工 重启恢复 巡检 文件变更');
  eq('增量任务 要做的', ['初始化', '增量', '重新解析', '补模型', 'other'].map(s => qx.qIntentWord(s)).join(' '), '首次导入 增量 整库重建 只生成模型 other');
  eq('增量任务 会话区间（只生成模型写「到 N」）', fx.rows.map(r => qx.qRange(r)).join(' | '), '1 → 448 | 112 → 115 | 到 39 | 88 → 90');
  eq('增量任务 会话区间 没有起点 / 都没有', [qx.qRange({ intent: '增量', end_sesno: 9 }), qx.qRange({ intent: '增量' })].join(' | '), '到 9 | —');
  eq('增量任务 类型', ['DESI', 'CATA', 'DICT', 'SYST', 'ISOD', ''].map(t => qx.qTypeWord(t)).join(' | '), 'DESI 设计库 | CATA 系统库 | DICT 字典库 | SYST 系统库 | ISOD 轴测图库 | —');

  let rows = qx.qTableRows(fx, now);
  eq('增量任务 队列表：在跑的不进表，暂停时不是节点带出的写「暂停中」，挂起的排最后', rows.map(r => line(r) + ' ' + r.wait).join(' | '),
    '— 7333 暂停中 4:12 | — 8000 暂停中 2:05 | — 7998 挂起 等系统库 7333 0:30');
  const node = { dbnum: 8001, state: 'queued', intent: '初始化', since: '2026-11-19T15:49:18+08:00', db_type: 'DESI', start_sesno: 1, end_sesno: 57,
    source: 'node_generate', pause_release: 'node_generate', origin_refno: '17496/102', prerequisites: { total: 3, done: 1, failed: 0 } };
  rows = qx.qTableRows(Object.assign({}, fx, { rows: [run, fx.rows[1], fx.rows[2], node, fx.rows[3]] }), now);
  eq('增量任务 暂停时只有节点带出的行写「放行」并排最前', rows.map(r => line(r) + ' ' + r.source).join(' | '),
    '1 8001 放行 下一个跑 节点带出 | — 7333 暂停中 巡检 | — 8000 暂停中 人工 | — 7998 挂起 等系统库 7333 巡检');
  eq('增量任务 放行的行高亮、挂起的行标黄', rows.map(r => r.tone).join(','), 'release,,,held');
  eq('增量任务 节点带出的行写系统库走到哪', rows[0].prereq, '系统库 1 / 3');
  const essential = { dbnum: 8191, state: 'queued', intent: '初始化', since: '2026-11-19T15:49:18+08:00', db_type: 'SYST', start_sesno: 1, end_sesno: 1512,
    source: 'rescan', pause_release: 'essential' };
  rows = qx.qTableRows(Object.assign({}, fx, { rows: [run, fx.rows[1], essential] }), now);
  eq('增量任务 暂停时系统库首载也放行，提示说的是系统库', [line(rows[0]), rows[0].tone, rows[0].status.tip].join(' | '),
    '1 8191 放行 下一个跑 | release | 系统库、字典库还没入过库：增量同步暂停时也先把它们放进库里');
  // ADR-110：后端启动那一轮要把必备数据库追到文件的最新会话，增量同步暂停着也照做——队列行的 pause_release 是 startup
  const startupRow = { dbnum: 8191, state: 'queued', intent: '增量', since: '2026-11-19T15:49:18+08:00', db_type: 'SYST', start_sesno: 1457, end_sesno: 1512,
    source: 'rescan', pause_release: 'startup' };
  rows = qx.qTableRows(Object.assign({}, fx, { rows: [run, fx.rows[1], startupRow] }), now);
  eq('增量任务 暂停时启动那一轮的必备数据库也放行，提示说的是启动时追到最新会话', [line(rows[0]), rows[0].tone, rows[0].status.tip].join(' | '),
    '1 8191 放行 下一个跑 | release | 启动时把必备数据库追到文件的最新会话：增量同步暂停时也照做');
  const open = Object.assign({}, fx, { paused: false, rows: [run, fx.rows[1], Object.assign({}, fx.rows[2], { waiting_on: [7333, 7334] }), node, fx.rows[3]] });
  rows = qx.qTableRows(open, now);
  eq('增量任务 没暂停：按原顺序编位次，节点带出也只是排队', rows.map(line).join(' | '),
    '1 7333 排队 | 2 8000 排队 等系统库 7333、7334 | 3 8001 排队 | — 7998 挂起 等系统库 7333');
  eq('增量任务 没暂停：没有高亮的放行行', rows.map(r => r.tone).join(','), ',,,held');

  // Spec 043：派发门关着时排着的行带 waiting_on_link；被暂停挡着的后端不报，照旧写「暂停中」
  const down = { reason: 'down', since: '2026-11-19T15:40:05+08:00' };
  const downAt = qx.fmtClock(Date.parse(down.since));
  const gated = r => Object.assign({}, r, { waiting_on_link: down });
  rows = qx.qTableRows(Object.assign({}, fx, { paused: false, rows: [run, gated(fx.rows[1]), gated(fx.rows[2]), fx.rows[3]] }), now);
  eq('增量任务 库连接断着：排着的行写「等库连接」和从几点断的，位次照旧', rows.map(line).join(' | '),
    `1 7333 等库连接 等库连接恢复（自 ${downAt}） | 2 8000 等库连接 等库连接恢复（自 ${downAt}） | — 7998 挂起 等系统库 7333`);
  eq('增量任务 库连接断着：状态标黄', rows.map(r => r.status.tone).join(','), 'warn,warn,warn');
  rows = qx.qTableRows(Object.assign({}, fx, { rows: [run, fx.rows[1], fx.rows[2], gated(node), fx.rows[3]] }), now);
  eq('增量任务 暂停中又断库：放行的行写「等库连接」，其余照旧「暂停中」', rows.map(line).join(' | '),
    `1 8001 等库连接 等库连接恢复（自 ${downAt}） | — 7333 暂停中 | — 8000 暂停中 | — 7998 挂起 等系统库 7333`);
  eq('增量任务 暂停中又断库：放行的行照旧高亮', rows[0].tone, 'release');
  const settling = { reason: 'settling', since: '2026-11-19T15:47:05+08:00', until: '2026-11-19T15:50:05+08:00' };
  eq('增量任务 库连接的几种等法', [qx.qLinkWait(settling), qx.qLinkWait({ reason: 'unknown' }), qx.qLinkWait({ reason: 'down' }), qx.qLinkWait(null)].join(' | '),
    `库连接刚恢复，${qx.fmtClock(Date.parse(settling.until))} 落定后开工 | 等库连接（还没探到） | 等库连接恢复 | `);
  eq('增量任务 队列表的行把字转义', qx.qRowHtml(qx.qTableRows({ rows: [{ dbnum: 1, state: 'queued', intent: '<b>', source: 'x&y' }] }, now)[0]).includes('&lt;b&gt;</span>') , true);
  eq('增量任务 没有队列数据：空表', qx.qTableRows(null, now).length, 0);

  const rec = qx.qRecentHtml(fx.recent, true);
  eq('增量任务 最近完成：成功的写做了什么、用时与变化', /q-recent-row ok.*<b>7997<\/b>　增量 447 → 448<\/span><span class="q-recent-meta">12\.6 s　.*新增 1 · 修改 1 · 模型 2 根/.test(rec), true);
  eq('增量任务 最近完成：失败的写失败与原因', /q-recent-row bad.*<b>8000<\/b>　只生成模型 到 39<\/span><span class="q-recent-meta">失败　.*2 根元素生成失败/.test(rec), true);
  eq('增量任务 最近完成：用时过一分钟写分秒', qx.qRecentHtml([{ dbnum: 1, ok: true, ms: 287000 }], true).includes('4:47'), true);
  eq('增量任务 最近完成：没读到任务列表不说「没有」', qx.qRecentHtml(undefined, false).includes('还没读到后端的任务列表'), true);
  eq('增量任务 最近完成：读到了但是空的', qx.qRecentHtml([], true).includes('近 24 小时没有做完的任务'), true);
  const multiRec = qx.qRecentHtml([
    { dbnum: 7352, ok: true, intent: '增量', start_sesno: 61, end_sesno: 62, ms: 12600, note: '新增 1 · 修改 1' },
    { dbnum: 1112, ok: true, intent: '初始化', start_sesno: 0, end_sesno: 39, ms: 248300, note: '保存 170,086 个元素' }
  ], true);
  eq('增量任务 最近完成：多批耗时对比写平均与最慢库号及相对耗时条',
    multiRec.includes('q-recent-summary') && multiRec.includes('最慢 库 1112（4:08）') && multiRec.includes('q-recent-bar-fill" style="width:100%"'),
    true);
  eq('增量任务 最近完成：没有耗时数字时不画耗时汇总条', qx.qRecentHtml([{ dbnum: 8000, ok: false, intent: '增量', note: '失败' }], true).includes('q-recent-summary'), false);

  // failures_24h 新的在前：状态页提示、增量页「库 X 失败」、失败弹窗都把第一条当最近那次
  const fail = (dbnum, at) => ({ dbnum, at, message: '' });
  const failOrder = list => qx.recentFails({ failures_24h: list }).map(f => f.dbnum).join();
  eq('近 24 小时失败 后端给的新的在前：照旧', failOrder([fail(7997, '2026-11-20T16:37:27+08:00'), fail(8000, '2026-11-20T16:19:34+08:00')]), '7997,8000');
  eq('近 24 小时失败 旧的在前的也排成新的在前', failOrder([fail(8000, '2026-11-20T16:19:34+08:00'), fail(7997, '2026-11-20T16:37:27+08:00')]), '7997,8000');
  eq('近 24 小时失败 没有时刻、时刻读不懂的排最后，彼此保持原次序', failOrder([fail(1, null), fail(2, '2026-11-20T16:00:00+08:00'), fail(3, 'x')]), '2,1,3');
  eq('近 24 小时失败 没读到任务摘要：空', [qx.recentFails(null).length, qx.recentFails({}).length].join(), '0,0');
  const given = [fail(8000, '2026-11-20T16:19:34+08:00'), fail(7997, '2026-11-20T16:37:27+08:00')];
  qx.recentFails({ failures_24h: given });
  eq('近 24 小时失败 不改代理给的数组', given.map(f => f.dbnum).join(), '8000,7997');
  eq('近 24 小时失败 网页不再把最后一条当最近那次', /fails\[fails\.length - 1\]|fails\.slice\(\)\.reverse\(\)/.test(read('c2-status.js') + read('e2-queue.js')), false);

  const markup = read('b-body.html');
  eq('增量任务 页签排在「概览与日志」后面', /data-view="overview"[^\n]*\n\s*<button class="seg-btn" data-view="queue" onclick="switchView\('queue'\)">增量任务/.test(markup), true);
  eq('增量任务 概览卡片有「看队列 →」', /onclick="switchView\('queue'\)">看队列 →<\/button>/.test(markup), true);
  eq('增量任务 切页认得这一页', /const VIEWS = \[[^\]]*'queue'/.test(read('c3-actions.js')), true);

  eq('库阶段不是执行步骤', [qx.isDataPhase('system'), qx.isDataPhase('catalog'), qx.isDataPhase('design'), qx.isDataPhase('解析'), qx.isDataPhase('')].join(','), 'true,true,true,false,false');
  const barePhase = (phase, stage) => qx.qRunHtml({ dbnum: 9, state: 'running', intent: '增量', phase, progress: stage ? { stage } : null }, false, now);
  eq('在跑卡片不把库阶段 system/catalog/design 当步骤名', [barePhase('design'), barePhase('catalog'), barePhase('system')].every(h => !/步骤：|design|catalog|system/.test(h)), true);
  eq('在跑卡片没有步骤名时仍写出模拟驱动的中文阶段', barePhase('解析').includes('解析'), true);
  eq('在跑卡片有步骤名时写中文步骤、不写库阶段', [/步骤：写回/.test(barePhase('design', 'commit')), barePhase('design', 'commit').includes('design')].join(), 'true,false');
  const blockedRow = { dbnum: 8000, state: 'queued', intent: '增量', db_type: 'DESI', waiting_on: [7333], waiting_on_blocked: [7333] };
  const blockedStatus = qx.qStatus(blockedRow, false, false);
  eq('前置库失败停跑：排队行标红「前置已停」', [blockedStatus.word, blockedStatus.tone, blockedStatus.sub].join('|'), '前置已停|bad|前置库 7333 失败停跑');
  eq('前置库失败停跑：队列表用红色芯片', qx.qRowHtml(qx.qTableRows({ paused: false, rows: [blockedRow] }, now)[0]).includes('chip bad'), true);
  eq('前置库失败停跑：缺省或空数组保持排队；挂起行仍写挂起', [qx.qStatus({ state: 'queued' }, false, false).word, qx.qStatus({ state: 'queued', waiting_on_blocked: [] }, false, false).word, qx.qStatus({ state: 'held', waiting_on_blocked: [1] }, false, false).word].join(' '), '排队 排队 挂起');

  const qDom = {};
  const qRec = { text: {}, html: {}, off: {}, tone: {}, pop: '' };
  const qCls = () => ({ toggle() {}, add() {}, remove() {}, contains() { return false; } });
  qx.byId = id => qDom[id] || (qDom[id] = { classList: qCls(), className: '', textContent: '', setAttribute() {}, getAttribute() { return null; }, hasAttribute() { return false; }, removeAttribute() {} });
  qx.setText = (id, t) => { qRec.text[id] = t; };
  qx.setHtml = (id, h) => { qRec.html[id] = h; };
  qx.setHidden = () => {};
  qx.setOff = (id, off, tip) => { qRec.off[id] = (off ? 'off' : 'on') + '|' + (tip || ''); };
  qx.setTip = () => {};
  qx.setLink = () => {};
  qx.kpiTone = (id, t) => { qRec.tone[id] = t || ''; };
  qx.srvNow = () => now;
  qx.doctorFinding = null;
  qx.recentNotices = [];
  qx.TICK_TIP = '';
  qx.hist = [];
  qx.enabledSvcs = () => [];
  qx.svcActing = () => false;
  qx.activeJob = () => null;
  qx.rootDisk = () => null;
  qx.systemDisk = () => null;
  qx.tickCells = () => [];
  qx.ticksHtml = () => '';
  qx.sparkSvg = () => '';
  qx.plantUiLinks = () => ({ plantUi: '', why: '', backend: '' });
  qx.URL = URL;
  qx.Pop = { open: (_a, html) => { qRec.pop = html; } };
  qx.curView = 'overview';
  const c2src = read('c2-status.js');
  for (const name of ['backendNoDb', 'backendUnresponsive', 'flagHtml', 'deriveProblems', 'openFailList', 'renderKpis', 'renderSubRow']) vm.runInContext(grab(c2src, name), qx);
  vm.runInContext(grab(read('c1-core.js'), 'safeUrl'), qx);

  const be = (extra) => ({ services: [Object.assign({ name: 'backend', state: 'stopped', pid: 0 }, extra)] });
  eq('backendUnresponsive 健康检查没通过', qx.backendUnresponsive(be({ state: 'bad', pid: 4, reason_code: 'health_failed' })), true);
  eq('backendUnresponsive 有进程但不是正常', qx.backendUnresponsive(be({ state: 'waiting', pid: 4 })), true);
  eq('backendUnresponsive 进程不在', qx.backendUnresponsive(be({ state: 'stopped', pid: 0, reason_code: 'not_running' })), false);
  eq('backendUnresponsive 连不上数据库不算', qx.backendUnresponsive(be({ state: 'bad', pid: 4, reason_code: 'db_disconnected' })), false);
  eq('backendUnresponsive 正常或没有后端', qx.backendUnresponsive(be({ state: 'ok', pid: 4 })) === false && qx.backendUnresponsive({ services: [] }) === false, true);

  qx.renderSubRow(Object.assign(be({ state: 'bad', pid: 15, reason_code: 'health_failed' }), { drift: [] }), { down: false });
  eq('队列开关 健康检查未响应', qRec.off['queue-toggle'], 'off|后端健康检查未响应，现在改不了');
  qx.renderSubRow(Object.assign(be({ state: 'stopped', pid: 0 }), { drift: [] }), { down: false });
  eq('队列开关 进程不在才写没在跑', qRec.off['queue-toggle'], 'off|后端没在跑，现在改不了');
  qx.renderSubRow(Object.assign(be({ state: 'bad', pid: 15, reason_code: 'db_disconnected' }), { drift: [] }), { down: false });
  eq('队列开关 连不上数据库优先', qRec.off['queue-toggle'], 'off|后端连不上数据库，现在改不了');

  const kCtx = { o: { key: 'ok' }, problems: [] };
  const hostless = extra => Object.assign({ guard: {}, host: {}, drift: [] }, be(extra));
  qx.renderKpis(hostless({ state: 'bad', pid: 20, reason_code: 'health_failed' }), kCtx);
  eq('概览任务卡 健康检查未响应', qRec.html['kpi-job-f1'], '后端健康检查未响应');
  qx.renderKpis(hostless({ state: 'stopped', pid: 0 }), kCtx);
  eq('概览任务卡 进程不在', qRec.html['kpi-job-f1'], '后端没在跑');
  qx.renderKpis(hostless({ state: 'bad', pid: 20, reason_code: 'db_disconnected' }), kCtx);
  eq('概览任务卡 连不上数据库', qRec.html['kpi-job-f1'], '后端连不上数据库');

  const rowOf = (phase, stage) => ({
    services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
    jobs_summary: {
      running: 1, queued: 0, held: 0, paused: false,
      rows: [{ state: 'running', dbnum: 7997, intent: '增量', phase, since: 'not-a-time', progress: stage ? { stage } : null }],
      failures_24h: [], done_24h: { ok: 1, failed: 0 }
    }
  });
  qx.renderKpis(rowOf('design', 'commit'), kCtx);
  eq('概览任务卡 没时刻时写步骤中文、不露库阶段', /写回/.test(qRec.html['kpi-job-f1']) && !/design/.test(qRec.html['kpi-job-f1']), true);
  qx.renderKpis(rowOf('design', ''), kCtx);
  eq('概览任务卡 只有库阶段时不写 design', /design/.test(qRec.html['kpi-job-f1']), false);
  qx.renderKpis(rowOf('解析', ''), kCtx);
  eq('概览任务卡 模拟驱动的中文阶段照旧写', /解析/.test(qRec.html['kpi-job-f1']), true);

  const withFails = (fails, failed) => ({
    services: [{ name: 'backend', state: 'ok', pid: 1 }], guard: {}, host: {},
    jobs_summary: { running: 0, queued: 0, rows: [], failures_24h: fails, done_24h: { ok: 1, failed } }
  });
  qx.renderKpis(withFails([{ dbnum: 1, message: 'a', at: '2026-11-20T16:00:00+08:00' }], 3), kCtx);
  eq('概览任务卡 失败次数取明细与 done_24h 的较大值，有明细就弹浮层', /data-act="fails"/.test(qRec.html['kpi-job-f2']) && /24 小时失败 3/.test(qRec.html['kpi-job-f2']) && qRec.tone['kpi-job'] === 'bad', true);
  qx.renderKpis(withFails([], 2), kCtx);
  eq('概览任务卡 只有 done_24h 失败数时红按钮跳增量任务', /data-act="fails"/.test(qRec.html['kpi-job-f2']) === false && /switchView\('queue'\)/.test(qRec.html['kpi-job-f2']) && /24 小时失败 2/.test(qRec.html['kpi-job-f2']) && qRec.tone['kpi-job'] === 'bad', true);
  qx.renderKpis(withFails([], 0), kCtx);
  eq('概览任务卡 没有失败不标红', qRec.html['kpi-job-f2'] === '' && qRec.tone['kpi-job'] === '', true);

  const problemOf = js => qx.deriveProblems({ services: [], guard: {}, host: {}, drift: [], jobs_summary: js }, null, false).find(p => p.key === 'fails');
  const both = problemOf({ failures_24h: [{ dbnum: 9, message: '写库失败', at: '2026-11-20T16:00:00+08:00' }], done_24h: { failed: 4, ok: 1 } });
  eq('问题条 失败次数取较大值，主按钮去增量任务', both.text + '|' + both.sub + '|' + both.act.label, '后端任务近 24 小时失败 4 次|写库失败|看增量任务');
  const jumped = [];
  qx.switchView = name => jumped.push(name);
  both.act.run();
  eq('问题条 主按钮切到 queue', jumped.join(), 'queue');
  const onlyDc = problemOf({ failures_24h: [], done_24h: { failed: 2, ok: 1 } });
  eq('问题条 只有 done_24h 失败也列出来', onlyDc.text + '|' + onlyDc.sub, '后端任务近 24 小时失败 2 次|');
  eq('问题条 没有失败不列', !!problemOf({ failures_24h: [], done_24h: { failed: 0, ok: 1 } }), false);

  // ADR-110 必备数据（SYST 等）：后端每次启动都要把它们入库，没全部入库站点不算起好。状态里 backend 多三格：
  // essential_verdict（ready / loading / failed / off，老后端老代理不报）、essential_reason、essential_counts。
  const essSt = bh => ({ services: [{ name: 'backend', state: 'ok', pid: 4 }], guard: {}, host: {}, drift: [],
    backend: Object.assign({ status: 'ok', degraded_sections: [], mdb_closure_status: 'ok' }, bh) });
  const essProblems = bh => qx.deriveProblems(essSt(bh), null, false);
  let ep = essProblems({ status: 'degraded', essential_verdict: 'failed', essential_reason: 'DICT 5100：入库失败 3 次，已停止自动重试：文件被占用',
    essential_counts: { total: 17, reached: 16, failed: 1, behind: 0 } });
  eq('问题条 必备数据没全部入库：只列一条红的，说原因和几个库，不另列说不出缘由的「后端降级」', ep.map(p => [p.key, p.sev, p.text, p.sub, p.act.label].join('|')).join(' ## '),
    'essential|bad|必备数据没有全部入库 · DICT 5100：入库失败 3 次，已停止自动重试：文件被占用|17 个库里到了 16 个。修好原因后到「项目管理」页点重新初始化，或重启后端|去项目管理');
  jumped.length = 0;
  ep[0].act.run();
  eq('问题条 必备数据：主按钮切到项目管理', jumped.join(), 'project');
  ep = essProblems({ status: 'degraded', degraded_sections: ['dbnum_consistency'], essential_verdict: 'failed', essential_reason: '' });
  eq('问题条 必备数据没入库又另有降级项：两条都列，红的在前；后端没给原因就照实说', ep.map(p => p.key + ':' + p.text + ':' + p.sub).join(' ## '),
    'essential:必备数据没有全部入库 · 后端没有给出原因:修好原因后到「项目管理」页点重新初始化，或重启后端 ## degraded:后端降级 · dbnum_consistency:降级项：dbnum_consistency');
  eq('问题条 必备数据还在入库、已入库、老后端不报、不入库的形态：都不列', ['loading', 'ready', '', 'off'].map(v => essProblems({ essential_verdict: v }).length).join(), '0,0,0,0');
  eq('问题条 后端没在正常状态时不据此报红（这时另有「后端异常」那一条）',
    qx.deriveProblems(Object.assign(essSt({ essential_verdict: 'failed' }), { services: [{ name: 'backend', state: 'bad', pid: 4 }] }), null, false).some(p => p.key === 'essential'), false);

  vm.runInContext(grab(c2src, 'essentialLine'), qx);
  const essLine = bh => { const l = qx.essentialLine(bh); return l ? l.tone + ':' + l.text : 'null'; };
  eq('后端那一格 必备数据的一行：已入库 / 入库中 / 没入库，带几个库',
    [essLine({ essential_verdict: 'ready', essential_counts: { total: 17, reached: 17 } }), essLine({ essential_verdict: 'loading', essential_counts: { total: 17, reached: 3 } }),
      essLine({ essential_verdict: 'failed', essential_counts: { total: 17, reached: 16 } })].join(' | '),
    'ok:必备数据已入库（17 个库） | busy:必备数据入库中 3/17 | bad:必备数据没入库（17 个库里到了 16 个）');
  eq('后端那一格 没有计数时只说结论', [essLine({ essential_verdict: 'ready' }), essLine({ essential_verdict: 'loading', essential_counts: { total: 0, reached: 0 } }), essLine({ essential_verdict: 'failed' })].join(' | '),
    'ok:必备数据已入库 | busy:必备数据入库中 | bad:必备数据没入库');
  eq('后端那一格 老后端不报、不入库的形态、没有后端健康：不写这一行', [essLine({}), essLine({ essential_verdict: '' }), essLine({ essential_verdict: 'off' }), essLine(null)].join(), 'null,null,null,null');
  // 后端那一格整格：没入库标红并写原因（太长只留开头），入库中转圈，已入库在「正常」旁边写一行；别的服务、老后端照旧只写「正常」
  for (const name of ['reasonPhrase', 'waitingMs', 'fmtDur', 'fmtSpan', 'stateWord']) if (typeof qx[name] !== 'function') qx[name] = () => '';
  if (typeof qx.icon !== 'function') qx.icon = () => '';
  vm.runInContext(grab(c2src, 'svcStateCell'), qx);
  const beSvc = { name: 'backend', state: 'ok', enabled: true };
  const cell = bh => { const st = essSt(bh); return qx.svcStateCell(beSvc, { problems: qx.deriveProblems(st, null, false), bh: st.backend }, ''); };
  const longWhy = 'DICT 5100：连着 3 次读不出：文件头读不出（文件被占用、截断或损坏）；另有 16 个库排着入不了库';
  const failedCell = cell({ status: 'degraded', essential_verdict: 'failed', essential_reason: longWhy, essential_counts: { total: 17, reached: 0, failed: 1, behind: 0 } });
  eq('后端那一格 没入库：红标签、原因只留开头、全文在悬停提示里', [/st-pill bad/.test(failedCell), failedCell.includes('必备数据没入库'), failedCell.includes(longWhy.slice(0, 36) + '…</span>'),
    /data-tip="[^"]*必备数据没有全部入库[^"]*重新初始化/.test(failedCell), /正常/.test(failedCell)].join(), 'true,true,true,true,false');
  const loadingCell = cell({ essential_verdict: 'loading', essential_counts: { total: 17, reached: 3 } });
  eq('后端那一格 入库中：转圈并写进度，不写「正常」', [/class="spin"/.test(loadingCell), loadingCell.includes('必备数据入库中 3/17'), /正常/.test(loadingCell)].join(), 'true,true,false');
  const readyCell = cell({ essential_verdict: 'ready', essential_counts: { total: 17, reached: 17 } });
  eq('后端那一格 已入库：「正常」旁边写一行', [/dot ok/.test(readyCell), readyCell.includes('正常<span class="st-why">必备数据已入库（17 个库）</span>')].join(), 'true,true');
  const oldCell = cell({});
  eq('后端那一格 老后端不报：照旧只写「正常」', [/dot ok/.test(oldCell), /必备数据/.test(oldCell)].join(), 'true,false');
  const dbCell = qx.svcStateCell({ name: 'database', state: 'ok', enabled: true }, { problems: [], bh: { essential_verdict: 'failed', essential_reason: 'x' } }, '');
  eq('后端那一格 别的服务不带这一行', /必备数据/.test(dbCell), false);
  eq('队列页与状态页 源码里认得 startup 的放行、状态页把后端健康交给那一格', [/pause_release === 'startup'/.test(read('e2-queue.js')), /bh: st\.backend \|\| null/.test(c2src)].join(), 'true,true');

  qx.curView = 'overview';
  qx.lastStatus = { jobs_summary: { failures_24h: [{ dbnum: 9, message: '写库失败', at: '2026-11-20T16:00:00+08:00' }] }, urls: { ops: 'http://10.0.0.5:8022/ops' } };
  qx.openFailList({});
  eq('失败浮层 去增量任务页并打开运维面板，不再去任务记录', /switchView\('queue'\)/.test(qRec.pop) && /去增量任务页/.test(qRec.pop) && /打开后端运维面板/.test(qRec.pop) && /runAct\(\{ href:/.test(qRec.pop) && !/switchView\('jobs'\)/.test(qRec.pop), true);
  qx.curView = 'queue';
  qx.lastStatus = { jobs_summary: { failures_24h: [{ dbnum: 9, message: '', at: '2026-11-20T16:00:00+08:00' }] } };
  qx.openFailList({});
  eq('失败浮层 已在增量任务页且没有运维链接：不画空跳转', /pop-sep|switchView|去增量任务页|打开后端运维面板/.test(qRec.pop), false);
  qx.lastStatus = { jobs_summary: { failures_24h: [] }, urls: { ops: 'http://10.0.0.5:8022/ops' } };
  qx.openFailList({});
  eq('失败浮层 已在增量任务页仍给出运维面板', /打开后端运维面板/.test(qRec.pop) && /pop-sep/.test(qRec.pop) && !/去增量任务页/.test(qRec.pop), true);
  qx.lastStatus = { jobs_summary: { failures_24h: [] }, urls: { ops: 'javascript:alert(1)' } };
  qx.openFailList({});
  eq('失败浮层 不安全的运维链接不画', /pop-sep|打开后端运维面板/.test(qRec.pop), false);

  qx.renderQueue(be({ state: 'bad', pid: 15, reason_code: 'health_failed' }), { down: false });
  eq('增量页 健康检查未响应，不写没在跑', qRec.html['q-run'].includes('后端健康检查未响应') && qRec.html['q-body'].includes('后端健康检查未响应') && qRec.off['q-resume'] === 'off|后端健康检查未响应，现在改不了' && !qRec.html['q-run'].includes('后端没在跑'), true);
  qx.renderQueue(be({ state: 'stopped', pid: 0 }), { down: false });
  eq('增量页 进程不在才写没在跑', qRec.html['q-run'].includes('后端没在跑') && !qRec.html['q-run'].includes('健康检查'), true);
  const dayFail = (dbnum, at) => ({ dbnum, at, message: '写失败' });
  qx.renderQueue({
    backend: {},
    jobs_summary: {
      running: 0, queued: 0, held: 1, paused: false,
      rows: [{ dbnum: 7998, state: 'held', intent: '增量', waiting_on: [7333], waiting_on_blocked: [7333, 8000] }],
      failures_24h: [dayFail(1, '2026-11-20T16:00:00+08:00'), dayFail(2, '2026-11-20T15:00:00+08:00')],
      done_24h: { ok: 4, failed: 0 }, recent: []
    }
  }, { down: false });
  eq('增量页 近 24 小时失败数取内存明细与 done_24h 的较大值', qRec.text['q-k-day-unit'], '完成 · 2 失败');
  eq('增量页 挂起行的前置库失败停跑如实提示', qRec.text['q-k-held-f1'], '7998 前置库 7333、8000 失败停跑');
  qx.renderQueue({
    backend: {},
    jobs_summary: {
      running: 0, queued: 0, held: 1, paused: false, rows: [{ dbnum: 7998, state: 'held', waiting_on: [7333] }],
      failures_24h: [dayFail(1, '2026-11-20T16:00:00+08:00')], done_24h: { ok: 4, failed: 5 }, recent: []
    }
  }, { down: false });
  eq('增量页 done_24h 失败更多时用它', qRec.text['q-k-day-unit'], '完成 · 5 失败');
  eq('增量页 挂起行没有 waiting_on_blocked 时照旧', qRec.text['q-k-held-f1'], '7998 等系统库 7333 跑完');
}

// ── 服务守护（规范 045）：开关出不出、为什么置灰、每个服务的一句、菜单里的「恢复自动重启」、开关和恢复发什么请求 ──
{
  const c2 = read('c2-status.js');
  const w = { location: { origin: 'http://10.0.0.5:8600' }, console };
  vm.createContext(w);
  Object.assign(w, {
    esc: s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
    fmtShortTime: s => 'T(' + s + ')',
    fmtDateTime: s => 'D(' + s + ')'
  });
  for (const fn of ['watchdogToggleView', 'watchdogLine', 'watchdogLineHtml']) vm.runInContext(grab(c2, fn), w);

  const info = { schema: 1, caps: ['jobs.v1', 'watchdog.v1'] };
  const svc = (service, o) => Object.assign({ service, state: 'idle', reason: '', restarts_in_window: 0, paused: false, paused_reason: '', last: null }, o || {});
  const snap = enabled => ({ services: [], watchdog: { enabled, services: ['database', 'backend', 'rs_server', 'frontend'].map(n => svc(n)) } });
  const tv = v => [v.show, v.on, v.off, v.desc, v.tip].join('|');
  eq('守护开关 代理不报 watchdog.v1：不出', w.watchdogToggleView({ schema: 1, caps: ['jobs.v1'] }, snap(true), 'ok', true).show, false);
  eq('守护开关 还没读到代理信息：不出', w.watchdogToggleView(null, snap(true), 'ok', true).show, false);
  eq('守护开关 开着', tv(w.watchdogToggleView(info, snap(true), 'ok', true)), 'true|true|false|开|开着：服务被外部关掉（进程没了）时自动起回来，手动停的不起。点一下关掉');
  eq('守护开关 关着', tv(w.watchdogToggleView(info, snap(false), 'ok', true)), 'true|false|false|关|关着：服务被外部关掉也不自动起。点一下打开，暂停了的服务一并恢复');
  eq('守护开关 没有令牌（只读）：照实显示开关，置灰说原因', tv(w.watchdogToggleView(info, snap(true), 'ok', false)), 'true|true|true|开|没有填访问令牌，现在只能看；要改先填令牌');
  eq('守护开关 要令牌', tv(w.watchdogToggleView(info, snap(true), 'token', false)), 'true|true|true|开|需要访问令牌');
  eq('守护开关 拿不到状态（还留着旧状态）', tv(w.watchdogToggleView(info, snap(true), 'error', true)), 'true|true|true|开|现在拿不到状态');
  eq('守护开关 没有状态', [w.watchdogToggleView(info, null, 'error', true), w.watchdogToggleView(info, null, 'loading', true)].map(tv).join(' / '), 'true|false|true|—|现在拿不到状态 / true|false|true|—|正在读取状态');
  eq('守护开关 状态里没有守护一节', tv(w.watchdogToggleView(info, { services: [] }, 'ok', true)), 'true|false|true|—|状态里没有自动重启的信息');
  eq('守护开关 状态旧了照样能点', w.watchdogToggleView(info, snap(true), 'stale', true).off, false);

  const line = (x, enabled, s) => { const v = w.watchdogLine(x, enabled, s); return v.text + '|' + v.tone; };
  const gone = { name: 'rs_server', state: 'bad', reason_code: 'not_running', pid: 0, enabled: true };
  const okSvc = { name: 'backend', state: 'ok', pid: 7, enabled: true };
  const last = o => Object.assign({ at: '2026-11-21T10:12:03+08:00', service: 'backend', pid: 12346, job_id: 57, result: 'ok', result_text: '已起好' }, o || {});
  const at = 'T(2026-11-21T10:12:03+08:00)';
  eq('守护一句 关着、进程不在：写「自动重启关着」', line(svc('rs_server'), false, gone), '自动重启关着|');
  eq('守护一句 关着、老代理没有 reason_code 但没有进程：一样写', line(svc('rs_server'), false, { name: 'rs_server', state: 'bad', pid: 0 }), '自动重启关着|');
  eq('守护一句 关着、服务好好的或者只是检查没通过、没启用：不写',
    [line(svc('backend', { last: last() }), false, okSvc), line(null, false, { name: 'backend', state: 'bad', reason_code: 'health_failed', pid: 9 }), line(null, false, Object.assign({}, gone, { enabled: false }))].join(' / '), '| / | / |');
  eq('守护一句 开着、没事、从没自动重启过：不写', line(svc('backend'), true, okSvc), '|');
  eq('守护一句 没有这个服务的守护信息：不写', line(null, true, gone), '|');
  const pausedRs = svc('rs_server', { state: 'paused', reason: '10 分钟里自动重启了 3 次还是不行', paused: true, paused_reason: '10 分钟里自动重启了 3 次还是不行', restarts_in_window: 3,
    last: last({ service: 'rs_server', pid: null, job_id: 61, result: 'failed', result_text: '退出码 1：没起来' }) });
  eq('守护一句 暂停：短句、标黄（原因在提示里）', line(pausedRs, true, gone), '自动重启已暂停|warn');
  eq('守护一句 暂停的提示：原因、怎么恢复、最近一次（没有进程号就不写）', w.watchdogLine(pausedRs, true, gone).tip,
    '10 分钟里自动重启了 3 次还是不行，不再替它自动重启。在右边的 ⋯ 菜单里点「恢复自动重启」，或者手动把它启动成功，就接着自动重启。最近一次：D(2026-11-21T10:12:03+08:00) 自动重启（任务 #61）：退出码 1：没起来');
  eq('守护一句 暂停但代理没给原因：提示里补一句', w.watchdogLine(svc('rs_server', { state: 'paused', paused: true, paused_reason: '' }), true, gone).tip.split('，')[0], '重启了几次还是不行');
  eq('守护一句 开关关着时不说暂停', line(pausedRs, false, gone), '自动重启关着|');
  eq('守护一句 依赖停着：代理给的原因去掉末尾的服务名、标黄', line(svc('backend', { state: 'blocked', reason: '数据库停着，不自动重启后端' }), true, gone), '数据库停着，不自动重启|warn');
  eq('守护一句 依赖停着的提示：代理的原话、怎么办', w.watchdogLine(svc('backend', { state: 'blocked', reason: '数据库停着，不自动重启后端' }), true, gone).tip,
    '数据库停着，不自动重启后端。它依赖的服务是手动停的，不替你起；先把那个服务启动起来');
  eq('守护一句 依赖停着但没给原因', line(svc('backend', { state: 'blocked', reason: '' }), true, gone), '依赖停着，不自动重启|warn');
  const doing = [['suspect', '进程不在（连续第 1 次）'], ['waiting', '退避：还要等 30 秒'], ['restarting', '任务 #62 在起它']].map(([st, why]) => w.watchdogLine(svc('rs_server', { state: st, reason: why, last: last() }), true, gone));
  eq('守护一句 正在处理的几种：只说到哪一步', doing.map(v => v.text + '|' + v.tone).join(' / '), '自动重启：确认中| / 自动重启：等待中| / 自动重启：正在起|');
  eq('守护一句 正在处理的提示：代理给的原因', doing.map(v => v.tip).join(' / '), '进程不在（连续第 1 次） / 退避：还要等 30 秒 / 任务 #62 在起它');
  eq('守护一句 最近一次起好了', line(svc('backend', { last: last() }), true, okSvc), at + ' 自动重启：已起好|');
  const failedLast = svc('backend', { last: last({ result: 'failed', result_text: '退出码 1：没起来' }) });
  const sick = { name: 'backend', state: 'bad', reason_code: 'health_failed', pid: 9, enabled: true };
  eq('守护一句 最近一次没起来、服务还没好：标黄，代理的原话在提示里', [w.watchdogLine(failedLast, true, sick)].map(v => v.text + '|' + v.tone + '|' + v.tip)[0],
    at + ' 自动重启：没起来|warn|D(2026-11-21T10:12:03+08:00) 进程 12346 不在了，自动重启（任务 #57）：退出码 1：没起来');
  eq('守护一句 最近一次没起来、后来手动起好了：只是历史，不标黄', line(failedLast, true, okSvc), at + ' 自动重启：没起来|');
  eq('守护一句 最近一次还在跑 / 不知道结果',
    [last({ result: 'running', result_text: '' }), last({ result: 'unknown', result_text: '' })].map(l => line(svc('backend', { last: l }), true, okSvc)).join(' / '),
    at + ' 自动重启：进行中| / ' + at + ' 自动重启：结果不明|');
  eq('守护一句 不知道结果的提示说为什么', w.watchdogLine(svc('backend', { last: last({ result: 'unknown', result_text: '' }) }), true, okSvc).tip, 'D(2026-11-21T10:12:03+08:00) 进程 12346 不在了，自动重启（任务 #57）：结果不明（代理中途重启过）');
  eq('守护一句 最近一次的提示：时刻、进程号、任务号、结果', w.watchdogLine(svc('backend', { last: last() }), true, okSvc).tip, 'D(2026-11-21T10:12:03+08:00) 进程 12346 不在了，自动重启（任务 #57）：已起好');
  eq('守护一句 拼成 HTML：转义、带提示、按服务名找', w.watchdogLineHtml({ name: 'backend' }, { enabled: true, services: [svc('database'), svc('backend', { state: 'blocked', reason: '<b>' })] }),
    '<span class="wd-line warn" data-tip="&lt;b&gt;。它依赖的服务是手动停的，不替你起；先把那个服务启动起来">&lt;b&gt;</span>');
  eq('守护一句 没有守护一节（老代理）、没什么好说：不出', [w.watchdogLineHtml({ name: 'backend' }, null), w.watchdogLineHtml({ name: 'backend' }, snap(true).watchdog)].join('|'), '|');

  let pop = '';
  Object.assign(w, {
    icon: n => `<i:${n}>`,
    connState: () => 'ok',
    activeJob: () => null,
    canStopSingleService: () => true,
    singleStopDisabledTip: () => '',
    hasProc: s => s.pid > 0,
    rsServerDownReason: () => 'rs-server 没在跑',
    serviceWebUrl: () => '',
    upgradeOffWhy: () => '',
    hasWatchdogCap: () => true,
    getActiveToken: () => 'tok',
    Pop: { open: (_a, html) => { pop = html; } }
  });
  vm.runInContext(grab(c2, 'openSvcMenu'), w);
  const rsDown = { name: 'rs_server', title: 'rs-server', state: 'bad', reason_code: 'not_running', enabled: true, port: 3100, pid: 0 };
  const menu = wd => { w.lastStatus = { services: [rsDown], watchdog: wd }; w.openSvcMenu('rs_server', {}); return pop; };
  const pausedWd = () => ({ enabled: true, services: [pausedRs] });
  eq('守护菜单 暂停了：有「恢复自动重启」，在「设置…」前面',
    /role="menuitem" data-pop-act="wd-resume" data-svc="rs_server"><i:play>恢复自动重启</.test(menu(pausedWd())) && pop.indexOf('恢复自动重启') < pop.indexOf('设置…'), true);
  eq('守护菜单 没暂停：没有', /wd-resume/.test(menu({ enabled: true, services: [svc('rs_server', { state: 'suspect' })] })), false);
  eq('守护菜单 开关关着：没有', /wd-resume/.test(menu({ enabled: false, services: [pausedRs] })), false);
  eq('守护菜单 状态里没有守护：没有', /wd-resume/.test(menu(undefined)), false);
  w.hasWatchdogCap = () => false;
  eq('守护菜单 代理不报 watchdog.v1：没有', /wd-resume/.test(menu(pausedWd())), false);
  w.hasWatchdogCap = () => true;
  w.getActiveToken = () => '';
  eq('守护菜单 没有令牌：置灰说原因', /aria-disabled="true" data-tip="没有填访问令牌，现在只能看；要恢复先填令牌" data-pop-act="wd-resume"/.test(menu(pausedWd())), true);
  w.getActiveToken = () => 'tok';
  w.connState = () => 'error';
  eq('守护菜单 拿不到状态：置灰', /aria-disabled="true" data-tip="现在拿不到状态" data-pop-act="wd-resume"/.test(menu(pausedWd())), true);
  w.connState = () => 'ok';
  w.activeJob = () => ({ id: 3, kind: 'up', state: 'running' });
  eq('守护菜单 有任务在跑：照样能点（恢复不是任务）', /role="menuitem" data-pop-act="wd-resume"/.test(menu(pausedWd())), true);
  w.activeJob = () => null;

  const markup = read('b-body.html');
  eq('守护开关 紧挨「服务」标题、默认藏着、是开关', /<h2 class="card-title">服务<\/h2>\s*<button type="button" class="toggle-wrap hidden" id="wd-toggle" role="switch" aria-checked="false" aria-disabled="true" onclick="toggleWatchdog\(\)">/.test(markup), true);
  eq('守护开关 字是「自动重启」', /id="wd-switch"><\/span>\s*<span>自动重启<\/span>\s*<span class="toggle-desc" id="wd-desc">/.test(markup), true);
  eq('守护菜单 点「恢复自动重启」交给 resumeWatchdog', /act === 'wd-resume'\) resumeWatchdog\(svc\)/.test(read('i-init.js')), true);
  eq('守护一句 有样式：不撑宽状态列，长了省略', /\.wd-line\{[^}]*width:0;min-width:100%[^}]*text-overflow:ellipsis/.test(read('a-head.html')), true);

  asyncCases.push(async () => {
    const calls = [], toasts = [];
    let fail = null;
    Object.assign(w, {
      activeBase: '', switchEpoch: 0,
      api: async (p, o) => { calls.push(`${o.method} ${p} ${o.body}`); if (fail) throw fail; return {}; },
      refreshNow: () => { calls.push('刷新'); },
      toast: (m, k) => { toasts.push(`${k}:${m}`); },
      svcLabel: s => ({ label: s === 'rs_server' ? 'rs-server' : s }),
      actErrText: (what, e) => `${what}没做成：${e.message}`
    });
    const c3 = read('c3-actions.js');
    for (const fn of ['toggleWatchdog', 'resumeWatchdog']) vm.runInContext(grab(c3, fn), w);
    w.lastStatus = snap(true);
    await w.toggleWatchdog();
    w.lastStatus = snap(false);
    await w.toggleWatchdog();
    eq('守护开关 开着点一下发关、关着点一下发开，发完刷新', calls.join(' / '), 'PUT /v1/watchdog {"enabled":false} / 刷新 / PUT /v1/watchdog {"enabled":true} / 刷新');
    calls.length = 0;
    w.lastStatus = { services: [] };
    await w.toggleWatchdog();
    eq('守护开关 状态里没有守护：不发请求', calls.length, 0);
    await w.resumeWatchdog('rs_server');
    eq('守护恢复 发 POST /v1/watchdog/resume 带服务名，说一声再刷新', calls.join(' / ') + ' | ' + toasts.join(' / '),
      'POST /v1/watchdog/resume {"service":"rs_server"} / 刷新 | ok:rs-server 恢复自动重启了：进程不在时接着替它起');
    toasts.length = 0;
    fail = Object.assign(new Error('服务器返回 HTTP 500'), { status: 500 });
    w.lastStatus = snap(true);
    await w.toggleWatchdog();
    await w.resumeWatchdog('rs_server');
    eq('守护 出错照实说', toasts.join(' / '), 'bad:关掉自动重启没做成：服务器返回 HTTP 500 / bad:恢复rs-server的自动重启没做成：服务器返回 HTTP 500');
    toasts.length = 0;
    fail = Object.assign(new Error('需要目标服务器访问令牌 (401)'), { status: 401 });
    await w.toggleWatchdog();
    await w.resumeWatchdog('rs_server');
    eq('守护 401 不另外说（填令牌的框已经弹出来）', toasts.length, 0);
    calls.length = 0;
    fail = null;
    w.api = async (p, o) => { calls.push(`${o.method} ${p}`); w.switchEpoch++; return {}; };
    await w.resumeWatchdog('rs_server');
    eq('守护 回话前切了服务器：不说也不刷新', calls.join(' / ') + ' | ' + toasts.length, 'POST /v1/watchdog/resume | 0');
  });
}

// ── 异地协同（规范 046）：校验、成员匹配、下发编排、密钥只在内存 ──
{
  const src = read('j-collab.js');
  const cx = vm.createContext({
    Uint8Array, Date, Number, String, Object, Array, Math, JSON, Promise, encodeURIComponent, URL, Map, Set,
    crypto: globalThis.crypto
  });
  vm.runInContext(grab(read('c1-core.js'), 'esc'), cx);
  const names = [
    'collabIdOk', 'collabFitId', 'collabCodeKey', 'collabHost', 'collabServerId', 'collabMemberKey', 'collabSiteArg', 'collabApiBase',
    'defaultLocation', 'brokerHostFor', 'collabAdvertiseFor', 'collabAdvertiseOk', 'collabBrokerHostOk', 'collabDbList', 'collabMemberName',
    'validateCollabPlan', 'collabEntryVisible', 'collabCandidateSite', 'collabCandidates', 'collabGroupSig', 'mergeGroups',
    'collabDefaultGroupId', 'collabBrokerReady', 'collabBrokerChoices', 'collabMemberBlock', 'collabGroupIdConflict',
    'collabRevFor', 'collabPlanRev', 'collabUsername', 'collabBuildGroup', 'collabStripSecrets', 'collabHasSecretKey', 'collabMemberBody',
    'collabHex', 'collabGenerateSecrets', 'collabMemberByKey', 'planSteps', 'collabRetryPlan', 'collabRemoveSteps', 'collabDissolveSteps',
    'collabBroadcastSteps', 'collabWithoutMember', 'convergence', 'collabRelayWord', 'collabConnWord', 'collabLagSummary',
    'collabLagText', 'collabAccountNeedsStart', 'collabApplyPrior',
    'collabUnwrap', 'collabGroupOf', 'collabErrMessage', 'collabClassifyBackend', 'collabActivateUncertain', 'collabOpLabel',
    'collabPill', 'collabBtn', 'collabProgressHtml', 'collabDoctorHtml',
    'collabPollDue', 'collabDissolveMatch', 'collabSameMember', 'collabStepRequest', 'collabCoverRequest',
    'collabPollActivate', 'collabExecStep', 'collabRunSteps', 'collabRunDeploy', 'collabPrecheck'
  ];
  for (const name of names) vm.runInContext(grab(src, name), cx);

  const member = (over) => Object.assign({
    origin: 'http://10.0.0.5:8600', base: 'http://10.0.0.5:8600', site: 'A', siteKey: 'A',
    location: 'site-a', location_dbs: [6000], code: 'SCB', broker_host: '10.0.0.8', advertise_base: 'http://10.0.0.5:8022'
  }, over || {});
  const basePlan = (over) => Object.assign({
    group_id: 'scb-main', project_code: 'SCB', broker: { origin: 'http://10.0.0.8:8600', base: 'http://10.0.0.8:8600', port: 1883 },
    members: [
      member(),
      member({ origin: 'http://10.0.0.6:8600', base: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022', code: 'scb' })
    ]
  }, over || {});
  const rulesOf = (plan) => cx.validateCollabPlan(plan).errors.map(e => e.rule);
  const has = (plan, rule) => rulesOf(plan).indexOf(rule) >= 0;

  eq('协同校验 一份合法计划通过', cx.validateCollabPlan(basePlan()).ok, true);
  eq('协同校验 合法计划没有错误', rulesOf(basePlan()).join(','), '');
  eq('协同校验 组标识不合法', has(basePlan({ group_id: '带空格' }), 'group_id'), true);
  eq('协同校验 组标识合法时不报这一条', has(basePlan(), 'group_id'), false);
  eq('协同校验 只有一个成员', has(basePlan({ members: [member()] }), 'member_count'), true);
  eq('协同校验 两个成员不报人数', has(basePlan(), 'member_count'), false);
  eq('协同校验 location 不合法', has(basePlan({ members: [member({ location: '1' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'ok', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'location') === false && has(basePlan({ members: [member({ location: '' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'location'), true);
  eq('协同校验 location 重名不分大小写', has(basePlan({ members: [member({ location: 'site-a' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'Site-A', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'location_dup'), true);
  eq('协同校验 location 不同不报重名', has(basePlan(), 'location_dup'), false);
  const overlap = cx.validateCollabPlan(basePlan({ members: [member({ location_dbs: [6000, 6001] }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [6001, 7000], advertise_base: 'http://10.0.0.6:8022' })] }));
  const overlapErr = overlap.errors.filter(e => e.rule === 'db_overlap')[0];
  eq('协同校验 库号重叠点名两个成员和库号', !overlap.ok && overlapErr && overlapErr.dbnums.join(',') === '6001' && /site-a/.test(overlapErr.message) && /site-b/.test(overlapErr.message), true);
  eq('协同校验 库号不重叠不报', has(basePlan(), 'db_overlap'), false);
  eq('协同校验 同一成员库号重复', has(basePlan({ members: [member({ location_dbs: [6000, 6000] }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'db_dup'), true);
  eq('协同校验 库号不重复不报', has(basePlan(), 'db_dup'), false);
  eq('协同校验 库号超出范围', has(basePlan({ members: [member({ location_dbs: [0] }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'db_range'), true);
  eq('协同校验 全组都没有自有库', has(basePlan({ members: [member({ location_dbs: [] }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [], advertise_base: 'http://10.0.0.6:8022' })] }), 'no_owned'), true);
  eq('协同校验 一个成员只收不发可以', has(basePlan({ members: [member({ location_dbs: [] }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'no_owned'), false);
  eq('协同校验 工程代号不一致', has(basePlan({ members: [member({ code: 'SCB' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022', code: 'OTHER' })] }), 'code_mismatch'), true);
  eq('协同校验 工程代号只是大小写不同可以通过', has(basePlan(), 'code_mismatch'), false);
  eq('协同校验 同一台服务器对外地址相同', has(basePlan({ members: [member({ site: 'A', advertise_base: 'http://10.0.0.5:8022' }), member({ origin: 'http://10.0.0.5:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.5:8022' })] }), 'advertise_dup'), true);
  eq('协同校验 同一台服务器对外地址不同可以通过', has(basePlan({ members: [member({ advertise_base: 'http://10.0.0.5:8022' }), member({ origin: 'http://10.0.0.5:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.5:8122' })] }), 'advertise_dup'), false);
  eq('协同校验 对外地址带路径不行', has(basePlan({ members: [member({ advertise_base: 'http://10.0.0.5:8022/api' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'advertise_bad'), true);
  eq('协同校验 中继主机名带协议不行', has(basePlan({ members: [member({ broker_host: 'mqtt://10.0.0.8' }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), 'broker_host'), true);

  eq('协同 location 缺省：主机名和站点名，非标识字符换成连字符', cx.defaultLocation({ name: '', origin: 'http://10.0.0.5:8600' }, 'SCB'), '10-0-0-5-SCB');
  eq('协同 location 缺省：别名里的非标识字符丢掉后还能留下站点名', cx.defaultLocation({ name: '机房甲', origin: 'http://10.0.0.5:8600' }, 'SCB'), 'SCB');
  eq('协同 location 缺省截到 32', cx.defaultLocation('abcdefghij', 'klmnopqrstuvwxyz0123456789').length, 32);
  eq('协同 location 缺省结果合标识格式', cx.collabIdOk(cx.defaultLocation('abcdefghij', 'klmnopqrstuvwxyz0123456789')), true);
  eq('协同 成员和中继在同一台服务器上用回环地址', cx.brokerHostFor(member(), { origin: 'http://10.0.0.5:8600', host: '10.0.0.5' }), '127.0.0.1');
  eq('协同 成员和中继不在同一台时用中继的主机名', cx.brokerHostFor(member(), { origin: 'http://10.0.0.8:8600', host: '10.0.0.8' }), '10.0.0.8');
  eq('协同 对外地址用成员自己的主机和后端端口', cx.collabAdvertiseFor({ origin: 'http://10.0.0.5:8600', backendPort: 8022 }), 'http://10.0.0.5:8022');

  const oldAndNew = cx.collabCandidates([
    { origin: 'http://old', base: 'http://old', name: '旧', caps: ['sites.v1'], sites: [{ name: 'A', code: 'SCB', backend: 'up' }] },
    { origin: 'http://new', base: 'http://new', name: '新', caps: ['collab.v1', 'broker.v1'], sites: [{ name: 'B', code: ' scb ', backend: 'up', is_default: true, siteKey: '' }] },
    { origin: 'http://other', base: 'http://other', name: '乙', caps: ['collab.v1'], sites: [{ name: 'C', code: '', backend: 'up' }] }
  ]);
  eq('协同 老代理没有 collab.v1 时不进候选', oldAndNew.skipped, 1);
  eq('协同 入口：一台都没有能力就不显示', cx.collabEntryVisible([{ caps: ['sites.v1'] }, { caps: [] }]), false);
  eq('协同 入口：有一台报 collab.v1 就显示', oldAndNew.visible, true);
  eq('协同 按工程代号归并，大小写和空白不计，空代号丢掉', oldAndNew.projects.length === 1 && oldAndNew.projects[0].key === 'scb' && oldAndNew.projects[0].sites.length === 1 && oldAndNew.projects[0].sites[0].site === 'B', true);
  eq('协同 后端不支持时列得出来但不能勾', cx.collabMemberBlock({ backend: 'unsupported', configGroupId: '' }, 'scb'), '后端版本不支持异地协同');
  eq('协同 后端没在跑不能勾', cx.collabMemberBlock({ backend: 'down' }, 'scb'), '后端没在跑');
  eq('协同 已经属于别的组不能勾', cx.collabMemberBlock({ backend: 'up', configGroupId: 'other-group' }, 'scb'), '已经属于别的组（other-group）');
  eq('协同 同一组（大小写不同）可以勾', cx.collabMemberBlock({ backend: 'up', configGroupId: 'SCB' }, 'scb'), '');
  eq('协同 中继没装不能选', cx.collabBrokerChoices([{ caps: ['broker.v1'], broker: { installed: false } }])[0].selectable, false);
  eq('协同 中继没报能力的服务器不出现', cx.collabBrokerChoices([{ caps: ['collab.v1'], broker: { installed: true } }]).length, 0);
  eq('协同 端口被别的进程占着预检不过', cx.collabBrokerReady({ installed: true, running: false, port_owner: { pid: 9, name: 'other.exe' } }).ok, false);
  eq('协同 中继已装且端口空着预检通过', cx.collabBrokerReady({ installed: true, running: true, port_owner: null }).ok, true);
  eq('协同 本组标识和别的工程撞了', cx.collabGroupIdConflict('scb', 'SCB', [{ group_id: 'SCB', project_code: 'OTHER' }]).conflict, true);
  eq('协同 本组标识就是这个工程的，不撞', cx.collabGroupIdConflict('scb', 'SCB', [{ group_id: 'scb', project_code: 'scb' }]).conflict, false);

  const groups = [
    { group_id: 'scb-main', project_code: 'SCB', rev: 2, updated_at: '2026-11-23T09:00:00Z', members: [{ server: 'http://a', site: 'A' }] },
    { group_id: 'SCB-MAIN', project_code: 'SCB', rev: 4, updated_at: '2026-11-23T10:00:00Z', members: [{ server: 'http://a', site: 'A' }, { server: 'http://b', site: 'B' }] },
    { group_id: 'scb-main', project_code: 'SCB', rev: 4, updated_at: '2026-11-23T08:00:00Z', members: [{ server: 'http://a', site: 'A' }] }
  ];
  const merged = cx.mergeGroups(groups);
  eq('协同 组定义按 rev 取最大的一份', merged.buckets.length === 1 && merged.buckets[0].maxRev === 4 && merged.buckets[0].latest.updated_at === '2026-11-23T10:00:00Z', true);
  eq('协同 组定义 rev 落后或同 rev 内容不同算不一致', merged.inconsistent && merged.buckets[0].behind.length === 2, true);
  const same = cx.mergeGroups([
    { group_id: 'scb-main', project_code: 'SCB', rev: 3, members: [{ server: 'http://a', site: 'A', location: 'a', location_dbs: [1] }] },
    { group_id: 'scb-main', project_code: 'SCB', rev: 3, members: [{ server: 'http://a', site: 'A', location: 'a', location_dbs: [1] }] }
  ]);
  eq('协同 组定义 rev 和内容都一样不算不一致', same.inconsistent, false);
  const split = cx.mergeGroups([
    { group_id: 'one', project_code: 'SCB', rev: 1, members: [] },
    { group_id: 'two', project_code: 'SCB', rev: 9, members: [] }
  ]);
  eq('协同 同一工程出现两个组标识算不一致', split.inconsistent && split.buckets.length === 2, true);

  const ops = (plan) => cx.planSteps(plan).map(s => s.op + (s.member ? '@' + s.member : '')).join(' ');
  const keyA = cx.collabMemberKey(basePlan().members[0]);
  const keyB = cx.collabMemberKey(basePlan().members[1]);
  eq('协同 下发顺序：先账号再启动中继，然后每个成员配置、组定义、探测、激活，最后收敛',
    ops(basePlan()),
    ['broker.account', 'broker.start', 'config@' + keyA, 'group@' + keyA, 'test-broker@' + keyA, 'activate@' + keyA, 'config@' + keyB, 'group@' + keyB, 'test-broker@' + keyB, 'activate@' + keyB, 'converge'].join(' '));
  eq('协同 中继步骤在成员步骤之前', cx.planSteps(basePlan()).filter(s => s.phase === 'member').every(s => s.wave > 0) && cx.planSteps(basePlan())[0].wave === 0, true);
  const retryB = ops(Object.assign(basePlan(), { mode: 'retry', failure: { phase: 'member', member: keyB, op: 'activate' } }));
  eq('协同 只重试失败成员、从失败的那一步起', retryB, 'activate@' + keyB + ' converge');
  eq('协同 重试失败成员不带上别人', retryB.indexOf(keyA) < 0, true);
  eq('协同 中继失败后重试从失败的那一步继续，成功后再做成员',
    ops(Object.assign(basePlan(), { mode: 'retry', failure: { phase: 'broker', op: 'broker.start' }, continueMembers: true })).startsWith('broker.start config@'), true);
  eq('协同 轮换只改账号和各成员配置、激活，不改组定义、不重启中继',
    ops(Object.assign(basePlan(), { mode: 'rotate' })),
    ['broker.account', 'config@' + keyA, 'activate@' + keyA, 'config@' + keyB, 'activate@' + keyB, 'converge'].join(' '));
  const addPlan = basePlan({ mode: 'add', secrets: { shared_secret: 'x', broker_password: 'y' }, members: [Object.assign(member(), { existing: true }), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022', existing: false })] });
  eq('协同 加成员且密钥还在：老成员只改组定义，新成员走全套，不动中继',
    ops(addPlan),
    ['group@' + keyA, 'config@' + keyB, 'group@' + keyB, 'test-broker@' + keyB, 'activate@' + keyB, 'converge'].join(' '));

  const removed = cx.collabRemoveSteps(basePlan(), keyB).map(s => s.op + '@' + s.member + '#' + s.wave).join(' ');
  eq('协同 移出成员：先停再删配置再删组定义，然后给其余成员改组定义', removed, 'stop@' + keyB + '#0 delete-config@' + keyB + '#0 delete-group@' + keyB + '#0 group@' + keyA + '#1');
  const gone = cx.collabWithoutMember(basePlan(), keyB);
  eq('协同 移出后的组定义不再包含该成员，rev 加一', cx.collabBuildGroup(gone, { rev: gone.plannedRev }, 't').members.length === 1 && gone.plannedRev === 1, true);
  eq('协同 解散：每个成员停止并删除，最后删中继账号', cx.collabDissolveSteps(basePlan()).map(s => s.op).join(','), 'stop,delete-config,delete-group,stop,delete-config,delete-group,broker.delete-account');
  eq('协同 解散确认要和组标识一模一样', cx.collabDissolveMatch(' scb-main ', 'scb-main') && !cx.collabDissolveMatch('SCB-MAIN', 'scb-main'), true);
  eq('协同 覆盖落后成员时带上它自己的旧 rev', cx.collabCoverRequest({ origin: 'http://a', site: 'A', siteKey: 'A', base: 'http://a', group: { rev: 2 } }, { rev: 4, group_id: 'scb-main' }).body.expect_rev, 2);

  const secret = 'SENTINEL-SECRET-VALUE';
  const built = cx.collabBuildGroup(Object.assign(basePlan(), { secrets: { shared_secret: secret, broker_password: secret }, members: basePlan().members.map(m => Object.assign({}, m, { password: secret })) }), { rev: 3 }, '2026-11-23T00:00:00Z');
  eq('协同 组定义里没有秘密字段', cx.collabHasSecretKey(built), false);
  eq('协同 组定义里搜不到哨兵秘密', JSON.stringify(built).indexOf(secret) < 0, true);
  const cfgBody = cx.collabMemberBody(basePlan(), basePlan().members[0], { shared_secret: secret, broker_password: secret }, true);
  eq('协同 预检配置带 check_only 和两个秘密', cfgBody.check_only === true && cfgBody.shared_secret === secret && cfgBody.broker.password === secret, true);
  eq('协同 下发请求里的组定义会剥掉嵌进来的秘密', cx.collabHasSecretKey(cx.collabStepRequest({ op: 'group', member: keyA }, Object.assign(basePlan(), { plannedRev: 2, groupDoc: { rev: 2, password: secret, nested: { token: secret } } }), {}).body.group), false);

  let n = 0;
  const gen = cx.collabGenerateSecrets(buf => { for (let i = 0; i < buf.length; i++) buf[i] = (n++ + i) & 0xff; });
  eq('协同 共享密钥是 32 字节的十六进制（64 个字符）', /^[0-9a-f]{64}$/.test(gen.shared_secret), true);
  eq('协同 中继口令是 24 字节的十六进制（48 个字符）', /^[0-9a-f]{48}$/.test(gen.broker_password), true);
  eq('协同 两个秘密不相同', gen.shared_secret !== gen.broker_password, true);
  eq('协同 页面隐藏时轮询放慢到每 6 拍一次', cx.collabPollDue(false, 1) === true && cx.collabPollDue(true, 1) === false && cx.collabPollDue(true, 6) === true, true);
  eq('协同 收敛：两条连接都连上、对端数是成员数减一、没有警告', cx.convergence(
    [{ location: 'a', publisher: { state: 'connected' }, subscriber: { state: 'connected' } }, { location: 'b', publisher: { state: 'connected' }, subscriber: { state: 'connected' } }],
    [{ total: 1, warnings: [] }, { total: 1, warnings: [] }], 2).ok, true);
  eq('协同 收敛：有警告不算齐', cx.convergence(
    [{ publisher: { state: 'connected' }, subscriber: { state: 'connected' } }, { publisher: { state: 'connected' }, subscriber: { state: 'connected' } }],
    [{ total: 1, warnings: [{ kind: 'dbnums_overlap' }] }, { total: 1, warnings: [] }], 2).ok, false);
  eq('协同 收敛：有一条没连上不算齐', cx.convergence(
    [{ publisher: { state: 'disconnected' }, subscriber: { state: 'connected' } }, { publisher: { state: 'connected' }, subscriber: { state: 'connected' } }],
    [{ total: 1, warnings: [] }, { total: 1, warnings: [] }], 2).ok, false);
  eq('协同 后端 501 视为不支持', cx.collabClassifyBackend({ status: 501, code: 'collab_unsupported' }), 'unsupported');
  eq('协同 后端没在跑', cx.collabClassifyBackend({ status: 409, code: 'backend_down' }), 'down');
  eq('协同 激活超时或 502 改为看状态', cx.collabActivateUncertain({ status: 502, message: '超时' }) && cx.collabActivateUncertain({ timeout: true }), true);
  const nullLag = cx.collabLagSummary({ items: [{ behind_count: 1, lag: [{ db: 1, lag: null }] }] });
  eq('协同 水位缺一边时 lag 为 null 不当成 0', nullLag.maxLag, null);
  eq('协同 落后库数仍计入', nullLag.behind, 1);
  eq('协同 lag 为 null 时界面用破折号', cx.collabLagText({ items: [{ behind_count: 1, lag: [{ lag: null }] }] }), '1 / —');
  eq('协同 聚合最大滞后时跳过 null', cx.collabLagSummary({ items: [{ behind_count: 2, lag: [{ lag: null }, { lag: 4 }, { lag: 1 }] }] }).maxLag, 4);
  eq('协同 有效滞后 0 仍显示 0', cx.collabLagSummary({ items: [{ behind_count: 0, lag: [{ lag: 0 }] }] }).maxLag, 0);
  eq('协同 非有限滞后不参与最大滞后', cx.collabLagSummary({ items: [{ behind_count: 1, lag: [{ lag: Infinity }, { lag: null }] }] }).maxLag, null);
  eq('协同 没有滞后条目时最大滞后仍是 0', cx.collabLagText({ items: [{ behind_count: 0, lag: [] }] }), '0 / 0');
  eq('协同 轮换账号没重载时需要补启动', cx.collabAccountNeedsStart({ reloaded: false }) === true && cx.collabAccountNeedsStart({ reloaded: true }) === false && cx.collabAccountNeedsStart({ running: false }) === true, true);
  const okChecks = [];
  for (let i = 0; i < 19; i++) okChecks.push({ id: 'c' + i, status: 'ok', message: '正常' });
  cx.collabDoctor = { key: 'k', loading: false, checks: okChecks, error: '', latency_ms: 37 };
  const docOk = cx.collabDoctorHtml();
  eq('协同 预检全部通过时展开行有绿色摘要', docOk.indexOf('全部 19 项预检通过') >= 0 && docOk.indexOf('37') >= 0 && docOk.indexOf('collab-check') < 0, true);
  cx.collabDoctor = { key: 'k', loading: false, checks: [{ id: 'x', status: 'fail', message: '连不上 broker' }, { id: 'y', status: 'ok', message: '正常' }], error: '' };
  const docBad = cx.collabDoctorHtml();
  eq('协同 预检有失败项时仍只列失败', docBad.indexOf('连不上 broker') >= 0 && docBad.indexOf('正常') < 0, true);
  eq('协同页源码不打日志', /console\./.test(src), false);
  const stores = [...src.matchAll(/localStorage\.(?:getItem|setItem)\(\s*'([^']+)'/g)].map(m => m[1]);
  eq('协同页只把视图选择写进浏览器', stores.join(','), 'aios_collab_status_view,aios_collab_status_view');

  const markup = read('b-body.html');
  eq('异地协同 页签排在「房间」后面', /data-view="rooms"[^\n]*\n\s*<button class="seg-btn hidden" id="tab-collab" data-view="collab" onclick="switchView\('collab'\)">异地协同<\/button>/.test(markup), true);
  eq('异地协同 切页认得这一页', /const VIEWS = \[[^\]]*'collab'/.test(read('c3-actions.js')), true);

  asyncCases.push(async () => {
    const plan = basePlan({ plannedRev: 2, secrets: { shared_secret: secret, broker_password: secret }, activated_at: {} });
    const calls = [];
    const io = {
      activateWaitMs: 0,
      activateGapMs: 0,
      sleep: async () => {},
      call: async (req) => {
        calls.push({ op: req.op, method: req.method, member: req.member || '', path: req.path, body: req.body });
        if (req.op === 'activate' && req.member === keyB) throw new Error('激活失败');
        if (req.op === 'activate') return { data: { activated_at: req.member + '-t0' } };
        if (req.op === 'test-broker') return { data: { reachable: true, subscribe_ok: true, message: '已连接' } };
        return { data: {} };
      }
    };
    const first = await cx.collabRunDeploy(plan, io);
    eq('协同 下发：一个成员激活失败，其余照常，中继只做一遍', first.ok, false);
    eq('协同 下发：失败成员停在激活', first.members[keyB].failedOp, 'activate');
    eq('协同 下发：成功成员记下激活时刻', first.activated_at[keyA], keyA + '-t0');
    eq('协同 下发：失败成员没有激活时刻', first.activated_at[keyB] || '', '');
    const memberCalls = (key) => calls.filter(c => c.member === key).map(c => c.op).join(',');
    eq('协同 下发：失败成员没能走到激活之后', memberCalls(keyB), 'config,group,test-broker,activate');
    eq('协同 下发：另一个成员四步都做了', memberCalls(keyA), 'config,group,test-broker,activate');
    eq('协同 下发：组定义请求里没有哨兵秘密', calls.filter(c => c.op === 'group').every(c => JSON.stringify(c.body).indexOf(secret) < 0), true);
    eq('协同 下发：成员配置请求里有哨兵秘密（要交给代理）', calls.filter(c => c.op === 'config').every(c => c.body && c.body.shared_secret === secret), true);
    const beforeA = first.activated_at[keyA];
    calls.length = 0;
    const retry = cx.collabRetryPlan(plan, first);
    retry.secrets = plan.secrets;
    io.call = async (req) => {
      calls.push({ op: req.op, member: req.member || '', method: req.method, body: req.body });
      if (req.op === 'group-get') return { group: { rev: 2 } };
      if (req.op === 'activate') return { data: { activated_at: 'b-new' } };
      return { data: {} };
    };
    const second = await cx.collabRunDeploy(retry, io);
    eq('协同 重试只打到失败的那一台', calls.every(c => !c.member || c.member === keyB), true);
    eq('协同 重试从激活开始，组定义已经是这一轮的 rev 就不再写', calls.map(c => c.op).join(','), 'activate');
    eq('协同 重试后其他成员的激活时刻不变', second.activated_at[keyA] === beforeA && first.activated_at[keyA] === beforeA, true);
    eq('协同 重试把失败成员的激活时刻补上', second.activated_at[keyB], 'b-new');

    calls.length = 0;
    io.call = async (req) => {
      calls.push(req.op);
      if (req.op === 'broker.account') throw new Error('账号没写成');
      return {};
    };
    const brokerFail = await cx.collabRunDeploy(plan, io);
    eq('协同 中继账号失败时一个成员都不动', brokerFail.stopped === true && calls.join(',') === 'broker.account', true);
    const brokerRetry = cx.collabRetryPlan(plan, brokerFail);
    eq('协同 中继失败的重试计划从失败步骤继续并带着成员', brokerRetry.failure.op === 'broker.account' && brokerRetry.continueMembers === true, true);

    calls.length = 0;
    let statusOnce = 0;
    io.call = async (req) => {
      calls.push(req.op + (req.member ? '@' + req.member : ''));
      if (req.op === 'activate') {
        const err = new Error('超时');
        err.status = 502;
        throw err;
      }
      if (req.op === 'status') {
        statusOnce += 1;
        return { data: { active: true, activated_at: 'polled' } };
      }
      if (req.op === 'test-broker') return { data: { reachable: true, subscribe_ok: true } };
      return { data: {} };
    };
    const polled = await cx.collabRunDeploy(basePlan({ plannedRev: 1, secrets: plan.secrets, members: [member(), member({ origin: 'http://10.0.0.6:8600', site: 'B', siteKey: 'B', location: 'site-b', location_dbs: [7000], advertise_base: 'http://10.0.0.6:8022' })] }), io);
    eq('协同 激活返回 502 后改看 status，连上了就算成功', polled.ok === true && polled.activated_at[keyA] === 'polled' && statusOnce >= 1, true);

    calls.length = 0;
    const pre = await cx.collabPrecheck(plan, plan.secrets, async (req) => {
      calls.push(req);
      if (req.op === 'broker.status') return { installed: true, running: false, port_owner: { pid: 3, name: 'nginx' } };
      if (req.body && req.body.check_only) {
        const err = new Error('库号重叠');
        err.status = 400;
        throw err;
      }
      return { data: {} };
    });
    eq('协同 预检：中继端口被占、成员校验失败都不能下发', pre.ok, false);
    eq('协同 预检请求是 check_only', calls.filter(c => c.op === 'config').every(c => c.body && c.body.check_only === true), true);

    calls.length = 0;
    io.call = async (req) => {
      calls.push({ op: req.op, method: req.method, body: req.body });
      if (req.op === 'group-get') return { group: { rev: 1 } };
      return { data: {} };
    };
    const retryGroup = Object.assign(basePlan(), { mode: 'retry', plannedRev: 2, failure: { phase: 'member', member: keyA, op: 'group' }, secrets: plan.secrets, revSame: true });
    await cx.collabRunSteps(cx.planSteps(retryGroup), retryGroup, io);
    const groupPut = calls.filter(c => c.op === 'group')[0];
    eq('协同 重试写组定义前先读，旧 rev 对不上就用读到的 expect_rev，rev 不加号', groupPut && groupPut.body.expect_rev === 1 && groupPut.body.group.rev === 2, true);

    eq('协同 重试成功后先前激活的成员步骤还在', second.steps.some(s => s.member === keyA && s.op === 'activate' && s.ok), true);
    cx.collabBusy = false;
    cx.collabSecrets = plan.secrets;
    cx.collabConverge = null;
    cx.collabSnap = null;
    cx.collabLive = '';
    cx.collabDraft = { _plan: plan };
    cx.collabResult = second;
    const progress = cx.collabProgressHtml();
    const rowA = (progress.split('data-member="' + keyA + '"')[1] || '').split('</tr>')[0];
    eq('协同 重试后先前成员仍显示完成', rowA.indexOf('未开始') < 0 && rowA.indexOf('完成') >= 0, true);
    cx.collabResult = {
      ok: true,
      steps: [{ op: 'activate', phase: 'member', member: keyB, ok: true }],
      members: { [keyA]: { ok: true, message: '' }, [keyB]: { ok: true, message: '' } },
      activated_at: { [keyA]: 't0', [keyB]: 't1' },
      brokerError: null
    };
    const onlyAt = cx.collabProgressHtml();
    const rowAt = (onlyAt.split('data-member="' + keyA + '"')[1] || '').split('</tr>')[0];
    eq('协同 只有激活时刻、本轮没有步骤时显示已激活', rowAt.indexOf('未开始') < 0 && rowAt.indexOf('已激活') >= 0, true);

    calls.length = 0;
    const rotatePlan = Object.assign(basePlan(), { mode: 'rotate', secrets: plan.secrets, broker: Object.assign({}, basePlan().broker, { port: 18873 }) });
    io.call = async (req) => {
      calls.push({ op: req.op, path: req.path, port: req.body && req.body.port });
      if (req.op === 'broker.account') return { reloaded: false, created: false };
      if (req.op === 'broker.start') return { running: true };
      if (req.op === 'activate') return { data: { activated_at: 'rot' } };
      return { data: {} };
    };
    const rotated = await cx.collabRunDeploy(rotatePlan, io);
    const brokerOps = calls.filter(c => c.op === 'broker.account' || c.op === 'broker.start').map(c => c.op);
    eq('协同 轮换时中继已停会再发 broker.start', rotated.ok === true && brokerOps.join(',') === 'broker.account,broker.start', true);
    eq('协同 轮换补启动用的是向导端口', calls.filter(c => c.op === 'broker.start')[0].port, 18873);
    calls.length = 0;
    io.call = async (req) => {
      calls.push(req.op);
      if (req.op === 'broker.account') return { reloaded: true };
      if (req.op === 'activate') return { data: { activated_at: 'rot' } };
      return { data: {} };
    };
    await cx.collabRunDeploy(Object.assign(basePlan(), { mode: 'rotate', secrets: plan.secrets }), io);
    eq('协同 轮换时中继已重载就不再启动', calls.indexOf('broker.start') < 0, true);

    calls.length = 0;
    const prePort = await cx.collabPrecheck(basePlan({ broker: { origin: 'http://10.0.0.8:8600', base: 'http://10.0.0.8:8600', port: 18873 } }), plan.secrets, async (req) => {
      calls.push(req);
      if (req.op === 'broker.status') return { installed: true, running: false, port_owner: null };
      return { data: {} };
    });
    eq('协同 预检向导端口写进 broker status 查询', calls.filter(c => c.op === 'broker.status')[0].path, '/v1/broker/status?port=18873');
    eq('协同 目标端口空闲时预检可以通过', prePort.ok, true);
  });
}

// ── 异地协同拓扑（规范 047）：布局、连线、边状态 ──
{
  const src = read('j2-collab-topo.js');
  const tx = vm.createContext({ URL: URL, Math: Math, String: String, Number: Number, Array: Array });
  for (const name of ['topoLayout', 'topoEdges', 'topoEdgeState']) vm.runInContext(grab(src, name), tx);
  const hit = (a, b) => a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
  const inside = (a, b) => a.x >= b.x - 0.01 && a.y >= b.y - 0.01 && a.x + a.w <= b.x + b.w + 0.01 && a.y + a.h <= b.y + b.h + 0.01;
  const fitReport = (layout) => {
    const canvas = { x: 0, y: 0, w: layout.width, h: layout.height };
    const nodes = layout.nodes || [];
    const machines = layout.machines || [];
    if (!inside(layout.broker, canvas)) return 'broker 超出画布';
    for (let i = 0; i < nodes.length; i++) {
      if (!inside(nodes[i], canvas)) return '节点超出画布 ' + nodes[i].key;
      const home = machines.filter(m => m.key === nodes[i].machineKey)[0];
      if (!home) return '节点没有机器 ' + nodes[i].key;
      if (!inside(nodes[i], home)) return '节点不在机器框内 ' + nodes[i].key;
      for (let j = i + 1; j < nodes.length; j++) if (hit(nodes[i], nodes[j])) return '节点重叠 ' + nodes[i].key + ' ' + nodes[j].key;
    }
    for (let i = 0; i < machines.length; i++) {
      if (!inside(machines[i], canvas)) return '机器超出画布 ' + machines[i].key;
      if (hit(machines[i], layout.broker)) return '机器压住 broker ' + machines[i].key;
      for (let j = i + 1; j < machines.length; j++) if (hit(machines[i], machines[j])) return '机器重叠 ' + machines[i].key;
    }
    return '';
  };
  const overMembers = [];
  for (let i = 0; i < 9; i++) overMembers.push({ server: 'http://10.0.0.1:8600', location: 'm' + i, location_dbs: [i + 1] });
  const overN = tx.topoLayout({ broker: { port: 1883 }, members: overMembers }, { width: 836 });
  eq('拓扑 成员超过 8 个', overN.overflow, true);
  eq('拓扑 超限写出人数', overN.memberCount, 9);
  eq('拓扑 超限原因', overN.reason, '成员超过 8 个或机器超过 4 台，请改看列表视图');
  const overM = [];
  for (let i = 0; i < 5; i++) overM.push({ server: 'http://10.0.0.' + (i + 1) + ':8600', location: 's' + i, location_dbs: [i + 1] });
  const overMachines = tx.topoLayout({ members: overM }, { width: 836 });
  eq('拓扑 机器超过 4 台', overMachines.overflow, true);
  eq('拓扑 超限写出机器数', overMachines.machineCount, 5);
  const bigMembers = [];
  for (let m = 0; m < 4; m++) {
    for (let k = 0; k < 2; k++) {
      bigMembers.push({
        server: 'http://10.0.0.' + (m + 1) + ':8600',
        site: 'S' + m,
        location: 'l' + m + k,
        location_dbs: [1000 + m * 10 + k],
        broker_host: '10.9.9.9',
        advertise_base: 'http://10.0.0.' + (m + 1) + ':8022'
      });
    }
  }
  const big = tx.topoLayout({ broker: { host: '10.9.9.9', port: 1883 }, members: bigMembers }, { width: 836 });
  eq('拓扑 8 成员 4 机器不超限', big.overflow, false);
  eq('拓扑 8 成员都有卡片', big.nodes.length, 8);
  eq('拓扑 4 台机器各一个框', big.machines.length, 4);
  eq('拓扑 8 成员 4 机器无重叠且都在框内', fitReport(big), '');
  eq('拓扑 broker 在顶部居中', Math.abs((big.broker.x + big.broker.w / 2) - big.width / 2) <= 1 && big.broker.y < big.nodes[0].y, true);
  const grouped = tx.topoLayout({
    broker: { port: 1883 },
    members: [
      { server: 'HTTP://10.0.0.5:8600', location: 'a', location_dbs: [1] },
      { origin: 'http://10.0.0.5:8600/', location: 'b', location_dbs: [2] },
      { server: 'http://10.0.0.6:8600', location: 'c', location_dbs: [] }
    ]
  }, { width: 836 });
  eq('拓扑 同一台机器归进一个框', grouped.machines.length, 2);
  eq('拓扑 机器框包住同机成员', grouped.machines.filter(m => m.members.length === 2).length, 1);
  const quiet = {
    broker: { port: 1883 },
    members: [
      { server: 'http://10.0.0.1:8600', location: 'aa', location_dbs: [1], broker_host: '10.1.1.1' },
      { server: 'http://10.0.0.2:8600', location: 'bb', location_dbs: [], broker_host: '10.1.1.1' }
    ]
  };
  const quietEdges = tx.topoEdges(quiet, tx.topoLayout(quiet, { width: 836 }));
  const quietDl = quietEdges.filter(e => e.kind === 'download');
  eq('拓扑 只收不发没有出边', quietDl.length === 1 && quietDl[0].key === 'dl:aa->bb', true);
  quietDl[0].dbs.push(99);
  eq('拓扑 下载库号是副本', quiet.members[0].location_dbs.length, 1);
  eq('拓扑 每个成员一条 MQTT', quietEdges.filter(e => e.kind === 'mqtt').map(e => e.key).sort().join(','), 'mqtt:aa,mqtt:bb');
  eq('拓扑 MQTT 标签是主机和端口', quietEdges.filter(e => e.key === 'mqtt:aa')[0].label, '10.1.1.1:1883');
  const net = {
    broker: { port: 1883 },
    members: [
      { server: 'http://10.0.0.1:8600', location: 'aa', location_dbs: [6000, 6001], broker_host: '10.9.9.9' },
      { server: 'http://10.0.0.2:8600', location: 'mm', location_dbs: [8000], broker_host: '10.9.9.9' },
      { server: 'http://10.0.0.3:8600', location: 'zz', location_dbs: [7000], broker_host: '10.9.9.9' }
    ]
  };
  const netLayout = tx.topoLayout(net, { width: 836 });
  const netEdges = tx.topoEdges(net, netLayout);
  const go = netEdges.filter(e => e.key === 'dl:aa->mm')[0];
  const back = netEdges.filter(e => e.key === 'dl:mm->aa')[0];
  const cross = netEdges.filter(e => e.key === 'dl:aa->zz')[0];
  const crossBack = netEdges.filter(e => e.key === 'dl:zz->aa')[0];
  const mid = netLayout.nodes.filter(n => n.location === 'mm')[0];
  eq('拓扑 相邻双向边上下错开', !!(go && back && go.points.length === 2 && back.points.length === 2 && go.points[0][1] !== back.points[0][1]), true);
  eq('拓扑 跨节点走底部折线', !!(cross && cross.points.length >= 4 && cross.points[1][1] > mid.y + mid.h && cross.points[2][1] > mid.y + mid.h), true);
  eq('拓扑 双向折线错开', !!(cross && crossBack && cross.points[1][1] !== crossBack.points[1][1]), true);
  eq('拓扑 空组不抛', tx.topoLayout(null).overflow, false);
  eq('拓扑 超限没有连线', tx.topoEdges(net, { overflow: true }).length, 0);
  eq('拓扑 空状态', tx.topoEdgeState(null, null).length, 0);
  const marked = tx.topoEdgeState([
    { key: 'dl:a->b', kind: 'download', from: 'a', to: 'b', dbs: [1], points: [[0, 0], [1, 1]] },
    { key: 'dl:b->a', kind: 'download', from: 'b', to: 'a', dbs: [2], points: [[1, 1], [0, 0]] },
    { key: 'mqtt:a', kind: 'mqtt', from: 'a', to: 'broker', label: 'h:1883', points: [[0, 0], [1, 1]] },
    { key: 'mqtt:b', kind: 'mqtt', from: 'b', to: 'broker', label: 'h:1883', points: [[0, 0], [1, 1]] }
  ], [
    {
      location: 'a',
      status: { publisher: { state: 'connected' }, subscriber: { state: 'connected' } },
      peers: { items: [{ location: 'b', behind_count: 1, lag: [{ dbnum: 1, status: 'behind' }, { dbnum: 2, status: 'synced' }] }] },
      inbox: { items: [] }
    },
    {
      location: 'b',
      status: { publisher: { state: 'disconnected', last_error: '连接断开' }, subscriber: { state: 'connected' } },
      peers: { items: [] },
      inbox: { items: [{ id: 'd1', location: 'a', state: 'dead', dbnum: 6000, last_error: '403 token', declared_sesno: 12 }] }
    }
  ]);
  const deadEdge = marked.filter(e => e.key === 'dl:a->b')[0];
  const okEdge = marked.filter(e => e.key === 'dl:b->a')[0];
  eq('拓扑 收方死信把下载边标红', deadEdge.state === 'bad' && deadEdge.deadCount === 1 && deadEdge.deadItems[0].id === 'd1' && deadEdge.reason.indexOf('403 token') >= 0, true);
  eq('拓扑 死信边仍记下滞后', deadEdge.lagCount, 1);
  eq('拓扑 没有死信也没有滞后是通的', okEdge.state, 'ok');
  eq('拓扑 发布订阅都连上', marked.filter(e => e.key === 'mqtt:a')[0].state, 'ok');
  eq('拓扑 连接断开是坏的', marked.filter(e => e.key === 'mqtt:b')[0].state, 'bad');
  const lagged = tx.topoEdgeState([
    { key: 'dl:a->b', kind: 'download', from: 'a', to: 'b' }
  ], [
    { location: 'a', peers: { items: [{ location: 'b', lag: [{ dbnum: 7, status: 'never_received' }] }] }, inbox: { items: [] } },
    { location: 'b', inbox: { items: [] }, peers: { items: [] } }
  ]);
  eq('拓扑 从未收到算滞后', lagged[0].state === 'warn' && lagged[0].lagCount === 1, true);
  const wrongBox = tx.topoEdgeState([
    { key: 'dl:a->b', kind: 'download', from: 'a', to: 'b' }
  ], [
    { location: 'a', inbox: { items: [{ id: 'x', from: 'b', state: 'dead', last_error: 'nope' }] }, peers: { items: [] } },
    { location: 'b', inbox: { items: [{ id: 'y', from: 'zzz', state: 'dead', last_error: 'other' }] } }
  ]);
  eq('拓扑 不是这条边的死信不算', wrongBox[0].state, 'ok');
  const aliased = tx.topoEdgeState([
    { key: 'dl:a->b', kind: 'download', from: 'a', to: 'b' }
  ], [
    { location: 'b', inbox: { items: [{ id: 'z', from: 'a', state: 'dead', last_error: 'token' }] } }
  ]);
  eq('拓扑 死信可以用 from 指来源', aliased[0].state === 'bad' && aliased[0].deadItems[0].id === 'z', true);
  eq('拓扑 没有快照的边是空闲', tx.topoEdgeState([{ key: 'dl:a->b', kind: 'download', from: 'a', to: 'b' }], [])[0].state, 'idle');
}

// ── 异地协同拓扑实况（规范 047 M3 + M4）：livePollMs / liveFallback / liveMerge / liveEvents / 4步向导 ──
{
  const src = read('j3-collab-live.js');
  const lx = vm.createContext({ Date: Date, Math: Math, String: String, Number: Number, Object: Object, Array: Array, isNaN: isNaN });
  for (const name of ['livePollMs', 'liveFallback', 'liveMerge', 'liveEvents', 'collabGuideModel', 'collabStepTipHtml']) vm.runInContext(grab(src, name), lx);
  vm.runInContext(grab(read('c1-core.js'), 'esc'), lx);

  // SC-7：轮询频率与可见性
  eq('实况轮询 拓扑视图且可见时每 2 秒一次', lx.livePollMs({ hidden: false, viewMode: 'topo', stage: 'status', paused: false }), 2000);
  eq('实况轮询 列表视图且可见时每 10 秒一次', lx.livePollMs({ hidden: false, viewMode: 'list', stage: 'status', paused: false }), 10000);
  eq('实况轮询 页面不可见时请求为 0', lx.livePollMs({ hidden: true, viewMode: 'topo', stage: 'status', paused: false }), 0);
  eq('实况轮询 手动暂停时请求为 0', lx.livePollMs({ hidden: false, viewMode: 'topo', stage: 'status', paused: true }), 0);
  eq('实况轮询 不在组状态页时为 0', lx.livePollMs({ hidden: false, viewMode: 'topo', stage: 'members', paused: false }), 0);
  eq('实况轮询 位置参数签名兼容', lx.livePollMs(false, 'topo', false) + '|' + lx.livePollMs(true, 'topo', false), '2000|0');

  // SC-5 & SC-6：老后端或老代理降级，且错误文本剥掉 URL 查询串
  const fbOldCap = lx.liveFallback({
    location: 'ding-scb',
    status: { inbox: { pending: 2 } },
    inbox: {
      items: [
        { id: 'in-1', location: 'yi-scb', file_name: 'scb6000_0001', declared_sesno: 113, state: 'running', attempts: 0, updated_at: '2026-11-24T07:52:05Z' },
        { id: 'in-2', location: 'yi-scb', file_name: 'scb7000_0001', declared_sesno: 35, state: 'dead', attempts: 3, last_error: 'fail http://10.0.0.12:8022/a.cba?e=99&t=SENTINEL_SECRET', updated_at: '2026-11-24T07:50:00Z' }
      ]
    }
  }, ['collab.v1']);
  eq('实况降级 标记 degraded 且给出说明', fbOldCap.degraded === true && /collab\.activity\.v1/.test(fbOldCap.reason), true);
  eq('实况降级 从 running 行提取在途下载且无百分比', fbOldCap.in_flight && fbOldCap.in_flight.dbnum === 6000 && fbOldCap.in_flight.sesno === 113 && fbOldCap.in_flight.bytes_total === null, true);
  eq('实况降级 错误文本去掉查询串不漏哨兵秘密', fbOldCap.landed.length === 1 && fbOldCap.landed[0].error.indexOf('SENTINEL_SECRET') < 0 && fbOldCap.landed[0].error.indexOf('t=') < 0, true);

  // SC-1 / SC-2 / SC-3 / SC-4：实况合并、五段进度、阶段与百分比单调不回退、增量任务关联与并发合并
  const nowMs = Date.parse('2026-11-24T07:52:08Z');
  const group = {
    group_id: 'scb-main',
    project_code: 'SCB',
    members: [
      { location: 'yi-scb', site: 'SCB', server: 'http://10.0.0.12:8600', location_dbs: [6000] },
      { location: 'ding-scb', site: 'SCB', server: 'http://10.0.0.19:8600', location_dbs: [7000] },
      { location: 'ding-scb-check', site: 'SCB-校对', server: 'http://10.0.0.19:8600', location_dbs: [] }
    ]
  };
  const snap1 = [
    {
      location: 'yi-scb',
      caps: ['collab.v1', 'collab.activity.v1'],
      activity: {
        generated_at: '2026-11-24T07:52:08Z',
        location: 'yi-scb',
        queued: 0,
        in_flight: null,
        published: [
          { at: '2026-11-24T07:52:06Z', file_name: 'scb6000_0001', dbnum: 6000, sesno_from: 112, sesno_to: 113, cba_bytes: 4200000, diff: { inserted: 3, deleted: 0, modified: 12 }, status: 'ok' }
        ],
        landed: [
          { inbox_id: 'u-7000', from: 'ding-scb', file_name: 'scb7000_0001', dbnum: 7000, sesno: 35, received_at: '2026-11-24T07:51:40Z', finished_at: '2026-11-24T07:51:45Z', outcome: 'landed', error: null, next_retry_at: null, increment: { state: 'running', task_id: 't-inc-7000' } }
        ]
      }
    },
    {
      location: 'ding-scb',
      caps: ['collab.v1', 'collab.activity.v1'],
      activity: {
        generated_at: '2026-11-24T07:52:08Z',
        location: 'ding-scb',
        queued: 0,
        in_flight: {
          inbox_id: 'u-6000-a', from: 'yi-scb', file_name: 'scb6000_0001', dbnum: 6000, sesno: 113,
          stage: 'download', started_at: '2026-11-24T07:52:06Z', attempt: 1, bytes_done: 2604000, bytes_total: 4200000
        },
        published: [
          { at: '2026-11-24T07:51:39Z', file_name: 'scb7000_0001', dbnum: 7000, sesno_from: 34, sesno_to: 35, cba_bytes: 800000, diff: { inserted: 1, deleted: 0, modified: 2 }, status: 'ok' }
        ],
        landed: []
      }
    },
    {
      location: 'ding-scb-check',
      caps: ['collab.v1', 'collab.activity.v1'],
      activity: {
        generated_at: '2026-11-24T07:52:08Z',
        location: 'ding-scb-check',
        queued: 0,
        in_flight: {
          inbox_id: 'u-6000-b', from: 'yi-scb', file_name: 'scb6000_0001', dbnum: 6000, sesno: 113,
          stage: 'swap', started_at: '2026-11-24T07:52:06Z', attempt: 1, bytes_done: 4200000, bytes_total: 4200000
        },
        published: [],
        landed: []
      }
    }
  ];
  const m1 = lx.liveMerge(group, snap1, nowMs, null);
  eq('实况合并 识别正在同步的 6000·s113 与已落盘的 7000·s35', m1.items.length === 2 && m1.items[0].code === '6000·s113' && m1.items[0].state === 'running', true);
  eq('实况合并 下载百分比算成 62%', m1.edgeLive['dl:yi-scb->ding-scb'].percent === 62 && /6000·s113 62%/.test(m1.edgeLive['dl:yi-scb->ding-scb'].chip), true);
  eq('实况合并 落盘阶段显示落盘中且停止虚线流动', m1.edgeLive['dl:yi-scb->ding-scb-check'].liveState === 'landing' && m1.edgeLive['dl:yi-scb->ding-scb-check'].flowing === false, true);
  eq('实况合并 刚发布的 MQTT 线带紫点广播', m1.edgeLive['mqtt:yi-scb'].liveState === 'broadcast' && m1.edgeLive['mqtt:yi-scb'].flying === true, true);
  eq('实况合并 增量状态写入节点活动行并保留 task_id', m1.nodeLive['yi-scb'].state === 'publish' && m1.items[1].receivers.filter(r => r.to === 'yi-scb')[0].increment.task_id === 't-inc-7000', true);
  eq('实况合并 10 分钟时间轴固定 20 格', m1.timeline.length, 20);

  // SC-2：即使下一拍网络乱序报了更早的 stage 或更小的 bytes_done，合并结果也不回退
  const snapRegress = JSON.parse(JSON.stringify(snap1));
  snapRegress[1].activity.in_flight.stage = 'judge';
  snapRegress[1].activity.in_flight.bytes_done = 1000000;
  const m2 = lx.liveMerge(group, snapRegress, nowMs + 2000, m1);
  const recDing = m2.items[0].receivers.filter(r => r.to === 'ding-scb')[0];
  eq('实况合并 阶段与百分比单调不回退', recDing.stage === 'download' && recDing.percent === 62, true);

  // SC-2：小文件没抓到在途、直接在下一拍出现在 landed 时，liveEvents 自动补齐四步重放
  const fastPrev = [{ location: 'ding-scb', activity: { in_flight: null, landed: [] } }];
  const fastNext = [{
    location: 'ding-scb',
    activity: {
      in_flight: null,
      landed: [{ inbox_id: 'fast-1', from: 'yi-scb', dbnum: 6001, sesno: 9, outcome: 'landed', finished_at: '2026-11-24T07:52:10Z' }]
    }
  }];
  const evs = lx.liveEvents(fastPrev, fastNext, nowMs + 2000);
  eq('实况事件 小文件未抓到在途时补齐四步重放', evs.map(e => e.stage).join(','), 'publish,broadcast,download,landed');
  eq('实况事件 补齐的四步时间偏移单调递增', evs.every((e, idx) => e.synthetic === true && (idx === 0 || e.offsetMs > evs[idx - 1].offsetMs)), true);

  // SC-9：CSS 包含 prefers-reduced-motion 与 .ct-reduced-motion 禁用动画
  const css = read('a2-extra.css');
  eq('减少动态效果 CSS 禁用流动与闪烁动画', /@media\s*\(prefers-reduced-motion:\s*reduce\)[\s\S]*animation:\s*none/.test(css) && /\.ct-reduced-motion[\s\S]*animation:\s*none/.test(css), true);

  // M4：4 步向导步骤条与第 2 步前置校验
  const jCollab = read('j-collab.js');
  const wx = vm.createContext({ Date, Number, String, Object, Array, Math, JSON, URL, Map, Set });
  vm.runInContext(grab(read('c1-core.js'), 'esc'), wx);
  for (const fn of ['collabIdOk', 'collabCodeKey', 'collabStepsHtml']) vm.runInContext(grab(jCollab, fn), wx);
  wx.collabStage = 'members';
  const stepsHtml = wx.collabStepsHtml();
  eq('4步向导 步骤条合并为 4 步', (stepsHtml.match(/<li /g) || []).length === 4 && /成员与 broker/.test(stepsHtml) && /分库与地址/.test(stepsHtml) && /预检/.test(stepsHtml) && /下发并激活/.test(stepsHtml), true);

  // 5 步快速组网教学向导与步骤内嵌提示
  const gEmpty = lx.collabGuideModel([], [], 0);
  eq('组网教学向导 固定 5 步且缺服务器时第 1 步提示待添加', gEmpty.steps.length === 5 && gEmpty.current.tone === 'warn' && gEmpty.current.act === 'guide-import', true);
  const gReady = lx.collabGuideModel(
    [
      { origin: 'http://10.0.0.12:8600', caps: ['collab.v1', 'broker.v1'], broker: { installed: true, running: true } },
      { origin: 'http://10.0.0.19:8600', caps: ['collab.v1'] }
    ],
    [{ key: 'ams', code: 'AMS', sites: [{ backend: 'up' }, { backend: 'up' }], group: null }],
    1
  );
  eq('组网教学向导 有可组网工程时第 2 步提供一键开启向导动作', gReady.current.tone === 'ok' && gReady.current.act === 'guide-start-wizard' && gReady.current.targetKey === 'ams', true);
  eq('组网教学向导 向导内嵌填写提示覆盖第 1 至第 4 步', /第 1 步怎么选/.test(lx.collabStepTipHtml('members')) && /第 2 步怎么填/.test(lx.collabStepTipHtml('assign')) && /第 3 步做什么/.test(lx.collabStepTipHtml('precheck')) && /第 4 步说明/.test(lx.collabStepTipHtml('progress')), true);

  // 审查改进验证：edit 模式（直接改分库/地址）步骤编排
  for (const fn of ['collabCodeKey', 'collabServerId', 'collabMemberKey', 'planSteps']) vm.runInContext(grab(jCollab, fn), wx);
  const editPlanWithSec = {
    mode: 'edit',
    secrets: { shared_secret: 's', broker_password: 'p' },
    forceRotate: false,
    members: [
      { origin: 'http://10.0.0.12:8600', site: 's1' },
      { origin: 'http://10.0.0.19:8600', site: 's2' }
    ]
  };
  const editSteps1 = wx.planSteps(editPlanWithSec);
  eq('改分库模式 有密钥时不重写 broker 账号，全员重写 config+group+activate',
    editSteps1.map(s => s.op).join(','),
    'config,group,activate,config,group,activate,converge');
  const editSteps2 = wx.planSteps(Object.assign({}, editPlanWithSec, { secrets: null }));
  eq('改分库模式 无内存密钥时先更新 broker.account 再全员重写 config+group+activate',
    editSteps2.map(s => s.op).join(','),
    'broker.account,config,group,activate,config,group,activate,converge');

  // 审查改进验证：小文件四步合成重放调度器（0/400/800/1400ms）
  const scheduled = [];
  const rx = vm.createContext({
    Date, Number, String, Object, Array, Math, JSON,
    collabReplayTimers: [],
    collabStage: 'status',
    collabLiveState: { nodeLive: {}, edgeLive: {} },
    liveMerge: lx.liveMerge,
    setTimeout: (fn, ms) => { scheduled.push({ fn, ms }); return scheduled.length; },
    clearTimeout: () => {}
  });
  let paintCount = 0;
  rx.collabPaintStatus = () => { paintCount += 1; };
  for (const fn of ['collabReducedMotion', 'collabClearReplayTimers', 'collabScheduleSyntheticReplay']) {
    vm.runInContext(grab(read('j3-collab-live.js'), fn), rx);
  }
  rx.collabScheduleSyntheticReplay(evs, group, fastNext, nowMs + 2000);
  eq('四步合成重放 0ms 立即触发 publish 帧且排队 400/800/1400ms 三帧',
    paintCount === 1 && rx.collabLiveState.nodeLive['yi-scb'].state === 'publish' && scheduled.map(s => s.ms).join(',') === '400,800,1400',
    true);
  scheduled[0].fn();
  eq('四步合成重放 400ms 触发订阅端 MQTT 投递飞点',
    rx.collabLiveState.edgeLive['mqtt:ding-scb'].liveState === 'broadcast' && rx.collabLiveState.edgeLive['mqtt:ding-scb'].flying === true,
    true);
  scheduled[1].fn();
  eq('四步合成重放 800ms 触发 CBA 下载虚线流动',
    rx.collabLiveState.edgeLive['dl:yi-scb->ding-scb'].liveState === 'downloading' && rx.collabLiveState.edgeLive['dl:yi-scb->ding-scb'].flowing === true,
    true);
  scheduled[2].fn();
  eq('四步合成重放 1400ms 收敛到已落盘终态',
    rx.collabLiveState.edgeLive['dl:yi-scb->ding-scb'].liveState === 'done',
    true);
}

// 设计库表头排序：按库号、类型、名称、文件大小、模型升/降序排，相同值按库号升序稳定兜底
{
  const dx = {};
  vm.createContext(dx);
  const src = read('d-dbnums.js');
  for (const name of ['dbnumModelRank', 'compareDbnums']) vm.runInContext(grab(src, name), dx);
  const sample = [
    { dbnum: 7998, db_type: 'DESI', name: '/PIPES', file_size: 4096, initialized: true, pieces: 120 },
    { dbnum: 1112, db_type: 'DESI', name: '/EQUIP', file_size: 1024, initialized: false, pieces: 0 },
    { dbnum: 7330, db_type: 'ISOD', name: '/MDS/SPECIALS', file_size: 8192, initialized: true, pieces: 364 },
    { dbnum: 6003, db_type: 'DESI', name: '', file_size: null, initialized: false, pieces: 0 },
  ];
  const by = (key, desc) => sample.slice().sort((a, b) => dx.compareDbnums(a, b, key, desc)).map(d => d.dbnum).join(',');
  eq('设计库排序 按库号升序/降序', by('dbnum', false) + ' | ' + by('dbnum', true), '1112,6003,7330,7998 | 7998,7330,6003,1112');
  eq('设计库排序 按类型升序/降序', by('type', false) + ' | ' + by('type', true), '1112,6003,7998,7330 | 7330,1112,6003,7998');
  eq('设计库排序 按名称升序/降序', by('name', false) + ' | ' + by('name', true), '6003,1112,7330,7998 | 7998,7330,1112,6003');
  eq('设计库排序 按文件大小升序/降序（缺大小排最前/最后）', by('size', false) + ' | ' + by('size', true), '6003,1112,7998,7330 | 7330,7998,1112,6003');
  eq('设计库排序 按模型（未生成 < 已生成件数）升序/降序', by('model', false) + ' | ' + by('model', true), '1112,6003,7998,7330 | 7330,7998,1112,6003');
  dx.dbnumsList = sample;
  vm.runInContext(grab(src, 'isDesignDb'), dx);
  vm.runInContext(grab(src, 'uninitializedDbnums'), dx);
  eq('设计库一键初始化 筛选全部未初始化库并升序排列', dx.uninitializedDbnums().join(','), '1112,6003');
  eq('isDesignDb 只认空类型、DESI、ISOD', [dx.isDesignDb({ db_type: 'DESI' }), dx.isDesignDb({ db_type: 'cata' }), dx.isDesignDb({ db_type: 'SYST' }), dx.isDesignDb({ kind: 'ISOD' }), dx.isDesignDb({ db_type: 'DICT' }), dx.isDesignDb({}), dx.isDesignDb({ db_type: '  desi  ' })].join(','), 'true,false,false,true,false,true,true');
  dx.dbnumsList = sample.concat([
    { dbnum: 500, db_type: 'CATA', name: '/CATA', initialized: false },
    { dbnum: 90, db_type: 'SYST', initialized: false },
    { dbnum: 70, db_type: 'DICT', initialized: false },
    { dbnum: 42, db_type: ' desi ', initialized: false },
    { dbnum: 7, kind: 'ISOD', initialized: false },
    { dbnum: 8, db_type: '', initialized: false }
  ]);
  eq('设计库一键初始化 丢掉元件库、系统库和字典库', dx.uninitializedDbnums().join(','), '7,8,42,1112,6003');

  const els = {};
  const mk = () => ({ textContent: '', className: '', checked: false, indeterminate: false, disabled: false, classList: { toggle() {} } });
  const body = { html: '' };
  Object.defineProperty(body, 'innerHTML', { get: () => body.html, set: v => { body.html = v; } });
  const offs = {};
  dx.byId = id => {
    if (id === 'dbnums-head') return null;
    if (id === 'dbnums-body') return body;
    if (id === 'dbnum-filter') return { value: '' };
    return els[id] || (els[id] = mk());
  };
  dx.setHidden = () => {};
  dx.setText = () => {};
  dx.setOff = (id, off, tip) => { offs[id] = (off ? 'off' : 'on') + '|' + (tip || ''); };
  dx.roomBusy = () => false;
  dx.roomGateText = () => '';
  dx.lastStatus = { backend: { room_status: 'ready' } };
  dx.selectedDbnums = new Set();
  dx.dbnumRows = () => [];
  dx.dbnumsErr = '';
  dx.dbnumsSort = { key: 'dbnum', desc: false };
  dx.esc = s => String(s == null ? '' : s);
  dx.fmtFileSize = n => String(n);
  for (const name of ['syncDbnumsSortHead', 'syncDbnumSel', 'renderDbnums']) vm.runInContext(grab(src, name), dx);
  dx.dbnumsList = [
    { dbnum: 1112, db_type: 'DESI', name: '/EQUIP', initialized: false },
    { dbnum: 3, db_type: 'CATA', name: '/CATA', initialized: false },
    { dbnum: 4, db_type: 'SYST', name: '/SYST', initialized: false },
    { dbnum: 7330, db_type: 'ISOD', name: '/ISO', initialized: true, pieces: 2, file_size: 10 }
  ];
  dx.renderDbnums();
  eq('设计库表不展示元件库和系统库', body.html.includes('1112') && body.html.includes('7330') && !body.html.includes('CATA') && !body.html.includes('SYST'), true);
  dx.dbnumsList = [{ dbnum: 3, db_type: 'CATA', name: '/CATA', initialized: false }];
  dx.renderDbnums();
  eq('设计库表只有元件库时写没有设计库', body.html.includes('这个工程里没有设计库'), true);
  dx.dbnumsList = [
    { dbnum: 1, db_type: 'DESI', initialized: false },
    { dbnum: 2, db_type: 'CATA', initialized: false },
    { dbnum: 3, db_type: 'SYST', initialized: false },
    { dbnum: 4, db_type: 'DESI', initialized: true }
  ];
  dx.syncDbnumSel();
  eq('一键初始化全部不计元件库和系统库', dx.byId('btn-dbnums-init-all').textContent + '|' + offs['btn-dbnums-init-all'], '一键初始化全部 (1)…|on|无需勾选，将全部未初始化的设计库排入初始化队列');
  dx.dbnumsList = [{ dbnum: 2, db_type: 'CATA', initialized: false }];
  dx.syncDbnumSel();
  eq('一键初始化全部 没有设计库时置灰', dx.byId('btn-dbnums-init-all').textContent + '|' + offs['btn-dbnums-init-all'], '一键初始化全部…|off|暂无可初始化的设计库');
  dx.dbnumsList = Array.from({ length: 2000 }, (_, i) => ({ dbnum: i + 1, db_type: 'DESI', initialized: false }));
  dx.syncDbnumSel();
  eq('一键初始化全部 2000 个设计库仍可提交', offs['btn-dbnums-init-all'].startsWith('on|'), true);
  dx.dbnumsList.push({ dbnum: 2001, db_type: 'DESI', initialized: false });
  dx.syncDbnumSel();
  eq('一键初始化全部 超过 2000 个设计库置灰', offs['btn-dbnums-init-all'], 'off|单次最多 2000 个库，请分批勾选初始化');
  dx.dbnumsList = Array.from({ length: 2001 }, (_, i) => ({ dbnum: i + 1, db_type: i % 2 ? 'CATA' : 'SYST', initialized: false }));
  dx.dbnumsList.push({ dbnum: 9000, db_type: 'DESI', initialized: false });
  dx.syncDbnumSel();
  eq('一键初始化全部 元件库和系统库不占 2000 名额', dx.byId('btn-dbnums-init-all').textContent + '|' + offs['btn-dbnums-init-all'].startsWith('on|'), '一键初始化全部 (1)…|true');
  const proto = fs.readFileSync(path.join(__dirname, '..', 'deploy-dash-proto', 'PROTOCOL.md'), 'utf8');
  const spec = fs.readFileSync(path.join(__dirname, '..', '..', '..', 'docs', 'specs', 'deploy-dash-acceptance-spec.md'), 'utf8');
  eq('协议 init 库号上限写成 2000', /\{ "dbnums": \[u32…\] \}`（1–2000 个正整数）/.test(proto) && !/1–200 个正整数/.test(proto), true);
  eq('验收 AC-06.2 与用户故事把设计库上限写成 2000', /2000 库上限护栏/.test(spec) && /超 `2000` 个库/.test(spec) && /`1\.\.2000`/.test(spec) && !/超 `200` 个库/.test(spec) && !/`1\.\.200`/.test(spec), true);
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
