// apiClient 的用例。前一半移植自旧单测 tests/web-unit.js 分段 14（api() 什么时候改写路径、401 怎么说），用例名和期望值照抄；
// 旧签名 api(path, opts, overrideBase, overrideToken) 的后两个参数现在合成第三个参数 { base, token }。
// 后一半是新加的：切换目标以后迟到的答复作废（方案 §3.5 的 S2），以及请求走 window.fetch（契约 C6）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { StaleResponse, api, bindApiHost, isStale, loginWithPassword, probeSummary, type ApiError } from '../../src/services/apiClient';

const OTHER = 'http://10.0.0.9:8600';
type Sent = { url: string; o: RequestInit & { headers: Record<string, string> } };
let sent: Sent[];
let answer: () => unknown;
let target: { activeBase: string; curSite: string; epoch: number };
let modal: string[];
const last = () => sent[sent.length - 1];
const ok = (body: string, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => body });

beforeEach(() => {
  sent = [];
  modal = [];
  answer = () => ok('{"schema":1}');
  target = { activeBase: '', curSite: '', epoch: 0 };
  bindApiHost({
    origin: () => 'http://10.0.0.5:8600',
    activeBase: () => target.activeBase,
    curSite: () => target.curSite,
    epoch: () => target.epoch,
    tokenFor: (b) => (b ? 'tok-other' : 'tok-here'),
    onAuthRequired: (m) => modal.push(m)
  });
  vi.stubGlobal('fetch', async (url: string, o: Sent['o']) => { sent.push({ url, o }); return answer(); });
});
afterEach(() => vi.unstubAllGlobals());

async function caught(run: () => Promise<unknown>): Promise<ApiError> {
  try { await run(); } catch (e) { return e as ApiError; }
  throw new Error('应该抛出错误');
}

describe('站点维度（Spec 042）：api() 什么时候改写路径', () => {
  it('api 默认站点：路径原样', async () => {
    await api('/v1/status');
    expect(last().url).toBe('/v1/status');
  });

  describe('当前站点是 PLANT-B', () => {
    beforeEach(() => { target.curSite = 'PLANT-B'; });

    it('api 发往当前服务器：按当前站点改写', async () => {
      await api('/v1/status?since=3');
      expect(last().url).toBe('/v1/sites/PLANT-B/status?since=3');
    });
    it('api 调用处把当前服务器原样传回来：照样改写', async () => {
      await api('/v1/config', {}, { base: '' });
      expect(last().url).toBe('/v1/sites/PLANT-B/config');
    });
    it('api 传的是本页自己的地址：也是当前服务器', async () => {
      await api('/v1/config', {}, { base: 'http://10.0.0.5:8600' });
      expect(last().url).toBe('/v1/sites/PLANT-B/config');
    });
    it('api 发往别的服务器：不改写', async () => {
      await api('/v1/status', {}, { base: OTHER });
      expect(last().url).toBe(OTHER + '/v1/status');
    });
    it('api 发往别的服务器、调用处写明了站点：按写明的', async () => {
      await api('/v1/status', { site: 'C' }, { base: OTHER });
      expect(last().url).toBe(OTHER + '/v1/sites/C/status');
    });
    it('api 调用处写明默认站点：发往当前服务器也不改写', async () => {
      await api('/v1/jobs', { method: 'POST', body: '{}', site: '', silentAuth: true });
      expect(last().url).toBe('/v1/jobs');
    });
    it('api site、silentAuth 不传给 fetch，别的原样', async () => {
      await api('/v1/jobs', { method: 'POST', body: '{}', site: '', silentAuth: true });
      expect(['site' in last().o, 'silentAuth' in last().o, last().o.method, last().o.body].join('|')).toBe('false|false|POST|{}');
    });
    it('api 调用处写明另一个站点：按写明的，不按当前站点', async () => {
      await api('/v1/config', { site: 'C' });
      expect(last().url).toBe('/v1/sites/C/config');
    });
    it('api ping 和站点清单不带站点', async () => {
      await api('/v1/ping');
      await api('/v1/sites');
      expect(sent.slice(-2).map((s) => s.url).join(' ')).toBe('/v1/ping /v1/sites');
    });
    it('api 令牌按服务器取', async () => {
      await api('/v1/status');
      await api('/v1/status', {}, { base: OTHER });
      expect(sent.map((s) => s.o.headers.Authorization).join('|')).toBe('Bearer tok-here|Bearer tok-other');
    });

    describe('当前服务器是另一台', () => {
      beforeEach(() => { target.activeBase = OTHER; });

      it('api 当前服务器是另一台：带那台的地址和当前站点', async () => {
        await api('/v1/status');
        expect(last().url).toBe(OTHER + '/v1/sites/PLANT-B/status');
      });
      it('api 地址写法不同（结尾多个斜杠）也认得是当前服务器', async () => {
        await api('/v1/status', {}, { base: OTHER + '/' });
        expect(last().url).toBe(OTHER + '/v1/sites/PLANT-B/status');
      });
      it('api 这时发往本页所在的服务器：算别的服务器，不改写', async () => {
        await api('/v1/status', {}, { base: '' });
        expect(last().url).toBe('/v1/status');
      });
    });
  });

  it('api 站点不在：错误里带着状态码和错误码', async () => {
    answer = () => ok('{"schema":1,"error":"site_not_found","message":"没有这个站点"}', 404);
    const e = await caught(() => api('/v1/status'));
    expect([e.status, e.code, e.message].join('|')).toBe('404|site_not_found|没有这个站点');
  });

  describe('401', () => {
    beforeEach(() => { answer = () => ok('', 401); });

    it('api 401、带了令牌：错误里记着带了令牌，弹框说登录失效', async () => {
      const e = await caught(() => api('/v1/jobs', { method: 'POST', body: '{}' }));
      expect([e.status, e.hadToken, modal.pop()].join('|')).toBe('401|true|登录已失效或凭据无效，请重新登录');
    });
    it('api 401、没带令牌：弹框说还没登录，不说登录失效', async () => {
      const e = await caught(() => api('/v1/jobs', { method: 'POST', body: '{}' }, { token: '' }));
      expect([e.status, e.hadToken, modal.pop()].join('|')).toBe('401|false|请先使用账号密码登录（默认 admin / admin）');
    });
    it('api 401、silentAuth：不弹框，错误照样带着', async () => {
      const e = await caught(() => api('/v1/status', { silentAuth: true }));
      expect([e.status, e.hadToken, modal.length].join('|')).toBe('401|true|0');
    });
    it('401 来自别的服务器：不弹当前服务器的登录框', async () => {
      const e = await caught(() => api('/v1/status', {}, { base: OTHER }));
      expect([e.status, modal.length].join('|')).toBe('401|0');
    });
  });
});

describe('请求和答复的写法', () => {
  it('统一带 X-Client 和 Content-Type，调用处给的请求头并进来', async () => {
    await api('/v1/status', { headers: { 'X-Upgrade-Nonce': 'n1' } });
    expect(last().o.headers).toEqual({ 'Content-Type': 'application/json', 'X-Client': 'web-dashboard', 'X-Upgrade-Nonce': 'n1', Authorization: 'Bearer tok-here' });
  });
  it('304：返回 notModified', async () => {
    answer = () => ok('', 304);
    expect(await api('/v1/status?since=3')).toEqual({ notModified: true });
  });
  it('答复不是 JSON：原文放在 raw 里；空答复是空对象', async () => {
    answer = () => ok('plain text');
    expect(await api('/v1/x')).toEqual({ raw: 'plain text' });
    answer = () => ok('');
    expect(await api('/v1/x')).toEqual({});
  });
  it('出错的答复没有说明文字：错误信息写 HTTP 状态码', async () => {
    answer = () => ok('', 502);
    const e = await caught(() => api('/v1/status'));
    expect([e.status, e.code, e.message].join('|')).toBe('502||HTTP 502');
  });
  it('每次调用时现取 window.fetch：页面加载以后再换掉它也管用（走查场景靠这个记录请求）', async () => {
    await api('/v1/status');
    const seen: string[] = [];
    vi.stubGlobal('fetch', async (url: string) => { seen.push(url); return ok('{}'); });
    await api('/v1/info');
    expect([sent.length, seen.join()].join('|')).toBe('1|/v1/info');
  });
});

describe('切换目标以后迟到的答复作废（S2）', () => {
  // 让请求停在路上，等我们放行
  function hold(body = '{"schema":1}', status = 200) {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    answer = async () => { await gate; return ok(body, status); };
    return release;
  }

  it('发往当前目标的请求：等答复的时候换了服务器或站点，抛 StaleResponse', async () => {
    const release = hold();
    const p = api('/v1/status');
    target.epoch++;
    release();
    const e = await caught(() => p);
    expect([e instanceof StaleResponse, isStale(e)].join('|')).toBe('true|true');
  });
  it('没换：答复照常交回', async () => {
    const release = hold();
    const p = api('/v1/status');
    release();
    expect(await p).toEqual({ schema: 1 });
  });
  it('指定了服务器的请求不绑定纪元：换了目标，答复照常交回', async () => {
    const release = hold();
    const p = api('/v1/status', {}, { base: OTHER });
    target.epoch++;
    release();
    expect(await p).toEqual({ schema: 1 });
  });
  it('写明 bind: false 的请求（走查场景用的 api）不绑定纪元', async () => {
    const release = hold();
    const p = api('/v1/sites', {}, { bind: false });
    target.epoch++;
    release();
    expect(await p).toEqual({ schema: 1 });
  });
  it('迟到的错误答复也作废：不当成新目标出错', async () => {
    const release = hold('{"error":"internal"}', 500);
    const p = api('/v1/status');
    target.epoch++;
    release();
    expect(isStale(await caught(() => p))).toBe(true);
  });
  it('迟到的 401：换的是服务器就不弹登录框，按作废处理', async () => {
    const release = hold('', 401);
    const p = api('/v1/status');
    target.epoch++;
    target.activeBase = OTHER;
    release();
    const e = await caught(() => p);
    expect([isStale(e), modal.length].join('|')).toBe('true|0');
  });
  it('请求发不出去时目标已经换了：按作废处理，不当成连不上', async () => {
    let fail!: (e: Error) => void;
    answer = () => new Promise((_, rej) => { fail = rej; });
    const p = api('/v1/status');
    target.epoch++;
    fail(new TypeError('Failed to fetch'));
    expect(isStale(await caught(() => p))).toBe(true);
  });
  it('请求发不出去、目标没换：原样抛出', async () => {
    answer = () => Promise.reject(new TypeError('Failed to fetch'));
    const e = await caught(() => api('/v1/status'));
    expect([isStale(e), e.message].join('|')).toBe('false|Failed to fetch');
  });
});

describe('账号登录与巡检用的请求', () => {
  it('登录：发到 /v1/auth/login，账号没填用 admin，返回令牌和账号名', async () => {
    answer = () => ok('{"token":"sess-1","username":"root"}');
    const res = await loginWithPassword('', '  ', 'pw');
    expect([last().url, last().o.method, last().o.body, 'Authorization' in last().o.headers, JSON.stringify(res)].join('|'))
      .toBe('/v1/auth/login|POST|{"username":"admin","password":"pw"}|false|{"token":"sess-1","username":"root"}');
  });
  it('登录另一台：发到那一台；传的是本页自己的地址就是本页所在的这台', async () => {
    answer = () => ok('{"token":"t"}');
    await loginWithPassword(OTHER + '/', 'admin', 'pw');
    await loginWithPassword('http://10.0.0.5:8600', 'admin', 'pw');
    expect(sent.map((s) => s.url).join(' ')).toBe(OTHER + '/v1/auth/login /v1/auth/login');
  });
  it('登录：没填密码不发请求', async () => {
    const e = await caught(() => loginWithPassword('', 'admin', ''));
    expect([e.message, sent.length].join('|')).toBe('请输入密码（默认 admin）|0');
  });
  it('登录：被拒绝时用代理说的原因，没说就写账号或密码不对；没给令牌也算失败', async () => {
    answer = () => ok('{"message":"账号已锁定"}', 401);
    const a = await caught(() => loginWithPassword('', 'admin', 'x'));
    answer = () => ok('', 401);
    const b = await caught(() => loginWithPassword('', 'admin', 'x'));
    answer = () => ok('', 500);
    const c = await caught(() => loginWithPassword('', 'admin', 'x'));
    answer = () => ok('{}');
    const d = await caught(() => loginWithPassword('', 'admin', 'x'));
    expect([a.message, b.message, c.message, d.message].join('|')).toBe('账号已锁定|账号或密码不对|登录失败 HTTP 500|代理未返回会话令牌');
  });
  it('巡检：只问状态摘要，只带 X-Client 和令牌', async () => {
    await probeSummary(OTHER, 'tok');
    await probeSummary('', '');
    expect(sent.map((s) => s.url + ' ' + JSON.stringify(s.o.headers)).join(' | '))
      .toBe(OTHER + '/v1/status?summary=1 {"X-Client":"web-dashboard","Authorization":"Bearer tok"} | /v1/status?summary=1 {"X-Client":"web-dashboard"}');
  });
});
