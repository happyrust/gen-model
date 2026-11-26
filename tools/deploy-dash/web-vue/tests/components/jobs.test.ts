// 任务记录页的组件用例：列表（读取中、空、读不到、一行怎么画、选中）、状态一格的几种写法、下半截的结果和输出、自检结论、升级结果。
// 旧单测没有测这一页（loadJobs / viewJobOut / jobStateHtml / doctorHtml / upgradeReportHtml 都是直接拼页面），这一组是新加的；
// 期望值对着旧分片 e-jobs.js 里那几个函数拼出来的 HTML 定（框架留的注释节点不算）。读什么、怎么算在 jobsStore 的用例里测。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick, type Component } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useJobsStore, type JobOut, type JobRow } from '../../src/stores/jobsStore';
import { useUiStore } from '../../src/stores/uiStore';
import DoctorReport from '../../src/views/jobs/DoctorReport.vue';
import JobStateCell from '../../src/views/jobs/JobStateCell.vue';
import JobsView from '../../src/views/jobs/JobsView.vue';
import UpgradeReport from '../../src/views/jobs/UpgradeReport.vue';

type Data = Record<string, unknown>;

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const ICON = (name: string, cls = '') => `<svg class="ico${cls ? ' ' + cls : ''}" aria-hidden="true"><use href="#i-${name}"></use></svg>`;
/** 画出来的 HTML（不排版；框架留的注释节点不算） */
const htmlOf = (w: { html: (o: { raw: true }) => string }): string => w.html({ raw: true }).replace(/<!--[\s\S]*?-->/g, '');
/** 里面的 HTML：去掉最外面那一层标签 */
const innerOf = (w: { html: (o: { raw: true }) => string }): string => htmlOf(w).replace(/^<[^>]*>/, '').replace(/<\/[^>]*>$/, '');

let sent: string[];
let route: (url: string) => unknown;
let mounted: VueWrapper[] = [];

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  route = () => new Promise(() => undefined);
  vi.stubGlobal('fetch', async (url: string, o?: RequestInit) => {
    sent.push(String((o && o.method) || 'GET') + ' ' + url);
    return route(url);
  });
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

/** 单画一个组件，返回它画出来的 HTML */
function draw(comp: Component, props: Data): string {
  const pinia = createPinia();
  setActivePinia(pinia);
  const w = mount(comp, { props, global: { plugins: [pinia] } });
  mounted.push(w);
  return htmlOf(w);
}
function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const w = mount(JobsView, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  return { w, jobs: useJobsStore(), ui: useUiStore() };
}
const row = (r: Partial<JobRow> & { id: string }): JobRow => ({ job: {}, label: '', when: '—', whenTip: '', dur: '—', msg: '', ...r });
const out = (o: Partial<JobOut>): JobOut => ({ phase: 'ready', id: '1', title: '任务 1', job: { state: 'done' }, bits: '', msg: '', reasons: '', preview: '', lines: '', none: '', err: '', ...o });
const settle = async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); await nextTick(); };
/** 下半截里一块一块的内容：类名=文字 */
const blocks = (view: Element) => Array.from(view.children).map((c) => c.className.replace(/ /g, '.') + '=' + (c.textContent || '').replace(/\n/g, '↵')).join(' ; ');

// =====================================================================================================================
// 状态一格
// =====================================================================================================================
describe('任务的状态', () => {
  const st = (job: Data) => draw(JobStateCell, { job });

  it('在跑：转圈；排队：钟的图标；做完且退出码是 0 或没有：绿点加「完成」', () => {
    expect([st({ state: 'running' }), st({ state: 'queued' }), st({ state: 'done', exit_code: 0 }), st({ state: 'done' })].join(' | '))
      .toBe(`<span class="st"><span class="spin"></span>在跑</span> | <span class="st">${ICON('clock')}排队</span> | <span class="st"><span class="dot ok"></span>完成</span> | <span class="st"><span class="dot ok"></span>完成</span>`);
  });
  it('做完但退出码不是 0：红底「失败」，后面写退出码', () => {
    expect(st({ state: 'done', exit_code: 3 })).toBe(`<span class="st"><span class="st-pill bad">${ICON('x')}失败</span><span class="st-why">退出码 3</span></span>`);
  });
  it('没收下、没跑完：带一句说明的提示；已取消：没有图标也没有提示', () => {
    expect([st({ state: 'rejected' }), st({ state: 'cancelled' }), st({ state: 'lost' })].join(' | '))
      .toBe(`<span class="st" data-tip="发起的时候被拒绝了，没有执行"><span class="st-pill warn">${ICON('alert')}没收下</span></span> | <span class="st"><span class="st-pill off">已取消</span></span> | <span class="st" data-tip="没有留下结束记录，多半是面板程序中途重启了"><span class="st-pill bad">${ICON('x')}没跑完</span></span>`);
  });
  it('不认识的状态原样写出来（当文字，不当标签）；没有状态写「—」', () => {
    expect([st({ state: 'half<b>way' }), st({})].join(' | ')).toBe('half&lt;b&gt;way | —');
  });
});

// =====================================================================================================================
// 自检结论、升级结果
// =====================================================================================================================
describe('自检的结论', () => {
  const doc = (doctor: Data) => draw(DoctorReport, { doctor });

  it('不能启动：红色的一句话写几项要处理；每一项列查的是什么、结果、下一步、配置项，没有的不列；最后是几条说明', () => {
    expect(doc({ can_start: false, problems: [{ what: '数据库端口被占用', checked: '端口 8020', result: '被别的程序占着', next: '换一个端口', field: 'database.port' }, { what: '没有装运行库' }], notes: ['说明一', '说明 <二>'] }))
      .toBe(`<div class="doc"><div class="doc-head bad">${ICON('x')}现在不能启动：2 项要处理</div>`
        + '<div class="doc-item"><div class="doc-what">数据库端口被占用</div><div class="doc-kv"><span class="k">查的是</span><span>端口 8020</span><span class="k">结果</span><span>被别的程序占着</span><span class="k">下一步</span><span>换一个端口</span><span class="k">配置项</span><span>database.port</span></div></div>'
        + '<div class="doc-item"><div class="doc-what">没有装运行库</div></div>'
        + '<ul class="doc-notes"><li>说明一</li><li>说明 &lt;二&gt;</li></ul></div>');
  });
  it('能启动但有要留意的：黄色的一句话；什么问题都没有：绿色的一句话，下面什么都不列', () => {
    expect([doc({ can_start: true, problems: [{ what: '磁盘快满了', next: '清一清' }] }), doc({})].join(' | '))
      .toBe(`<div class="doc"><div class="doc-head warn">${ICON('alert')}可以启动；有 1 项要留意</div><div class="doc-item"><div class="doc-what">磁盘快满了</div><div class="doc-kv"><span class="k">下一步</span><span>清一清</span></div></div></div>`
        + ` | <div class="doc"><div class="doc-head ok">${ICON('check')}自检通过，可以启动</div></div>`);
  });
});

describe('升级任务的结果', () => {
  /** 结论那一句（颜色类、图标、文字）和下面的明细（名字=值） */
  function rep(upgrade: Data): string {
    const pinia = createPinia();
    setActivePinia(pinia);
    const w = mount(UpgradeReport, { props: { upgrade }, global: { plugins: [pinia] } });
    mounted.push(w);
    const head = w.find('.doc-head');
    const spans = w.findAll('.doc-kv > span').map((s) => s.text());
    const kv: string[] = [];
    for (let i = 0; i < spans.length; i += 2) kv.push(spans[i] + '=' + spans[i + 1]);
    return [head.classes().join('.'), head.find('use').attributes('href'), head.text(), kv.join('; ')].join(' / ');
  }

  it('成功：绿色的结论带代理的话；明细列应用编号、会话、密钥指纹、前后版本（版本号没有就用包名）、文件变更、停服耗时、保留的本地修改', () => {
    expect(rep({ outcome: 'ok', message: '已升到 1.4.0', id: 'app-1', session: 's-9', key_id: 'ab12', from: { version: '1.3.0', channel: 'stable' }, to: { name: 'pkg-140' }, files: { added: 2, replaced: 5 }, stopped_services: true, downtime_ms: 65000, kept_modified: ['a.toml', 'b.toml'] }))
      .toBe('doc-head.ok / #i-check / 升级成功：已升到 1.4.0 / 应用编号=app-1; 会话=s-9; 密钥指纹=ab12; 原版本=1.3.0 (stable); 目标版本=pkg-140 (—); 文件变更=新增 2 · 替换 5 · 删除 0; 停服耗时=1 分 5 秒; 保留本地修改=a.toml, b.toml');
  });
  it('无需变更：绿色；没有值的那几项不列，版本写「—」，没停服写「未停服」', () => {
    expect(rep({ outcome: 'nothing_to_do' })).toBe('doc-head.ok / #i-check / 无需变更 / 原版本=—; 目标版本=—; 文件变更=新增 0 · 替换 0 · 删除 0; 停服耗时=未停服');
  });
  it('已自动换回旧版：黄色；列失败步骤、回滚结果、冲突文件；停了服但没有耗时写「已停服」', () => {
    expect(rep({ outcome: 'rolled_back', failed_step: 'verify', rollback: { ok: true, message: '已换回 1.3.0' }, stopped_services: true, conflicts: ['x.dll', 'y.dll'] }))
      .toBe('doc-head.warn / #i-alert / 已自动换回旧版 / 原版本=—; 目标版本=—; 文件变更=新增 0 · 替换 0 · 删除 0; 停服耗时=已停服; 失败步骤=verify; 回滚结果=成功 · 已换回 1.3.0; 冲突文件=x.dll, y.dll');
  });
  it('失败、或者代理没说结果：红色的「升级失败」；回滚也没成照实写', () => {
    expect([rep({ outcome: 'failed', rollback: { ok: false } }), rep({})].join(' | '))
      .toBe('doc-head.bad / #i-x / 升级失败 / 原版本=—; 目标版本=—; 文件变更=新增 0 · 替换 0 · 删除 0; 停服耗时=未停服; 回滚结果=失败 ·'
        + ' | doc-head.bad / #i-x / 升级失败 / 原版本=—; 目标版本=—; 文件变更=新增 0 · 替换 0 · 删除 0; 停服耗时=未停服');
  });
  it('画出来的结构：结论一句，明细是一组「名字、值」', () => {
    expect(draw(UpgradeReport, { upgrade: { outcome: 'ok', id: 'app-1', from: { version: '1.3.0' }, stopped_services: false } }))
      .toBe(`<div class="doc"><div class="doc-head ok">${ICON('check')}升级成功</div><div class="doc-item"><div class="doc-kv"><span class="k">应用编号</span><span>app-1</span><span class="k">原版本</span><span>1.3.0 (—)</span><span class="k">目标版本</span><span>—</span><span class="k">文件变更</span><span>新增 0 · 替换 0 · 删除 0</span><span class="k">停服耗时</span><span>未停服</span></div></div></div>`);
  });
});

// =====================================================================================================================
// 任务记录页
// =====================================================================================================================
describe('任务记录页', () => {
  it('不在这一页时藏着；列表还没读到写「正在读取…」，读到是空的写「还没有任务记录」，读不到用红字写原因；都是占满六列的一行', async () => {
    const { w, jobs, ui } = open();
    const one = () => { const td = w.find('#jobs-body td'); return [w.findAll('#jobs-body tr').length, td.attributes('colspan'), td.classes().join('.'), td.text()].join(':'); };
    const sec = w.find('#view-jobs');
    const before = sec.classes().includes('hidden');
    ui.switchView('jobs');
    await nextTick();
    const loading = one();
    jobs.jobs = [];
    await nextTick();
    const none = one();
    jobs.jobsErr = '连不上 10.0.0.5';
    await nextTick();
    expect([before + ':' + sec.classes().join('.') + ':' + sec.attributes('aria-label'), w.findAll('thead th').map((t) => t.text() + (t.classes().includes('num') ? '#' : '')).join(), loading, none, one()].join(' | '))
      .toBe('true:panel-card:任务记录 | 编号,任务,状态,开始,用时#,结果 | 1:6:empty-cell:正在读取… | 1:6:empty-cell:还没有任务记录 | 1:6:empty-cell.bad:读不到任务记录：连不上 10.0.0.5');
  });

  it('一行任务：编号、任务名（是个按钮，带提示）、状态、开始时刻（完整时刻在提示里，没有就不带提示）、用时、结果；选中的那一行标出来', async () => {
    const { w, jobs } = open();
    jobs.jobs = [
      row({ id: '12', label: '自检', job: { id: 12, kind: 'doctor', state: 'done', exit_code: 0 }, when: '10:00', whenTip: '2026-11-25 10:00:00', dur: '8 秒', msg: '可以启动' }),
      row({ id: '11', label: '全部停止', job: { id: 11, kind: 'down', state: 'queued' } })
    ];
    jobs.selectedJobId = '11';
    await nextTick();
    expect(w.findAll('#jobs-body tr').map((tr) => htmlOf(tr)).join('\n')).toBe(
      '<tr class="pick" data-job="12"><td class="cell-mono">12</td><td><button type="button" class="link-btn" data-job="12" data-tip="看这个任务的结果和输出">自检</button></td><td><span class="st"><span class="dot ok"></span>完成</span></td><td class="cell-mono" data-tip="2026-11-25 10:00:00">10:00</td><td class="num">8 秒</td><td class="cell-wrap">可以启动</td></tr>\n'
      + `<tr class="pick selected" data-job="11"><td class="cell-mono">11</td><td><button type="button" class="link-btn" data-job="11" data-tip="看这个任务的结果和输出">全部停止</button></td><td><span class="st">${ICON('clock')}排队</span></td><td class="cell-mono">—</td><td class="num">—</td><td class="cell-wrap"></td></tr>`);
  });

  it('点一行：这一行马上标成选中，下半截先写「正在读取…」；读到以后标题带任务名，依次是状态那一行、代理的话、自检结论、输出，并从头看起', async () => {
    const { w, jobs } = open();
    let release!: () => void;
    route = (url) => {
      if (url === '/v1/jobs/12') return new Promise((r) => { release = () => r(json({ id: 12, kind: 'doctor', state: 'done', exit_code: 0, message: '可以启动', result: { doctor: { can_start: true } } })); });
      return json({ lines: ['第一行', '第二行'], next: 2 });
    };
    jobs.jobs = [row({ id: '12', label: '自检', job: { state: 'done' } }), row({ id: '11', label: '全部停止', job: { state: 'done' } })];
    await nextTick();
    const view = w.find('#job-out-view');
    await w.find('#jobs-body tr[data-job="12"]').trigger('click');
    const loading = [w.findAll('#jobs-body tr.selected').map((tr) => tr.attributes('data-job')).join(), w.find('#job-out-title').text(), innerOf(view)].join(':');
    (view.element as HTMLElement).scrollTop = 40;
    release();
    await settle();
    expect([loading, w.find('#job-out-title').text(), blocks(view.element), (view.element as HTMLElement).scrollTop, sent.join()].join(' | '))
      .toBe('12:任务 12:<div class="log-empty">正在读取…</div> | 任务 12 · 自检 | job-sum=完成 ; job-msg=可以启动 ; doc=自检通过，可以启动 ; job-lines=第一行↵第二行 | 0 | GET /v1/jobs/12,GET /v1/jobs/12/output?after=0&max=500');
  });

  it('正在拖选行里的字时点到这一行：不算点，不去读', async () => {
    const { w, jobs } = open();
    jobs.jobs = [row({ id: '12', label: '自检', job: { state: 'done' } })];
    await nextTick();
    vi.stubGlobal('getSelection', () => ({ toString: () => ' 自检 ' }));
    await w.find('#jobs-body tr').trigger('click');
    expect([jobs.selectedJobId, sent.length, w.find('#job-out-title').text()].join()).toBe(',0,输出');
  });

  it('下半截：还没点过任务时只有一句提示；读不到用红字写读不到哪一条、为什么', async () => {
    const { w, jobs } = open();
    const view = w.find('#job-out-view');
    const first = [w.find('#job-out-title').text(), innerOf(view), view.attributes('tabindex'), view.classes().join('.')].join(':');
    jobs.jobOut = out({ phase: 'error', id: '9', title: '任务 9', err: '没有这条任务' });
    await nextTick();
    expect([first, w.find('#job-out-title').text(), innerOf(view)].join(' | ')).toBe('输出:点一条任务，在这里看它的输出:0:log-scroll | 任务 9 | <div class="log-empty bad">读不到任务 9：没有这条任务</div>');
  });

  it('下半截读到以后：状态和起止那一行总在；代理的话、没收下的原因、升级结果、预览、输出有才列；什么输出都没有时写一句', async () => {
    const { w, jobs } = open();
    const view = w.find('#job-out-view');
    const kids = () => blocks(view.element);
    jobs.jobOut = out({ job: { state: 'rejected' }, bits: '来自 web-dashboard', msg: '后端正忙', reasons: '没收下的原因：后端在写库', none: '这个任务没有输出。' });
    await nextTick();
    const rejected = kids() + ' # ' + innerOf(view.find('.job-sum'));
    jobs.jobOut = out({ job: { state: 'done', exit_code: 0, result: { upgrade: { outcome: 'nothing_to_do' } } }, preview: '{\n  "a": 1\n}', lines: '一\n二' });
    await nextTick();
    expect([rejected, kids().replace(/doc=[^;]*?(?= ;)/, 'doc=…')].join(' | '))
      .toBe(`job-sum=没收下来自 web-dashboard ; job-msg=后端正忙 ; job-msg=没收下的原因：后端在写库 ; job-none=这个任务没有输出。 # <span class="st" data-tip="发起的时候被拒绝了，没有执行"><span class="st-pill warn">${ICON('alert')}没收下</span></span><span>来自 web-dashboard</span>`
        + ' | job-sum=完成 ; doc=… ; job-lines={↵  "a": 1↵} ; job-lines=一↵二');
  });

  it('点刷新：重读任务列表，编号大的在前', async () => {
    const { w } = open();
    route = () => json({ jobs: [{ id: 3, kind: 'up', state: 'done', exit_code: 0 }, { id: 5, kind: 'down', state: 'running' }] });
    const btn = w.find('.card-tools button');
    await btn.trigger('click');
    await settle();
    expect([btn.attributes('aria-label'), btn.attributes('data-tip'), btn.classes().join('.'), btn.find('use').attributes('href'), sent.join(), w.findAll('#jobs-body tr').map((tr) => tr.attributes('data-job') + '=' + tr.find('.link-btn').text() + '/' + tr.find('.st').text()).join()].join(' | '))
      .toBe('刷新任务列表 | 刷新任务列表 | btn-sm.ghost.icon-only | #i-restart | GET /v1/jobs | 5=全部停止/在跑,3=一键启动/完成');
  });
});
