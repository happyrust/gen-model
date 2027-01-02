// 增量任务页两档切换与「按名称」一档（ADR-098）的组件用例：换档只切换显示、记在浏览器里；批次列表、点一批画出结果表、
// 按类别筛、展开一行、交付单元与折叠的几样、手工入口、老后端的提示。样例是 deploy-dash-proto 的 jobs-summary-progress.json 和
// name-diff.json：代理发什么网页就读什么。都是新加的，没有对应的旧断言。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useUiStore } from '../../src/stores/uiStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { QUEUE_MODE_KEY } from '../../src/stores/storageKeys';
import QueueView from '../../src/views/queue/QueueView.vue';

type Data = Record<string, any>;
const fixture = (name: string): Data => JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', name), 'utf8'));
const jobs = fixture('jobs-summary-progress.json');
const fx = fixture('name-diff.json');
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
const view = (more?: Data): Data => ({ ...fx, report: { ...fx.report, ...more } });

let sent: string[];
let answer: (url: string) => unknown;
let mounted: VueWrapper[] = [];

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json(view());
  vi.stubGlobal('fetch', async (url: string) => { sent.push(decodeURIComponent(String(url).replace(/^https?:\/\/[^/]+/, ''))); return answer(url); });
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

const settle = async () => { await new Promise((r) => setTimeout(r, 0)); await nextTick(); };

/** 挂上增量任务页；mode 是浏览器里上次存的那一档 */
function open(mode?: string) {
  if (mode) localStorage.setItem(QUEUE_MODE_KEY, mode);
  const pinia = createPinia();
  setActivePinia(pinia);
  const status = useStatusStore();
  status.lastStatus = { backend: { state: 'running' }, jobs_summary: jobs };
  status.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
  const w = mount(QueueView, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  const hidden = (sel: string) => w.find(sel).classes().includes('hidden');
  const modeBtn = (m: string) => w.find(`#q-mode [data-q-mode="${m}"]`);
  const shows = () => [hidden('.kpi-grid') ? '' : '四张卡', hidden('.q-cols') ? '' : '队列', hidden('#q-names') ? '' : '按名称'].filter(Boolean).join('+');
  const reads = () => sent.filter((u) => u.startsWith('/v1/name-diff'));
  const pick = async (i = 0) => { await w.findAll('#qn-batches .qn-batch')[i].trigger('click'); await settle(); };
  const cells = (tr: ReturnType<typeof w.find>) => tr.findAll('td').map((td) => td.text()).join(' | ');
  return { w, status, hidden, modeBtn, shows, reads, pick, cells };
}

// =====================================================================================================================
// 两档切换
// =====================================================================================================================
describe('两档切换', () => {
  it('增量筛选和 RVM 校核互斥，离开增量任务页会卸载校核表', async () => {
    const p = open();
    const ui = useUiStore();
    ui.curView = 'queue';
    for (const mode of ['filter', 'verify', 'filter', 'names', 'batch', 'verify']) {
      await p.modeBtn(mode).trigger('click');
      expect(p.w.findAll('#q-mode [aria-pressed="true"]').map(btn => btn.attributes('data-q-mode'))).toEqual([mode]);
      expect(p.w.find('[aria-label="增量筛选"]').exists()).toBe(mode === 'filter');
      expect(p.w.find('[aria-label="实时校核设置"]').exists()).toBe(mode === 'verify');
      expect(p.hidden('.q-cols')).toBe(mode !== 'batch');
      expect(p.hidden('#q-names')).toBe(mode !== 'names');
    }
    expect(localStorage.getItem(QUEUE_MODE_KEY)).toBe('verify');
    ui.curView = 'overview';
    await nextTick();
    expect(p.w.find('[aria-label="实时校核设置"]').exists()).toBe(false);
  });

  it('缺省是「批次」：原来的四张卡和队列都在，「按名称」那一档藏着', () => {
    const p = open();
    expect([p.shows(), p.modeBtn('batch').classes().includes('active'), p.modeBtn('batch').attributes('aria-pressed'), p.modeBtn('names').attributes('aria-pressed'), p.w.find('.q-head .q-note').text()].join(' | '))
      .toBe('四张卡+队列 | true | true | false | 文件变了先解析保存，再生成模型');
  });

  it('点「按名称」：换成按名称那一档，记在浏览器里，不发请求；再点「批次」换回来', async () => {
    const p = open();
    await p.modeBtn('names').trigger('click');
    const names = [p.shows(), p.modeBtn('names').classes().includes('active'), p.modeBtn('names').attributes('aria-pressed'), localStorage.getItem(QUEUE_MODE_KEY), p.w.find('.q-head .q-note').text(), p.reads().length].join(' | ');
    await p.modeBtn('batch').trigger('click');
    expect([names, p.shows(), localStorage.getItem(QUEUE_MODE_KEY)].join(' / '))
      .toBe('按名称 | true | true | names | 同库内按真实名称和类型配对 | 0 / 四张卡+队列 / batch');
  });

  it('上次选的是「按名称」：打开就是它；暂停说明那一条两档都照常', () => {
    const p = open('names');
    expect([p.shows(), p.w.find('#q-paused').exists()].join(' | ')).toBe('按名称 | true');
  });

  it('两档都常驻页面：换档以后另一档的元素还在，只是藏起来', async () => {
    const p = open();
    await p.modeBtn('names').trigger('click');
    expect([p.w.find('#q-body').exists(), p.w.find('#q-recent').exists(), p.w.find('#qn-body').exists()].join()).toBe('true,true,true');
  });
});

// =====================================================================================================================
// 批次列表与结果表
// =====================================================================================================================
describe('批次列表与结果表', () => {
  it('左边列最近做完的增量批次（只生成模型的那批不列）；还没点的时候右边说怎么开始', () => {
    const p = open('names');
    const rows = p.w.findAll('#qn-batches .qn-batch');
    expect([rows.length, rows[0].find('.q-recent-main').text(), rows[0].attributes('aria-pressed'), p.w.find('#qn-title').text(), p.w.find('#qn-body .empty-cell').text(), p.hidden('#qn-chips'), p.hidden('#qn-units')].join(' | '))
      .toBe('1 | 7997　447 → 448 | false | 按名称对比 | 在左边点一批，或者填库号和会话直接比 | true | true');
  });

  it('状态里没有做完的增量批次：左边说没有，可以直接填', async () => {
    const p = open('names');
    p.status.lastStatus = { backend: { state: 'running' }, jobs_summary: { ...jobs, recent: [] } };
    await nextTick();
    expect([p.w.findAll('#qn-batches .qn-batch').length, p.w.find('#qn-batches .q-empty').text()].join(' | ')).toBe('0 | 最近没有做完的增量批次；可以在下面填库号和会话直接比');
  });

  it('点一批：按它的会话区间去读，这一批标成选中，标题、摘要、基准写出来', async () => {
    const p = open('names');
    await p.pick();
    const b = p.w.find('#qn-batches .qn-batch');
    expect([p.reads().join(' '), b.classes().includes('selected'), b.attributes('aria-pressed'), p.w.find('#qn-title').text(), p.w.find('#qn-summary').text(), p.w.find('#qn-baseline').text()].join(' | ')).toBe(
      '/v1/name-diff?dbnum=7997&from=447&b=448&limit=100 | true | true | 库 7997 · 批次 447 → 448 | 新增 1 · 删除 1 · 修改 1 · 未修改 2 · 换号 2 · 用时 0.8 s | 基准会话 787，目标会话 788'
    );
  });

  it('结果表每个有名构件一行：名称、类型、类别（换了号的另标一枚）、参考号、所属单元、变化', async () => {
    const p = open('names');
    await p.pick();
    const trs = p.w.findAll('#qn-body tr');
    expect(trs.map((tr) => p.cells(tr)).join('\n')).toBe([
      '/AIOS-SUITE-BOX-A1 | BOX | 修改换号 | 24384/26570 → 24384/26620 | /AIOS-SUITE-EQ-A | XLEN 从 2000 改成 2500',
      '/AIOS-SUITE-BRAN-S | BRAN | 未修改换号 | 24384/26603 → 24384/26616 | 单元本身 | —',
      '/AIOS-SUITE-EQ-B | EQUI | 删除 | 24384/26580 | 单元本身 | 改名为 /AIOS-SUITE-EQ-B-RENAMED',
      '/AIOS-SUITE-EQ-B-RENAMED | EQUI | 新增 | 24384/26580 | 单元本身 | 由 /AIOS-SUITE-EQ-B 改名而来'
    ].join('\n'));
  });

  it('类别的颜色：修改黄、未修改不着色、删除红、新增绿；只有一页不画翻页', async () => {
    const p = open('names');
    await p.pick();
    expect([p.w.findAll('#qn-body tr').map((tr) => tr.find('.chip').classes().join('.')).join(' '), p.hidden('#qn-pager')].join(' | ')).toBe('chip.warn chip chip.bad chip.ok | true');
  });

  it('按类别筛的片带各类行数；点「修改」带上类别重读，这一片标成选中', async () => {
    const p = open('names');
    await p.pick();
    const chips = () => p.w.findAll('#qn-chips .chip');
    const before = chips().map((c) => c.text() + (c.classes().includes('accent') ? '*' : '')).join(' ');
    await p.w.find('#qn-chips [data-filter="modified"]').trigger('click');
    await settle();
    expect([before, chips().filter((c) => c.classes().includes('accent')).map((c) => c.attributes('data-filter')).join(), p.reads().pop()].join(' | '))
      .toBe('变化及换号* 新增 1 删除 1 修改 1 未修改 2 | modified | /v1/name-diff?dbnum=7997&from=447&b=448&category=modified&limit=100');
  });

  it('还有下一页时画翻页：点「下一页」带着后端给的 cursor 去读', async () => {
    const p = open('names');
    answer = (url) => json(view(String(url).includes('cursor=') ? {} : { truncated: true, next_cursor: 'n:/AIOS-SUITE-EQ-B' }));
    await p.pick();
    const first = [p.w.find('#qn-pager .card-note').text(), p.w.find('#qn-pager [data-page="prev"]').attributes('disabled') !== undefined].join();
    await p.w.find('#qn-pager [data-page="next"]').trigger('click');
    await settle();
    expect([first, p.reads().pop(), p.w.find('#qn-pager .card-note').text(), p.w.find('#qn-pager [data-page="next"]').attributes('disabled') !== undefined].join(' | '))
      .toBe('第 1 页 · 本页 4 行,true | /v1/name-diff?dbnum=7997&from=447&b=448&limit=100&cursor=n:/AIOS-SUITE-EQ-B | 第 2 页 · 本页 4 行 · 最后一页 | true');
  });

  it('点一行：下面展开它的全部变化，这一行标成选中；点「收起」收起', async () => {
    const p = open('names');
    await p.pick();
    const before = p.hidden('#qn-detail');
    await p.w.find('#qn-body tr[data-name="/AIOS-SUITE-BOX-A1"]').trigger('click');
    const opened = [p.w.find('#qn-detail .qn-detail-head span').text(), p.w.findAll('#qn-detail .qn-list li').map((li) => li.text()).join('；'), p.w.find('#qn-body tr.selected').attributes('data-name')].join(' | ');
    await p.w.find('#qn-detail .qn-detail-head button').trigger('click');
    expect([before, opened, p.hidden('#qn-detail'), p.w.find('#qn-body tr.selected').exists()].join(' / '))
      .toBe('true / /AIOS-SUITE-BOX-A1 · BOX · 修改 · 24384/26570 → 24384/26620 | XLEN 从 2000 改成 2500 | /AIOS-SUITE-BOX-A1 / true / false');
  });

  it('没有变化摘要的行展开时说一句', async () => {
    const p = open('names');
    await p.pick();
    await p.w.find('#qn-body tr[data-name="/AIOS-SUITE-BRAN-S"]').trigger('click');
    expect(p.w.findAll('#qn-detail .qn-list li').map((li) => li.text()).join('；')).toBe('这一行没有变化摘要');
  });
});

// =====================================================================================================================
// 交付单元与折叠的几样
// =====================================================================================================================
describe('交付单元与折叠的几样', () => {
  it('可继续查看第 201 个交付单元与成员原因，重新查询后从头展示', async () => {
    const units = Array.from({ length: 201 }, (_, i) => ({
      ...fx.report.units[1], name: '/U' + i, refno: '8000/' + i, changes: ['成员 BOX 尺寸改变'],
    }));
    answer = () => json(view({ units, stale_predecessors: ['8000/400'] }));
    const p = open('names');
    await p.pick();
    expect(p.w.findAll('#qn-units-body tr')).toHaveLength(200);
    expect(p.w.text()).toContain('已排除的同名旧记录 · 8000/400');
    await p.w.get('[data-more-units]').trigger('click');
    expect(p.w.get('[data-unit="/U200"]').text()).toContain('成员 BOX 尺寸改变');
    expect(p.w.find('[data-more-units]').exists()).toBe(false);
    await p.w.get('#qn-refresh').trigger('click');
    await settle();
    expect(p.w.findAll('#qn-units-body tr')).toHaveLength(200);
  });

  it('交付单元：一句汇总，每个单元一行（类别、参考号、属于它的行）；两个会话比时基准那一格是空的', async () => {
    const p = open('names');
    await p.pick();
    const trs = p.w.findAll('#qn-units-body tr');
    expect([p.w.find('#qn-units summary').text(), trs.length, p.cells(trs[0]), p.cells(trs[1])].join('\n')).toBe([
      '交付单元 4 个，其中有变化、换了号或基准有问题的 4 个', '4',
      '/AIOS-SUITE-BRAN-S | BRAN | 未修改换号 | 24384/26603 → 24384/26616 | — | 未修改 1',
      '/AIOS-SUITE-EQ-A | EQUI | 修改 | 24384/26560 | — | 修改 1 · 未修改 1'
    ].join('\n'));
  });

  it('以上一次提资为基准时：基准那一格写会话号和来源，标题下面写各种来源各几个单元', async () => {
    const p = open('names');
    const units = fx.report.units.map((u: Data, i: number) => ({ ...u, baseline_sesno: i < 2 ? 700 : null, baseline_source: i < 2 ? 'published_sesno' : null, baseline_problem: i === 2 ? 'no_baseline' : null, never_published: i === 3 }));
    answer = () => json(view({ baseline: 'published', a: null, units, stats: { baseline_groups: 1 } }));
    await p.pick();
    expect([p.w.find('#qn-baseline').text(), p.w.findAll('#qn-units-body tr').map((tr) => tr.findAll('td')[4].text()).join(' / ')].join(' | ')).toBe(
      '目标会话 788（这个库现在入库到的会话）；各单元的基准：提资时记的会话 2 个 · 没有基准 1 个 · 从未提资 1 个；分 1 组对比 | '
      + '会话 700（提资时记的） / 会话 700（提资时记的） / 没有基准 / 从未提资'
    );
  });

  it('折叠的几样：一句汇总，里面是告警、重名、别的库里的同名、只计数的数量', async () => {
    const p = open('names');
    answer = () => json(view({
      duplicates: [{ name: '/DUP', side: 'base', refnos: ['1/2', '1/3'] }], same_name_elsewhere: [{ name: '/EQ-NEW', dbnum: 7999, refno: '9/9' }],
      warnings: ['找引用方没做完，改成每个名称都比']
    }));
    await p.pick();
    expect([p.w.find('#qn-extras summary').text(), p.w.findAll('#qn-extras li').map((li) => li.attributes('data-extra') + '=' + li.text()).join('\n')].join('\n')).toBe([
      '重名 1 · 别的库里同名 1 · 告警 1',
      'warning=告警：找引用方没做完，改成每个名称都比',
      'duplicate=重名（不配对、不出行）：/DUP（基准一侧：1/2、1/3）',
      'elsewhere=别的库里也有这个名称（只提示，不算同一个构件）：/EQ-NEW：库 7999 的 9/9',
      'skipped=只计数、不出行的：没有名字的元素 1203 个 · 自动命名的元素 35 个 · 没有真实名字的单元 120 个'
    ].join('\n'));
  });
});

// =====================================================================================================================
// 手工入口
// =====================================================================================================================
describe('手工入口', () => {
  const fill = async (p: ReturnType<typeof open>, db: string, a: string, b: string) => {
    await p.w.find('#qn-db').setValue(db);
    await p.w.find('#qn-a').setValue(a);
    await p.w.find('#qn-b').setValue(b);
    await p.w.find('#qn-form').trigger('submit');
    await settle();
  };

  it('填库号和两个会话点「对比」：按两个会话去读，标题写会话从哪到哪', async () => {
    const p = open('names');
    await fill(p, '8000', '787', '788');
    expect([p.reads().join(' '), p.w.find('#qn-title').text(), p.hidden('#qn-form-err'), p.w.findAll('#qn-body tr').length].join(' | '))
      .toBe('/v1/name-diff?dbnum=8000&a=787&b=788&limit=100 | 库 8000 · 会话 787 → 788 | true | 4');
  });

  it('只填库号：以上一次提资为基准', async () => {
    const p = open('names');
    await fill(p, '8000', '', '');
    expect([p.reads().join(' '), p.w.find('#qn-title').text()].join(' | ')).toBe('/v1/name-diff?dbnum=8000&limit=100 | 库 8000 · 以上一次提资为基准');
  });

  it('填得不对：框下面说错在哪，不发请求', async () => {
    const p = open('names');
    await fill(p, '8000', '787', '');
    expect([p.reads().length, p.hidden('#qn-form-err'), p.w.find('#qn-form-err').text()].join(' | ')).toBe('0 | false | 两个会话要么都填，要么都不填');
  });
});

// =====================================================================================================================
// 比不出来
// =====================================================================================================================
describe('比不出来', () => {
  it('老后端没有这条接口：一句平常的话（不标红、没有重试），结果表是空的，筛选片和折叠的几块都不画', async () => {
    const p = open('names');
    answer = () => json({ schema: 1, state: 'backend_too_old', reason: '后端没有 /api/v1/name-diff', code: '', report: null });
    await p.pick();
    const note = p.w.find('#qn-notes .rooms-note');
    expect([note.text(), note.classes().join('.'), note.find('button').exists(), p.w.find('#qn-body .empty-cell').text(), p.hidden('#qn-chips'), p.hidden('#qn-units'), p.hidden('#qn-extras')].join(' | '))
      .toBe('这个后端还不支持按名称对比：升级后端以后再看 | rooms-note | false | — | true | true | true');
  });

  it('后端出错：标红、带原因，点「重试」再读一次，成了那句话消失', async () => {
    const p = open('names');
    answer = () => json({ schema: 1, state: 'error', reason: '超过 300 秒', code: 'COMPUTATION_TIMEOUT', report: null });
    await p.pick();
    const note = p.w.find('#qn-notes .rooms-note');
    const bad = [note.text(), note.classes().join('.')].join(',');
    answer = () => json(view());
    await note.find('button').trigger('click');
    await settle();
    expect([bad, p.reads().length, p.hidden('#qn-notes'), p.w.findAll('#qn-body tr').length].join(' | ')).toBe('比不出来：超过 300 秒 重试,rooms-note.bad | 2 | true | 4');
  });

  it('还在等答复：摘要和空表都写正在对比', async () => {
    const p = open('names');
    answer = () => new Promise(() => undefined);
    await p.pick();
    expect([p.w.find('#qn-summary').text(), p.w.find('#qn-body .empty-cell').text().startsWith('正在对比…')].join(' | ')).toBe('正在对比… | true');
  });
});

// =====================================================================================================================
// 规则口径显示与当前页本地筛选
// =====================================================================================================================
describe('规则口径与当前页筛选', () => {
  it('显示提资读取清单规则（stamps_only 与 manifest），并能用关键字和仅换号筛选表行', async () => {
    const p = open('names');
    await p.pick();
    expect([p.hidden('#qn-rules'), p.w.find('#qn-rules').text(), p.hidden('#qn-match-count')].join(' | '))
      .toBe('false | 规则：仅跳过时间戳与维护字段（未启用提资读取清单） | true');

    answer = () => json(view({
      rules: {
        pure_metadata: 'manifest',
        read_manifest: { repo: 'happyrust/rs-server', commit: 'bea9fdd7a5bfc34ce03e90237590a010469f29dc', path: 'data/datacenter_read_set.json' }
      }
    }));
    await p.w.find('#qn-refresh').trigger('click');
    await settle();
    expect(p.w.find('#qn-rules').text()).toBe('规则：按提资读取清单跳过纯元数据（happyrust/rs-server@bea9fdd7a5bf）');

    await p.w.find('#qn-renumbered').trigger('click');
    expect([
      p.w.find('#qn-renumbered').attributes('aria-pressed'),
      p.hidden('#qn-match-count'),
      p.w.find('#qn-match-count').text(),
      p.w.findAll('#qn-body tr').map((tr) => tr.attributes('data-name')).join(',')
    ].join(' | ')).toBe('true | false | 当前页匹配 2 / 4 行 | /AIOS-SUITE-BOX-A1,/AIOS-SUITE-BRAN-S');

    await p.w.find('#qn-search').setValue('BRAN-S');
    expect([
      p.w.find('#qn-match-count').text(),
      p.w.findAll('#qn-body tr').map((tr) => tr.attributes('data-name')).join(',')
    ].join(' | ')).toBe('当前页匹配 1 / 4 行 | /AIOS-SUITE-BRAN-S');

    await p.w.find('#qn-search').setValue('NOT_FOUND');
    expect(p.w.find('#qn-body .empty-cell').text()).toBe('当前页没有匹配筛选条件的行');
  });
});
