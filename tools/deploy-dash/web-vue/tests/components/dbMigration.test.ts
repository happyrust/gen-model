import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import DbWriteModal from '../../src/modals/DbWriteModal.vue';
import { useDataStore } from '../../src/stores/dataStore';
import { useDbMigrationStore } from '../../src/stores/dbMigrationStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';
import DbMigrationPane from '../../src/views/data/DbMigrationPane.vue';
import JobStateCell from '../../src/views/jobs/JobStateCell.vue';

const side = { kind: 'normal', count: 3, schemafull: false };
const base = { category: 'existing', source: side, target: side, eligible: true, selected: true, fields: [], indexes: [], reason: '结构一致' };
const plan = { plan: 'plan-id', tables: [
  { ...base, name: 'review' },
  { ...base, name: 'history', category: 'create', target: null, reason: '自动创建普通无约束表' },
  { ...base, name: 'parse_error', selected: false, reason: '影响健康状态' },
  { ...base, name: 'pe', category: 'protected', source: { ...side, count: null }, eligible: false, selected: false, reason: 'E3D' }
] };
const connection = { session: 'session-id', source: 'test-source', target: 'test-target', writable: true, idle_seconds: 900 };
const job = { kind: 'db_migration', id: 42, state: 'running', migration: { tables: [
  { name: 'review', state: 'running', replaced: 2, skipped: 0, inserted: 3, total: null }
] } };
const json = (body: unknown, status = 200) => ({ status, ok: status < 400, text: async () => JSON.stringify(body) });
const settle = async () => { for (let i = 0; i < 24; i++) await Promise.resolve(); await nextTick(); };
let answer: (path: string) => unknown;
const sent: { url: string; request: RequestInit }[] = [];
const bodies = (suffix: string) => sent.filter(s => s.url.endsWith('/' + suffix)).map(s => JSON.parse(String(s.request.body)));
const wrappers: VueWrapper[] = [];
function normal(path: string) {
  if (path.endsWith('/info')) return json({ state: 'ok', ns: 'test', db: 'destination', write_allowed: true });
  if (path.endsWith('/connect')) return json(connection);
  if (path.endsWith('/compare')) return json(plan);
  if (path.endsWith('/preflight')) return json({ preflight: 'check', files: 3, reuse: 1, bytes: 100, blocked: [] });
  if (path.endsWith('/start')) return json({ job_id: job.id, job }, 202);
  if (path.endsWith('/jobs/42')) return json(job);
  return json({});
}
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  sent.length = 0;
  answer = normal;
  vi.stubGlobal('fetch', (url: string, request: RequestInit) => {
    sent.push({ url, request });
    return Promise.resolve(answer(url));
  });
});
afterEach(() => {
  for (const w of wrappers.splice(0)) w.unmount();
  useDbMigrationStore().resetForTarget();
  useDataStore().exitWriteMode();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function open(mock = true) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore(), fleet = useFleetStore(), data = useDataStore(), m = useDbMigrationStore();
  fleet.agentInfo = { schema: 1, caps: ['db.migration.v2'], mock };
  fleet.token = crypto.randomUUID();
  fleet.curSite = 'red';
  fleet.onTargetSwitch({ beforeSwitch: m.resetForTarget, resetForTarget: data.resetForTarget });
  await data.loadInfo();
  const options = { attachTo: document.body, global: { plugins: [pinia] } };
  const pane = mount(DbMigrationPane, options), modal = mount(DbWriteModal, options);
  wrappers.push(pane, modal);
  const button = (label: string) => pane.findAll('button').find(b => b.text() === label)!;
  async function connect() {
    await pane.get('form').trigger('submit');
    await settle();
  }
  async function write() {
    const asked = data.enterWriteMode();
    ui.settleConfirm(true);
    await asked;
  }
  return { ui, fleet, data, m, pane, modal, button, connect, write };
}

describe('数据迁移', () => {
  it('只向当前站点发送一次源口令，表单立即清空，比较结果沿用服务器默认与禁用规则', async () => {
    const { pane, m, fleet, button } = await open(false);
    const secret = crypto.randomUUID();
    const fields = { host: 'source', port: '1234', ns: 'test', db: 'src', user: 'reader', password: secret };
    for (const [name, value] of Object.entries(fields)) await pane.get('[name=' + name + ']').setValue(value);
    const password = pane.get('input[type=password]').element as HTMLInputElement;
    const submitting = pane.get('form').trigger('submit');
    expect(password.value).toBe('');
    await submitting;
    await settle();
    expect(bodies('connect')).toEqual([{ ...fields, port: 1234 }]);
    expect(bodies('compare')).toEqual([{ session: connection.session }]);
    expect(sent.every(s => s.url.startsWith('/v1/sites/red/db/') && new Headers(s.request.headers).get('authorization') === 'Bearer ' + fleet.token)).toBe(true);
    expect(JSON.stringify([localStorage, sessionStorage, m.$state])).not.toContain(secret);
    expect(m.selected.map(t => t.name)).toEqual(['review', 'history']);
    expect(pane.text()).toContain('未知');
    expect(pane.get('[aria-label="迁移 pe"]').attributes('disabled')).toBeDefined();
    await pane.get('[aria-label="筛选迁移表"]').setValue('protected');
    expect(pane.findAll('tbody tr')).toHaveLength(1);
    await pane.get('[aria-label="筛选迁移表"]').setValue('all');
    await pane.get('[aria-label="搜索迁移表"]').setValue('REVIEW');
    expect(pane.findAll('tbody tr')).toHaveLength(1);
    await button('清空选择').trigger('click');
    expect(m.selected).toHaveLength(0);
    await button('恢复默认').trigger('click');
    expect(m.selected).toHaveLength(2);
  });

  it('写模式与二次确认均生效，提交逐表策略，支持取消和查看部分完成', async () => {
    const { m, pane, data, modal, connect, write, button } = await open();
    await connect();
    expect(bodies('connect')).toEqual([{}]);
    await m.start();
    expect(bodies('start')).toHaveLength(0);
    await write();
    await pane.get('[aria-label="迁移 parse_error"]').setValue(true);
    expect(button('开始迁移…').attributes('disabled')).toBeDefined();
    await pane.get('[aria-label="review 处理方式"]').setValue('clear_import');
    await pane.get('[aria-label="parse_error 处理方式"]').setValue('clear_import');
    await button('开始迁移…').trigger('click'); await settle();
    expect(data.ask.warn).toContain('健康状态');
    expect(data.ask.warn).toContain('目标独有记录');
    expect(data.ask.statements).toHaveLength(3);
    await modal.get('#db-write-cancel').trigger('click');
    await settle();
    expect(data.ask.warn).toBe('');
    expect(bodies('start')).toHaveLength(0);
    await button('开始迁移…').trigger('click'); await settle();
    expect(modal.get('#db-write-ok').attributes('disabled')).toBeDefined();
    expect(data.ask.warn).toContain('校审附件 3 个');
    await modal.get('#db-migration-backup').setValue(true);
    await modal.get('#db-write-ok').trigger('click');
    await settle();
    expect(bodies('start')).toEqual([{ session: connection.session, plan: plan.plan, confirm: true, backup_and_paused: true, preflight: 'check', tables: [
      { name: 'review', action: 'clear_import' }, { name: 'history', action: 'create_import' }, { name: 'parse_error', action: 'clear_import' }
    ] }]);
    expect(m.plan).toBe('');
    expect(pane.get('[aria-label="逐表迁移结果"]').text()).toContain('迁移中');
    await button('取消剩余批次').trigger('click');
    expect(bodies('jobs/42/cancel')).toEqual([{}]);
    const done = { ...job, state: 'done', exit_code: 7, message: '数据迁移部分完成' };
    answer = url => url.endsWith('/jobs/42') ? json(done) : normal(url);
    await m.progress(42);
    await settle();
    expect(m.active).toBe(false);
    expect(pane.text()).toContain('数据迁移部分完成');
    const cell = mount(JobStateCell, { props: { job: done } });
    wrappers.push(cell);
    expect(cell.text()).toContain('部分完成');
  });

  it('附件预检失败不弹确认、不写库，已有表可批量跳过', async () => {
    const { m, data, connect, write } = await open();
    await connect(); await write();
    m.existing(false);
    answer = url => url.endsWith('/preflight') ? json({ blocked: ['missing.pdf'] }) : normal(url);
    await m.start();
    expect(m.error).toContain('missing.pdf');
    expect(data.ask.migration).toBe(false);
    expect(bodies('preflight')[0].tables[0].action).toBe('skip');
    expect(bodies('start')).toHaveLength(0);
  });

  it('切换站点会向旧目标断开，并清除确认、计划、结果和写状态', async () => {
    const { m, fleet, data, connect, write } = await open();
    await connect();
    await write();
    m.existing(false);
    const pending = m.start(); await settle();
    expect(data.ask.migration).toBe(true);
    fleet.switchTarget('', undefined, 'blue');
    await pending;
    expect(sent.some(s => s.url === '/v1/sites/red/db/migration/disconnect')).toBe(true);
    expect(bodies('start')).toHaveLength(0);
    expect([m.job, m.connection, m.rows, m.busy, data.ask.warn, data.writeMode]).toEqual([null, null, [], '', '', false]);
  });

  it('只读站点只允许比对，过期会话必须重新连接', async () => {
    const { m, pane, connect, write } = await open();
    answer = url => url.endsWith('/connect') ? json({ ...connection, writable: false }) : normal(url);
    await connect();
    await write();
    expect(pane.text()).toContain('只允许比对');
    await m.start();
    expect(bodies('start')).toHaveLength(0);
    answer = () => json({ error: 'migration_session_expired', message: '连接已失效' }, 409);
    await m.compare();
    expect(m.connection).toBeNull();
    expect(m.error).toContain('连接已失效');
  });

  it('闲置到期会关闭待确认的迁移，旧进度不会覆盖新的比对', async () => {
    vi.useFakeTimers();
    const { m, data, connect, write } = await open();
    await connect();
    let release!: () => void;
    answer = url => url.endsWith('/jobs/42') ? new Promise(resolve => { release = () => resolve(json(job)); }) : normal(url);
    const progress = m.progress(42);
    await m.compare();
    release();
    await progress;
    expect(m.job).toBeNull();
    await write();
    m.existing(false);
    const pending = m.start(); await settle();
    expect(data.ask.migration).toBe(true);
    await vi.advanceTimersByTimeAsync(900000);
    await pending;
    expect([m.connection, m.plan, m.rows, data.ask.warn]).toEqual([null, '', [], '']);
    expect(bodies('start')).toHaveLength(0);
    expect(bodies('disconnect')).toHaveLength(1);
  });

  it('验收只发当前站点任务号，显示表数和孔洞请求结果，重查失败撤销通过状态', async () => {
    const { m, pane, fleet, button } = await open(false);
    fleet.agentInfo!.caps = ['db.migration.v2', 'db.migration.verify.v1'];
    const written = { ...job, state: 'done', exit_code: 0, message: '数据已写入', migration: {
      target_digest: 'digest', tables: [{ ...job.migration.tables[0], name: 'hole_data', action: 'create_import', created: true,
        replace: false, message: '', state: 'succeeded', total: 3 }]
    } };
    m.job = written;
    const check = { checked_at: '2026-12-28T11:00:00+08:00', expected: 1, matched: 1, passed: true, message: '验收通过',
      tables: [{ name: 'hole_data', actual: 3, passed: true, message: '一致' }],
      apis: [{ path: '/get_hole_data_all', status: 200, rows: 3, passed: true, message: '条数和标识一致' }] };
    await settle();
    expect(pane.text()).toContain('待验收');
    const cell = mount(JobStateCell, { props: { job: written } });
    wrappers.push(cell);
    expect(cell.text()).toContain('待验收');
    let resolve!: (value: unknown) => void;
    answer = url => url.endsWith('/verify') ? new Promise(r => { resolve = r; }) : normal(url);
    await button('验收检查').trigger('click');
    await m.verify(42);
    expect(button('检查中…').attributes('disabled')).toBeDefined();
    expect(bodies('verify')).toEqual([{ job_id: 42 }]);
    expect(sent.at(-1)?.url).toBe('/v1/sites/red/db/migration/verify');
    resolve(json({ ...written, migration_acceptance: check }));
    await settle();
    expect(pane.text()).toContain('验收通过');
    expect(pane.text()).toContain('1/1');
    expect(pane.text()).toContain('GET /get_hole_data_all · HTTP 200 · 3 条');
    expect(pane.get('[aria-label="逐表迁移结果"]').text()).toContain('目标实查');
    await cell.setProps({ job: { ...written, migration_acceptance: check } });
    expect(cell.text()).toContain('验收通过');
    answer = () => json({ ...written, migration_acceptance: { ...check, passed: false, matched: 0, message: '行数变化',
      tables: [{ name: 'hole_data', actual: null, passed: false, message: '目标缺表' }],
      apis: [{ path: '/get_hole_record', status: 503, rows: null, passed: false, message: '请求失败' }] } });
    await button('重新检查').trigger('click'); await settle();
    expect(pane.text()).toContain('验收未通过');
    expect(pane.text()).toContain('目标缺表');
    expect(pane.text()).toContain('HTTP 503');
    expect(pane.text()).not.toContain('验收通过');
    answer = () => json({ message: '站点忙' }, 409);
    await button('重新检查').trigger('click'); await settle();
    expect(pane.text()).toContain('验收未完成：站点忙');
    expect(m.job?.migration_acceptance).toBeUndefined();
    expect(bodies('start')).toHaveLength(0);
  });

  it('不向已切换的站点回填验收结果，不允许验收运行中、旧版或取消任务', async () => {
    const { m, fleet, button, pane } = await open(false);
    fleet.agentInfo!.caps = ['db.migration.v2', 'db.migration.verify.v1'];
    const written = { ...job, state: 'done', exit_code: 0, message: '写入', migration: {
      target_digest: 'digest', tables: [{ ...job.migration.tables[0], action: 'clear_import', created: false,
        replace: false, message: '', state: 'succeeded', total: 3 }]
    } };
    for (const state of ['running', 'cancelled', 'lost']) {
      m.job = { ...written, state };
      await nextTick();
      expect(button('验收检查')).toBeUndefined();
    }
    m.job = { ...written, migration: { ...written.migration, target_digest: '' } };
    await settle();
    expect(button('验收检查')).toBeUndefined();
    expect(pane.text()).toContain('历史任务');
    m.job = written;
    let resolve!: (value: unknown) => void;
    answer = url => url.endsWith('/verify') ? new Promise(r => { resolve = r; }) : normal(url);
    const pending = m.verify(42);
    fleet.switchTarget('', undefined, 'blue');
    resolve(json({ ...written, migration_acceptance: { passed: true } }));
    await pending; await settle();
    expect(m.job).toBeNull();
    expect(m.verifying).toBeNull();
    expect(pane.text()).not.toContain('验收通过');
  });
});
