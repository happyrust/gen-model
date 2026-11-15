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
vm.runInContext(grab(read('c2-status.js'), 'plantUiLinks'), ctx);
vm.runInContext(grab(read('c2-status.js'), 'startedPlantUiAct'), ctx);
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

console.log(failed ? `== ${failed} 条不对` : '== 全部通过');
process.exit(failed ? 1 : 0);
