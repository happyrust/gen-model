// M1 移植的「改签名」类用例：旧单测 tests/web-unit.js 分段 1 和分段 17 里测纯函数的那些断言。
// 用例名沿用旧断言的名字，期望值原样照抄；变的只是调用方式：原来函数自己读的顶层状态和环境值，现在由入参给。
// 台账见 specs/048-deploy-dash-vue/test-ledger.md。
import { describe, expect, it } from 'vitest';
import { safeUrl } from '../../src/domain/core.js';
import { cfgTargetText, curSiteName, encodeSiteSharePayload, shownSites, siteKey, siteRowInfo, takeHashImport } from '../../src/domain/servers.js';
import { histKey, siteGone } from '../../src/domain/status.js';

const ORIGIN = 'http://10.0.0.5:8600';
const OTHER = 'http://10.0.0.9:8600';

const A = { name: 'PLANT-A', is_default: true, state: 'configured', dir: '', ports: { database: 8009, backend: 3100, rs_server: 3200, frontend: 3101 }, version: '1.4.0', services: { enabled: 4, ok: 4 } };
const B = { name: 'PLANT-B', is_default: false, state: 'configured', dir: 'PLANT-B', ports: { database: 8019, backend: 3110, rs_server: 3210, frontend: 3111 }, version: '1.4.0', services: { enabled: 4, ok: 2 } };
const GONE = { name: '旧站', is_default: false, state: 'missing', dir: '旧站', ports: null, version: '', services: null };
const BLANK = { name: '', is_default: true, state: 'unconfigured', dir: '', ports: null, version: '', services: null };

describe('safeUrl：只放行 http(s) 和落在本页这个源上的相对路径', () => {
  const cases: [string, unknown, string][] = [
    ['safeUrl 反斜杠相对路径（浏览器会当成 //evil.com）', '/\\evil.com', ''],
    ['safeUrl 两个反斜杠', '/\\\\evil.com/x', ''],
    ['safeUrl 协议相对地址', '//evil.com', ''],
    ['safeUrl javascript:', 'javascript:alert(1)', ''],
    ['safeUrl 协议名里夹制表符', 'java\tscript:alert(1)', ''],
    ['safeUrl data:', 'data:text/html,x', ''],
    ['safeUrl 绝对地址里带反斜杠', 'http://a\\b', ''],
    ['safeUrl 空', null, ''],
    ['safeUrl 正常相对路径', '/setup.html?a=1#b', '/setup.html?a=1#b'],
    ['safeUrl 相对路径按解析后的写法给', '/a/../b', '/b'],
    ['safeUrl 正常绝对地址', 'http://10.0.0.5:3100/', 'http://10.0.0.5:3100/']
  ];
  for (const [name, raw, want] of cases) {
    it(name, () => expect(safeUrl(raw, ORIGIN)).toBe(want));
  }
});

describe('站点这一层（Spec 042）：纯函数', () => {
  it('站点清单 显示几条：没有清单、空清单、只有一个没配置的默认站点都不显示', () => {
    const count = (rows: unknown) => shownSites(rows).length;
    expect([count(null), count([]), count([BLANK]), count([A]), count([A, B]), count([BLANK, B])].join(',')).toBe('0,0,0,1,2,2');
  });

  it('站点清单 一行对应的当前站点取值：默认站点是空串', () => {
    expect([siteKey(A), siteKey(B), siteKey(BLANK), siteKey(null)].join('|')).toBe('|PLANT-B||');
  });

  it('当前站点的名字 默认站点从清单里取', () => expect(curSiteName('', [A, B])).toBe('PLANT-A'));
  it('当前站点的名字 别的站点就是它的名字', () => expect(curSiteName('PLANT-B', [A, B])).toBe('PLANT-B'));
  it('当前站点的名字 没有清单：不知道', () => expect(curSiteName('', null)).toBe(''));

  describe('站点行', () => {
    type Ctx = { curSite: string; activeSiteInfo: unknown; fleetCache: Record<string, unknown>; activeBase: string };
    const base: Ctx = { curSite: 'PLANT-B', activeSiteInfo: null, fleetCache: {}, activeBase: '' };
    const info = (row: unknown, ctx: Partial<Ctx> = {}) => {
      const i = siteRowInfo(row, { ...base, ...ctx });
      return i.health + '|' + i.word;
    };
    const busy = { name: 'PLANT-B', health: 'busy', word: '启动中', full: '正在启动' };

    it('站点行 当前站点用眼前这份状态', () => expect(info(B, { activeSiteInfo: busy })).toBe('busy|启动中'));
    it('站点行 默认站点用探测到的（和服务器那一行一致）', () => {
      expect(info(A, { activeSiteInfo: busy, fleetCache: { '': { name: 'PLANT-A', health: 'warn', word: '3/4', full: '部分正常 3/4' } } })).toBe('warn|3/4');
    });
    it('站点行 默认站点还没探测到：用清单里的数', () => expect(info(A, { activeSiteInfo: busy })).toBe('ok|4/4'));
    it('站点行 别的站点：部分正常', () => expect(info(B)).toBe('warn|2/4'));
    it('站点行 一个都不正常', () => expect(info({ ...B, services: { enabled: 4, ok: 0 } })).toBe('stopped|0/4'));
    it('站点行 没有启用的服务', () => expect(info({ ...B, services: { enabled: 0, ok: 0 } })).toBe('idle|—'));
    it('站点行 还没采到状态', () => expect(info({ ...B, services: null })).toBe('idle|—'));
    it('站点行 文件夹不在了', () => expect(info(GONE)).toBe('bad|目录丢失'));
    it('站点行 未配置', () => expect(info(BLANK)).toBe('idle|未配置'));
    it('站点行 当前服务器是另一台：默认站点取那一台探测到的', () => {
      expect(info(A, { activeBase: OTHER, fleetCache: { [OTHER]: { health: 'ok', word: '4/4' }, '': { health: 'bad', word: '离线' } } })).toBe('ok|4/4');
    });
  });

  it('设置页的目标 只有一个站点：只写服务器，和以前一样', () => {
    expect(cfgTargetText({ activeBase: '', host: '10.0.0.5:8600', siteRows: [A], curSite: '' })).toBe('当前面板 (10.0.0.5:8600)');
  });
  it('设置页的目标 两个以上站点：接着写明站点', () => {
    expect(cfgTargetText({ activeBase: '', host: '10.0.0.5:8600', siteRows: [A, B], curSite: '' })).toBe('当前面板 (10.0.0.5:8600) · 站点 PLANT-A');
  });
  it('设置页的目标 另一台服务器上的另一个站点', () => {
    expect(cfgTargetText({ activeBase: OTHER, host: '10.0.0.5:8600', siteRows: [A, B], curSite: 'PLANT-B' })).toBe('10.0.0.9:8600 · 站点 PLANT-B');
  });

  it('站点打不开 看着默认站点时不算', () => expect(siteGone({ status: 404, code: 'site_not_found' }, '')).toBe(false));
  it('站点打不开 site_not_found', () => expect(siteGone({ status: 404, code: 'site_not_found' }, 'B')).toBe(true));
  it('站点打不开 老代理不认带站点的路径（not_found）', () => expect(siteGone({ status: 404, code: 'not_found' }, 'B')).toBe(true));
  it('站点打不开 别的情况都不算', () => {
    const got = [siteGone({ status: 404 }, 'B'), siteGone({ status: 500, code: 'internal' }, 'B'), siteGone({ status: 409, code: 'site_exists' }, 'B'), siteGone(null, 'B'), siteGone(new Error('网络断了'), 'B')];
    expect(got.join('|')).toBe('false|false|false|false|false');
  });

  const PREFIX = 'aios_dash_hist:';
  it('历史曲线的键 默认站点和以前一样', () => {
    expect(histKey(PREFIX, '', '') + ' ' + histKey(PREFIX, OTHER, '')).toBe('aios_dash_hist:local aios_dash_hist:' + OTHER);
  });
  it('历史曲线的键 别的站点各存各的，不分大小写', () => {
    expect(histKey(PREFIX, '', 'PLANT-B') + ' ' + histKey(PREFIX, OTHER, 'Plant-B')).toBe('aios_dash_hist:local|plant-b aios_dash_hist:' + OTHER + '|plant-b');
  });
});

// 旧单测分段 8 里分享站点那一组的这一条：旧函数叫 consumeUrlHashImport，现在叫 takeHashImport，入参没变
describe('地址栏里带来的分享内容', () => {
  it('consumeUrlHashImport 提取分享站点并第一时间擦除地址栏 #import 保留其余参数', () => {
    const shareEnc = encodeSiteSharePayload([
      { base: '192.168.1.20', name: '二号车间生产服', note: 'E3D 3.1 主库', token: 'sec+tok/123=abc9876' },
      { base: 'http://10.0.0.12:8601/', name: '测试预发服', token: 'beta_token_5566' }
    ], { withToken: true, clientOrigin: 'http://127.0.0.1:8600', active: '192.168.1.20:8600' });
    let impCleanedUrl = '';
    const hashImpRes = takeHashImport(
      { pathname: '/', search: '', hash: '#import=' + shareEnc.b64 + '&view=overview' },
      { replaceState: (_s: unknown, _t: unknown, u: string) => { impCleanedUrl = u; } }
    ) as { ok: boolean; sites: unknown[] } | null;
    expect(!!hashImpRes && hashImpRes.ok && hashImpRes.sites.length === 2 && impCleanedUrl === '/#view=overview').toBe(true);
  });
});
