import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useDataStore } from '../../src/stores/dataStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useUiStore } from '../../src/stores/uiStore';
import DbLegacyExportPane from '../../src/views/data/DbLegacyExportPane.vue';

const base = '/v1/sites/red/db/legacy-export/';
const row = {
  name: 'inst_relate', group: '模型数据', total: 2, fields: ['out', 'aabb', 'world_trans'],
  target_count: 3, staged: 0, cleared: 0, inserted: 0, generated: 0, verified: 0, state: 'pending'
};
const plan = { plan: 'preview-id', source: '新库', target: '独立旧库', trial: false, digest: 'demo', warnings: [], writable: true, tables: [row], excluded: { queue_control: '队列控制' } };
const running = { job_id: 13, trial: false, phase: 'staging', commit: 'not_started', state: 'running', message: '', tables: [{ ...row, state: 'running' }] };
let trial = false;
const calls: { path: string; body: unknown }[] = [];
let pane: VueWrapper | undefined;
let progress: unknown;
const json = (body: unknown) => ({ status: 200, ok: true, text: async () => JSON.stringify(body) });

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  calls.length = 0;
  progress = null;
  trial = false;
  vi.stubGlobal('fetch', async (url: string, options: RequestInit) => {
    const body = options.body ? JSON.parse(String(options.body)) : null;
    const path = new URL(url, 'https://example.invalid').pathname;
    calls.push({ path, body });
    if (path.endsWith('/info')) return json({ state: 'ok', ns: 'test', db: 'destination', write_allowed: true });
    if (path.endsWith('/preview')) return json({ ...plan, trial, warnings: trial ? ['缺少完成标记'] : [] });
    if (path.endsWith('/recover')) return json({ ...running, phase: 'finished', commit: 'committed', verified: true, cleanup_pending: false, state: 'succeeded', message: '已核对原提交' });
    if (path.endsWith('/start')) {
      progress = running;
      return json({ job_id: 13 });
    }
    if (path.endsWith('/progress')) return json({ progress });
    if (path.endsWith('/cancel')) {
      progress = { ...running, state: 'cancelled', message: '已取消，未提交业务数据' };
      return json({ ok: true });
    }
    return json({ state: 'ok', tables: [] });
  });
});

afterEach(() => {
  pane?.unmount();
  pane = undefined;
  useDataStore().exitWriteMode();
  vi.unstubAllGlobals();
});

async function open(supported = true) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const ui = useUiStore(), fleet = useFleetStore(), data = useDataStore();
  fleet.agentInfo = { schema: 1, caps: supported ? ['db.legacy_export.v3'] : [], mock: true };
  fleet.token = crypto.randomUUID();
  fleet.curSite = 'red';
  await data.loadInfo();
  const view = mount(DbLegacyExportPane, { attachTo: document.body, global: { plugins: [pinia] } });
  pane = view;
  await flushPromises();
  async function write() {
    const answer = data.enterWriteMode();
    ui.settleConfirm(true);
    await answer;
    await nextTick();
  }
  return { data, view, write };
}

describe('旧库导出', () => {
  it('旧代理不发起请求', async () => {
    const { view } = await open(false);
    expect(view.text()).toContain('当前代理不支持旧库导出');
    expect(calls.some(c => c.path.includes('legacy-export'))).toBe(false);
  });

  it('真实连接只在预览时发送，放弃确认和修改旧库都不会提交清理', async () => {
    const { view, data, write } = await open();
    useFleetStore().agentInfo = { schema: 1, caps: ['db.legacy_export.v3'], mock: false };
    await write();
    const target = { host: 'old', port: 1234, db: 'destination', ns: 'test', user: 'importer', password: crypto.randomUUID() };
    for (const [key, value] of Object.entries(target)) await view.get(`[name=${key}]`).setValue(String(value));
    await view.get('#legacy-target').trigger('submit');
    await flushPromises();
    expect(calls).toContainEqual({ path: base + 'preview', body: { target } });
    expect((view.get('[name=password]').element as HTMLInputElement).value).toBe('');
    await checked(view);
    await view.get('#btn-legacy-start').trigger('click');
    expect(data.ask.actionLabel).toBe('确认清理并镜像');
    expect(data.ask.statements[0]).toContain('清理 3 行');
    data.settleAsk(false);
    await flushPromises();
    await view.get('[name=db]').setValue('changed');
    expect(view.get('#btn-legacy-start').attributes('disabled')).toBeDefined();
    expect(calls.some(c => c.path.endsWith('/start'))).toBe(false);
  });

  it('仅允许完整镜像，备份和停写均确认后才可提交', async () => {
    const { view, write } = await open();
    await view.get('#btn-legacy-preview').trigger('click');
    await flushPromises();
    expect(calls).toContainEqual({ path: base + 'preview', body: {} });
    expect(view.find('select').exists()).toBe(false);
    expect(view.text()).toContain('world_trans');
    expect(view.text()).toContain('queue_control');
    const start = view.get('#btn-legacy-start');
    expect(start.attributes('disabled')).toBeDefined();
    await write();
    expect(start.attributes('disabled')).toBeDefined();
    await view.get('#legacy-backup').setValue(true);
    expect(start.attributes('disabled')).toBeDefined();
    await view.get('#legacy-paused').setValue(true);
    expect(start.attributes('disabled')).toBeUndefined();
    expect(view.text()).toContain('旧库待清理 3 行');
  });
  it('缺少证据时试导必须明确显示和确认，不能把试导写成正式验收', async () => {
    const { view, data, write } = await open();
    await write();
    trial = true;
    await view.get('#btn-legacy-preview').trigger('click');
    await flushPromises();
    expect(view.text()).toContain('缺少完成标记');
    expect(view.text()).toContain('不作为正式验收');
    await checked(view);
    await view.get('#btn-legacy-start').trigger('click');
    expect(data.ask.title).toContain('隔离库试导');
    data.settleAsk(true);
    await flushPromises();
    expect(calls.find(c => c.path.endsWith('/start'))?.body).toMatchObject({ confirm_trial: true });
  });

  it('重新授权只核实原任务，不再开始镜像', async () => {
    progress = { ...running, state: 'failed', phase: 'finished', commit: 'unknown', cleanup_pending: true };
    const { view, write, data } = await open();
    useFleetStore().agentInfo = { schema: 1, caps: ['db.legacy_export.v3'], mock: false };
    await write();
    await nextTick();
    for (const [key, value] of Object.entries({ host: 'old', port: '1234', db: 'destination', ns: 'test', user: 'importer', password: crypto.randomUUID() })) {
      await view.get(`[name=${key}]`).setValue(value);
    }
    expect(view.text()).toContain('提交结果未知');
    await view.get('#btn-legacy-recover').trigger('click');
    expect(data.ask.title).toContain('#13');
    data.settleAsk(true);
    await flushPromises();
    expect(calls.find(c => c.path.endsWith('/recover'))?.body).toMatchObject({ confirm: true, job_id: 13 });
    expect(calls.some(c => c.path.endsWith('/start'))).toBe(false);
    expect((view.get('[name=password]').element as HTMLInputElement).value).toBe('');
    expect(view.text()).toContain('已核对原提交');
  });

  it('事务提交后不可取消', async () => {
    progress = { ...running, phase: 'committing' };
    const { view, write } = await open();
    await write();
    expect(view.get('#btn-legacy-cancel').attributes('disabled')).toBeDefined();
  });

  it('确认后只向当前站点提交一次，取消也须二次确认', async () => {
    const { view, write, data } = await open();
    await write();
    await view.get('#btn-legacy-preview').trigger('click');
    await flushPromises();
    await checked(view);
    await view.get('#btn-legacy-start').trigger('click');
    expect(data.ask.title).toContain('确认旧库全量镜像');
    expect(data.ask.target).toBe('独立旧库');
    expect(data.ask.actionLabel).toBe('确认清理并镜像');
    expect(data.ask.warn).toContain('3 行');
    expect(calls.some(c => c.path.endsWith('/start'))).toBe(false);
    data.settleAsk(true);
    await flushPromises();
    expect(calls.filter(c => c.path.endsWith('/start'))).toEqual([{
      path: base + 'start', body: { plan: plan.plan, confirm: true, confirm_cleanup: true, writes_paused: true, backup_confirmed: true, confirm_trial: false }
    }]);
    expect(view.text()).toContain('任务 #13');
    await view.get('#btn-legacy-cancel').trigger('click');
    data.settleAsk(false);
    await flushPromises();
    expect(calls.some(c => c.path.endsWith('/cancel'))).toBe(false);
    await view.get('#btn-legacy-cancel').trigger('click');
    data.settleAsk(true);
    await flushPromises();
    expect(calls).toContainEqual({ path: base + 'cancel', body: { job_id: 13, confirm: true } });
    expect(view.text()).toContain('未提交业务数据');
  });

  it('切换站点销毁页签时撤销待确认请求，不再轮询旧站点', async () => {
    progress = running;
    const { view, data, write } = await open();
    await write();
    await view.get('#btn-legacy-cancel').trigger('click');
    expect(data.ask.title).toContain('确认取消');
    const n = calls.length;
    view.unmount();
    pane = undefined;
    data.resetForTarget();
    data.settleAsk(true);
    await flushPromises();
    expect(calls).toHaveLength(n);
  });
});

async function checked(view: VueWrapper) {
  await view.get('#legacy-backup').setValue(true);
  await view.get('#legacy-paused').setValue(true);
}
