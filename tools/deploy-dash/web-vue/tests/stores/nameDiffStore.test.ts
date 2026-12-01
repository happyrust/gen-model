// nameDiffStore 的用例（增量任务页的两档与「按名称」一档，ADR-098）：选的哪一档记在浏览器里、点一批读什么、按类别筛、翻页、
// 手工入口、面板服务或后端没有这条接口时说什么、先后两次读取只认后一次、切换目标清掉。都是新加的，没有对应的旧断言。
import fs from 'node:fs';
import path from 'node:path';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { NAME_AGENT_OLD, type NameBatch } from '../../src/stores/nameDiffModel';
import { nameRowKey, useNameDiffStore } from '../../src/stores/nameDiffStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { QUEUE_MODE_KEY } from '../../src/stores/storageKeys';

type Data = Record<string, any>;
const fx: Data = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'name-diff.json'), 'utf8'));
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
const view = (more?: Data): Data => ({ ...fx, report: { ...fx.report, ...more } });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json(view());
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const settle = async () => { await new Promise((r) => setTimeout(r, 0)); };
const pathOf = (url: string) => decodeURIComponent(url.replace(/^https?:\/\/[^/]+/, ''));
const batch: NameBatch = { key: '7997|447|448|t', dbnum: 7997, from: 447, to: 448, ok: true, at: 't' };
function open() {
  const fleet = useFleetStore();
  const status = useStatusStore();
  const names = useNameDiffStore();
  const reads = () => sent.map((s) => pathOf(s.url)).filter((u) => u.startsWith('/v1/name-diff'));
  const noteText = () => (names.note ? `${names.note.text}[${names.note.tone}${names.note.retry ? ',重试' : ''}]` : '');
  return { fleet, status, names, reads, noteText };
}

// =====================================================================================================================
// 两档切换
// =====================================================================================================================
describe('两档切换', () => {
  it('缺省是「批次」；换到「按名称」记在浏览器里，换档本身不发请求', () => {
    const { names, reads } = open();
    const before = [names.mode, names.on].join();
    names.setMode('names');
    expect([before, names.mode, names.on, localStorage.getItem(QUEUE_MODE_KEY), reads().length].join(' | ')).toBe('batch,false | names | true | names | 0');
  });

  it('上次选的是「按名称」，再打开还是它；存的值认不出来就回到「批次」', () => {
    localStorage.setItem(QUEUE_MODE_KEY, 'names');
    const first = open().names.mode;
    localStorage.setItem(QUEUE_MODE_KEY, 'whatever');
    setActivePinia(createPinia());
    expect([first, open().names.mode].join()).toBe('names,batch');
  });
});

// =====================================================================================================================
// 选一批
// =====================================================================================================================
describe('选一批', () => {
  it('批次列表取自状态里最近做完的批次，只留带会话区间的增量批次', () => {
    const { status, names } = open();
    const none = names.batches.length;
    status.lastStatus = { jobs_summary: { recent: [
      { dbnum: 7997, ok: true, intent: '增量', start_sesno: 447, end_sesno: 448, at: '2026-11-19T15:31:00+08:00' },
      { dbnum: 8000, ok: false, intent: '补模型', end_sesno: 39 }
    ] } };
    expect([none, names.batches.map((b) => `${b.dbnum} ${b.from}-${b.to}`).join()].join(' | ')).toBe('0 | 7997 447-448');
  });

  it('点一批：按这一批的会话区间去读，结果、标题、摘要、基准都有了', async () => {
    const { names, reads } = open();
    names.pickBatch(batch);
    const during = [names.loading, names.summary, names.emptyText.slice(0, 5)].join();
    await settle();
    expect([reads().join(' '), during, names.picked, names.title, names.summary, names.baselineText, names.rows.length, names.loading].join(' | ')).toBe(
      '/v1/name-diff?dbnum=7997&from=447&b=448&limit=100 | true,正在对比…,正在对比… | 7997|447|448|t | 库 7997 · 批次 447 → 448 | '
      + '新增 1 · 删除 1 · 修改 1 · 未修改 2 · 换号 2 · 用时 0.8 s | 基准会话 787，目标会话 788 | 4 | false'
    );
  });

  it('换一批：类别、页、展开都回到头，上一批的结果不留在新标题下面', async () => {
    const { names, reads } = open();
    names.pickBatch(batch);
    await settle();
    names.setFilter('modified');
    await settle();
    names.showRow(nameRowKey(names.rows[0]));
    names.pickBatch({ ...batch, key: 'k2', dbnum: 8000, from: 788, to: 790 });
    const during = [names.filter, names.detail, names.report === null, names.title].join('|');
    await settle();
    expect([during, reads().pop()].join(' / ')).toBe('||true|库 8000 · 批次 788 → 790 / /v1/name-diff?dbnum=8000&from=788&b=790&limit=100');
  });

  it('先后点了两批：只认后点的那一批的答复，先点的回来得晚也不覆盖', async () => {
    const { names } = open();
    let releaseFirst: (v: unknown) => void = () => undefined;
    answer = (url) => (url.includes('dbnum=7997') ? new Promise((r) => { releaseFirst = r; }) : json(view({ dbnum: 8000, target_sesno: 790 })));
    names.pickBatch(batch);
    names.pickBatch({ ...batch, key: 'k2', dbnum: 8000, from: 788, to: 790 });
    await settle();
    releaseFirst(json(view({ dbnum: 7997, target_sesno: 448 })));
    await settle();
    expect([names.report!.dbnum, names.report!.target_sesno, names.loading].join()).toBe('8000,790,false');
  });
});

// =====================================================================================================================
// 按类别筛、翻页、展开
// =====================================================================================================================
describe('按类别筛、翻页、展开', () => {
  it('按类别筛：带上类别从第一页重读；点「未修改」把没换号的也要来；点已选中的那一片不重读', async () => {
    const { names, reads } = open();
    names.pickBatch(batch);
    await settle();
    names.setFilter('modified');
    await settle();
    names.setFilter('modified');
    names.setFilter('unchanged');
    await settle();
    names.setFilter('');
    await settle();
    expect(reads().slice(1).map((u) => u.replace('/v1/name-diff?dbnum=7997&from=447&b=448&', '')).join(' ')).toBe('category=modified&limit=100 category=unchanged&unchanged=all&limit=100 limit=100');
  });

  it('还没选比什么的时候点类别、翻页、重新对比都不发请求', async () => {
    const { names, reads } = open();
    names.setFilter('added');
    names.goPage(1);
    names.goPage(-1);
    await names.load();
    expect([reads().length, names.emptyText].join(' | ')).toBe('0 | 在左边点一批，或者填库号和会话直接比');
  });

  it('翻页：下一页带后端给的 cursor，往回翻用记下来的那个；没有下一页就翻不动', async () => {
    const { names, reads } = open();
    answer = (url) => json(view(url.includes('cursor=c2') ? { truncated: false, next_cursor: null } : url.includes('cursor=c1') ? { truncated: true, next_cursor: 'c2' } : { truncated: true, next_cursor: 'c1' }));
    names.pickBatch(batch);
    await settle();
    const first = names.pager!.text + (names.pager!.prevOff ? ' 首页' : '');
    names.goPage(-1);
    names.goPage(1);
    await settle();
    names.goPage(1);
    await settle();
    const last = names.pager!.text;
    names.goPage(1);
    names.goPage(-1);
    await settle();
    expect([first, last, names.page, reads().map((u) => (u.split('limit=100')[1] || '').replace('&cursor=', '') || '-').join(' ')].join(' | '))
      .toBe('第 1 页 · 本页 4 行 首页 | 第 3 页 · 本页 4 行 · 最后一页 | 1 | - c1 c2 c1');
  });

  it('换类别回到第一页', async () => {
    const { names, reads } = open();
    answer = () => json(view({ truncated: true, next_cursor: 'c1' }));
    names.pickBatch(batch);
    await settle();
    names.goPage(1);
    await settle();
    names.setFilter('added');
    await settle();
    expect([names.page, reads().pop()].join(' | ')).toBe('0 | /v1/name-diff?dbnum=7997&from=447&b=448&category=added&limit=100');
  });

  it('点一行展开它，再点一次收起；重新读过以后展开的那一行收起', async () => {
    const { names } = open();
    names.pickBatch(batch);
    await settle();
    const key = nameRowKey(names.rows[0]);
    names.showRow(key);
    const opened = names.detailRow ? names.detailRow.name : '';
    names.showRow(key);
    const closed = names.detailRow === null;
    names.showRow(key);
    await names.load();
    expect([opened, closed, names.detail].join(' | ')).toBe('/AIOS-SUITE-BOX-A1 | true | ');
  });
});

// =====================================================================================================================
// 手工入口
// =====================================================================================================================
describe('手工入口', () => {
  it('填库号和两个会话：按两个会话比，不算选了哪一批', async () => {
    const { names, reads } = open();
    names.pickBatch(batch);
    await settle();
    names.formDb = '8000';
    names.formA = '787';
    names.formB = '788';
    names.runManual();
    await settle();
    expect([reads().pop(), names.picked, names.title, names.formErr].join(' | ')).toBe('/v1/name-diff?dbnum=8000&a=787&b=788&limit=100 |  | 库 8000 · 会话 787 → 788 | ');
  });

  it('只填库号：以上一次提资为基准，摘要多一个从未提资，基准写目标会话', async () => {
    const { names, reads } = open();
    answer = () => json(view({ baseline: 'published', a: null, counts: { ...fx.report.counts, never_published: 1 } }));
    names.formDb = '8000';
    names.runManual();
    await settle();
    expect([reads().pop(), names.title, names.summary.includes('从未提资 1'), names.baselineText.startsWith('目标会话 788')].join(' | '))
      .toBe('/v1/name-diff?dbnum=8000&limit=100 | 库 8000 · 以上一次提资为基准 | true | true');
  });

  it('填得不对：说错在哪，不发请求，正看着的结果不动；改对以后那句话消失', async () => {
    const { names, reads } = open();
    names.pickBatch(batch);
    await settle();
    names.formDb = '8000';
    names.formA = '787';
    names.runManual();
    const bad = [names.formErr, reads().length, names.picked, names.rows.length].join(',');
    names.formB = '788';
    names.runManual();
    await settle();
    expect([bad, names.formErr, reads().length].join(' | ')).toBe('两个会话要么都填，要么都不填,1,7997|447|448|t,4 |  | 2');
  });
});

// =====================================================================================================================
// 比不出来
// =====================================================================================================================
describe('比不出来', () => {
  it('面板服务的能力表里没有 name_diff：不发请求，说先升级面板服务', async () => {
    const { fleet, names, reads, noteText } = open();
    fleet.agentInfo = { schema: 1, caps: ['project', 'rooms'] };
    names.pickBatch(batch);
    await settle();
    expect([reads().length, noteText(), names.loading, names.report === null].join(' | ')).toBe(`0 | ${NAME_AGENT_OLD}[warn] | false | true`);
  });

  it('能力表还没读到时照常去读；面板服务答 404（没有这条路由）也说先升级面板服务', async () => {
    const { names, reads, noteText } = open();
    answer = () => json({ error: 'not_found', message: 'no route' }, 404);
    names.pickBatch(batch);
    await settle();
    expect([reads().length, noteText()].join(' | ')).toBe(`1 | ${NAME_AGENT_OLD}[warn]`);
  });

  it('后端没有这条接口：一句平常的话，不当成出错', async () => {
    const { names, noteText } = open();
    answer = () => json({ schema: 1, state: 'backend_too_old', reason: '后端没有 /api/v1/name-diff', code: '', report: null });
    names.pickBatch(batch);
    await settle();
    expect([noteText(), names.report === null, names.emptyText].join(' | ')).toBe('这个后端还不支持按名称对比：升级后端以后再看[] | true | —');
  });

  it('后端没在跑、后端说比不了、后端出错：各说各的，能重试的给重试', async () => {
    const { names, noteText } = open();
    const seen: string[] = [];
    for (const body of [
      { state: 'backend_down', reason: '' },
      { state: 'error', code: 'INVALID_VERSION_PAIR', reason: '窗口从会话链的第一个会话开始，前面没有可比的基准' },
      { state: 'error', code: 'COMPUTATION_TIMEOUT', reason: '超过 300 秒' }
    ]) {
      answer = () => json({ schema: 1, report: null, ...body });
      names.pickBatch(batch);
      await settle();
      seen.push(noteText());
    }
    expect(seen.join(' | ')).toBe('后端没在跑：先一键启动[warn,重试] | 窗口从会话链的第一个会话开始，前面没有可比的基准[warn] | 比不出来：超过 300 秒[bad,重试]');
  });

  it('面板服务说请求写得不对（400）或者连不上：照实写出来，给重试；重试成了那句话消失', async () => {
    const { names, noteText } = open();
    answer = () => json({ error: 'bad_request', message: 'a 与 from 只能给一个' }, 400);
    names.pickBatch(batch);
    await settle();
    const bad = noteText();
    answer = () => { throw new TypeError('Failed to fetch'); };
    await names.load();
    const down = noteText();
    answer = () => json(view());
    await names.load();
    expect([bad, down, noteText(), names.rows.length].join(' | ')).toBe('a 与 from 只能给一个[bad,重试] | 连不上 10.0.0.5:8600[bad,重试] |  | 4');
  });

  it('没登录（401）：留一句要登录，给重试', async () => {
    const { names, noteText } = open();
    answer = () => json({ error: 'unauthorized' }, 401);
    names.pickBatch(batch);
    await settle();
    expect(noteText()).toBe('要登录才能看[warn,重试]');
  });
});

// =====================================================================================================================
// 切换目标
// =====================================================================================================================
describe('切换目标', () => {
  it('切换服务器或站点：结果、选中的批次、填的框都清掉，选的哪一档不动；在飞的读取回来作废', async () => {
    const { names } = open();
    names.setMode('names');
    names.pickBatch(batch);
    await settle();
    names.setFilter('modified');
    await settle();
    names.formDb = '8000';
    let release: (v: unknown) => void = () => undefined;
    answer = () => new Promise((r) => { release = r; });
    names.pickBatch(batch);
    names.resetForTarget();
    const cleared = [names.query === null, names.picked, names.filter, names.formDb, names.report === null, names.note === null, names.loading, names.mode].join('|');
    release(json(view()));
    await settle();
    expect([cleared, names.report === null, names.loading].join(' / ')).toBe('true||||true|true|false|names / true / false');
  });
});

// =====================================================================================================================
// 规则口径与当前页本地筛选
// =====================================================================================================================
describe('规则口径与当前页本地筛选', () => {
  it('rulesText 显示清单或仅跳过时间戳；本地关键字与仅换号筛选保留 across 类别切换，并在切批次与切目标时清掉', async () => {
    const { names } = open();
    answer = () => json(view({
      truncated: true,
      next_cursor: 'c1',
      rules: {
        pure_metadata: 'manifest',
        read_manifest: { repo: 'happyrust/rs-server', commit: 'bea9fdd7a5bfc34ce03e90237590a010469f29dc', path: 'data/datacenter_read_set.json' }
      }
    }));
    names.pickBatch(batch);
    await settle();
    expect(names.rulesText).toBe('规则：按提资读取清单跳过纯元数据（happyrust/rs-server@bea9fdd7a5bf）');

    names.setSearch('RENAMED');
    expect([names.rawRows.length, names.rows.length, names.pager!.text, names.localFiltered].join(' | '))
      .toBe('4 | 2 | 第 1 页 · 本页 4 行 | true');

    names.setFilter('modified');
    await settle();
    expect([names.search, names.rows.length].join(',')).toBe('RENAMED,2');

    names.setSearch('NO_SUCH_ROW');
    expect([names.rows.length, names.emptyText].join(' | ')).toBe('0 | 当前页没有匹配筛选条件的行');

    names.clearLocalFilter();
    names.toggleRenumbered();
    expect([names.renumberedOnly, names.rows.map((r) => r.name).join(',')].join(' | '))
      .toBe('true | /AIOS-SUITE-BOX-A1,/AIOS-SUITE-BRAN-S');

    names.pickBatch({ ...batch, key: 'k2', dbnum: 8000, from: 788, to: 790 });
    await settle();
    expect([names.search, names.renumberedOnly, names.localFiltered].join(',')).toBe(',false,false');

    names.setSearch('BOX');
    names.toggleRenumbered();
    names.resetForTarget();
    expect([names.search, names.renumberedOnly, names.rulesText].join('|')).toBe('|false|');
  });
});
