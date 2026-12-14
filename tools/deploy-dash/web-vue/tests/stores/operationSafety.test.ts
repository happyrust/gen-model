// \u64CD\u4F5C\u5B89\u5168\u56DE\u5F52\uFF1A\u76EE\u6807\u7ED1\u5B9A\uFF08T001\u3001T002\uFF09\u3001\u83DC\u5355\u6743\u9650\uFF08T003\u3001T004\uFF09\u3001\u751F\u6210\u6A21\u578B\u53D6\u6D88\u540E\u518D\u63D0\u4EA4\uFF08T005\u3001T006\uFF09\u3002
import { mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import ServiceRowMenu from '../../src/components/pops/ServiceRowMenu.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { freshen } from '../helpers/freshStatus';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
const settle = async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); await nextTick(); };
let writes: string[];
let jobState: string;
let afterCancel: unknown;
const svcs = [{ name: 'backend', title: '\u540E\u7AEF', state: 'ok', pid: 10, enabled: true }];

beforeEach(() => {
  localStorage.clear();
  writes = [];
  jobState = 'running';
  afterCancel = null;
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    const method = String((o && o.method) || 'GET');
    const full = url.replace(/^https?:\/\//, '');
    const path = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    if (method !== 'GET') writes.push(method + ' ' + full.split('?')[0]);
    if (method === 'GET' && /\/v1\/jobs\/7$/.test(path)) return Promise.resolve(json({ job: { id: 7, kind: 'init', state: jobState } }));
    if (method === 'GET' && /\/v1\/status$/.test(path)) return Promise.resolve(json({ schema: 1, seq: 2, instance: 'i1', generated_at: new Date().toISOString(), sample_health: { id: 500 + writes.length, age_ms: 0, consecutive_failures: 0 }, services: svcs, job: afterCancel }));
    if (method === 'POST' && /\/v1\/jobs$/.test(path)) return Promise.resolve(json({ job_id: 9 }));
    return Promise.resolve(json({}));
  });
  setActivePinia(createPinia());
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function setup(job: unknown = null) {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();
  fleet.agentInfo = { schema: 1, caps: ['jobs', 'jobs.stop_single', 'jobs.cancel'] };
  status.lastStatus = { schema: 1, seq: 1, instance: 'i1', services: svcs, job };
  freshen(status);
  return { ui, fleet, status };
}
const jobPosts = () => writes.filter((w) => /\/v1\/(sites\/[^/]+\/)?jobs$/.test(w));

describe('T001 \u786E\u8BA4\u671F\u95F4\u5207\u6362\u670D\u52A1\u5668', () => {
  it('T001 \u62D2\u7EDD\uFF1A\u786E\u8BA4\u6846\u6253\u5F00\u65F6\u6362\u5230\u53E6\u4E00\u53F0\u670D\u52A1\u5668\uFF0C\u539F\u76EE\u6807\u4E0E\u65B0\u76EE\u6807\u90FD\u6536\u4E0D\u5230\u5199\u8BF7\u6C42', async () => {
    const { ui, fleet, status } = setup();
    const p = status.stopSingleService('backend');
    await settle();
    expect(ui.isModalOpen('confirm-modal')).toBe(true);
    expect(ui.confirmBox.body).toMatch(/^\u670D\u52A1\u5668 .+ \u00B7 \u7AD9\u70B9 \u9ED8\u8BA4\u7AD9\u70B9/);
    fleet.switchTarget('http://10.9.9.9:8600');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([]);
  });
  it('T001 \u5141\u8BB8\uFF1A\u76EE\u6807\u672A\u53D8\uFF0C\u786E\u8BA4\u540E\u63D0\u4EA4\u5230\u539F\u670D\u52A1\u5668', async () => {
    const { ui, status } = setup();
    const p = status.stopSingleService('backend');
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(jobPosts().length).toBe(1);
  });
});

describe('T002 \u786E\u8BA4\u671F\u95F4\u7AD9\u70B9\u88AB\u5220\u9664', () => {
  it('T002 \u62D2\u7EDD\uFF1A\u7AD9\u70B9 A \u88AB\u5220\u9664\u56DE\u5230\u9ED8\u8BA4\u7AD9\u70B9\uFF0C\u539F\u64CD\u4F5C\u5931\u6548\uFF1BA\u2192B\u2192A \u4E5F\u5931\u6548', async () => {
    const { ui, fleet, status } = setup();
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    status.lastStatus = { schema: 1, seq: 3, instance: 'i1', services: svcs, job: null }; freshen(status);
    const p = status.confirmDown();
    await settle();
    expect(ui.confirmBox.body).toContain('\u7AD9\u70B9 A');
    fleet.switchTarget(fleet.activeBase, undefined, '');
    ui.settleConfirm(true);
    await p;
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    status.lastStatus = { schema: 1, seq: 4, instance: 'i1', services: svcs, job: null }; freshen(status);
    const q = status.confirmDown();
    await settle();
    fleet.switchTarget(fleet.activeBase, undefined, 'B');
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    ui.settleConfirm(true);
    await q;
    expect(writes).toEqual([]);
  });
  it('T002 \u5141\u8BB8\uFF1A\u7AD9\u70B9\u672A\u53D8\uFF0C\u63D0\u4EA4\u4E00\u6B21', async () => {
    const { ui, fleet, status } = setup();
    fleet.switchTarget(fleet.activeBase, undefined, 'A');
    status.lastStatus = { schema: 1, seq: 5, instance: 'i1', services: svcs, job: null }; freshen(status);
    const p = status.confirmDown();
    await settle();
    ui.settleConfirm(true);
    await p;
    expect(writes).toEqual([expect.stringMatching(/\/v1\/sites\/A\/jobs$/)]);
    expect(jobPosts().length).toBe(1);
  });
});

function menuState(w: ReturnType<typeof mount>) {
  const dis = (act: string) => {
    const b = w.find('[data-pop-act="' + act + '"]');
    return b.exists() ? b.attributes('aria-disabled') === 'true' : null;
  };
  return { restart: dis('restart'), stop: dis('stop') };
}

describe('T003 \u91C7\u6837\u8FC7\u671F\u540E\u6253\u5F00\u66F4\u591A\u83DC\u5355', () => {
  it('T003 \u62D2\u7EDD\uFF1A\u91C7\u6837\u8D85\u8FC7 15 \u79D2\u6CA1\u6709\u66F4\u65B0\uFF0C\u542F\u505C\u5168\u90E8\u7981\u7528\uFF0C\u539F\u56E0\u4E0E\u6267\u884C\u51FD\u6570\u4E00\u81F4', () => {
    vi.useFakeTimers();
    const { status } = setup();
    vi.setSystemTime(Date.now() + 20000);
    status.conn = { ...status.conn, lastOkAt: Date.now() };
    const w = mount(ServiceRowMenu, { props: { name: 'backend' } });
    expect(menuState(w)).toEqual({ restart: true, stop: true });
    expect(w.find('[data-pop-act="stop"]').attributes('data-tip')).toBe(status.decide('stop', 'backend').message);
    w.unmount();
  });
  it('T003 \u5141\u8BB8\uFF1A\u91C7\u6837\u65B0\u9C9C\u65F6\u542F\u505C\u53EF\u7528', () => {
    setup();
    const w = mount(ServiceRowMenu, { props: { name: 'backend' } });
    expect(menuState(w)).toEqual({ restart: false, stop: false });
    w.unmount();
  });
});

describe('T004 \u5DF2\u6253\u5F00\u83DC\u5355\u65F6\u91C7\u6837\u5931\u8D25', () => {
  it('T004 \u83DC\u5355\u6253\u5F00\u671F\u95F4\u91C7\u6837\u5931\u8D25\uFF1A\u6743\u9650\u7ACB\u5373\u5237\u65B0\u4E3A\u7981\u7528\uFF0C\u6062\u590D\u540E\u91CD\u65B0\u53EF\u7528', async () => {
    const { status } = setup();
    const w = mount(ServiceRowMenu, { props: { name: 'backend' } });
    expect(menuState(w)).toEqual({ restart: false, stop: false });
    status.acceptSnapshot({ schema: 1, seq: 6, instance: 'i1', generated_at: new Date().toISOString(), services: svcs, sample_health: { id: 99, age_ms: 0, consecutive_failures: 2 } });
    await nextTick();
    expect(menuState(w)).toEqual({ restart: true, stop: true });
    status.acceptSnapshot({ schema: 1, seq: 7, instance: 'i1', generated_at: new Date().toISOString(), services: svcs, sample_health: { id: 100, age_ms: 0, consecutive_failures: 0 } });
    await nextTick();
    expect(menuState(w)).toEqual({ restart: false, stop: false });
    w.unmount();
  });
});

describe('T005 \u751F\u6210\u6A21\u578B\u671F\u95F4\u5355\u670D\u52A1\u505C\u6B62', () => {
  it('T005 \u5141\u8BB8\uFF1A\u5408\u5E76\u786E\u8BA4\u53EA\u95EE\u4E00\u6B21\uFF0C\u53D6\u6D88\u5B8C\u6210\u5E76\u590D\u6838\u72B6\u6001\u540E\u624D\u63D0\u4EA4\u505C\u6B62', async () => {
    vi.useFakeTimers();
    const { ui, status } = setup({ id: 7, kind: 'init', state: 'running', label: '\u751F\u6210\u6A21\u578B' });
    const titles: string[] = [];
    ui.askConfirm = async (o) => { titles.push(typeof o === 'string' ? o : (o && o.title) || ''); return true; };
    const p = status.stopSingleService('backend');
    await vi.advanceTimersByTimeAsync(0);
    expect(writes.some((x) => x.endsWith('/v1/jobs/7/cancel'))).toBe(true);
    expect(jobPosts()).toEqual([]);
    jobState = 'cancelled';
    await vi.advanceTimersByTimeAsync(1500);
    await p;
    expect(titles).toEqual(['\u5148\u53D6\u6D88\u751F\u6210\u6A21\u578B\uFF0C\u518D\u505C\u6B62\u540E\u7AEF\uFF1F']);
    expect(writes.findIndex((x) => x.endsWith('/cancel'))).toBeLessThan(writes.findIndex((x) => /\/v1\/(sites\/[^/]+\/)?jobs$/.test(x)));
    expect(jobPosts().length).toBe(1);
  });
  it('T005 \u62D2\u7EDD\uFF1A\u7528\u6237\u5728\u5408\u5E76\u786E\u8BA4\u91CC\u70B9\u8FD4\u56DE\uFF0C\u4E0D\u53D6\u6D88\u4E5F\u4E0D\u505C\u6B62', async () => {
    const { ui, status } = setup({ id: 7, kind: 'init', state: 'running' });
    ui.askConfirm = async () => false;
    await status.stopSingleService('backend');
    expect(writes).toEqual([]);
  });
  it('T005 \u62D2\u7EDD\uFF1A\u53D6\u6D88\u540E\u53C8\u63D2\u5165\u65B0\u4EFB\u52A1\uFF0C\u4E2D\u6B62\u4E14\u4E0D\u63D0\u4EA4\u505C\u6B62', async () => {
    vi.useFakeTimers();
    const { ui, status } = setup({ id: 7, kind: 'init', state: 'running' });
    ui.askConfirm = async () => true;
    jobState = 'cancelled';
    afterCancel = { id: 8, kind: 'upgrade', state: 'running' };
    const p = status.stopSingleService('backend');
    await vi.advanceTimersByTimeAsync(1500);
    await p;
    expect(jobPosts()).toEqual([]);
    expect(ui.toasts.some((x) => x.kind === 'bad' && x.text.includes('\u53C8\u6709\u4EFB\u52A1\u5728\u8DD1'))).toBe(true);
  });
});

describe('T006 \u53D6\u6D88\u751F\u6210\u6A21\u578B\u8D85\u65F6', () => {
  it('T006 \u62D2\u7EDD\uFF1A60 \u79D2\u5185\u6CA1\u505C\u4E0B\uFF0C\u62A5\u9519\u5E76\u4E2D\u6B62\uFF0C\u4E0D\u63D0\u4EA4\u505C\u6B62', async () => {
    vi.useFakeTimers();
    const { ui, status } = setup({ id: 7, kind: 'init', state: 'running' });
    ui.askConfirm = async () => true;
    const p = status.stopSingleService('backend');
    await vi.advanceTimersByTimeAsync(59000);
    expect(jobPosts()).toEqual([]);
    await vi.advanceTimersByTimeAsync(3000);
    await p;
    expect(jobPosts()).toEqual([]);
    expect(ui.toasts.some((x) => x.kind === 'bad' && x.text.includes('60 \u79D2\u5185\u6CA1\u6709\u505C\u4E0B'))).toBe(true);
  });
  it('T006 \u5141\u8BB8\uFF1A\u5728 60 \u79D2\u5185\u505C\u4E0B\u5219\u63D0\u4EA4', async () => {
    vi.useFakeTimers();
    const { ui, status } = setup({ id: 7, kind: 'init', state: 'running' });
    ui.askConfirm = async () => true;
    const p = status.stopSingleService('backend');
    await vi.advanceTimersByTimeAsync(30000);
    jobState = 'cancelled';
    await vi.advanceTimersByTimeAsync(1500);
    await p;
    expect(jobPosts().length).toBe(1);
  });
});
