// 增量任务页的组件用例：「正在跑」卡片、队列表、最近完成、四张卡、暂停说明、页签上的角标。
// 大部分移植自旧单测 tests/web-unit.js 分段 20（「改写」类和几条文本断言）：旧断言查的是 qRunHtml / qRowHtml / qRecentHtml 拼出来的
// HTML 字符串和假页面元素，这里查真正画出来的元素，用例名沿用旧断言的名字，期望值照旧。样例还是 deploy-dash-proto 的
// jobs-summary-progress.json：代理发什么网页就读什么。没有对应旧断言的是新加的。台账见 test-ledger.md。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AppPopover from '../../src/components/common/AppPopover.vue';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import QueueRecentList from '../../src/views/queue/QueueRecentList.vue';
import QueueRunningCard from '../../src/views/queue/QueueRunningCard.vue';
import QueueView from '../../src/views/queue/QueueView.vue';

type Data = Record<string, unknown>;

const fx = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'jobs-summary-progress.json'), 'utf8'));
const NOW = Date.parse('2026-11-19T15:49:38+08:00');
const run = fx.rows[0];

let sent: string[];
let mounted: VueWrapper[] = [];

beforeEach(() => {
  // 只把「现在」定住（已等多久、已用多久按它算），定时器还是真的
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(NOW);
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    sent.push(String((o && o.method) || 'GET') + ' ' + url + (o && typeof o.body === 'string' ? ' ' + o.body : ''));
    return new Promise(() => undefined);
  });
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function show(comp: Component, props?: Data, st?: Data | null) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const status = useStatusStore();
  const ui = useUiStore();
  if (st) {
    status.acceptSnapshot({ generated_at: new Date().toISOString(), ...st });
    status.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
  }
  const w = mount(comp, { props, attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, status, ui, pinia };
}

// =====================================================================================================================
// 「正在跑」卡片
// =====================================================================================================================
describe('「正在跑」卡片', () => {
  const card = (r: Data | null, paused = false) => show(QueueRunningCard, { run: r, paused, now: NOW }).w;
  const withProgress = (progress: unknown) => Object.assign({}, run, { progress });

  it('增量任务 没有总数：卡片底下说不估剩余', () => {
    expect(card(withProgress({ stage: 'ingest_and_generate', data_done: 52310 })).find('.q-run-foot').text().includes('总数出来前只显示已完成的数和已用时间')).toBe(true);
  });
  it('增量任务 没有进度格子：正在跑卡片不画条、不画步骤', () => {
    const w = card(withProgress(undefined));
    expect(w.find('.q-bar-row').exists() || w.find('.q-steps').exists()).toBe(false);
  });
  const depCard = () => card(withProgress({ stage: 'dependency_write', data_done: 42252, data_total: 42252, dependency_done: 534, dependency_total: 1068, units_done: 2784, units_total: 6217 }));
  it('增量任务 目录依赖：在跑卡片三条，解析保存、目录依赖、生成模型依次排', () => {
    expect(depCard().findAll('.q-bar-row .q-bar-label').map((l) => l.text()).join()).toBe('解析保存,目录依赖,生成模型');
  });
  it('增量任务 目录依赖：条上写笔数与百分比', () => {
    const row = depCard().findAll('.q-bar-row')[1];
    expect([row.find('.q-bar-text').text(), row.find('.q-bar-pct').text(), (row.find('.q-bar-fill').element as HTMLElement).style.width].join(' | ')).toBe('534 / 1,068 笔 | 50% | 50%');
  });
  it('增量任务 节点带出：写节点号', () => expect(card(run, true).text().includes('节点 24381/535 带出')).toBe(true));
  it('增量任务 节点带出：系统库进度', () => expect(card(run, true).find('.q-run-foot').text().includes('节点带出：系统库 5 / 5 已完成 → 库 7997 在跑')).toBe(true));
  it('增量任务 系统库有失败的也写出来', () => {
    expect(card(Object.assign({}, run, { prerequisites: { total: 5, done: 3, failed: 1 } })).text().includes('系统库 3 / 5 已完成，失败 1')).toBe(true);
  });
  it('增量任务 暂停中照样跑的库：标「暂停中放行」', () => {
    const has = (w: VueWrapper) => w.findAll('.q-run-head .chip.warn').some((c) => c.text() === '暂停中放行');
    expect([has(card(run, true)), has(card(run, false))].join()).toBe('true,false');
  });
  it('增量任务 目录依赖那一步：画步骤条、不露后端的名字', () => {
    const w = card(withProgress(Object.assign({}, run.progress, { stage: 'dependency_closure' })));
    expect([w.find('.q-steps').exists(), w.text().includes('步骤：目录依赖'), w.html().includes('dependency_closure')].join()).toBe('true,true,false');
  });
  const barePhase = (phase: string, stage?: string) => card({ dbnum: 9, state: 'running', intent: '增量', phase, progress: stage ? { stage } : null });
  it('在跑卡片不把库阶段 system/catalog/design 当步骤名', () => {
    expect([barePhase('design'), barePhase('catalog'), barePhase('system')].every((w) => !/步骤：|design|catalog|system/.test(w.text()))).toBe(true);
  });
  it('在跑卡片没有步骤名时仍写出模拟驱动的中文阶段', () => expect(barePhase('解析').find('.q-run-foot').text().includes('解析')).toBe(true));
  it('在跑卡片有步骤名时写中文步骤、不写库阶段', () => {
    const w = barePhase('design', 'commit');
    expect([/步骤：写回/.test(w.text()), w.text().includes('design')].join()).toBe('true,false');
  });

  it('样例里在跑的那个库：标题、几枚标签、两根进度条（生成模型带失败数）、步骤条、开始时刻和已用时间；不估剩余时间', () => {
    const w = card(run, false);
    const rows = w.findAll('.q-bar-row').map((r) => [r.find('.q-bar-label').text(), r.find('.q-bar-text').element.firstChild!.textContent, r.find('.q-bar-pct').text(), r.find('.q-bar-fill').classes().join(' '), r.find('.chip.bad').exists() ? r.find('.chip.bad').text() : ''].join(':')).join(' ');
    expect([w.find('.q-run-title').text(), w.find('.q-dot').classes().join(' '), w.findAll('.q-run-head .chip').map((c) => c.classes().join('.') + '=' + c.text()).join(' '), rows,
      w.findAll('.q-step').filter((s) => s.classes().includes('now')).map((s) => s.text()).join(), /已用 3:12/.test(w.find('.q-run-foot').text()), /还要|预计|剩下/.test(w.text())].join(' | '))
      .toBe('正在跑　库 7997 | q-dot accent | chip=DESI 设计库 chip.accent=首次导入 1 → 448 chip.accent=节点 24381/535 带出 | 解析保存:127,564 / 170,086 元素:74%:q-bar-fill: 生成模型:4,131 / 6,772 根:61%:q-bar-fill ok:失败 2 | 解析保存,生成模型 | true | false');
  });
  it('没有在跑的库：写「现在没有在跑的库」和一句说明', () => {
    const w = card(null);
    expect([w.find('.q-run-title').text(), w.find('.q-dot').classes().join(' '), w.find('.q-note').text(), w.find('.q-run-foot').exists()].join(' | ')).toBe('现在没有在跑的库 | q-dot | 排到的库会出现在这里 | false');
  });
});

// =====================================================================================================================
// 队列表和整页
// =====================================================================================================================
describe('增量任务页', () => {
  const up = [{ name: 'backend', state: 'ok', pid: 1 }];
  const page = (js: Data | null, more?: Data) => show(QueueView, undefined, Object.assign({ services: up, backend: {}, jobs_summary: js }, more || {}));
  const text = (w: VueWrapper, id: string) => w.find('#' + id).text();
  const node = { dbnum: 8001, state: 'queued', intent: '初始化', since: '2026-11-19T15:49:18+08:00', db_type: 'DESI', start_sesno: 1, end_sesno: 57,
    source: 'node_generate', pause_release: 'node_generate', origin_refno: '17496/102', prerequisites: { total: 3, done: 1, failed: 0 } };
  const withNode = Object.assign({}, fx, { rows: [run, fx.rows[1], fx.rows[2], node, fx.rows[3]] });

  it('增量任务 放行的行高亮、挂起的行标黄', () => {
    expect(page(withNode).w.findAll('#q-body tr').map((r) => r.classes().join(' ')).join(',')).toBe('release,,,held');
  });
  // 暂停中照样出队的另外两种：Meta 库从没入过库的首载（ADR-107）、「项目管理」里人工点的重新初始化（ADR-108）
  const released = (extra: Data) => {
    const r = Object.assign({ state: 'queued', since: '2026-11-19T15:49:18+08:00', start_sesno: 1 }, extra);
    const row = page(Object.assign({}, fx, { rows: [run, fx.rows[1], r] })).w.findAll('#q-body tr')[0];
    const cells = row.findAll('td');
    return [cells[0].text(), cells[1].text(), cells[6].find('.chip').text(), row.classes().join(' '), cells[6].find('.chip').attributes('data-tip')].join(' | ');
  };
  it('增量任务 暂停时系统库首载也放行，提示说的是系统库', () => {
    expect(released({ dbnum: 8191, intent: '初始化', db_type: 'SYST', end_sesno: 1512, source: 'rescan', pause_release: 'essential' }))
      .toBe('1 | 8191 | 放行 | release | 系统库、字典库还没入过库：增量同步暂停时也先把它们放进库里');
  });
  it('项目管理 队列页认得人工重新初始化的放行', () => {
    expect(released({ dbnum: 8190, intent: '重新初始化', db_type: 'COMM', end_sesno: 31, source: 'manual', pause_release: 'manual_reinit' }))
      .toBe('1 | 8190 | 放行 | release | 在「项目管理」里点的重新初始化必备数据：增量同步暂停时照样执行');
  });
  it('增量任务 暂停时启动那一轮的必备数据库也放行，提示说的是启动时追到最新会话', () => {
    expect(released({ dbnum: 8191, intent: '增量', db_type: 'SYST', start_sesno: 1457, end_sesno: 1512, source: 'rescan', pause_release: 'startup' }))
      .toBe('1 | 8191 | 放行 | release | 启动时把必备数据库追到文件的最新会话：增量同步暂停时也照做');
  });
  it('增量任务 暂停时配置了房间的含房设计库也放行，提示说的是将 pe/属性/三维模型落库', () => {
    expect(released({ dbnum: 7997, intent: '初始化', db_type: 'DESI', end_sesno: 50, source: 'rescan', pause_release: 'startup_room' }))
      .toBe('1 | 7997 | 放行 | release | 配置了房间：启动时将含房设计库的 pe、属性与三维模型落库，增量同步暂停时也照做');
  });
  it('增量任务 节点带出的行写系统库走到哪', () => {
    const cells = page(withNode).w.findAll('#q-body tr')[0].findAll('td');
    expect([cells[5].element.firstChild!.textContent, cells[5].find('.q-sub-text').text(), cells[0].text(), cells[1].find('b').text(), cells[6].find('.chip').text()].join(' | ')).toBe('节点带出 | 系统库 1 / 3 | 1 | 8001 | 放行');
  });
  it('增量任务 队列表的行把字转义', () => {
    const w = page({ rows: [{ dbnum: 1, state: 'queued', intent: '<b>', source: 'x&y' }] }).w;
    const cells = w.findAll('#q-body tr')[0].findAll('td');
    expect([cells[3].find('.chip').element.textContent, cells[3].find('b').exists(), cells[5].text()].join(' | ')).toBe('<b> | false | x&y');
  });
  it('前置库失败停跑：队列表用红色芯片', () => {
    const w = page({ paused: false, rows: [{ dbnum: 8000, state: 'queued', intent: '增量', db_type: 'DESI', waiting_on: [7333], waiting_on_blocked: [7333] }] }).w;
    const cell = w.findAll('#q-body tr')[0].findAll('td')[6];
    expect([cell.find('.chip').classes().join(' '), cell.find('.chip').text(), cell.find('.q-sub-text').classes().join(' '), cell.find('.q-sub-text').text()].join(' | ')).toBe('chip bad | 前置已停 | q-sub-text bad | 前置库 7333 失败停跑');
  });

  const be = (extra: Data) => ({ services: [Object.assign({ name: 'backend', state: 'stopped', pid: 0 }, extra)] });
  const bare = (st: Data) => show(QueueView, undefined, st).w;
  const resumeOff = (w: VueWrapper) => (w.find('#q-resume').attributes('aria-disabled') === 'true' ? 'off' : 'on') + '|' + (w.find('#q-resume').attributes('data-tip') || '');
  it('增量页 健康检查未响应，不写没在跑', () => {
    const w = bare(be({ state: 'bad', pid: 15, reason_code: 'health_failed' }));
    expect([text(w, 'q-run').includes('后端健康检查未响应'), text(w, 'q-body').includes('后端健康检查未响应'), resumeOff(w), text(w, 'q-run').includes('后端没在跑')].join(' | ')).toBe('true | true | off|后端健康检查未响应，现在改不了 | false');
  });
  it('增量页 进程不在才写没在跑', () => {
    const w = bare(be({ state: 'stopped', pid: 0 }));
    expect([text(w, 'q-run').includes('后端没在跑'), text(w, 'q-run').includes('健康检查')].join()).toBe('true,false');
  });
  const dayFail = (dbnum: number, at: string) => ({ dbnum, at, message: '写失败' });
  const heldOnly = (row: Data, fails: unknown[], failed: number) => page({ running: 0, queued: 0, held: 1, paused: false, rows: [row], failures_24h: fails, done_24h: { ok: 4, failed }, recent: [] }, { services: [] }).w;
  const blocked = () => heldOnly({ dbnum: 7998, state: 'held', intent: '增量', waiting_on: [7333], waiting_on_blocked: [7333, 8000] }, [dayFail(1, '2026-11-20T16:00:00+08:00'), dayFail(2, '2026-11-20T15:00:00+08:00')], 0);
  const plain = () => heldOnly({ dbnum: 7998, state: 'held', waiting_on: [7333] }, [dayFail(1, '2026-11-20T16:00:00+08:00')], 5);
  it('增量页 近 24 小时失败数取内存明细与 done_24h 的较大值', () => expect(text(blocked(), 'q-k-day-unit')).toBe('完成 · 2 失败'));
  it('增量页 挂起行的前置库失败停跑如实提示', () => expect(text(blocked(), 'q-k-held-f1')).toBe('7998 前置库 7333、8000 失败停跑'));
  it('增量页 done_24h 失败更多时用它', () => expect(text(plain(), 'q-k-day-unit')).toBe('完成 · 5 失败'));
  it('增量页 挂起行没有 waiting_on_blocked 时照旧', () => expect(text(plain(), 'q-k-held-f1')).toBe('7998 等系统库 7333 跑完'));

  it('样例（暂停中）：暂停说明出现；四张卡、队列上方的几枚标签、规则说明、页脚、最近完成的件数都按暂停的说法', () => {
    const w = page(fx).w;
    expect([
      w.find('#q-paused').classes().join(' '), resumeOff(w),
      [text(w, 'q-k-run-val'), text(w, 'q-k-run-f1'), text(w, 'q-k-run-f2')].join(':'),
      [text(w, 'q-k-wait-hint'), text(w, 'q-k-wait-val'), text(w, 'q-k-wait-f1')].join(':'),
      [text(w, 'q-k-held-val'), text(w, 'q-k-held-f1')].join(':'),
      w.findAll('#q-chips .chip').map((c) => c.classes().join('.') + '=' + c.text()).join(' '),
      text(w, 'q-rule'), text(w, 'q-foot-r'), w.find('#q-run').classes().join(' '),
      w.findAll('#q-body tr').map((r) => r.findAll('td').map((c) => c.text()).join(',')).join(' ; ')
    ].join(' | ')).toBe('q-paused | on|后端没在跑，现在改不了 | 1:库 7997 · 首次导入 · 节点带出 · 暂停中放行:已用 3:12 | 放行 0 · 暂停中 2:2:暂停中最早一批已等 4:12 | 1:7998 等系统库 7333 跑完 | chip.accent=放行 0 chip=暂停中 2 chip.warn=挂起 1 | 暂停中只有节点带出的库出队，其余原样留在队里 | 每库一行 · 共 3 行 | panel-card q-run on | '
      + '—,7333,CATA 系统库,增量,112 → 115,巡检,暂停中,4:12 ; —,8000,DESI 设计库,只生成模型,到 39,人工,暂停中,2:05 ; —,7998,DESI 设计库,增量,88 → 90,巡检,挂起等系统库 7333,0:30');
  });
  it('没暂停：暂停说明藏着；排队的按出队顺序编位次；点「恢复增量同步」发恢复（暂停时）', async () => {
    const open = page(Object.assign({}, fx, { paused: false })).w;
    const paused = page(fx, { backend: { queue_paused: true } }).w;
    await paused.find('#q-resume').trigger('click');
    expect([open.find('#q-paused').classes().includes('hidden'), text(open, 'q-k-wait-hint'), open.findAll('#q-body tr').map((r) => r.findAll('td')[0].text()).join(), open.findAll('#q-chips .chip').map((c) => c.text()).join(), text(open, 'q-rule'),
      sent.filter((x) => x.includes('/v1/queue/')).join()].join(' | '))
      .toBe('true | 按出队顺序 | 1,2,— | 排队 2,挂起 1 | 同一个库只有一行，新的变更会并进去；系统库先于设计库 | POST /v1/queue/resume {}');
  });
  it('还没拿到过状态：写「正在读取…」；拿不到状态：写明；四张卡都是「—」', () => {
    const loading = show(QueueView).w;
    const failed = show(QueueView, undefined, null);
    failed.status.conn = { since: Date.now(), lastOkAt: 0, fails: 2, lastErr: '连不上' };
    return nextTick().then(() => {
      const vals = (w: VueWrapper) => ['run', 'wait', 'held', 'day'].map((k) => text(w, `q-k-${k}-val`)).join('');
      expect([text(loading, 'q-run'), text(loading, 'q-body'), vals(loading), text(loading, 'q-recent'), text(loading, 'q-foot-r'), loading.find('#q-chips').element.children.length, text(failed.w, 'q-run'), text(failed.w, 'q-body')].join(' | '))
        .toBe('正在读取… | 正在读取… | ———— | — |  | 0 | 现在拿不到状态 | 现在拿不到状态');
    });
  });
  it('队里没有等着的库：表里写明；没有失败时「看失败」藏着，卡片不标红', () => {
    const w = page({ running: 0, queued: 0, held: 0, paused: false, rows: [], failures_24h: [], done_24h: { ok: 18, failed: 0 }, recent: [] }).w;
    expect([text(w, 'q-body'), text(w, 'q-k-run-f1'), text(w, 'q-k-wait-f1'), text(w, 'q-k-held-f1'), text(w, 'q-k-day-val'), text(w, 'q-k-day-unit'), text(w, 'q-k-day-f1'), w.find('#q-k-day-go').classes().includes('hidden'), w.find('#q-k-day').classes().join(' '), text(w, 'q-recent-n'), text(w, 'q-recent')].join(' | '))
      .toBe('队里没有等着的库 | 空闲 | 没有排队的 | 没有挂起的 | 18 | 完成 · 0 失败 | 没有失败的 | true | kpi-card | 近 24 小时 18 / 0 | 近 24 小时没有做完的任务');
  });
  it('有失败：「近 24 小时」卡标红，写最近那次是哪个库；点「看失败」弹出失败清单，已经在这一页就不再给「去增量任务页」', async () => {
    const { w, ui, pinia } = page({ running: 0, queued: 0, held: 0, rows: [], failures_24h: [dayFail(8000, '2026-11-19T15:00:00+08:00'), dayFail(7997, '2026-11-19T15:30:00+08:00')], done_24h: { ok: 3, failed: 2 }, recent: [] });
    ui.switchView('queue');
    const layer = mount(AppPopover, { attachTo: document.body, global: { plugins: [pinia] } });
    mounted.push(layer);
    const shown = [w.find('#q-k-day').classes().join(' '), w.find('#q-k-day-f1 .flag.bad').text(), w.find('#q-k-day-go').classes().includes('hidden'), w.find('#q-k-day-go').attributes('aria-haspopup')].join(' | ');
    await w.find('#q-k-day-go').trigger('click');
    await nextTick();
    expect([shown, layer.find('.pop-title').text(), layer.findAll('button.pop-item').length].join(' # ')).toBe('kpi-card bad | 库 7997 失败 · 15:30 | false | true # 近 24 小时失败 2 次 # 0');
  });
  it('近 24 小时失败 网页不再把最后一条当最近那次', () => {
    // 旧断言查旧分片的源码里没有这两种写法；这里查新页面的源码
    const src = path.join(__dirname, '..', '..', 'src');
    const files = ['domain/status.js', 'domain/queue.js', 'stores/statusStore.ts', 'views/overview/KpiCardsGrid.vue', 'views/queue/QueueView.vue', 'components/pops/FailListPop.vue'];
    const all = files.map((f) => fs.readFileSync(path.join(src, f), 'utf8')).join('\n');
    expect(/fails\[fails\.length - 1\]|fails\.slice\(\)\.reverse\(\)/.test(all)).toBe(false);
  });
});

// =====================================================================================================================
// 最近完成
// =====================================================================================================================
describe('最近完成', () => {
  const list = (rows: unknown, counted: boolean) => show(QueueRecentList, { list: rows, counted }).w;
  const rowOf = (w: VueWrapper, kind: string) => w.find('.q-recent-row.' + kind);

  it('增量任务 最近完成：成功的写做了什么、用时与变化', () => {
    const r = rowOf(list(fx.recent, true), 'ok');
    expect([r.find('.q-recent-main b').text(), r.find('.q-recent-main').text(), /^12\.6 s　/.test(r.find('.q-recent-meta').element.textContent || ''), /新增 1 · 修改 1 · 模型 2 根/.test(r.find('.q-recent-note').text()), r.find('use').attributes('href')].join(' | '))
      .toBe('7997 | 7997　增量 447 → 448 | true | true | #i-check');
  });
  it('增量任务 最近完成：失败的写失败与原因', () => {
    const r = rowOf(list(fx.recent, true), 'bad');
    expect([r.find('.q-recent-main').text(), /^失败　/.test(r.find('.q-recent-meta').element.textContent || ''), /2 根元素生成失败/.test(r.find('.q-recent-note').text()), r.find('use').attributes('href')].join(' | ')).toBe('8000　只生成模型 到 39 | true | true | #i-x');
  });
  it('增量任务 最近完成：用时过一分钟写分秒', () => expect(list([{ dbnum: 1, ok: true, ms: 287000 }], true).text().includes('4:47')).toBe(true));
  it('增量任务 最近完成：没读到任务列表不说「没有」', () => expect(list(undefined, false).find('.q-empty').text()).toBe('还没读到后端的任务列表'));
  it('增量任务 最近完成：读到了但是空的', () => expect(list([], true).find('.q-empty').text()).toBe('近 24 小时没有做完的任务'));
  it('增量任务 最近完成：多批耗时对比写平均与最慢库号及相对耗时条', () => {
    const w = list([
      { dbnum: 7352, ok: true, intent: '增量', start_sesno: 61, end_sesno: 62, ms: 12600, note: '新增 1 · 修改 1' },
      { dbnum: 1112, ok: true, intent: '初始化', start_sesno: 0, end_sesno: 39, ms: 248300, note: '保存 170,086 个元素' }
    ], true);
    const widths = w.findAll('.q-recent-bar-fill').map((b) => (b.element as HTMLElement).style.width).join();
    const ticks = w.findAll('.q-recent-tick').map((t) => [t.classes().join('.'), (t.element as HTMLElement).style.height, t.attributes('tabindex'), t.attributes('data-tip')].join(':')).join(' ; ');
    expect([w.find('.q-recent-summary').exists(), w.find('.q-recent-stat').text(), widths, w.find('.q-recent-bars').attributes('aria-label'), ticks].join(' | '))
      .toBe('true | 平均 2:10 · 最慢 库 1112（4:08） | 5%,100% | 最近批次耗时对比 | q-recent-tick.ok:18%:0:库 7352 · 增量 61 → 62 · 12.6 s ; q-recent-tick.ok:100%:0:库 1112 · 首次导入 0 → 39 · 4:08');
  });
  it('增量任务 最近完成：没有耗时数字时不画耗时汇总条', () => {
    const w = list([{ dbnum: 8000, ok: false, intent: '增量', note: '失败' }], true);
    expect([w.find('.q-recent-summary').exists(), w.find('.q-recent-bar').exists(), w.find('.q-recent-row').classes().join(' ')].join()).toBe('false,false,q-recent-row bad');
  });
});

// =====================================================================================================================
// 页签
// =====================================================================================================================
describe('「增量任务」页签', () => {
  const up = [{ name: 'backend', state: 'ok', pid: 1 }];

  it('增量任务 页签排在「概览与日志」后面', () => {
    const tabs = show(TopHeader).w.findAll('#view-tabs .seg-btn');
    expect(tabs.slice(0, 2).map((t) => t.attributes('data-view') + ':' + t.element.firstChild!.textContent).join()).toBe('overview:概览与日志,queue:增量任务');
  });
  it('增量任务 切页认得这一页', async () => {
    const { w, ui } = show(TopHeader);
    await w.find('#view-tabs [data-view=queue]').trigger('click');
    expect([ui.curView, w.find('#view-tabs [data-view=queue]').classes().includes('active'), w.find('#view-tabs [data-view=queue]').attributes('aria-current')].join()).toBe('queue,true,page');
  });
  it('页签上的角标是排队加挂起的批数；没有就藏着；拿不到状态时也藏着', async () => {
    const { w, status } = show(TopHeader, undefined, { services: up, jobs_summary: { queued: 2, held: 3 } });
    const badge = () => w.find('#q-tab-badge');
    const some = [badge().text(), badge().classes().join(' ')].join(':');
    status.lastStatus = { services: up, jobs_summary: { queued: 0, held: 0 } };
    await nextTick();
    const zero = [badge().text(), badge().classes().includes('hidden')].join(':');
    status.lastStatus = { services: up, jobs_summary: { queued: 4, held: 0 } };
    status.conn = { ...status.conn, fails: 2 };
    await nextTick();
    expect([some, zero, badge().classes().includes('hidden')].join(' | ')).toBe('5:tab-badge | :true | true');
  });
});
