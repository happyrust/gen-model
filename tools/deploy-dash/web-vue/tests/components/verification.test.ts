import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import HeroStatusRow from '../../src/components/layout/HeroStatusRow.vue';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { bytes, rate, useVerificationStore } from '../../src/stores/verificationStore';
import QueueView from '../../src/views/queue/QueueView.vue';
import VerificationView from '../../src/views/queue/VerificationView.vue';

const task = 'inc+72/88&test';
const policy = { revision: 4, enabled: false, scope_mode: 'monitored', dbnums: [] as number[],
  position_mm: 0.2, angle_deg: 0.05, number: 0.001, surface_p95_mm: 10, surface_max_mm: 25 };
const audit = { expected: 8, registered: 7, passed: 4, missing: 1, duplicates: 0, unknown: 1,
  partial: 2, deferred: 1, skipped: 3, pending: 2, different: 1, incomplete: 1, failed: 0,
  expected_roots: 10, verified_roots: 9, oldest_pending_ms: 3500, evidence_bytes: 2048, free_bytes: 0,
  backlog_alert: true, space_alert: true, window_limit: 100, issues: [{ task_id: task, dbnum: 8000, reason: '漏登' }] };
const initial = { project: 'AMS', mdb: '/ALL', durable: true, data_face: 'ingest', supported: true, rvm_verify: true,
  can_write: true, preflight: '', last_export_ms: null as number | null, rvm_increment_verify: policy, audit };
const counts = { checked: 3, different: 0, unavailable: 0 };
const job = { task_id: task, job_key: 'c'.repeat(64), status: 'incomplete', attempt: 1, dbnum: 8000,
  start_sesno: 71, end_sesno: 73, created_ms: 1734567800000, summary: { geometry_verdict: 'passed',
    expected_roots: 10, verified_roots: 9, geometry: counts, attributes: { ...counts, unavailable: 1 }, storage: counts,
    objects: 2, verified_objects: 1, elapsed_ms: 9321, export_ms: 1200, compare_ms: 12, rebuild_ms: 0, evidence_bytes: 3072 } };
const response = (data: unknown, status = 200) => ({ ok: status === 200, status, text: async () => JSON.stringify(data) });
const endpoint = '/v1/increment-verifications';
let settings: typeof initial;
let rows: unknown[];
let writes: typeof policy[];
let requests: string[];
let pinia: ReturnType<typeof createPinia>;
const mounted: VueWrapper[] = [];
function show(comp: typeof VerificationView | typeof HeroStatusRow | typeof QueueView) {
  const wrapper = mount(comp, { global: { plugins: [pinia] } });
  mounted.push(wrapper);
  return wrapper;
}
function seed() {
  const status = useStatusStore();
  status.acceptSnapshot({ generated_at: new Date().toISOString(),
    services: [{ name: 'backend', state: 'ok', pid: 1 }], backend: { queue_paused: false },
    jobs_summary: { recent: [{ task_id: task, dbnum: 8000, ok: true, ms: 103 }, { dbnum: 8001, ok: true }] } });
  status.conn = { since: Date.now(), lastOkAt: Date.now(), fails: 0, lastErr: '' };
}
beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  pinia = createPinia();
  setActivePinia(pinia);
  settings = structuredClone(initial);
  rows = [job];
  requests = [];
  writes = [];
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
    requests.push(url);
    if (url.endsWith('/settings')) {
      if (o.method === 'PUT') {
        const p = JSON.parse(String(o.body));
        writes.push(p);
        if (p.revision !== settings.rvm_increment_verify.revision) return response({ message: '冲突' }, 409);
        settings.rvm_increment_verify = { ...p, revision: p.revision + 1 };
      }
      return response(settings);
    }
    if (url.includes(job.job_key)) return response({ job, attempts: [job], attempt: 1, items: [], total: 0 });
    return response({ items: rows, total: rows.length });
  });
});
afterEach(() => {
  for (const w of mounted.splice(0)) w.unmount();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('实时校核开关', () => {
  it('概览开关复用已保存的范围与容差，校核页区分预检和真实导出，关闭继续处理积压', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    seed();
    settings.preflight = 'TTY 未配置';
    const hero = show(HeroStatusRow);
    await flushPromises();
    const toggle = hero.get('#rvm-toggle');
    expect(toggle.text()).toContain('已关闭');
    expect(requests).toEqual([endpoint + '/settings']);
    await toggle.trigger('click');
    await flushPromises();
    expect(writes).toEqual([{ ...policy, enabled: true }]);
    expect(toggle.attributes('aria-checked')).toBe('true');
    expect(toggle.text()).toContain('导出未就绪');
    settings.preflight = '';
    await vi.advanceTimersByTimeAsync(10000);
    expect(toggle.text()).toContain('预检通过');
    expect(toggle.text()).not.toContain('实际导出');
    settings.last_export_ms = 1734567800000;
    await vi.advanceTimersByTimeAsync(10000);
    expect(toggle.text()).toContain('已实际导出');
    await hero.get('#rvm-toggle + button').trigger('click');
    const page = show(QueueView);
    await flushPromises();
    expect(page.get('.rvm-verify').text()).toContain('最近实际导出：2024');
    expect(page.get('select[aria-label="校核范围"]').element).toHaveProperty('value', 'monitored');
    const close = page.findAll('button').find(b => b.text() === '关闭校核')!;
    await close.trigger('click');
    await flushPromises();
    expect(writes[1]).toEqual({ ...policy, revision: 5 });
    expect(page.text()).toContain('已登记的任务将继续执行');
    expect(requests.every(url => url.startsWith(endpoint))).toBe(true);
  });
  it('跟随监控不附加库号；指定范围拒绝空库号；快速开关不会提交草稿', async () => {
    const v = useVerificationStore();
    await v.refresh();
    v.scope = 'selected';
    await v.save(true);
    expect(writes).toEqual([]);
    expect(v.configError).toContain('有效库号');
    v.dbs = '8001, 8000，8001';
    await v.save(true, true);
    expect(writes[0]).toEqual({ ...policy, enabled: true });
    expect(v.dbs).toContain('8001');
    await v.save(true);
    expect(writes[1]).toEqual({ ...policy, revision: 5, enabled: true, scope_mode: 'selected', dbnums: [8000, 8001] });
    v.scope = 'monitored';
    await v.save(true);
    expect(writes[2]).toEqual({ ...policy, revision: 6, enabled: true });
    expect(v.draft).toBeNull();
  });
  it('旧版未标明范围按指定库处理，不把空范围当作全部，也不发送新字段', async () => {
    Reflect.deleteProperty(settings.rvm_increment_verify, 'scope_mode');
    const v = useVerificationStore();
    const w = show(VerificationView);
    await flushPromises();
    expect(v.needsScope).toBe(true);
    expect(w.find('select[aria-label="校核范围"]').exists()).toBe(false);
    await v.save(true, true);
    expect(writes).toHaveLength(0);
    await w.get('[aria-label="验证库号"]').setValue('8000');
    await w.get('form').trigger('submit');
    await flushPromises();
    expect(writes[0]).not.toHaveProperty('scope_mode');
    expect(writes[0].dbnums).toEqual([8000]);
  });
  it.each([
    [{ durable: false }, 'RocksDB'],
    [{ data_face: 'read_through' }, 'ingest'],
    [{ supported: false }, '不支持'],
    [{ rvm_verify: false }, '不支持'],
    [{ can_write: false }, '只读']
  ] as const)('阻止不可写设置、关闭和重验：%o', async (change, reason) => {
    Object.assign(settings, change);
    settings.rvm_increment_verify.enabled = true;
    seed();
    const hero = show(HeroStatusRow);
    const page = show(VerificationView);
    await flushPromises();
    const v = useVerificationStore();
    expect(v.blocked).toContain(reason);
    expect(hero.get('#rvm-toggle').attributes('disabled')).toBeDefined();
    expect(page.get('[type=submit]').attributes('disabled')).toBeDefined();
    if (settings.durable) await v.open(job.job_key);
    await v.save(false);
    await v.save(true);
    await v.retry();
    expect(writes).toHaveLength(0);
    expect(requests.some(url => url.endsWith('/retry'))).toBe(false);
  });
  it('前台轮询同步外部状态，保留未保存范围并拒绝覆盖新版本', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    const w = show(VerificationView);
    await flushPromises();
    const v = useVerificationStore();
    await w.get('[aria-label="校核范围"]').setValue('selected');
    await w.get('[aria-label="验证库号"]').setValue('8101');
    settings.preflight = '导出不可用';
    await vi.advanceTimersByTimeAsync(3000);
    expect(v.dbs).toBe('8101');
    expect(v.conflict).toBe(false);
    settings.rvm_increment_verify = { ...policy, revision: 7, enabled: true, scope_mode: 'selected', dbnums: [999] };
    await vi.advanceTimersByTimeAsync(3000);
    expect(w.text()).toContain('已开启 · 导出未就绪');
    expect(w.text()).toContain('配置版本冲突');
    expect(v.scopeLabel).toContain('999');
    expect(v.dbs).toBe('8101');
    await v.save(true);
    expect(writes).toHaveLength(0);
    v.resetDraft();
    expect(v.dbs).toBe('999');
    expect(v.conflict).toBe(false);
  });
  it('PUT 返回 409 后主动读回，保留当前草稿；站点切换清空草稿和告警', async () => {
    const v = useVerificationStore();
    await v.refresh();
    v.scope = 'selected';
    v.dbs = '8000';
    settings.rvm_increment_verify.revision++;
    await v.save(true);
    expect(v.configError).toContain('版本冲突');
    expect(v.policy?.revision).toBe(5);
    expect(v.dbs).toBe('8000');
    await v.save(true);
    expect(writes).toHaveLength(1);
    useFleetStore().switchTarget('', undefined, 'next');
    expect([v.policy, v.draft, v.configError, v.dbs]).toEqual([undefined, null, '', '']);
  });
  it('延迟轮询不能覆盖成功写入；读取失败后禁止按旧配置写入，读回后恢复', async () => {
    const v = useVerificationStore();
    await v.refresh();
    const original = fetch;
    let resolve = (_response: unknown) => {};
    vi.stubGlobal('fetch', () => new Promise(r => { resolve = r; }));
    const pending = v.refresh();
    vi.stubGlobal('fetch', original);
    await v.save(true);
    resolve(response(initial));
    await pending;
    expect(v.policy?.enabled).toBe(true);
    vi.stubGlobal('fetch', async () => response({ message: '未连接' }, 503));
    await v.refresh();
    expect(v.disabled).toBe(true);
    expect(v.stateLabel).toBe('状态未知');
    await v.save(false);
    expect(writes).toHaveLength(1);
    vi.stubGlobal('fetch', original);
    await v.refresh();
    expect(v.disabled).toBe(false);
  });
});

describe('覆盖、异常与批次联查', () => {
  it('最近窗口显示三个独立分母、告警、等待时间和证据容量；明细分列几何与综合判定', async () => {
    const w = show(VerificationView);
    await flushPromises();
    expect(w.get('.rvm-rates').text()).toContain('登记率87.5%（7 / 8）');
    expect(w.get('.rvm-rates').text()).toContain('首验通过率50%（4 / 8）');
    expect(w.get('.rvm-rates').text()).toContain('根覆盖率90%（9 / 10）');
    expect(w.text()).toContain('最近 100 批');
    expect(w.text()).toContain('积压告警 · 待处理 2');
    expect(w.text()).toContain('空间告警 · 可用 0 B');
    expect(w.text()).toContain('最长等待 3.5 s');
    expect(w.text()).toContain('证据占用 2.0 KiB');
    await w.get('.rvm-issues button').trigger('click');
    await flushPromises();
    expect(requests.some(url => url.includes('task_id=' + encodeURIComponent(task)))).toBe(true);
    const result = w.get('[aria-label="所选执行结果"]');
    expect(result.text()).toContain('综合判定：证据不足');
    expect(result.text()).toContain('几何判定：通过');
    expect(w.text()).toContain('导出 1.2 s');
    expect(w.text()).toContain('比较 12 ms');
    expect(w.text()).toContain('隔离重算 0 ms');
    expect(w.text()).toContain('证据占用 3.0 KiB');
  });
  it('空分母不冒充通过，旧报告不从综合结果推断几何判定', async () => {
    expect(rate(0, 0)).toBe('N/A');
    expect(rate(9999, 10000)).not.toContain('100%');
    expect(bytes(null)).toBe('未记录');
    Reflect.deleteProperty(settings, 'audit');
    rows = [{ ...job, status: 'passed', summary: { elapsed_ms: 4, geometry: counts, verified_objects: 1, objects: 1 } }];
    const w = show(VerificationView);
    await flushPromises();
    expect(w.find('.rvm-rates').exists()).toBe(false);
    const cells = w.findAll('.rvm-verify-batches tbody td');
    expect(cells[2].text()).toBe('通过');
    expect(cells[3].text()).toBe('未记录');
    expect(cells[4].text()).toBe('未记录');
  });
  it('最近完成按任务号唯一精确跳转，不依赖队列新增字段；手动收起后轮询不再打开', async () => {
    seed();
    useUiStore().switchView('queue');
    const w = show(QueueView);
    expect(w.findAll('#q-recent button')).toHaveLength(1);
    const v = useVerificationStore();
    v.query.status = 'passed';
    v.query.dbnum = '1234';
    await w.get('#q-recent button').trigger('click');
    await flushPromises();
    expect(requests[1]).toBe(endpoint + '?task_id=' + encodeURIComponent(task) + '&limit=25&offset=0');
    expect(v.detail?.job.task_id).toBe(task);
    v.close();
    await v.load(true);
    expect(v.detail).toBeNull();
  });
  it('任务列表正确但返回另一批次的明细时，不把另一批证据挂到本批', async () => {
    rows = [{ ...job, task_id: 'another' }];
    const v = useVerificationStore();
    v.focusTask('another');
    await v.load(true);
    expect(v.error).toContain('明细任务号不匹配');
    expect(v.detail).toBeNull();
  });
  it.each(['missing', 'duplicate', 'mismatch'])('任务结果 %s 时不自动打开明细', async scenario => {
    const v = useVerificationStore();
    rows = scenario === 'missing' ? [] : scenario === 'duplicate' ? [job, { ...job, job_key: 'd'.repeat(64) }] : [{ ...job, task_id: task + 'x' }];
    v.focusTask(task);
    await v.load(true, 0);
    expect(requests).toHaveLength(2);
    expect(v.detail).toBeNull();
  });
});
