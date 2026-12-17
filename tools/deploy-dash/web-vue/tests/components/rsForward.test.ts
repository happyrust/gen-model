import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import HeroStatusRow from '../../src/components/layout/HeroStatusRow.vue';
import ServiceRow from '../../src/views/overview/ServiceRow.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRsForwardStore } from '../../src/stores/rsForwardStore';
import { useStatusStore } from '../../src/stores/statusStore';

function setupStatus(rsState = 'ok', rsEnabled = true) {
  const pinia = createPinia();
  setActivePinia(pinia);
  const fleet = useFleetStore();
  const status = useStatusStore();
  const rsForward = useRsForwardStore();
  fleet.onTargetSwitch(status.targetHooks);
  status.lastStatus = {
    schema: 1,
    generated_at: new Date().toISOString(),
    services: [
      { name: 'database', title: '数据库', enabled: true, state: 'ok', port: 8009, pid: 100 },
      { name: 'backend', title: '后端', enabled: true, state: 'ok', port: 8022, pid: 101 },
      { name: 'rs_server', title: 'rs-server', enabled: rsEnabled, state: rsEnabled ? rsState : 'disabled', port: 9098, pid: rsState === 'ok' ? 102 : 0 },
      { name: 'frontend', title: '前端', enabled: true, state: 'ok', port: 3100, pid: 103 }
    ],
    urls: {
      frontend: 'http://127.0.0.1:3100/',
      backend: 'http://127.0.0.1:8022/',
      ops: 'http://127.0.0.1:8022/ops.html',
      rs_server: rsEnabled ? 'http://127.0.0.1:9098/' : ''
    }
  };
  rsForward.users = [
    { code: 'KANGWP', name: '康文平', forwardKey: '87825147060BDAA6E940623D3EDFA2ED' }
  ];
  rsForward.loaded = true;
  return { pinia, fleet, status, rsForward };
}

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  vi.stubGlobal('fetch', () => new Promise(() => {}));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('rs-forward UI controls', () => {
  it('人员来源和旧版服务的回退提示都显示布置平台', async () => {
    const { pinia, rsForward } = setupStatus();
    rsForward.source = 'puhua';
    const w = mount(HeroStatusRow, { global: { plugins: [pinia] } });
    const tip = () => w.get('.rs-forward-user-wrap').attributes('data-tip');
    expect(tip()).toContain('来源：布置平台人员库');
    rsForward.fallbackReason = '未连接\u666e\u534e人员库，已回退 PDMS 用户列表';
    await nextTick();
    expect(tip()).toContain('未连接布置平台人员库，已回退 PDMS 用户列表');
    w.unmount();
  });

  it('HeroStatusRow renders selectors when rs-server is enabled and rewrites #link-api href', async () => {
    const { pinia, rsForward } = setupStatus('ok', true);
    const w = mount(HeroStatusRow, { global: { plugins: [pinia] } });
    expect(w.find('#rs-forward-user').exists()).toBe(true);
    expect(w.find('#rs-forward-major').attributes('disabled')).toBeDefined();
    expect(w.find('#link-api').attributes('href')).toBe('http://127.0.0.1:9098/');

    await w.find('#rs-forward-user').setValue('KANGWP');
    await w.find('#rs-forward-major').setValue('DQ');
    await w.find('#rs-forward-role').setValue('查看');
    await nextTick();

    expect(rsForward.selectedCode).toBe('KANGWP');
    const href = w.find('#link-api').attributes('href')!;
    expect(href).toContain('http://127.0.0.1:9098/forward?token=');
    const tok = new URL(href).searchParams.get('token')!;
    const decoded = new TextDecoder().decode(Uint8Array.from(atob(tok), (c) => c.charCodeAt(0)));
    expect(decoded).toBe('KANGWP_DQ_查看_87825147060BDAA6E940623D3EDFA2ED');
  });

  it('HeroStatusRow hides selectors when rs-server is disabled and leaves backend link untouched', () => {
    const { pinia } = setupStatus('disabled', false);
    const w = mount(HeroStatusRow, { global: { plugins: [pinia] } });
    expect(w.find('#rs-forward-bar').exists()).toBe(false);
    expect(w.find('#link-api').attributes('href')).toBe('http://127.0.0.1:8022/');
  });

  it('ServiceRow opens rs-server with /forward?token= when tester is selected', async () => {
    const openSpy = vi.fn();
    vi.stubGlobal('open', openSpy);
    const { pinia, status, rsForward } = setupStatus('ok', true);
    rsForward.setSelectedCode('KANGWP');
    rsForward.setMajor('YK');
    rsForward.setRole('设计');

    const rsSvc = status.lastStatus.services[2];
    const w = mount(
      { template: '<table><tbody><ServiceRow :s="s" :ctx="ctx" /></tbody></table>', components: { ServiceRow }, props: ['s', 'ctx'] },
      { props: { s: rsSvc, ctx: status.ctx! }, global: { plugins: [pinia] } }
    );
    await w.find('button.svc-ttl').trigger('click');
    expect(openSpy).toHaveBeenCalledTimes(1);
    const opened = openSpy.mock.calls[0][0] as string;
    expect(opened).toContain('http://127.0.0.1:9098/forward?token=');
    const tok = new URL(opened).searchParams.get('token')!;
    const decoded = new TextDecoder().decode(Uint8Array.from(atob(tok), (c) => c.charCodeAt(0)));
    expect(decoded).toBe('KANGWP_YK_设计_87825147060BDAA6E940623D3EDFA2ED');
  });
});
