// 数据管理页的组件用例（ADR-109）。编辑器换成假的：happy-dom 里 CodeMirror 量不了布局，编辑器本身在真浏览器走查里验。
// 看的是：表清单分组与置顶、点表看记录、记录 ID 可点开抽屉、只读与写模式下页面上多了什么、查询结果卡片、
// 语法错误标在编辑器里、写确认框列出语句。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import DbWriteModal from '../../src/modals/DbWriteModal.vue';
import { useDataStore } from '../../src/stores/dataStore';
import { useUiStore } from '../../src/stores/uiStore';
import DataView from '../../src/views/data/DataView.vue';

interface FakeEditor { doc: string; marked: number | null; sel: string; opts: { onRun?: (t: string, s: boolean) => void; onChange?: (d: string) => void } }
const fake = vi.hoisted(() => ({ editors: [] as FakeEditor[] }));
vi.mock('../../src/views/data/sqlEditor', () => ({
  createSqlEditor: (parent: HTMLElement, opts: FakeEditor['opts'] & { doc: string }) => {
    const ed: FakeEditor = { doc: opts.doc, marked: null, sel: '', opts };
    fake.editors.push(ed);
    parent.setAttribute('data-fake-editor', String(fake.editors.length));
    return {
      getDoc: () => ed.doc,
      setDoc: (d: string) => { ed.doc = d; },
      getSelection: () => ed.sel,
      focus: () => undefined,
      markError: (at: number | null) => { ed.marked = at; },
      setReadOnly: () => undefined,
      destroy: () => undefined
    };
  }
}));

type Data = Record<string, unknown>;
const json = (body: unknown) => ({ status: 200, ok: true, text: async () => JSON.stringify(body) });
const rec = (q: string) => ({ $surreal: 'record', q, v: q });
let answer: (url: string) => unknown;
let mounted: VueWrapper[] = [];

function defaultAnswer(url: string): unknown {
  if (url.includes('/v1/db/info')) return json({ state: 'ok', reason: '', version: 'surrealdb-2.1.4', ns: '1516', db: 'AMS', viewer_ready: true, write_allowed: true, tables: 3 });
  if (url.includes('/v1/db/tables')) {
    return json({ state: 'ok', reason: '', tables: [{ name: 'pe', kind: 'normal', define: 'DEFINE TABLE pe' }, { name: 'pe_owner', kind: 'relation', define: '' }, { name: 'USER', kind: 'normal', define: '' }] });
  }
  if (url.includes('/v1/db/table?')) return json({ state: 'ok', reason: '', name: 'pe', fields: [], indexes: [] });
  if (url.includes('/v1/db/records')) {
    return json({ state: 'ok', reason: '', table: 'pe', start: 0, limit: 50, has_more: false, sorted: false, rows: [{ id: rec('pe:1'), owner: rec('pe:0'), noun: 'SITE', tags: ['a', 'b'] }], time: '1ms' });
  }
  if (url.includes('/v1/db/count')) return json({ state: 'ok', reason: '', table: 'pe', count: 1 });
  if (url.includes('/v1/db/record?')) return json({ state: 'ok', reason: '', id: 'pe:0', record: { id: rec('pe:0'), name: '/SITE', modified: { $surreal: 'datetime', q: 'd"2026-11-26T06:17:13Z"', v: '2026-11-26T06:17:13Z' } } });
  return json({});
}

beforeEach(() => {
  localStorage.clear();
  fake.editors.length = 0;
  answer = defaultAnswer;
  vi.stubGlobal('fetch', async (url: string) => answer(url));
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

const settle = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); await nextTick(); };

async function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore();
  ui.curView = 'data';
  const w = mount(DataView, { attachTo: document.body, global: { plugins: [pinia] } });
  const m = mount(DbWriteModal, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w, m);
  const data = useDataStore();
  data.enter();
  await settle();
  const $ = (sel: string) => document.querySelector(sel) as HTMLElement | null;
  const text = (sel: string) => ($(sel)?.textContent || '').replace(/\s+/g, ' ').trim();
  return { w, m, ui, data, $, text };
}

describe('表浏览', () => {
  it('表清单按种类分组，置顶的单独一组；点表名看记录，记录 ID 可点，数组只说几项', async () => {
    const { w, data, text } = await open();
    const groups = () => w.findAll('.db-group-title').map((g) => g.text().replace(/\d+$/, ''));
    expect(groups()).toEqual(['普通表', '关系表']);
    expect(text('#db-summary')).toBe('surrealdb-2.1.4 · 1516 / AMS · 3 张表');
    await w.findAll('.db-pin')[1].trigger('click');
    expect(groups(), '置顶 USER').toEqual(['置顶', '普通表', '关系表']);

    await w.findAll('.db-table-item').find((b) => b.text() === 'pe')!.trigger('click');
    await settle();
    expect(data.active).toBe('pe');
    expect(w.findAll('.db-table th').map((t) => t.text())).toEqual(['id', 'noun', 'owner', 'tags']);
    expect(w.findAll('.db-table tbody tr')[0].findAll('td').map((t) => t.text())).toEqual(['pe:1', 'SITE', 'pe:0', '[2 项]']);
    expect(text('#db-count')).toBe('共 1 条');

    await w.findAll('.db-table .db-link')[1].trigger('click');
    await settle();
    expect([data.drawer.open, text('#db-drawer-title')]).toEqual([true, 'pe:0']);
    expect(text('#db-drawer .db-code')).toBe('{ id: pe:0, name: "/SITE", modified: d"2026-11-26T06:17:13Z" }');
    expect(w.find('#btn-db-edit').exists(), '只读时没有编辑').toBe(false);
  });

  it('数据库用不了时顶上说清；只读时右上是「只读」和「写模式…」，代理关了写模式就置灰', async () => {
    answer = (url) => (url.includes('/v1/db/info') ? json({ state: 'not_configured', reason: '后端配置还没有生成', version: '', ns: '', db: '', viewer_ready: false, write_allowed: false, tables: 0 }) : defaultAnswer(url));
    const { w, text } = await open();
    expect(text('#db-problem')).toBe('站点还没配置好数据库：后端配置还没有生成');
    expect(w.find('#btn-db-write-enter').attributes('aria-disabled')).toBe('true');
    expect(w.find('#db-write-banner').exists()).toBe(false);
  });

  it('写模式：红色横幅写明目标，记录表多新建和多选删除，抽屉多编辑和删除，执行按钮换成「以 root 执行」', async () => {
    const { w, data, text } = await open();
    data.openTable('pe');
    data.writeMode = true;
    await settle();
    expect(text('#db-write-banner')).toContain('写模式 · root');
    expect(text('#db-write-banner')).toContain('1516 / AMS');
    expect([w.find('#btn-db-new').exists(), w.find('#btn-db-delete').attributes('disabled')]).toEqual([true, '']);
    await w.find('.db-table tbody input[type=checkbox]').setValue(true);
    expect([data.selected, text('#btn-db-delete')]).toEqual([['pe:1'], '删除所选（1）…']);
    await data.openRecord('pe:0');
    await settle();
    expect([w.find('#btn-db-edit').exists(), w.find('#btn-db-delete-one').exists()]).toEqual([true, true]);
    expect([text('#btn-db-run'), w.find('#btn-db-run').classes()]).toEqual(['以 root 执行…Ctrl+Enter', ['danger-solid']]);
  });
});

describe('查询', () => {
  it('编辑器里的字进当前标签页；Ctrl+Enter 执行，结果按语句一条一卡，只读下没生效的写语句标出来', async () => {
    const { w, data } = await open();
    data.section = 'query';
    await settle();
    const ed = fake.editors[fake.editors.length - 1];
    ed.opts.onChange && ed.opts.onChange('SELECT * FROM pe LIMIT 1; DELETE pe:1;');
    expect(data.currentTab.sql).toBe('SELECT * FROM pe LIMIT 1; DELETE pe:1;');
    answer = (url) => (url.includes('/v1/db/query') ? json({
      state: 'ok', reason: '', mode: 'read', truncated: true, error_line: null, error_column: null, elapsed_ms: 4,
      statements: [
        { status: 'OK', time: '2ms', result: [{ id: rec('pe:1'), noun: 'SITE' }], rows: 23780, truncated: true },
        { status: 'OK', time: '1ms', result: [], rows: 0, truncated: false }
      ]
    }) : defaultAnswer(url));
    ed.opts.onRun && ed.opts.onRun('SELECT * FROM pe LIMIT 1; DELETE pe:1;', false);
    await settle();
    const cards = w.findAll('.db-result');
    expect(cards.length).toBe(2);
    expect(cards[0].find('.db-stmt').text()).toBe('SELECT * FROM pe LIMIT 1');
    expect(cards[0].text()).toContain('已截断：只给了前 1 行');
    expect(cards[0].find('.db-table').exists(), '对象数组缺省用表格看').toBe(true);
    expect(cards[1].text()).toContain('只读，没有生效');
    await cards[0].findAll('.seg-btn').find((b) => b.text() === 'JSON')!.trigger('click');
    expect(cards[0].find('.db-code').text()).toBe('[\n  {\n    "id": "pe:1",\n    "noun": "SITE"\n  }\n]');
  });

  it('语法错误：原样显示库的报错和行列，编辑器里标出位置', async () => {
    const { w, data } = await open();
    data.section = 'query';
    data.setSql('RETURN 1;\nSELEC nope;');
    await settle();
    answer = (url) => (url.includes('/v1/db/query') ? json({ state: 'parse_error', reason: 'Parse error: Unexpected token\n --> [2:1]', mode: 'read', statements: [], truncated: false, error_line: 2, error_column: 1, elapsed_ms: 2 }) : defaultAnswer(url));
    await w.find('#btn-db-run').trigger('click');
    await settle();
    expect(w.find('#db-result-error').text()).toContain('语法错误：整段一条都没有执行（第 2 行第 1 列）');
    expect(fake.editors[fake.editors.length - 1].marked).toBe(10);
  });

  it('写确认框列出目标和全部语句，点「以 root 执行」才发', async () => {
    const { data, ui } = await open();
    const sent: string[] = [];
    answer = (url) => { sent.push(url); return url.includes('/v1/db/write') ? json({ state: 'ok', reason: '', mode: 'write', statements: [], truncated: false, error_line: null, error_column: null, elapsed_ms: 1 }) : defaultAnswer(url); };
    data.writeMode = true;
    const p = data.executeWrite('DELETE pe:1; DELETE pe:2;', '有人改过');
    await settle();
    expect(ui.isModalOpen('db-write-modal')).toBe(true);
    const modal = document.querySelector('#db-write-modal') as HTMLElement;
    expect(Array.from(modal.querySelectorAll('.db-ask-list .db-code')).map((e) => e.textContent)).toEqual(['DELETE pe:1', 'DELETE pe:2']);
    expect(modal.textContent).toContain('有人改过');
    expect(sent.some((u) => u.includes('/v1/db/write'))).toBe(false);
    (modal.querySelector('#db-write-ok') as HTMLElement).click();
    await p;
    expect(sent.some((u) => u.includes('/v1/db/write'))).toBe(true);
  });
});
