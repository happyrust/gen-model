// fleetStore 里连接（编辑）服务器、分享、导入三件事的用例。旧单测只测了这一块里的纯函数（encodeSiteSharePayload、
// parseSiteShareInput、planSiteShareMerge，留在 web-unit.js），弹窗里的流程没有用例，这一组是新加的。
// 假的只有 fetch 和剪贴板：fetch 按模拟代理的答法答，发出去的请求都记下来，用例拿它对照旧实现发的请求。
import { createPinia, setActivePinia } from 'pinia';
import { watch } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore, type ShareInputs } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';

const SELF = 'http://10.0.0.5:8600';
const OTHER = 'http://10.0.0.9:8600';
const INFO = { schema: 1, name: 'plant-stack', agent_version: '0.1.6', stack_version: '0.4.0', backend: '模拟数据', listen: '127.0.0.1:8600', lan_ips: ['192.0.2.10', '198.51.100.7'] };

type Sent = { method: string; url: string; auth: string; body: string | null };
type Resp = { status: number; ok: boolean; text: () => Promise<string>; json: () => Promise<unknown> };
const json = (body: unknown, status = 200): Resp => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
let sent: Sent[];
let route: ((s: Sent) => Resp | undefined | Promise<Resp | undefined>) | null;
let logins: number;

/** 模拟代理的答法：密码 admin 登得上；不带令牌的请求除了 ping 和登录一律 401 */
function agent(s: Sent): Resp {
  const p = s.url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
  if (p === '/v1/ping') return json({ agent: 'deploy-dash-agent', schema: 1, agent_version: '0.1.6' });
  if (p === '/v1/auth/login') {
    const b = JSON.parse(s.body || '{}');
    return b.password === 'admin' ? json({ schema: 1, token: 'tok-' + (++logins), username: b.username }) : json({ error: 'unauthorized', message: '账号或密码不对' }, 401);
  }
  if (!s.auth) return json({ error: 'unauthorized' }, 401);
  if (p === '/v1/info') return json(INFO);
  if (p === '/v1/status') return json({ schema: 1, services: [] });
  return json({});
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem('aios_agent_token', 'tok-self');
  history.replaceState(null, '', '/');
  sent = [];
  route = null;
  logins = 0;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    const h = (o.headers || {}) as Record<string, string>;
    const s: Sent = { method: o.method || 'GET', url, auth: h['Authorization'] || '', body: typeof o.body === 'string' ? o.body : null };
    sent.push(s);
    return (route && (await route(s))) || agent(s);
  });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const settle = async () => { for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0)); };
/** 发出去的请求，写成「方法 地址 [带了令牌]」，只看地址符合 filter 的 */
const calls = (filter: RegExp = /./) => sent.filter((s) => filter.test(s.url)).map((s) => `${s.method} ${s.url}${s.auth ? ' [' + s.auth.replace('Bearer ', '') + ']' : ''}`);
const saved = () => JSON.parse(localStorage.getItem('aios_dash_servers') || '[]');

function open() {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const toasts = () => ui.toasts.map((t) => t.kind + '|' + t.text);
  const hooks = { compareAdded: [] as string[], moved: [] as string[], imported: 0, selfTokenChanged: 0 };
  fleet.onServerEdit({
    compareAdded: (b) => { hooks.compareAdded.push(b); },
    moved: (a, b) => { hooks.moved.push(a + '>' + b); },
    imported: () => { hooks.imported++; },
    selfTokenChanged: () => { hooks.selfTokenChanged++; }
  });
  // 分享框的三个输入：用一个对象扮页面上的输入框，弹窗怎么写地址框这里就怎么写
  const share: ShareInputs = { selfHost: '', withToken: true, clientOrigin: 'http://127.0.0.1:8600' };
  fleet.bindShareInputs(() => ({ ...share }));
  watch(() => fleet.shareForm.selfHostFill.seq, () => { share.selfHost = fleet.shareForm.selfHostFill.value; }, { flush: 'sync' });
  return { ui, fleet, toasts, hooks, share };
}
const values = (host: string, more: { name?: string; username?: string; password?: string } = {}) =>
  ({ host, name: more.name || '', username: more.username || 'admin', password: more.password || '' });
const b64url = (o: unknown) => btoa(String.fromCharCode(...new TextEncoder().encode(JSON.stringify(o)))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const decode = (s: string) => {
  const b = s.replace(/^.*#import=/, '').replace(/^aios-site:\/\//, '').replace(/-/g, '+').replace(/_/g, '/');
  return JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(b + '='.repeat((4 - b.length % 4) % 4)), (c) => c.charCodeAt(0))));
};

// =====================================================================================================================
describe('连接服务器的框：打开', () => {
  it('连到另一台服务器：标题、按钮字、有「粘贴分享链接导入…」；看着本页这台时地址空着，账号 admin，没有提示', () => {
    const { ui, fleet } = open();
    fleet.promptAddServer();
    const f = fleet.serverForm;
    expect([ui.isModalOpen('server-modal'), f.heading, f.submitLabel, f.toImport, f.fill.host, f.fill.name, f.fill.username, f.err, f.testCls, f.testText].join('|'))
      .toBe('true|连到另一台服务器|连接|true|||admin||field-msg|');
  });
  it('正看着另一台时：地址先填着那一台（去掉协议）', () => {
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet } = open();
    fleet.promptAddServer();
    expect(fleet.serverForm.fill.host).toBe('10.0.0.9:8600');
  });
  it('添加待升级/对比服务器：标题、按钮字和说明换成对比用的，地址空着', () => {
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet } = open();
    fleet.promptAddCompareServer();
    const f = fleet.serverForm;
    expect([f.heading, f.submitLabel, f.toImport, f.fill.host, f.testText].join('|'))
      .toBe('添加待升级/对比服务器|保存并对比|true||保存后留在当前页面，直接拉取该服务器四个服务的版本号做实时对比。');
  });
  it('编辑：标题「编辑服务器」、按钮「保存」、没有「粘贴分享链接导入…」，地址和备注名照存着的填，说明留空密码不重新登录', () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '', username: 'ops' }]));
    const { fleet } = open();
    fleet.openEditServerModal(OTHER);
    const f = fleet.serverForm;
    // 账号预填不出存着的 ops：列表读出来不带这个字段（legacy-changes.md 的 L2）
    expect([f.heading, f.submitLabel, f.toImport, f.fill.host, f.fill.name, f.fill.username, f.testText].join('|'))
      .toBe('编辑服务器|保存|false|10.0.0.9:8600|二号机|admin|留空密码表示保持当前登录状态不变；填写新密码会重新登录。');
  });
  it('本页所在的那台不能编辑：框不开', () => {
    const { ui, fleet } = open();
    fleet.openEditServerModal(SELF);
    fleet.openEditServerModal('');
    expect(ui.isModalOpen('server-modal')).toBe(false);
  });
  it('「粘贴分享链接导入…」和「手动填单台 IP…」：关掉这个框、打开那个框', () => {
    const { ui, fleet } = open();
    fleet.promptAddServer();
    fleet.switchManualToImport();
    const a = [ui.isModalOpen('server-modal'), ui.isModalOpen('site-import-modal')].join();
    fleet.switchImportToManual();
    expect(a + ' | ' + [ui.isModalOpen('server-modal'), ui.isModalOpen('site-import-modal'), fleet.serverForm.heading].join()).toBe('false,true | true,false,连到另一台服务器');
  });
});

describe('连接服务器的框：测试连接', () => {
  it('地址空着：说先填地址，光标回地址框，不发请求', async () => {
    const { fleet } = open();
    fleet.promptAddServer();
    const before = fleet.serverForm.focusSeq;
    await fleet.testServerForm(values('  '));
    expect([fleet.serverForm.err, fleet.serverForm.focusSeq - before, sent.length].join('|')).toBe('先填地址|1|0');
  });
  for (const raw of ['ftp://10.0.0.9', 'javascript:alert(1)', 'localhost:8600']) {
    it('写法不对（' + raw + '）：说格式不对，不发请求' + (raw.startsWith('localhost') ? '（「主机名:端口」是 L8）' : ''), async () => {
      const { fleet } = open();
      fleet.promptAddServer();
      await fleet.testServerForm(values(raw));
      expect([fleet.serverForm.err, sent.length].join('|')).toBe('地址格式不对（请填 IP 或 http(s):// 地址）|0');
    });
  }
  it('密码不对：先探到代理、登录被拒，红字写原因，什么都不存', async () => {
    const { fleet } = open();
    fleet.promptAddServer();
    await fleet.testServerForm(values('10.0.0.9', { password: 'wrong' }));
    const f = fleet.serverForm;
    expect([f.testCls, f.testText, f.testBusy, calls().join(), saved().length].join(' | '))
      .toBe(`field-msg err | ✕ 账号或密码不对 | false | GET ${OTHER}/v1/ping,POST ${OTHER}/v1/auth/login | 0`);
  });
  it('密码对：探测、登录、带新令牌读代理信息、试一次立即刷新；写连接成功和代理版本、站点名、stack、后端、往返毫秒；什么都不存', async () => {
    const { ui, fleet } = open();
    fleet.promptAddServer();
    await fleet.testServerForm(values('10.0.0.9', { password: 'admin' }));
    const f = fleet.serverForm;
    const refresh = sent.find((s) => s.url.endsWith('/v1/refresh'));
    expect([f.testCls, f.testText.replace(/\d+ ms$/, 'N ms'), calls().join(), refresh && refresh.body, saved().length, ui.isModalOpen('server-modal')].join(' | '))
      .toBe(`field-msg ok | ✓ 连接成功 · 代理 0.1.6 · 站点 plant-stack · stack 0.4.0 · 模拟数据 · N ms | GET ${OTHER}/v1/ping,POST ${OTHER}/v1/auth/login,GET ${OTHER}/v1/info [tok-1],POST ${OTHER}/v1/refresh [tok-1] | {} | 0 | true`);
  });
  it('没填密码、也没有存着的令牌：代理在线但读不到代理信息，说要登录', async () => {
    const { fleet } = open();
    fleet.promptAddServer();
    await fleet.testServerForm(values('10.0.0.9'));
    expect(fleet.serverForm.testText).toBe('✕ 代理在线（v0.1.6），但未登录或凭据已失效 (401)');
  });
  it('编辑时不填密码：用这一台存着的令牌测', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '', note: '' }]));
    const { fleet } = open();
    fleet.openEditServerModal(OTHER);
    await fleet.testServerForm(values('10.0.0.9:8600'));
    expect([fleet.serverForm.testCls, calls().join()].join(' | ')).toBe(`field-msg ok | GET ${OTHER}/v1/ping,GET ${OTHER}/v1/info [t9],POST ${OTHER}/v1/refresh [t9]`);
  });
  it('端口上不是面板代理、代理协议过旧、探测本身不通：各自写明原因', async () => {
    const { fleet } = open();
    const got: string[] = [];
    for (const ans of [json({ agent: 'nginx' }), json({ agent: 'deploy-dash-agent', schema: 0 }), json({}, 502)]) {
      route = (s) => (s.url.endsWith('/v1/ping') ? ans : undefined);
      fleet.promptAddServer();
      await fleet.testServerForm(values('10.0.0.9'));
      got.push(fleet.serverForm.testText);
    }
    expect(got.join(' | ')).toBe('✕ 端口上的程序不是 deploy-dash-agent | ✕ 代理协议过旧（schema 0，需要 1），请整包更新服务器代理 | ✕ /v1/ping 返回 HTTP 502');
  });
  it('试刷新时带着令牌还被拒：算测试失败；连不上不算', async () => {
    const { fleet } = open();
    route = (s) => (s.url.endsWith('/v1/refresh') ? json({}, 401) : undefined);
    fleet.promptAddServer();
    await fleet.testServerForm(values('10.0.0.9', { password: 'admin' }));
    const a = fleet.serverForm.testText;
    route = (s) => { if (s.url.endsWith('/v1/refresh')) throw new TypeError('Failed to fetch'); return undefined; };
    await fleet.testServerForm(values('10.0.0.9', { password: 'admin' }));
    expect(a + ' | ' + fleet.serverForm.testCls).toBe('✕ 代理在线（v0.1.6），但登录凭据无效 (401) | field-msg ok');
  });
});

describe('连接服务器的框：连接、保存', () => {
  it('密码不对：框留着，原因写在框里，什么都不存', async () => {
    const { ui, fleet } = open();
    fleet.promptAddServer();
    await fleet.submitServerForm(values('10.0.0.9', { password: 'wrong' }));
    expect([ui.isModalOpen('server-modal'), fleet.serverForm.err, fleet.serverForm.submitBusy, saved().length, fleet.activeBase].join('|')).toBe('true|账号或密码不对|false|0|');
  });
  it('密码对：登录以后关框，这一台连同令牌、账号、备注名存进浏览器并切过去', async () => {
    const { ui, fleet } = open();
    fleet.promptAddServer();
    const ep = fleet.epoch;
    await fleet.submitServerForm(values('10.0.0.9', { name: ' 二号机 ', username: 'ops', password: 'admin' }));
    expect([ui.isModalOpen('server-modal'), JSON.stringify(saved()), fleet.activeBase, fleet.epoch - ep, localStorage.getItem('aios_dash_active_server')].join(' | '))
      .toBe(`false | [{"base":"${OTHER}","token":"tok-1","username":"ops","name":"二号机","note":""}] | ${OTHER} | 1 | ${OTHER}`);
  });
  it('不填密码：不登录，存进去（没有令牌）并切过去；已经存着的一台保留原来的令牌和名字', async () => {
    const { fleet } = open();
    fleet.promptAddServer();
    await fleet.submitServerForm(values('10.0.0.9'));
    const a = JSON.stringify(saved());
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
    fleet.promptAddServer();
    await fleet.submitServerForm(values('10.0.0.9'));
    expect([a, JSON.stringify(saved()), calls(/auth\/login/).length].join(' | '))
      .toBe(`[{"base":"${OTHER}","token":"","username":"admin","name":"","note":""}] | [{"base":"${OTHER}","token":"t9","username":"admin","name":"二号机","note":""}] | 0`);
  });
  it('填的是本页自己的地址：说一声，切回本页；登录了就换上本页的令牌和账号', async () => {
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet, toasts } = open();
    fleet.promptAddServer();
    await fleet.submitServerForm(values('10.0.0.5:8600', { username: 'ops', password: 'admin' }));
    expect([fleet.activeBase, fleet.token, localStorage.getItem('aios_agent_token'), localStorage.getItem('aios_agent_username'), toasts().join()].join(' | '))
      .toBe(' | tok-1 | tok-1 | ops | info|输入的是当前面板地址，已切换回当前面板');
  });
  it('保存并对比：存好以后留在当前页面，版本对比改选它', async () => {
    const { fleet, hooks } = open();
    fleet.promptAddCompareServer();
    await fleet.submitServerForm(values('10.0.0.9', { name: '待升级', password: 'admin' }));
    expect([fleet.activeBase, saved()[0].name, saved()[0].token, hooks.compareAdded.join()].join(' | ')).toBe(` | 待升级 | tok-1 | ${OTHER}`);
  });
  it('编辑：只改备注名、不填密码，不重新登录、令牌不变；正看着它就重新切一次', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet } = open();
    const ep = fleet.epoch;
    fleet.openEditServerModal(OTHER);
    await fleet.submitServerForm(values('10.0.0.9:8600', { name: '二号机（改名）' }));
    expect([saved()[0].name, saved()[0].token, calls(/auth\/login/).length, fleet.epoch - ep, fleet.activeBase].join(' | ')).toBe(`二号机（改名） | t9 | 0 | 1 | ${OTHER}`);
  });
  it('编辑没在看的一台：存好就行，不切过去', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '', note: '' }]));
    const { fleet } = open();
    const ep = fleet.epoch;
    fleet.openEditServerModal(OTHER);
    await fleet.submitServerForm(values('10.0.0.9:8600', { name: '备用' }));
    expect([saved()[0].name, fleet.epoch - ep, fleet.activeBase].join('|')).toBe('备用|0|');
  });
  it('编辑时改了地址：旧的那条换成新的（令牌带过去），为旧地址记着的东西挪到新地址', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '二号机', note: '' }]));
    const { fleet, hooks } = open();
    fleet.openEditServerModal(OTHER);
    await fleet.submitServerForm(values('10.0.0.19', { name: '二号机' }));
    expect([saved().map((x: { base: string; token: string }) => x.base + ':' + x.token).join(), hooks.moved.join()].join(' | '))
      .toBe(`http://10.0.0.19:8600:t9 | ${OTHER}>http://10.0.0.19:8600`);
  });
  it('编辑用主机名连上的服务器、地址照预填的保存：说格式不对（L8），框留着', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: 'http://srv01:8600', token: 't', name: '', note: '' }]));
    const { ui, fleet } = open();
    fleet.openEditServerModal('http://srv01:8600');
    await fleet.submitServerForm(values(fleet.serverForm.fill.host));
    expect([fleet.serverForm.fill.host, fleet.serverForm.err, ui.isModalOpen('server-modal')].join('|')).toBe('srv01:8600|地址格式不对（请填 IP 或 http(s):// 地址）|true');
  });
});

// =====================================================================================================================
describe('分享', () => {
  const seed = () => localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-other-1234', name: '二号机', note: '车间' }]));
  it('打开（侧栏顶上）：列出本页这台和存着的，缺省只勾存着的；带令牌；链接以缺省的客户机入口开头，里面是存着那台的地址、名字、备注和令牌', async () => {
    seed();
    const { ui, fleet } = open();
    await fleet.openShareSitesModal();
    const s = fleet.shareForm;
    const rows = s.rows.map((r) => [r.key, r.isSelf, r.title, r.mask, r.base, r.checked0].join(':'));
    const p = decode(s.link);
    expect([ui.isModalOpen('site-share-modal'), rows.join(' / '), s.loopShown, s.plainNote, s.off, s.msgCls, s.msgText, s.link.split('#')[0], JSON.stringify(p)].join(' | '))
      .toBe(`true | __self__:true:当前面板站点:已含令牌（••••）:${SELF}:false / ${OTHER}:false:二号机:已含令牌（••••1234）:${OTHER}:true | false | false | false | field-msg | 已就绪：共 1 台站点（含访问令牌）。客户机点开链接或在「连接 / 导入站点」中粘贴即可同步。 | http://127.0.0.1:8600/ | {"v":1,"sites":[{"base":"${OTHER}","name":"二号机","note":"车间","token":"tok-other-1234"}],"active":"${OTHER}"}`);
  });
  it('一台都没存：缺省勾本页这台；本页这台叫什么先看侧栏那一份，没有再看代理信息', async () => {
    const { fleet } = open();
    fleet.agentInfo = { schema: 1, name: '代理报的名字' };
    await fleet.openShareSitesModal();
    const a = fleet.shareForm.rows.map((r) => r.title + ':' + r.checked0).join();
    fleet.bindActiveSiteInfo(() => ({ name: '侧栏的名字' }));
    await fleet.openShareSitesModal();
    const p = decode(fleet.shareForm.link);
    expect(a + ' | ' + fleet.shareForm.rows[0].title + ' | ' + p.sites.map((x: { base: string; name: string }) => x.base + ':' + x.name).join()).toBe(`代理报的名字:true | 侧栏的名字 | ${SELF}:侧栏的名字`);
  });
  it('侧栏某一行的分享按钮：只勾那一台；本页那一行传的是空串', async () => {
    seed();
    const { fleet } = open();
    await fleet.openShareSitesModal('');
    const a = fleet.shareForm.rows.map((r) => r.checked0).join();
    await fleet.openShareSitesModal(OTHER);
    expect(a + ' | ' + fleet.shareForm.rows.map((r) => r.checked0).join()).toBe('true,false | false,true');
  });
  it('不带令牌：提醒换成一行普通说明，链接里没有令牌', async () => {
    seed();
    const { fleet, share } = open();
    await fleet.openShareSitesModal();
    share.withToken = false;
    fleet.refreshShareOutput();
    const p = decode(fleet.shareForm.link);
    expect([fleet.shareForm.plainNote, 'token' in p.sites[0], fleet.shareForm.msgText.slice(0, 17)].join('|')).toBe('true|false|已就绪：共 1 台站点（不含令牌）');
  });
  it('客户机面板入口：写成 javascript: 这类不用，退回缺省的；写别的地址就用它；空着也是缺省的', async () => {
    seed();
    const { fleet, share } = open();
    await fleet.openShareSitesModal();
    const heads: string[] = [];
    for (const o of ['javascript:alert(1)', '192.0.2.99:8600', '']) {
      share.clientOrigin = o;
      fleet.refreshShareOutput();
      heads.push(fleet.shareForm.link.split('#')[0]);
    }
    expect(heads.join(' | ')).toBe('http://127.0.0.1:8600/ | http://192.0.2.99:8600/ | http://127.0.0.1:8600/');
  });
  it('清空：一台都不勾，不出链接，按钮灰掉，说至少选一台；再勾一台又有了（清单不重画）', async () => {
    seed();
    const { fleet } = open();
    await fleet.openShareSitesModal();
    fleet.toggleAllShareSites(false);
    const s = fleet.shareForm;
    const a = [s.rows.map((r) => r.checked0).join(), s.link, s.off, s.msgCls, s.msgText].join('|');
    const seq = s.rowsSeq;
    fleet.setSharePicked(OTHER, true);
    expect(a + ' # ' + [s.off, decode(s.link).sites.length, s.rowsSeq === seq].join('|')).toBe('false,false||true|field-msg warn|至少需要选择 1 台有效的服务器站点 # false|1|true');
  });
  it('全选：清单重画，两台都勾上；页面不是从本机回环地址打开的，本页这台就用本页的地址，不问局域网地址', async () => {
    seed();
    const { fleet } = open();
    await fleet.openShareSitesModal();
    fleet.toggleAllShareSites(true);
    const p = decode(fleet.shareForm.link);
    expect([fleet.shareForm.rows.map((r) => r.checked0).join(), fleet.shareForm.loopShown, p.sites.map((x: { base: string }) => x.base).join(), p.active, calls(/v1\/info/).length].join(' | '))
      .toBe(`true,true | false | ${SELF},${OTHER} | ${SELF} | 0`);
  });
  it('复制口令和链接：复制成了提示已复制（写明几台）；复制不了就把内容放进链接框并选中，让人自己按 Ctrl+C', async () => {
    seed();
    const clip: string[] = [];
    let allow = true;
    vi.stubGlobal('navigator', { clipboard: { writeText: async (t: string) => { if (!allow) throw new Error('denied'); clip.push(t); } } });
    // 剪贴板写不了时的退路也失败
    const doc = document as unknown as { execCommand?: unknown };
    const prevExec = doc.execCommand;
    Object.defineProperty(document, 'execCommand', { configurable: true, writable: true, value: () => false });
    const { fleet, toasts } = open();
    await fleet.openShareSitesModal();
    await fleet.copyShareOutput('code');
    await fleet.copyShareOutput('link');
    const okPart = [clip[0].slice(0, 15), clip[1].split('#')[0], clip[1] === 'http://127.0.0.1:8600/#import=' + clip[0].slice('aios-site://'.length)].join(',');
    allow = false;
    const sel = fleet.shareForm.selectOutSeq;
    await fleet.copyShareOutput('code');
    if (prevExec === undefined) delete doc.execCommand; else Object.defineProperty(document, 'execCommand', { configurable: true, writable: true, value: prevExec });
    expect([okPart, fleet.shareForm.link.startsWith('aios-site://'), fleet.shareForm.selectOutSeq - sel, toasts().join(' / ')].join(' | '))
      .toBe('aios-site://eyJ,http://127.0.0.1:8600/,true | true | 1 | ok|已复制通用分享口令（共 1 台站点） / ok|已复制客户机导入链接（共 1 台站点） / info|浏览器限制自动复制，已为您全选内容，请按 Ctrl+C 复制');
  });
  it('没有链接时点复制：什么都不做', async () => {
    seed();
    const { fleet, toasts } = open();
    await fleet.openShareSitesModal();
    fleet.toggleAllShareSites(false);
    await fleet.copyShareOutput('link');
    expect(toasts().length).toBe(0);
  });
});

describe('分享：页面从本机回环地址打开', () => {
  const happy = (window as unknown as { happyDOM: { setURL: (u: string) => void } }).happyDOM;
  beforeEach(() => happy.setURL('http://127.0.0.1:8600/'));
  afterEach(() => happy.setURL('http://10.0.0.5:8600/'));
  it('只勾存着的那台：不问局域网地址；仍向本页这台重读一次代理信息（带本页的令牌）', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '', note: '' }]));
    const { fleet } = open();
    await fleet.openShareSitesModal();
    expect([fleet.shareForm.loopShown, calls(/v1\/info/).join()].join(' | ')).toBe('false | GET /v1/info [tok-self]');
  });
  it('勾了本页这台：要问局域网地址——地址框填代理报的第一个，下面列出几个，代理只听回环地址时提醒；链接里本页这台用填的地址', async () => {
    const { fleet, share } = open();
    fleet.agentInfo = INFO;
    await fleet.openShareSitesModal();
    const s = fleet.shareForm;
    const p = decode(s.link);
    expect([s.loopShown, share.selfHost, (s.chips || []).join(), s.listenWarn, p.sites[0].base, p.active].join(' | '))
      .toBe('true | 192.0.2.10:8600 | 192.0.2.10:8600,198.51.100.7:8600 | 提醒：当前本机代理仅监听 127.0.0.1:8600（回环模式），其他客户机连过来前请确保服务端以 --listen 0.0.0.0:8600 启动并放行防火墙。 | http://192.0.2.10:8600 | http://192.0.2.10:8600');
  });
  it('点下面列的另一个地址：填进地址框，链接跟着换；填回环地址：不出链接，提醒不能用 127.0.0.1 / localhost', async () => {
    const { fleet, share } = open();
    fleet.agentInfo = INFO;
    await fleet.openShareSitesModal();
    fleet.pickLanHost('198.51.100.7:8600');
    const a = [share.selfHost, decode(fleet.shareForm.link).sites[0].base].join(' ');
    share.selfHost = 'localhost:8600';
    fleet.refreshShareOutput();
    const s = fleet.shareForm;
    expect(a + ' | ' + [s.link, s.off, s.msgCls, s.msgText].join(' | '))
      .toBe('198.51.100.7:8600 http://198.51.100.7:8600 |  | true | field-msg warn | 请先在上方填写客户机可访问本机的真实局域网 IP（不能用 127.0.0.1 / localhost，否则客户机会连回它自己）。');
  });
  it('地址框里已经有字：不覆盖；代理没报局域网地址：换成一句请填的说明；代理听的是 0.0.0.0 也照样提醒「仅监听回环」（legacy-changes.md 的 L9）', async () => {
    const bare = { schema: 1, name: 'x', listen: '0.0.0.0:8600' };
    route = (s) => (s.url === '/v1/info' ? json(bare) : undefined);
    const { fleet, share } = open();
    fleet.agentInfo = bare;
    share.selfHost = '192.0.2.77:8600';
    await fleet.openShareSitesModal();
    expect([share.selfHost, fleet.shareForm.chips, fleet.shareForm.port, fleet.shareForm.listenWarn].join(' | '))
      .toBe('192.0.2.77:8600 |  | 8600 | 提醒：当前本机代理仅监听 0.0.0.0:8600（回环模式），其他客户机连过来前请确保服务端以 --listen 0.0.0.0:8600 启动并放行防火墙。');
  });
  it('正看着另一台时全选：只在打开那一下用了重读到的局域网地址，全选以后换成请填的说明（和旧页面一样）', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 't9', name: '', note: '' }]));
    localStorage.setItem('aios_dash_active_server', OTHER);
    const { fleet, share } = open();
    await fleet.openShareSitesModal();
    fleet.toggleAllShareSites(true);
    expect([fleet.shareForm.loopShown, share.selfHost, fleet.shareForm.chips, fleet.shareForm.off].join(' | ')).toBe('true |  |  | true');
  });
});

// =====================================================================================================================
describe('导入', () => {
  it('打开：输入框清空，没有预览，没有提示', () => {
    const { ui, fleet } = open();
    fleet.openImportSitesModal();
    const im = fleet.importForm;
    expect([ui.isModalOpen('site-import-modal'), im.inputFill.value, im.items.length, im.msgText, fleet.importPicked.size].join('|')).toBe('true||0||0');
  });
  it('坏口令：红字说解析不了；清空输入框：提示和预览都收起', () => {
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput('aios-site://!!!');
    const a = [fleet.importForm.msgCls, fleet.importForm.msgText].join('|');
    fleet.onImportInput('   ');
    expect(a + ' # ' + [fleet.importForm.msgCls, fleet.importForm.msgText, fleet.importForm.items.length].join('|')).toBe('field-msg err|✕ 分享口令损坏或无法解析：包含非法编码字符 # field-msg||0');
  });
  it('两行地址：本页这台标「无需添加」不勾，另一台标「新增站点」勾上；探测：本页这台带着本页的令牌在线，另一台不带令牌、说要令牌', async () => {
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(`${SELF}\n${OTHER}`);
    const before = fleet.importForm.items.map((it) => it.probeText).join();
    await settle();
    const rows = fleet.importForm.items.map((it) => [it.base, it.actionLabel, it.pillCls, it.checked0, it.probeTone, it.probeText].join(':'));
    expect([fleet.importForm.msgCls, fleet.importForm.msgText, before, rows.join(' / '), [...fleet.importPicked].join(), calls(/ping|info/).join()].join(' | '))
      .toBe(`field-msg ok | 已解析出 2 台服务器站点，请核对勾选后确认导入： | 正在检测连通…,正在检测连通… | ${SELF}:当前本机面板（无需添加）::false:ok:✓ 在线 · 站点 plant-stack · 代理 v0.1.6 / ${OTHER}:新增站点:ok:true:warn:代理在线（v0.1.6）· 需访问令牌 | 1 | GET /v1/ping,GET ${OTHER}/v1/ping,GET /v1/info [tok-self],GET ${OTHER}/v1/info`);
  });
  it('探不到的一台：写暂不可达和原因，仍可先导入；不是面板代理、代理信息读成别的状态码各有说法', async () => {
    const C = 'http://10.0.0.21:8600', D = 'http://10.0.0.22:8600';
    route = (s) => {
      if (s.url === OTHER + '/v1/ping') throw new TypeError('Failed to fetch');
      if (s.url === C + '/v1/ping') return json({ agent: 'nginx' });
      if (s.url === D + '/v1/info') return json({}, 500);
      return undefined;
    };
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(`${OTHER}\n${C}\n${D}`);
    await settle();
    expect(fleet.importForm.items.map((it) => it.probeTone + ':' + it.probeText).join(' / '))
      .toBe('bad:✕ 暂不可达（Failed to fetch，仍可先导入保存） / bad:✕ 暂不可达（非面板代理端口，仍可先导入保存） / warn:代理在线 · /v1/info HTTP 500');
  });
  it('口令带令牌和名字、列表里已有这一台：标「更新已有站点」勾上，用口令里的令牌探测；列表里一致的一台标「已在列表中（一致）」，只有它一台时也勾上', async () => {
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: '', name: '', note: '' }]));
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput('aios-site://' + b64url({ v: 1, sites: [{ base: OTHER, name: '二号机', token: 'tok-in' }] }));
    await settle();
    const it = fleet.importForm.items[0];
    const a = [it.name, it.actionLabel, it.pillCls, it.checked0, it.probeTone, calls(/10\.0\.0\.9.*info/).join()].join(':');
    localStorage.setItem('aios_dash_servers', JSON.stringify([{ base: OTHER, token: 'tok-in', name: '二号机', note: '' }]));
    fleet.onImportInput('aios-site://' + b64url({ v: 1, sites: [{ base: OTHER, name: '二号机', token: 'tok-in' }] }));
    const it2 = fleet.importForm.items[0];
    expect(a + ' | ' + [it2.actionLabel, it2.pillCls, it2.checked0, [...fleet.importPicked].join()].join(':'))
      .toBe(`二号机:更新已有站点:busy:true:ok:GET ${OTHER}/v1/info [tok-in] | 已在列表中（一致）::true:0`);
  });
  it('导入（不切换）：勾着的存进列表（探测读到的站点名当名字），留在本页；提示新增几台；对比服务器重读', async () => {
    const { ui, fleet, toasts, hooks } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(`${OTHER} tok-x`);
    await settle();
    fleet.confirmImportSites(false);
    expect([ui.isModalOpen('site-import-modal'), JSON.stringify(saved()), fleet.activeBase, hooks.imported, toasts().join()].join(' | '))
      .toBe(`false | [{"base":"${OTHER}","token":"tok-x","username":"admin","name":"plant-stack","note":""}] |  | 1 | ok|站点同步完成：新增 1 台`);
  });
  it('导入（切换）：分享时指明的那一台在里面就切它，不然切第一台；没勾的不存', async () => {
    const C = 'http://10.0.0.21:8600';
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput('aios-site://' + b64url({ v: 1, sites: [{ base: OTHER }, { base: C }], active: C }));
    fleet.confirmImportSites(true);
    const a = [fleet.activeBase, saved().length].join(':');
    localStorage.clear();
    fleet.openImportSitesModal();
    fleet.onImportInput('aios-site://' + b64url({ v: 1, sites: [{ base: OTHER }, { base: C }], active: C }));
    fleet.setImportPicked(1, false);
    fleet.confirmImportSites(true);
    expect(a + ' | ' + [fleet.activeBase, saved().map((x: { base: string }) => x.base).join()].join(':')).toBe(`${C}:2 | ${OTHER}:${OTHER}`);
  });
  it('一台都没勾：点导入什么都不做', () => {
    const { ui, fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(OTHER);
    fleet.setImportPicked(0, false);
    fleet.confirmImportSites(true);
    expect([ui.isModalOpen('site-import-modal'), saved().length].join('|')).toBe('true|0');
  });
  it('带来本页这台的新令牌：换上；正看着本页就从头同步；提示已更新当前面板令牌', async () => {
    const { fleet, toasts, hooks } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(`${SELF} tok-new`);
    const it = fleet.importForm.items[0];
    const a = [it.actionLabel, it.pillCls, it.checked0].join(':');
    fleet.confirmImportSites(true);
    expect(a + ' | ' + [fleet.token, localStorage.getItem('aios_agent_token'), hooks.selfTokenChanged, toasts().join()].join(' | '))
      .toBe('当前本机面板（更新令牌）:busy:true | tok-new | tok-new | 1 | ok|站点同步完成：已更新当前面板令牌');
  });
  it('地址栏带来的分享内容：输入框只写一句来历并选中，直接出预览；解析失败就写明原因', () => {
    const { fleet } = open();
    const sel = fleet.importForm.selectSeq;
    fleet.openImportSitesModal('', { ok: true, sites: [{ base: OTHER, name: '四号机', note: '', token: '' }], active: OTHER });
    const im = fleet.importForm;
    const a = [im.inputFill.value, im.selectSeq - sel, im.items.map((it) => it.name + ':' + it.actionLabel).join(), im.msgText].join(' | ');
    fleet.openImportSitesModal('', { ok: false, error: '分享链接中的 #import 参数为空' });
    expect(a + ' # ' + [im.msgCls, im.msgText, im.items.length].join(' | '))
      .toBe('（来自打开的分享链接，共 1 台站点，地址栏密文已自动擦除） | 1 | 四号机:新增站点 | 已解析出 1 台服务器站点，请核对勾选后确认导入： # field-msg err | ✕ 分享链接解析失败：分享链接中的 #import 参数为空 | 0');
  });
  it('先填好内容再打开：照粘贴一样解析', () => {
    const { fleet } = open();
    fleet.openImportSitesModal(OTHER);
    expect([fleet.importForm.inputFill.value, fleet.importForm.items.length].join('|')).toBe(OTHER + '|1');
  });
  it('重新解析或关掉导入框：之前在路上的探测结果不再采纳', async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => { release = r; });
    route = async (s) => { if (s.url === OTHER + '/v1/ping') { await gate; } return undefined; };
    const { fleet } = open();
    fleet.openImportSitesModal();
    fleet.onImportInput(OTHER);
    const first = fleet.importForm.items[0];
    fleet.onImportInput('http://10.0.0.21:8600');
    await settle();
    release();
    await settle();
    const a = [first.probeText, fleet.importForm.items[0].probeTone].join('|');
    let release2: () => void = () => {};
    const gate2 = new Promise<void>((r) => { release2 = r; });
    route = async (s) => { if (s.url === OTHER + '/v1/ping') { await gate2; } return undefined; };
    fleet.onImportInput(OTHER);
    const second = fleet.importForm.items[0];
    fleet.closeImportSitesModal();
    release2();
    await settle();
    expect(a + ' | ' + second.probeText).toBe('正在检测连通…|warn | 正在检测连通…');
  });
});
