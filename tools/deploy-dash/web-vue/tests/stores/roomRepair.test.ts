import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { useDeploymentStore } from '../../src/stores/deploymentStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore } from '../../src/stores/roomsStore';
import { deploymentReport } from '../../src/domain/deploymentReport';
import RoomDiagnostics from '../../src/views/wizard/RoomDiagnostics.vue';

const rule = { room_noun: 'FRMW', panel_depth: 2, key_words: ['-RM'] };
const snapshot = () => ({ generated_at: new Date().toISOString(), stack: { first_run: false, root: 'test' },
  project: { name: 'Test', mdb: 'ALL', code: 1516 },
  backend: { room_status: 'ready', room_generation: 'v1', essential_verdict: 'ready',
    room_panels_ready: 1, room_panels_total: 2, room_rule: rule },
  services: [{ name: 'backend', state: 'ok' }], urls: { backend: location.origin + '/model/' } });
const room = { refno: '1_1', room_num: 'R111', name: 'private-RM-R111', dbnum: 12, panel_count: 1, panel_refnos: ['1_2'],
  missing_panel_refnos: ['1_2'], member_counts_by_dbnum: {} };
const noPanel = { ...room, refno: '1_3', name: 'private-RM-R222', room_num: 'R222', panel_count: 0, panel_refnos: [], missing_panel_refnos: [] };
const good = { ...room, refno: '1_4', panel_refnos: ['1_5'], missing_panel_refnos: [], member_counts_by_dbnum: { '12': 5 } };
const lists = () => ({ state: 'ok', generation: 'v1', rooms: [room, noPanel, good], owed_dbnums: [] });
const logs = { source: 'backend', lines: [{ text: 'phase=room_preload_plan' },
  { text: 'dbnum=12 panel=1_2 stage=mesh-warm reason=private.mesh: panel mesh is not closed' }] };
const preview = { rule: { ...rule, panel_depth: 8 }, samples: [{ ...noPanel, panels: 0 }] };
const json = (body: unknown, status = 200) => ({ status, ok: status === 200, text: async () => JSON.stringify(body) });
let list: Record<string, unknown>;
let respond: (path: string, opts: RequestInit) => unknown;
let sent: { path: string; opts: RequestInit }[];
let wrapper: ReturnType<typeof mount> | undefined;
beforeEach(() => {
  setActivePinia(createPinia());
  localStorage.clear();
  list = lists();
  sent = [];
  respond = (path) => {
    if (path.includes('/logs?')) return json(logs);
    if (path.endsWith('/preview')) return json(preview);
    if (path.endsWith('/audit')) return json({ state: 'empty' });
    return undefined;
  };
  vi.stubGlobal('fetch', async (path: string, opts: RequestInit) => {
    sent.push({ path, opts });
    const res = respond(path, opts);
    if (res) return res;
    if (path.endsWith('/dbnums')) return json({ dbnums: [12, 13].map(dbnum => ({ dbnum, initialized: dbnum === 12, db_type: 'DESI' })) });
    if (path.includes('/rooms?')) return json(list);
    return json({});
  });
});
afterEach(() => {
  wrapper?.unmount();
  wrapper = undefined;
  disposePinia(getActivePinia()!);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});
async function setup(step = 6) {
  const ui = useUiStore();
  ui.switchView('wizard');
  const status = useStatusStore();
  status.conn = { ...status.conn, lastOkAt: Date.now() };
  status.acceptSnapshot(snapshot());
  const flow = useDeploymentStore();
  await flushPromises();
  flow.draft = { ...flow.draft, selected: [12], step };
  await flushPromises();
  sent.length = 0;
  return { flow, ui, status };
}

it('只在展开时诊断，重复操作与同版本轮询去重，按编号筛选，报告过滤日志路径和预览名称', async () => {
  const { flow, status } = await setup();
  const w = mount(RoomDiagnostics);
  wrapper = w;
  expect(sent).toHaveLength(0);
  w.element.setAttribute('open', '');
  await w.trigger('toggle');
  await flow.inspectRepairs();
  await flushPromises();
  status.acceptSnapshot(snapshot());
  await flushPromises();
  const posts = sent.filter(s => s.opts.method === 'POST');
  expect(posts.map(s => s.path)).toEqual(['/v1/config/rooms/preview']);
  expect(JSON.parse(String(posts[0].opts.body))).toMatchObject({ key_words: [noPanel.name], panel_depth: 8 });
  expect(rule.key_words).toEqual(['-RM']);
  expect(sent.filter(s => s.path.includes('/logs?'))).toHaveLength(1);
  expect(w.text()).toContain('试算覆盖 1/1');
  expect(w.text()).toContain('面板网格未闭合（日志线索）');
  expect(w.text()).toContain('还没有复核记录');
  await w.get('select').setValue('rules');
  expect(w.findAll('li')).toHaveLength(1);
  await w.get('input').setValue('1_2');
  expect(w.text()).toContain('没有匹配');
  await w.get('select').setValue('geometry');
  expect(w.get('li').text()).toContain('1_2');
  const report = deploymentReport(flow);
  expect(report).toContain('试算覆盖 1/1');
  expect(report).toContain('未就绪面板 1_2 · 面板网格未闭合');
  expect(report.match(/1_2/g)).toHaveLength(1);
  expect(report).toContain('还有 1 个库未生成');
  expect(report).not.toMatch(/private|mesh-warm/);
  expect(sent.some(s => s.opts.method === 'PUT' || s.path.endsWith('/run'))).toBe(false);
});

it('服务全部正常时仍单列实时资源告警，不带出路径，采样过期或恢复后清除', async () => {
  const { flow, status } = await setup();
  const low = {
    ...snapshot(), guard: { min_disk_free_gb: 3, abort_commit_free_gb: 2 },
    host: { disks: [{ role: 'root', drive: 'private/path', free_gb: 2.5 },
      { role: 'system', drive: 'private-drive', free_gb: 4 }], commit_free_gb: 1 }
  };
  status.acceptSnapshot(low);
  expect(flow.issue).toBe('');
  const report = deploymentReport(flow);
  expect(report).toContain('服务就绪  1/1');
  expect(report).toContain('部署盘剩余 2.5 GB，低于红线');
  expect(report).toContain('系统盘剩余 4.0 GB');
  expect(report).toContain('可提交内存不足');
  expect(report).not.toContain('private');
  status.acceptSnapshot({ ...low, sample_health: { id: 1, age_ms: 80000, consecutive_failures: 1 } });
  expect(flow.resourceNotice).toBe('');
  status.acceptSnapshot({ ...snapshot(), host: { disks: [{ role: 'root', free_gb: 85 }], commit_free_gb: 24 } });
  expect(flow.resourceNotice).toBe('');
  expect(deploymentReport(flow)).not.toContain('资源提醒');
  expect(sent).toHaveLength(0);
});

it('只读诊断各来源独立失败，优先使用状态给出的面板错误。复查不读取或覆盖规则表单', async () => {
  const { flow, status } = await setup(4);
  status.acceptSnapshot({ ...snapshot(), backend: { ...snapshot().backend, room_problems: [logs.lines[1].text] } });
  respond = path => path.endsWith('/preview') ? json({ message: 'private-error' }, 503) : undefined;
  const rooms = useRoomsStore();
  const seq = rooms.panels.rm.fill.seq;
  await flow.inspectRepairs();
  expect(flow.repairEvidence?.panels.get('1_2')?.log).toBe(false);
  expect(flow.repairEvidence?.notes.join()).toContain('试算中断');
  expect(flow.repairEvidence?.notes.join()).not.toContain('private');
  await flow.recheckRepairs();
  expect(flow.repairComparison).toContain('仍待处理 2 项');
  expect(rooms.panels.rm.fill.seq).toBe(seq);
  expect(sent.some(s => s.path.includes('/logs?') || s.path.endsWith('/audit') || s.path.endsWith('/config'))).toBe(false);
});

it.each(['exit', 'site', 'step', 'generation', 'scope', 'rule'])('延迟返回时丢弃已失效的诊断 %s', async change => {
  const { flow, status, ui } = await setup();
  let done!: (v: unknown) => void;
  const wait = new Promise(resolve => { done = resolve; });
  respond = path => path.endsWith('/preview') ? wait : undefined;
  const p = flow.inspectRepairs();
  expect(flow.repairLoading).toBe(true);
  if (change === 'exit') ui.switchView('overview');
  if (change === 'site') useFleetStore().curSite = 'another';
  if (change === 'step') flow.go(5);
  if (change === 'scope') flow.draft.selected.push(13);
  if (change === 'generation') status.acceptSnapshot({ ...snapshot(), backend: { ...snapshot().backend, room_generation: 'v2' } });
  if (change === 'rule') status.acceptSnapshot({ ...snapshot(), backend: { ...snapshot().backend, room_rule: { ...rule, panel_depth: 4 } } });
  done(json(preview));
  await p;
  expect(flow.repairEvidence).toBeNull();
  expect(flow.repairLoading).toBe(false);
  expect(sent.find(s => s.path.endsWith('/preview'))?.opts.signal?.aborted).toBe(true);
});

it('超时仍保留有效面板线索，允许重新检查', async () => {
  const { flow } = await setup();
  vi.useFakeTimers();
  respond = (path, opts) => {
    if (path.endsWith('/preview')) return new Promise((_, reject) => opts.signal?.addEventListener('abort', () => reject(new Error('timeout'))));
    if (path.includes('/logs?')) return json(logs);
    return undefined;
  };
  const p = flow.inspectRepairs();
  await vi.advanceTimersByTimeAsync(61000);
  await p;
  expect(flow.repairLoading).toBe(false);
  expect(flow.repairEvidence?.panels.size).toBe(1);
  expect(flow.repairEvidence?.notes.join()).toContain('试算中断');
});

it('全量恢复后仍保留复查结论，失败或无新清单不显示已修复', async () => {
  const { flow, status } = await setup();
  const w = mount(RoomDiagnostics);
  wrapper = w;
  w.element.setAttribute('open', '');
  await w.trigger('toggle');
  await flushPromises();
  status.acceptSnapshot({ ...snapshot(), backend: { ...snapshot().backend, room_panels_ready: 3, room_panels_total: 3 } });
  list = { ...lists(), rooms: [good, { ...room, missing_panel_refnos: [], member_counts_by_dbnum: { '12': 1 } },
    { ...noPanel, panel_count: 1, panel_refnos: ['1_9'], member_counts_by_dbnum: { '12': 1 } }] };
  await flow.recheckRepairs();
  await flushPromises();
  expect(flow.diagnostics.groups).toHaveLength(0);
  expect(w.get('.guide-recheck').text()).toContain('已恢复 2 项');
  expect(w.attributes('style') || '').not.toContain('display: none');
  expect(deploymentReport(flow)).toContain('已恢复 2 项');
  list = lists();
  await flow.refresh();
  await flushPromises();
  respond = path => path.includes('/rooms?') ? json({}, 401) : undefined;
  await flow.recheckRepairs();
  expect(flow.repairComparison).toContain('无法确认');
  expect(flow.repairComparison).not.toContain('已恢复');
});

it('欠重算时不使用旧复核，跳过无效统计，切换回向导不复用旧结论', async () => {
  const { flow, ui } = await setup();
  list = { ...lists(), owed_dbnums: [12] };
  await flow.refresh();
  await flow.inspectRepairs();
  expect(flow.repairEvidence?.audit).toContain('待重算');
  expect(sent.some(s => s.path.endsWith('/audit'))).toBe(false);
  expect(flow.issue).toContain('尚未重算');
  ui.switchView('overview');
  await flushPromises();
  expect(flow.repairEvidence).toBeNull();
});
