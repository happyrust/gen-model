// dataStore 的用例（数据管理页，ADR-109）：进页读什么、一页记录的请求怎么拼、查询与语法错误的位置、没有 LIMIT 先问、
// 写模式的进入 / 确认框 / 闲置退出 / 切换目标时作废，编辑保存前重读比对，本机存的标签页和历史按服务器 + 站点分。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { WRITE_IDLE_MS, useDataStore } from '../../src/stores/dataStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';

type Data = Record<string, unknown>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

const rec = (q: string) => ({ $surreal: 'record', q, v: q });
const info = (more?: Data): Data => ({ state: 'ok', reason: '', version: 'surrealdb-2.1.4', ns: '1516', db: 'AMS', viewer_ready: true, write_allowed: true, tables: 2, ...more });
const ok = (statements: Data[], more?: Data): Data => ({ state: 'ok', reason: '', mode: 'read', statements, truncated: false, error_line: null, error_column: null, elapsed_ms: 3, ...more });

function defaultAnswer(url: string, o: RequestInit): unknown {
  if (url.includes('/v1/db/info')) return json(info());
  if (url.includes('/v1/db/tables')) return json({ state: 'ok', reason: '', tables: [{ name: 'pe', kind: 'normal', define: '' }, { name: 'USER', kind: 'normal', define: '' }] });
  if (url.includes('/v1/db/table?')) return json({ state: 'ok', reason: '', name: 'pe', fields: [{ name: 'noun', define: '' }], indexes: [] });
  if (url.includes('/v1/db/records')) return json({ state: 'ok', reason: '', table: 'pe', start: 0, limit: 50, has_more: true, sorted: false, rows: [{ id: rec('pe:1'), noun: 'SITE' }], time: '1ms' });
  if (url.includes('/v1/db/count')) return json({ state: 'ok', reason: '', table: 'pe', count: 37 });
  if (url.includes('/v1/db/record?')) return json({ state: 'ok', reason: '', id: 'pe:1', record: { id: rec('pe:1'), noun: 'SITE', owner: rec('pe:0') } });
  if (url.includes('/v1/db/query') || url.includes('/v1/db/write')) return json(ok([{ status: 'OK', time: '1ms', result: [], rows: 0, truncated: false }], { mode: url.includes('write') ? 'write' : 'read' }));
  return json({ state: 'ok', o });
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = defaultAnswer;
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const settle = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };
function open() {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const data = useDataStore();
  const urls = (part: string) => sent.filter((s) => s.url.includes(part)).map((s) => decodeURIComponent(s.url));
  const bodies = (part: string) => sent.filter((s) => s.url.includes(part)).map((s) => JSON.parse(String(s.o.body)));
  const last = () => { const t = ui.toasts[ui.toasts.length - 1]; return t ? t.kind + '|' + t.text : ''; };
  return { ui, fleet, data, urls, bodies, last };
}

describe('进页与表浏览', () => {
  it('进页读库的概况和表清单；库没在跑时顶上写原因', async () => {
    const { data, urls } = open();
    data.enter();
    await settle();
    expect([urls('/v1/db/info').length, urls('/v1/db/tables').length, data.tables.map((t) => t.name).join(), data.problem]).toEqual([1, 1, 'pe,USER', '']);
    answer = (url, o) => (url.includes('/v1/db/info') ? json(info({ state: 'db_down', reason: '连不上库（127.0.0.1:8509）' })) : defaultAnswer(url, o));
    await data.loadInfo();
    expect(data.problem).toBe('连不上数据库（多半没在跑）：连不上库（127.0.0.1:8509）');
  });

  it('一页记录的请求：表名、起点、行数，排序三态，过滤回车才生效并回到第一页，总数跟着过滤', async () => {
    const { data, urls } = open();
    data.enter();
    data.openTable('pe');
    await settle();
    expect(urls('/v1/db/records').pop()).toBe('/v1/db/records?table=pe&start=0&limit=50');
    expect([data.count, data.fields.join()]).toEqual([37, 'noun']);
    data.setSort('noun');
    await settle();
    expect(urls('/v1/db/records').pop()).toBe('/v1/db/records?table=pe&start=0&limit=50&order=noun&dir=asc');
    data.setSort('noun');
    data.setSort('noun');
    data.goPage(1);
    await settle();
    expect(urls('/v1/db/records').pop(), '第三下不排序；下一页').toBe('/v1/db/records?table=pe&start=50&limit=50');
    data.filterText = "noun = 'SITE' AND x > 1";
    expect(urls('/v1/db/records').pop(), '没回车不生效').not.toContain('filter');
    data.applyFilter();
    await settle();
    expect(urls('/v1/db/records').pop()).toBe("/v1/db/records?table=pe&start=0&limit=50&filter=noun = 'SITE' AND x > 1");
    expect(urls('/v1/db/count').pop()).toBe("/v1/db/count?table=pe&filter=noun = 'SITE' AND x > 1");
    data.setLimit(100);
    await settle();
    expect(urls('/v1/db/records').pop()).toContain('limit=100');
    expect(JSON.parse(localStorage.getItem('aios_dash_data:local|') || '{}').limit).toBe(100);
  });

  it('总数超时：写「没数出来」，分页照样能用', async () => {
    const { data } = open();
    answer = (url, o) => (url.includes('/v1/db/count') ? json({ state: 'timeout', reason: '库没有答复', table: 'pe', count: null }) : defaultAnswer(url, o));
    data.enter();
    data.openTable('pe');
    await settle();
    expect([data.count, data.countNote, data.page && data.page.has_more]).toEqual([null, '总数没数出来（超时）', true]);
  });

  it('点记录开抽屉；「在查询里用」放进查询编辑器并切过去；没有的记录说清', async () => {
    const { data } = open();
    data.enter();
    await data.openRecord('pe:1');
    expect([data.drawer.open, data.drawer.err, JSON.stringify(data.drawer.record)]).toEqual([true, '', JSON.stringify({ id: rec('pe:1'), noun: 'SITE', owner: rec('pe:0') })]);
    data.useInQuery('pe:1');
    expect([data.section, data.currentTab.sql, data.drawer.open]).toEqual(['query', 'SELECT * FROM pe:1;', false]);
    answer = (url, o) => (url.includes('/v1/db/record?') ? json({ state: 'ok', reason: '', id: 'pe:9', record: null }) : defaultAnswer(url, o));
    await data.openRecord('pe:9');
    expect(data.drawer.err).toBe('库里没有这条记录');
  });
});

describe('查询', () => {
  it('执行整页：发语句、记进历史；语法错误标出在编辑器里的位置，只执行选中时不标', async () => {
    const { data, bodies } = open();
    data.enter();
    data.setSql('RETURN 1;\nSELEC nope;');
    answer = (url, o) => (url.includes('/v1/db/query') ? json(ok([], { state: 'parse_error', reason: 'Parse error \n --> [2:1]', error_line: 2, error_column: 1 })) : defaultAnswer(url, o));
    await data.runQuery();
    expect([bodies('/v1/db/query')[0].sql, data.errorAt, data.history[0].sql, data.result && data.result.state]).toEqual(['RETURN 1;\nSELEC nope;', 10, 'RETURN 1;\nSELEC nope;', 'parse_error']);
    await data.runQuery('SELEC nope;', true);
    expect(data.errorAt).toBe(null);
    expect(data.resultStatements).toEqual(['SELEC nope']);
  });

  it('没有 LIMIT 的 SELECT 先问一句：取消就不发，确定才发', async () => {
    const { ui, data, bodies } = open();
    data.enter();
    data.setSql('SELECT * FROM pe');
    let p = data.runQuery();
    await settle();
    expect(ui.confirmBox.title).toBe('没有 LIMIT 的 SELECT');
    ui.settleConfirm(false);
    await p;
    expect(bodies('/v1/db/query').length).toBe(0);
    p = data.runQuery();
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(bodies('/v1/db/query').length).toBe(1);
  });

  it('标签页、收藏存在浏览器里，按服务器 + 站点分开；关掉最后一页留一个新的', async () => {
    const { data } = open();
    data.enter();
    data.addTab('SELECT * FROM USER LIMIT 5;');
    data.addFavorite('', 'INFO FOR DB;');
    const saved = JSON.parse(localStorage.getItem('aios_dash_data:local|') || '{}');
    expect([saved.tabs.length, saved.activeTab, saved.favorites[0].name]).toEqual([2, 2, 'INFO FOR DB;']);
    data.closeTab(1);
    data.closeTab(2);
    expect([data.tabs.length, data.currentTab.sql]).toEqual([1, 'INFO FOR DB;']);
  });
});

describe('写模式', () => {
  async function enterWrite(o: ReturnType<typeof open>) {
    o.data.enter();
    await settle();
    const p = o.data.enterWriteMode();
    await settle();
    o.ui.settleConfirm(true);
    await p;
  }

  it('进入要先确认；代理关了写模式就进不去', async () => {
    const o = open();
    answer = (url, opts) => (url.includes('/v1/db/info') ? json(info({ write_allowed: false })) : defaultAnswer(url, opts));
    o.data.enter();
    await settle();
    await o.data.enterWriteMode();
    expect([o.data.writeMode, o.last()]).toEqual([false, 'warn|这台服务器的代理关掉了写模式（agent.toml 的 db_write = false）']);
    answer = defaultAnswer;
    await o.data.loadInfo();
    const p = o.data.enterWriteMode();
    await settle();
    expect([o.ui.confirmBox.title, o.ui.confirmBox.danger]).toEqual(['进入写模式', true]);
    o.ui.settleConfirm(true);
    await p;
    expect(o.data.writeMode).toBe(true);
  });

  it('写模式下执行：确认框列出全部语句和目标，取消不发，确定才带 confirm 发到 /v1/db/write', async () => {
    const o = open();
    await enterWrite(o);
    o.data.setSql('DELETE pe:1; UPDATE pe:2 SET a = "x;y"');
    let p = o.data.runQuery();
    await settle();
    expect([o.ui.isModalOpen('db-write-modal'), o.data.ask.statements, o.data.ask.target]).toEqual([true, ['DELETE pe:1', 'UPDATE pe:2 SET a = "x;y"'], '本页所在的服务器（10.0.0.5:8600） · 默认站点 · 1516 / AMS']);
    o.data.settleAsk(false);
    await p;
    expect(o.bodies('/v1/db/write').length).toBe(0);
    p = o.data.runQuery();
    await settle();
    o.data.settleAsk(true);
    await p;
    expect(o.bodies('/v1/db/write')).toEqual([{ sql: 'DELETE pe:1; UPDATE pe:2 SET a = "x;y"', confirm: true }]);
    expect([o.bodies('/v1/db/query').length, o.data.result && o.data.result.mode]).toEqual([0, 'write']);
  });

  it('编辑保存：保存前重读，打开以后变过就在确认框里提示；生成的是 UPDATE … CONTENT，类型写法不丢', async () => {
    const o = open();
    await enterWrite(o);
    await o.data.openRecord('pe:1');
    o.data.editRecord();
    expect([o.data.drawer.mode, o.data.drawer.text]).toEqual(['edit', '{ noun: "SITE", owner: pe:0 }']);
    o.data.drawer.text = '{ noun: "PIPE", owner: pe:0 }';
    answer = (url, opts) => (url.includes('/v1/db/record?') ? json({ state: 'ok', reason: '', id: 'pe:1', record: { id: rec('pe:1'), noun: 'ZONE', owner: rec('pe:0') } }) : defaultAnswer(url, opts));
    const p = o.data.saveDrawer();
    await settle();
    expect([o.data.ask.statements, o.data.ask.warn.startsWith('这条记录在你打开以后被改过')]).toEqual([['UPDATE pe:1 CONTENT { noun: "PIPE", owner: pe:0 }'], true]);
    o.data.settleAsk(true);
    await p;
    await settle();
    expect([o.bodies('/v1/db/write')[0].sql, o.last(), o.data.drawer.mode]).toEqual(['UPDATE pe:1 CONTENT { noun: "PIPE", owner: pe:0 };', 'ok|已保存', 'view']);
  });

  it('写不回去的记录不让编辑；删除多条生成一条 DELETE；库报错时说清', async () => {
    const o = open();
    await enterWrite(o);
    answer = (url, opts) => (url.includes('/v1/db/record?') ? json({ state: 'ok', reason: '', id: 'pe:1', record: { id: rec('pe:1'), x: { $surreal: 'unknown', v: 'NaN' } } }) : defaultAnswer(url, opts));
    await o.data.openRecord('pe:1');
    o.data.editRecord();
    expect([o.data.drawer.mode, o.last()]).toEqual(['view', 'bad|这条记录里有写不回去的值（NaN），不能在这里编辑']);
    answer = (url, opts) => (url.includes('/v1/db/write') ? json(ok([{ status: 'ERR', time: '1ms', result: 'Database record already exists', rows: null, truncated: false }], { mode: 'write' })) : defaultAnswer(url, opts));
    const p = o.data.deleteRecords(['pe:1', 'pe:⟨123⟩']);
    await settle();
    expect(o.data.ask.statements).toEqual(['DELETE pe:1, pe:⟨123⟩']);
    o.data.settleAsk(true);
    await p;
    expect(o.last()).toBe('bad|没删成：Database record already exists');
  });

  it('闲置 15 分钟自动退出；中间有动作就重新计时', async () => {
    const o = open();
    await enterWrite(o);
    vi.useFakeTimers();
    o.data.touchWrite();
    vi.advanceTimersByTime(WRITE_IDLE_MS - 1000);
    o.data.touchWrite();
    vi.advanceTimersByTime(WRITE_IDLE_MS - 1000);
    expect(o.data.writeMode).toBe(true);
    vi.advanceTimersByTime(2000);
    expect([o.data.writeMode, o.last()]).toEqual([false, 'info|写模式闲置 15 分钟，已经自动退出']);
  });

  it('切换服务器或站点：写模式退出、没答的写确认框当作取消、页面内容清掉，另一个站点有自己的标签页', async () => {
    const o = open();
    await enterWrite(o);
    o.data.openTable('pe');
    o.data.setSql('DELETE pe:1;');
    const p = o.data.runQuery();
    await settle();
    o.data.resetForTarget();
    await p;
    expect([o.data.writeMode, o.bodies('/v1/db/write').length, o.data.active, o.data.tables.length, o.ui.isModalOpen('db-write-modal')]).toEqual([false, 0, '', 0, false]);
    expect(o.last()).toBe('info|切换了服务器或站点，写模式已经退出');
    o.fleet.curSite = '二号工程';
    o.data.enter();
    expect([o.data.tabs.length, o.data.currentTab.sql]).toEqual([1, 'INFO FOR DB;']);
  });
});
