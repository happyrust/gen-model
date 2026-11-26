// 项目管理页的组件用例（ADR-108）：状态表一库一行、摘要与说明、点一行选库、按类型筛、搜索、翻页、展开属性、
// 元素明细要登录时页内给「登录」、「重新初始化全部必备数据…」的置灰；页签：点「项目管理」才读，不在这一页不发 /v1/project*。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import { projTime } from '../../src/stores/projectModel';
import { useProjectStore } from '../../src/stores/projectStore';
import { useUiStore } from '../../src/stores/uiStore';
import ProjectView from '../../src/views/project/ProjectView.vue';

type Data = Record<string, any>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: string[];
let answer: (url: string) => unknown;
let mounted: VueWrapper[] = [];

const FINISHED = '2026-11-26T03:31:02Z';
const lib = (dbnum: number, db_type: string, more?: Data): Data => ({
  dbnum, db_type, project: 'AvevaMarineSample', file_name: 'ams' + dbnum, file_path: 'D:/E3D/ams000/ams' + dbnum,
  file_latest_sesno: 10, applied_sesno: 10, initialized: true, write_state: { status: 'finished', finished_at: FINISHED },
  queue: [], excluded: false, elements: 5, nouns: [], ...more
});
const meta = (more?: Data): Data => ({
  schema: 1, state: 'ok', reason: '', project: 'AvevaMarineSample', mdb: '/ALL', data_face: 'ingest', queue_paused: false, warnings: [],
  libraries: [
    lib(8191, 'SYST', { elements: 47, nouns: [{ noun: 'USER', rows: 2 }, { noun: 'DB', rows: 3 }] }),
    lib(8190, 'COMM', { project: 'LIBPROJ', queue: [{ state: 'queued', intent: 'reinitialize', reinit_trigger: 'manual', start_sesno: 1 }] }),
    lib(9, 'SYST', { excluded: true, initialized: false, applied_sesno: 0, elements: null, write_state: null })
  ],
  ...more
});
const elems = (more?: Data): Data => ({
  schema: 1, state: 'ok', reason: '', start: 0, limit: 50, total: 120, redacted: ['PASS'], truncated: [],
  items: [
    { refno: '8191_11', name: '/ALICE', noun: 'USER', sesno: 1500, owner: '8191_1', attributes: { TEAM: ['8191_3'], DESC: '管道设计', NAME: '/ALICE', TYPE: 'USER' } },
    { refno: '8191_12', name: null, noun: 'USER', sesno: null, owner: null, attributes: {} }
  ],
  ...more
});
function defaultAnswer(url: string): unknown {
  if (url.includes('/v1/project/elements')) return json(elems());
  if (url.includes('/v1/project')) return json(meta());
  if (url.includes('/v1/jobs')) return json({ job_id: 9 });
  return new Promise(() => {});
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = defaultAnswer;
  vi.stubGlobal('fetch', async (url: string, o?: RequestInit) => { sent.push(String((o && o.method) || 'GET') + ' ' + decodeURIComponent(url)); return answer(url); });
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

const settle = async () => { await new Promise((r) => setTimeout(r, 0)); await nextTick(); };
const cells = (tr: { findAll: (s: string) => { text: () => string }[] }) => tr.findAll('td').map((td) => td.text().replace(/\s+/g, ' ').trim());

async function open(load = true) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  ui.curView = 'project';
  const project = useProjectStore();
  const w = mount(ProjectView, { global: { plugins: [pinia] } });
  mounted.push(w);
  if (load) {
    project.enter();
    await settle();
  }
  const rows = () => w.findAll('#project-libs-body tr');
  const projectGets = () => sent.filter((s) => s.startsWith('GET /v1/project'));
  return { w, ui, project, rows, projectGets };
}

describe('状态表', () => {
  it('一库一行：库号、类型、文件（别的工程注一句）、会话、水位、状态、元素、最后写入（本机时间）；被排除的没有「重新初始化…」', async () => {
    const { w, rows } = await open();
    expect(rows().map((r) => cells(r).join('|'))).toEqual([
      `8191|SYST|ams8191|10|10|已入库|47|${projTime(FINISHED)}|重新初始化…`,
      `8190|COMM|ams8190（LIBPROJ）|10|10|排队等重新初始化|5|${projTime(FINISHED)}|重新初始化…`,
      '9|SYST|ams9|10|0|不在本期范围|—|—|'
    ]);
    expect(rows().map((r) => r.find('.chip').classes().join(' ')).join(',')).toBe('chip ok,chip accent,chip');
    expect([rows()[0].classes().includes('selected'), rows()[0].find('td[data-tip]').attributes('data-tip')].join('|')).toBe('true|D:/E3D/ams000/ams8191');
    expect(w.find('#project-summary').text()).toBe('AvevaMarineSample · /ALL · 3 个必备数据库 · 1 个已入库');
  });

  it('说明条：暂停中、后端告警；读不到时写原因并给「重试」，点了重读', async () => {
    answer = (url) => (url.includes('/elements') ? json(elems()) : json(meta({ queue_paused: true, warnings: ['COMM 8190：元素数没数出来'] })));
    const { w, project, projectGets } = await open();
    const notes = () => w.findAll('#project-notes .rooms-note').map((n) => n.classes().join(' ') + ':' + n.text());
    expect(notes()).toEqual([
      'rooms-note:增量同步暂停中：从没入过库的必备数据和人工点的重新初始化照样执行，已入库的库的增量等打开增量同步',
      'rooms-note warn:COMM 8190：元素数没数出来'
    ]);
    answer = () => json({ state: 'backend_down', reason: '' });
    await project.loadProject();
    await nextTick();
    const n = projectGets().length;
    await w.find('#project-notes .link-btn').trigger('click');
    await settle();
    expect([notes().join(), w.find('#project-browse').classes().includes('hidden'), projectGets().length - n].join(' / '))
      .toBe('rooms-note bad:后端没在跑：先一键启动 重试 / true / 1');
  });

  it('「重新初始化全部必备数据…」：没读到时置灰并说原因、点了不问；读到以后点了弹确认框（不含被排除的）', async () => {
    const { w, ui, project } = await open(false);
    const btn = () => w.find('#project-reinit-all');
    const off = [btn().attributes('aria-disabled'), btn().attributes('data-tip')].join('|');
    await btn().trigger('click');
    const asked = ui.isModalOpen('confirm-modal');
    project.enter();
    await settle();
    const on = String(btn().attributes('aria-disabled'));
    await btn().trigger('click');
    const title = ui.confirmBox.title;
    ui.settleConfirm(false);
    expect([off, asked, on, title].join(' / ')).toBe('true|还没读到必备数据状态 / false / undefined / 重新初始化全部 2 个必备数据库？');
  });
});

describe('选库与库里的数据', () => {
  it('点一行选库：高亮换过去，下面的标题和元素换成那个库；点行里的「重新初始化…」不选库、只弹确认框', async () => {
    const { w, ui, rows, projectGets } = await open();
    await rows()[1].trigger('click');
    await settle();
    const picked = [rows().map((r) => r.classes().includes('selected')).join(), w.find('#project-browse-title').text(), projectGets().pop()].join(' | ');
    await rows()[0].find('.col-act button').trigger('click');
    const after = [rows()[1].classes().includes('selected'), ui.confirmBox.title, ui.confirmBox.danger].join(' | ');
    ui.settleConfirm(false);
    expect(picked + ' / ' + after).toBe('false,true,false | COMM 8190 库里的数据 | GET /v1/project/elements?dbnum=8190&limit=50 / true | 重新初始化 SYST 8191？ | true');
  });

  it('按类型的片（行多的在前）、搜索回车、下一页，都重读元素页', async () => {
    const { w, projectGets } = await open();
    const chips = () => w.findAll('#project-nouns .chip');
    const labels = chips().map((c) => c.text().replace(/\s+/g, ' ')).join(',');
    await chips()[2].trigger('click');
    await settle();
    const accent = chips().map((c) => c.classes().includes('accent')).join();
    const input = w.find('#project-filter');
    await input.setValue('ALICE');
    await input.trigger('keydown', { key: 'Enter' });
    await settle();
    const pager = [w.find('#project-pager .card-note').text(), ...w.findAll('#project-pager button').map((b) => b.attributes('disabled') !== undefined)].join('|');
    await w.findAll('#project-pager button')[1].trigger('click');
    await settle();
    expect([labels, accent, pager, projectGets().slice(2).join(' ; ')].join(' / ')).toBe(
      '全部 47,DB 3,USER 2 / false,false,true / 第 1–2 条，共 120 条|true|false / '
      + 'GET /v1/project/elements?dbnum=8191&noun=USER&limit=50 ; GET /v1/project/elements?dbnum=8191&noun=USER&q=ALICE&limit=50 ; GET /v1/project/elements?dbnum=8191&noun=USER&q=ALICE&start=50&limit=50'
    );
  });

  it('点元素行展开全部属性（名称、类型、父在前），点「收起」收起；空名字与空父写「—」；隐去的属性有一句', async () => {
    const { w } = await open();
    const elemRows = () => w.findAll('#project-elems-body tr');
    const second = cells(elemRows()[1]).join('|');
    await elemRows()[0].trigger('click');
    const detail = w.find('#project-detail');
    const shown = [detail.classes().includes('hidden'), detail.find('.proj-detail-head span').text(), w.findAll('#project-detail tbody tr').map((r) => cells(r).join('=')).join(' ')].join(' | ');
    await w.find('#project-detail .proj-detail-head button').trigger('click');
    expect([second, w.find('#project-elem-notes').text(), shown, w.find('#project-detail').classes().includes('hidden')].join(' / ')).toBe(
      '—|USER|8191_12|—|— / 已隐去 PASS（口令一类的属性不出服务器） / false | /ALICE · USER · 8191_11 | NAME=/ALICE TYPE=USER DESC=管道设计 TEAM=8191_3 / true'
    );
  });

  it('元素明细要登录：页内说一句、点「登录」才打开账号登录框；状态表照常', async () => {
    answer = (url) => (url.includes('/elements') ? json({ error: 'unauthorized' }, 401) : defaultAnswer(url));
    const { w, ui, rows } = await open();
    const before = ui.tokenOpenSeq;
    const note = w.find('#project-elem-notes .rooms-note');
    const said = [note.classes().join(' '), note.text(), w.find('#project-elems-body').text()].join(' | ');
    await note.find('.link-btn').trigger('click');
    expect([said, before, ui.tokenOpenSeq, rows().length].join(' / ')).toBe('rooms-note warn | 元素明细要登录才能看（SYST 里有账户信息） 登录 | — / 0 / 1 / 3');
  });
});

describe('页签', () => {
  it('「项目管理」排在「房间」后；点它才读，点别的页签不发 /v1/project*；每次进页都读一遍', async () => {
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const project = useProjectStore();
    // 和 boot.ts 一样登记进页取数
    ui.onEnterView('project', project.enter);
    const top = mount(TopHeader, { global: { plugins: [pinia] } });
    const view = mount(ProjectView, { global: { plugins: [pinia] } });
    mounted.push(top, view);
    const tabs = top.findAll('#view-tabs .seg-btn').map((t) => t.attributes('data-view'));
    const order = tabs.slice(tabs.indexOf('rooms'), tabs.indexOf('rooms') + 2).join(',');
    for (const v of ['overview', 'queue', 'rooms', 'data', 'config', 'jobs']) await top.find(`[data-view=${v}]`).trigger('click');
    await settle();
    const away = sent.filter((s) => s.includes('/v1/project')).length + '|' + view.find('#view-project').classes().includes('hidden');
    await top.find('[data-view=project]').trigger('click');
    await settle();
    const entered = sent.filter((s) => s.includes('/v1/project')).join(' ; ') + '|' + view.find('#view-project').classes().includes('hidden');
    await top.find('[data-view=jobs]').trigger('click');
    await top.find('[data-view=project]').trigger('click');
    await settle();
    expect([order, away, entered, sent.filter((s) => s === 'GET /v1/project').length].join(' / '))
      .toBe('rooms,project / 0|true / GET /v1/project ; GET /v1/project/elements?dbnum=8191&limit=50|false / 2');
  });

  it('boot.ts 登记了这一页：进页取数、切换目标时清空、切完正看着就重读', () => {
    const src = fs.readFileSync(path.join(__dirname, '..', '..', 'src', 'stores', 'boot.ts'), 'utf8');
    expect([
      src.includes("ui.onEnterView('project', project.enter)"),
      src.includes('fleet.onTargetSwitch({ resetForTarget: project.resetForTarget })'),
      src.includes('fleet.onTargetSwitch({ afterSwitch: project.afterSwitch })')
    ].join()).toBe('true,true,true');
  });
});
