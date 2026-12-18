import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { nextTick, reactive } from 'vue';
import BootStartPanel from '../../src/views/overview/BootStartPanel.vue';
const fake = vi.hoisted(() => ({ api: vi.fn(), fleet: {} as any }));
vi.mock('../../src/stores/fleetStore', () => ({ useFleetStore: () => fake.fleet }));
vi.mock('../../src/services/apiClient', () => ({ api: fake.api, isStale: () => false }));
const fixture = { task: { state: 'configured', login: 'S4U', repeat: true }, sites: [], policy: 'all-enabled' };
beforeEach(() => {
  vi.useFakeTimers();
  fake.api.mockReset();
  fake.fleet = reactive({ agentInfo: { caps: ['boot_start.v1'] }, activeBase: '', curSite: '', epoch: 1, getActiveToken: () => 'test' });
});
afterEach(() => { vi.useRealTimers(); });
describe('开机任务', () => {
  it('旧代理不请求', () => {
    fake.fleet.agentInfo.caps = [];
    const w = mount(BootStartPanel);
    expect(w.text()).toBe('');
    expect(fake.api).not.toHaveBeenCalled();
    w.unmount();
  });
  it('根冲突、写入失败和超时分开呈现，只读刷新', async () => {
    fake.api.mockResolvedValue({ ...fixture, task: { ...fixture.task, state: 'conflict' }, boot: 1, watchdog_save_error: true,
      sites: [{ name: 'A', items: [{ service: 'backend', phase: 'timeout', reason: '等待磁盘' }] }] });
    const w = mount(BootStartPanel);
    await nextTick(); await nextTick();
    expect(w.text()).toContain('勿直接覆盖');
    expect(w.text()).toContain('未能保存');
    await w.findAll('button')[1].trigger('click');
    expect(w.text()).toContain('等待磁盘');
    await w.find('button').trigger('click');
    expect(fake.api).toHaveBeenLastCalledWith('/v1/boot-start?refresh=1', { site: '', silentAuth: true });
    w.unmount();
  });
  it('切服务器使旧回包失效', async () => {
    let resolve!: (v: unknown) => void;
    fake.api.mockImplementationOnce(() => new Promise(ok => { resolve = ok; })).mockResolvedValueOnce(fixture);
    const w = mount(BootStartPanel);
    fake.fleet.epoch++;
    await nextTick(); await nextTick(); await nextTick();
    resolve({ ...fixture, issue: '旧服务器' });
    await nextTick(); await nextTick();
    expect(w.text()).not.toContain('旧服务器');
    expect(w.text()).toContain('等待下一次整机启动');
    w.unmount();
  });
});
