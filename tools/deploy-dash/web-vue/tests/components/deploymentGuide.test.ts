import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushPromises, shallowMount, type VueWrapper } from '@vue/test-utils';
import App from '../../src/App.vue';
import { useDeploymentStore } from '../../src/stores/deploymentStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore } from '../../src/stores/roomsStore';

vi.mock('../../src/stores/boot', () => ({ bootApp: vi.fn() }));

let wrapper: VueWrapper;
let writes: string[];
let rows: unknown[];
const status = (essential = 'ready', room = 'ready') => ({
  generated_at: new Date().toISOString(), stack: { first_run: false, root: 'stack' },
  project: { name: 'demo', mdb: 'ALL' },
  backend: { essential_verdict: essential, room_status: room, room_generation: 'demo' },
  services: [{ name: 'database', state: 'ok', port: 9981 }, { name: 'backend', state: 'ok', port: 9982 }],
  urls: { backend: location.origin + '/model/' }
});
beforeEach(() => {
  localStorage.clear();
  writes = [];
  rows = [{ refno: '1_2', name: 'demo', room_num: 'R01', dbnum: 1, panel_count: 1, member_counts_by_dbnum: { '1': 3 } }];
  const pinia = createPinia();
  setActivePinia(pinia);
  vi.stubGlobal('fetch', async (url: string, o: RequestInit = {}) => {
    if (o.method && o.method !== 'GET' && !url.endsWith('/refresh')) writes.push(url);
    const body = url.includes('/rooms?') ? { state: 'ok', generation: 'demo', rooms: rows, owed_dbnums: [] }
      : url.endsWith('/dbnums') ? { dbnums: [1, 2].map(dbnum => ({ dbnum, initialized: dbnum === 1, db_type: 'DESI' })) }
        : { rooms: { enabled: true, key_words: ['demo'] } };
    return { ok: true, status: 200, text: async () => JSON.stringify(body) };
  });
  wrapper = shallowMount(App, { global: { plugins: [pinia], stubs: {
    DeploymentWizard: false, PanelGuide: false, ServiceHelp: false, DbnumsView: false
  } } });
  const st = useStatusStore();
  st.conn = { ...st.conn, lastOkAt: Date.now() };
});
afterEach(() => {
  wrapper.unmount();
  disposePinia(getActivePinia()!);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('快速部署只显示三步，数据库或必备数据未就绪时不跳转，已就绪后进入真实房间页', async () => {
  const ui = useUiStore();
  const st = useStatusStore();
  const flow = useDeploymentStore();
  const pending = status('running');
  pending.services[0].state = 'stopped';
  st.acceptSnapshot(pending);
  flow.enter();
  await flushPromises();
  expect(wrapper.findAll('.guide-grid nav button')).toHaveLength(3);
  expect(wrapper.get('.guide-network').text()).toContain('9981');
  expect(ui.curView).toBe('wizard');
  st.acceptSnapshot(status('running'));
  await flushPromises();
  expect(ui.panelGuide).toBe(false);
  st.acceptSnapshot(status());
  await flushPromises();
  expect(ui.curView).toBe('rooms');
  expect(wrapper.find('.guide-grid').exists()).toBe(false);
  expect(wrapper.get('.panel-guide').text()).not.toContain('导出部署报告');
  expect(wrapper.get('#guide-metadata').text()).toBe('元数据验收');
  expect(flow.roomCount).toBe(1);
  expect(writes).toEqual([]);
});

it('已有工程可从监控面板直接查看模型，已有模型不需要提交生成或同意忽略缺口', async () => {
  const ui = useUiStore();
  const st = useStatusStore();
  const flow = useDeploymentStore();
  st.acceptSnapshot(status('ready', 'degraded'));
  await flushPromises();
  expect(ui.curView).toBe('overview');
  flow.enter();
  await flushPromises();
  await wrapper.get('.panel-guide .guide-actions button:nth-child(2)').trigger('click');
  await flushPromises();
  expect(ui.curView).toBe('dbnums');
  await wrapper.get('#dbnums-body tr[data-db="1"] input').setValue(true);
  expect(flow.draft.selected).toEqual([1]);
  expect(flow.issue).toBe('');
  flow.go(6);
  await flushPromises();
  expect(ui.curView).toBe('rooms');
  expect(wrapper.get('#guide-room').text()).toContain('R01');
  flow.showPanel(5);
  await flushPromises();
  await wrapper.get('#dbnums-body tr[data-db="2"] input').setValue(true);
  expect(flow.issue).toContain('缺口');
  await flow.generate();
  expect(writes).toEqual([]);
  flow.finish();
  await flushPromises();
  expect(ui.curView).toBe('dbnums');
  expect(ui.panelGuide).toBe(false);
  expect([...useDbnumsStore().selected]).toEqual([1, 2]);
});

it('空清单显示零，进入使用向导和关闭提示都不要求预览或写入', async () => {
  rows = [];
  const flow = useDeploymentStore();
  useStatusStore().acceptSnapshot(status());
  flow.enter();
  await flushPromises();
  expect(flow.roomCount).toBe(0);
  expect(wrapper.get('.guide-summary').text()).toContain('在册房间 0');
  flow.finish();
  await flushPromises();
  expect(useUiStore().curView).toBe('rooms');
  expect(writes).toEqual([]);
});

it('切换站点清除旧配置并退出当前教学，避免旧站点选择影响新站点', async () => {
  const flow = useDeploymentStore();
  const fleet = useFleetStore();
  const rooms = useRoomsStore();
  const db = useDbnumsStore();
  fleet.onTargetSwitch({ resetForTarget: rooms.resetForTarget });
  fleet.onTargetSwitch({ resetForTarget: db.resetForTarget });
  useStatusStore().acceptSnapshot(status());
  flow.enter();
  await flushPromises();
  expect(rooms.configRooms?.key_words).toEqual(['demo']);
  db.allowDegraded = true;
  fleet.switchTarget('', undefined, 'other');
  await flushPromises();
  expect(useUiStore().panelGuide).toBe(false);
  expect(rooms.configRooms).toBeNull();
  expect(db.allowDegraded).toBe(false);
  expect(writes).toEqual([]);
});

it('元数据验收使用当前站点的预览和三维数据接口，不发送发布请求', async () => {
  const st = useStatusStore();
  const ui = useUiStore();
  const enter = vi.fn();
  ui.onEnterView('meta-rules', enter);
  const open = vi.spyOn(window, 'open').mockReturnValue(null);
  const snap = status();
  st.acceptSnapshot({ ...snap, urls: { ...snap.urls, rs_server: location.origin + '/service/?private=1#old' },
    services: [...snap.services, { name: 'rs_server', state: 'ok', port: 9990 }] });
  const flow = useDeploymentStore();
  flow.enter();
  await flushPromises();
  await wrapper.get('#guide-metadata').trigger('click');
  expect(ui.panelGuide).toBe(true);
  expect(ui.curView).toBe('meta-rules');
  expect(enter).toHaveBeenCalledOnce();
  expect(wrapper.get('.panel-guide').text()).toContain('三维数据接口');
  expect(wrapper.get('.panel-guide').text()).toContain('创建 → 普通提资');
  await wrapper.get('#guide-preview-meta').trigger('click');
  expect(open).toHaveBeenCalledWith(location.origin + '/service/metadata', '_blank', 'noopener,noreferrer');
  const plant = vi.spyOn(st, 'openServiceWeb').mockImplementation(() => {});
  await wrapper.get('#guide-plant-data').trigger('click');
  expect(plant).toHaveBeenCalledWith('rs_server');
  await wrapper.get('.panel-guide .guide-actions button').trigger('click');
  expect(ui.curView).toBe('rooms');
  expect(writes).toEqual([]);
});

it('没有 rs-server 时仍可看房间，元数据不误连到模型后端', async () => {
  useStatusStore().acceptSnapshot(status());
  useDeploymentStore().enter();
  await flushPromises();
  await wrapper.get('#guide-metadata').trigger('click');
  expect(wrapper.get('#guide-preview-meta').attributes('disabled')).toBeDefined();
  expect(wrapper.get('#guide-plant-data').attributes('disabled')).toBeDefined();
  expect(wrapper.get('.panel-guide').text()).toContain('请检查代理连接');
  expect(writes).toEqual([]);
});
