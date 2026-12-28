import { createPinia, disposePinia, getActivePinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushPromises } from '@vue/test-utils';
import { previewRooms, readDraft } from '../../src/domain/deployment';
import { useDeploymentStore } from '../../src/stores/deploymentStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useFleetStore } from '../../src/stores/fleetStore';
import { GUIDE_PREFIX } from '../../src/stores/storageKeys';

const room = { refno: '17384_18', name: 'room', room_num: 'R101', dbnum: 8888, panel_count: 3,
  member_counts_by_dbnum: { '7997': 12, '8000': 6, '8012': 42 } };
const small = { ...room, refno: '17384_19', member_counts_by_dbnum: { '7997': 1 } };
const snap = () => ({ generated_at: new Date().toISOString(), stack: { first_run: false, root: 'stack' },
  project: { name: 'AMS', mdb: 'ALL', code: '1516' }, backend: { room_status: 'ready', room_generation: 'v1', essential_verdict: 'ready' },
  services: [{ name: 'backend', state: 'ok' }], urls: { backend: location.origin + '/model/' } });
let response: Record<string, unknown>;
let writes: number[][];
beforeEach(() => {
  setActivePinia(createPinia());
  localStorage.clear();
  writes = [];
  response = { state: 'ok', generation: 'v1', rooms: [small, room], owed_dbnums: [] };
  vi.stubGlobal('fetch', async (url: string, options: RequestInit) => {
    let body: unknown = {};
    if (url.includes('/rooms')) body = response;
    if (url.endsWith('/dbnums')) body = { dbnums: [7997, 8000, 8012].map(dbnum => ({ dbnum, initialized: dbnum !== 8012, db_type: 'DESI' })) };
    if (url.endsWith('/jobs') && options.method === 'POST') {
      writes.push(JSON.parse(String(options.body)).args.dbnums);
      body = { job_id: 42 };
    }
    return { ok: true, status: 200, text: async () => JSON.stringify(body) };
  });
});
afterEach(() => {
  useDbnumsStore().resetForTarget();
  disposePinia(getActivePinia()!);
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
async function setup() {
  const ui = useUiStore();
  ui.switchView('wizard');
  const status = useStatusStore();
  status.conn = { ...status.conn, lastOkAt: Date.now() };
  status.acceptSnapshot(snap());
  const flow = useDeploymentStore();
  await flushPromises();
  for (let i = 2; i <= 5; ++i) {
    flow.go(i);
    await flushPromises();
    expect(flow.step).toBe(i);
  }
  flow.draft.selected = [7997, 8000];
  return { flow, ui, status };
}

it('按构件的实际库归属推荐房间，缺统计、无面板及只命中房间所在库均排除', () => {
  expect(previewRooms([room], [8888])).toEqual([]);
  expect(previewRooms([{ ...room, panel_count: 0 }, { ...room, member_counts_by_dbnum: undefined }], [7997])).toEqual([]);
  expect(previewRooms([small, room], [7997, 8000])[0]).toEqual({ room, members: 18, dbnums: [7997, 8000] });
});
it('推荐与全部选择只更新范围，手动修改可恢复，生成仍须确认', async () => {
  const { flow, ui } = await setup();
  flow.chooseScope('clear');
  expect(flow.draft.selected).toEqual([]);
  flow.chooseScope('quick');
  expect(flow.draft.selected).toEqual([7997, 8000]);
  expect(flow.missing).toEqual([]);
  flow.chooseScope('all');
  expect(flow.draft.selected).toEqual([7997, 8000, 8012]);
  expect(flow.missing).toEqual([8012]);
  flow.draft.selected = [8012];
  ui.switchView('overview');
  await flushPromises();
  ui.switchView('wizard');
  await flushPromises();
  expect(flow.draft.selected).toEqual([8012]);
  expect(writes).toEqual([]);
});

it('只提交所选未生成的设计库，取消确认不写入', async () => {
  const { flow, ui } = await setup();
  flow.draft.selected.push(8012);
  vi.spyOn(ui, 'askConfirm').mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await flow.generate();
  expect(writes).toEqual([]);
  await flow.generate();
  expect(writes).toEqual([[8012]]);
  expect(flow.draft.jobId).toBe('42');
  expect(flow.step).toBe(5);
});
it('打开预览不改变房间总数，轮询保留回执，换房间后清空回执', async () => {
  const { flow, status } = await setup();
  const replace = vi.fn();
  const tab = { location: { replace }, document: document.implementation.createHTMLDocument(''), opener: window };
  vi.spyOn(window, 'open').mockReturnValue(tab as unknown as Window);
  flow.go(6);
  await flushPromises();
  expect(flow.issue).toBe('');
  flow.openPreview();
  const url = new URL(replace.mock.calls[0][0]);
  expect(tab.opener).toBeNull();
  expect(Object.fromEntries(url.searchParams)).toEqual({ tab: 'room_tree', room: room.refno, show_room_model: '1', dbnums: '7997,8000', guide_id: expect.stringMatching(/^[a-f0-9]{32}$/) });
  expect(flow.opened).toBe(false);
  expect(flow.roomRows).toHaveLength(2);
  flow.receipt = { state: 'ready', loaded: 1, total: 1 };
  status.acceptSnapshot(snap());
  await flushPromises();
  expect(flow.opened).toBe(true);
  flow.chosen = small.refno;
  await flushPromises();
  expect(flow.opened).toBe(false);
  expect(flow.receipt.state).toBe('idle');
});
it.each([
  { state: 'ok', rooms: [room], owed_dbnums: null },
  { state: 'blocked', rooms: [] }, { state: 'ok', generation: 'v0', rooms: [room] },
  { state: 'ok', rooms: [] }, { state: 'ok', rooms: [room], owed_dbnums: [8000] },
  { state: 'ok', owed_dbnums: [], rooms: [{ ...room, member_counts_by_dbnum: null }] }
])('拒绝用过期、缺失或不完整的归属验收 %#', async invalid => {
  const { flow } = await setup();
  response = invalid;
  flow.go(6);
  await flushPromises();
  expect(flow.issue).toBeTruthy();
  flow.openPreview();
  expect(flow.opened).toBe(false);
});
it('按站点恢复草稿，不缓存口令和验收结论', async () => {
  const { flow, ui } = await setup();
  const fleet = useFleetStore();
  const draft = Object.keys(localStorage).find(k => k.startsWith(GUIDE_PREFIX))!;
  expect(JSON.parse(localStorage.getItem(draft)!)).toEqual({ step: 5, selected: [7997, 8000], jobId: '', newSite: false });
  ui.switchView('overview');
  await flushPromises();
  const site = fleet.curSite;
  fleet.curSite = 'elsewhere';
  ui.switchView('wizard');
  await flushPromises();
  expect(flow.draft.selected).toEqual([]);
  fleet.curSite = site;
  await flushPromises();
  expect(flow.draft.selected).toEqual([7997, 8000]);
  expect(readDraft('{invalid')).toEqual(readDraft(null));
});

it('区分未知、无面板、无匹配及抽查遗漏的库，拦截弹窗后仍可关闭提示', async () => {
  const { flow, ui } = await setup();
  response = { state: 'ok', generation: 'v1', owed_dbnums: [], rooms: [
    small, { ...room, panel_count: 0 }, { ...room, refno: '17384_20', member_counts_by_dbnum: {} },
    { ...room, refno: '17384_21', member_counts_by_dbnum: undefined }
  ] };
  flow.go(6);
  await flushPromises();
  expect(flow.coverage).toEqual([8000]);
  expect(flow.quality.unknown.map(r => r.refno)).toEqual(['17384_21']);
  expect(flow.quality.noPanel).toHaveLength(1);
  expect(flow.quality.unmatched).toHaveLength(1);
  vi.spyOn(window, 'open').mockReturnValue(null);
  flow.openPreview();
  expect(flow.receipt.state).toBe('blocked');
  flow.finish();
  expect(ui.curView).toBe('rooms');
  expect(ui.panelGuide).toBe(false);
});

it('只接受当前预览的非空加载结果，离开时保留选库进度', async () => {
  const { flow, ui } = await setup();
  flow.draft.jobId = '22';
  flow.go(6);
  await flushPromises();
  vi.useFakeTimers();
  const postMessage = vi.fn();
  const tab = { location: { replace: vi.fn() }, document: document.implementation.createHTMLDocument(''), postMessage };
  vi.spyOn(window, 'open').mockReturnValue(tab as unknown as Window);
  const port = { close: vi.fn(), onmessage: vi.fn() };
  vi.stubGlobal('MessageChannel', class { port1 = port; port2 = {}; });
  flow.openPreview();
  await vi.advanceTimersByTimeAsync(1300);
  const [{ id }, origin] = postMessage.mock.calls[0];
  expect(origin).toBe(location.origin);
  const data = { type: 'plant-preview-status', state: 'ready', loaded: 1, total: 2 };
  port.onmessage({ data: { ...data, id: 'other' } });
  expect(flow.opened).toBe(false);
  port.onmessage({ data: { ...data, id } });
  expect(flow.opened).toBe(true);
  flow.finish();
  await flushPromises();
  expect(ui.curView).toBe('rooms');
  expect(ui.panelGuide).toBe(false);
  expect(flow.draft.selected).toEqual([7997, 8000]);
});

it('面板与房间关联独立排查，房号重复时按编号添加未选库并回到原房间，操作不提交任务', async () => {
  const { flow, status } = await setup();
  const outside = { ...small, refno: '17384_20', panel_count: 1, panel_refnos: ['2_8'], missing_panel_refnos: ['2_8'],
    member_counts_by_dbnum: { '8000': 5 } };
  status.acceptSnapshot({ ...snap(), backend: { ...snap().backend, room_panels_total: 4, room_panels_ready: 3 } });
  response = { state: 'ok', generation: 'v1', owed_dbnums: [], rooms: [small, outside] };
  flow.draft.selected = [7997];
  flow.go(6);
  await flushPromises();
  expect(flow.diagnostics.panelNote).toBe('');
  expect(flow.diagnostics.groups.map(g => [g.kind, g.rows[0].refno])).toEqual([
    ['geometry', '17384_20'], ['outside', '17384_20']
  ]);
  flow.includeLinked(small.refno);
  expect(flow.step).toBe(6);
  flow.includeLinked(outside.refno);
  await flushPromises();
  expect(flow.step).toBe(5);
  expect(flow.draft.selected).toEqual([7997, 8000]);
  flow.go(6);
  await flushPromises();
  expect(flow.preview.room.refno).toBe(outside.refno);
  expect(flow.previews[0].room.refno).toBe(small.refno);
  expect(flow.diagnostics.groups.map(g => g.kind)).toEqual(['geometry']);
  expect(writes).toEqual([]);
});

it('未就绪面板必须属于登记清单，老版本和未知编号不猜测归属。无可预览房间仍可导出排查报告', async () => {
  const { flow, status } = await setup();
  status.acceptSnapshot({ ...snap(), backend: { ...snap().backend, room_panels_total: 3, room_panels_ready: 1 } });
  const empty = { ...room, panel_count: 1, member_counts_by_dbnum: {} };
  response = { state: 'ok', generation: 'v1', owed_dbnums: [], rooms: [
    empty, { ...empty, refno: '17384_21', panel_refnos: ['2_3'], missing_panel_refnos: ['2_8'] },
    { ...empty, refno: '17384_22', panel_refnos: ['2_5'], missing_panel_refnos: ['2_5','2_5'] }
  ] };
  flow.go(6);
  await flushPromises();
  expect(flow.diagnostics.panelNote).toContain('清单能定位 0 块');
  expect(flow.diagnostics.groups.map(g => g.kind)).toEqual(['empty']);
  expect(flow.issue).toBeTruthy();
  expect(flow.canReport).toBe(true);
  flow.go(4);
  await flushPromises();
  expect(flow.diagnostics.groups).toEqual([]);
  expect(flow.canReport).toBe(false);
});

it('重新检查会清空旧回执，刷新缺口，不显示旧数据', async () => {
  const { flow } = await setup();
  flow.go(6);
  await flushPromises();
  flow.receipt = { state: 'ready', loaded: 1, total: 1 };
  response = { state: 'ok', generation: 'v1', owed_dbnums: [], rooms: [{ ...small, panel_count: 0 }] };
  const refresh = flow.refresh();
  expect(flow.canReport).toBe(false);
  expect(flow.receipt.state).toBe('idle');
  await refresh;
  expect(flow.opened).toBe(false);
  expect(flow.diagnostics.groups.map(g => g.kind)).toEqual(['rules']);
  expect(writes).toEqual([]);
});

const queued = { dbnum: 8012, phase: 'design', state: 'queued', intent: '增量' };
it('后台任务在确认时入队也禁止重复提交，不会阻止使用其他库', async () => {
  const { flow, status, ui } = await setup();
  flow.draft.selected = [8012];
  vi.spyOn(ui, 'askConfirm').mockImplementation(async () => {
    status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [queued] } });
    return true;
  });
  await flow.generate();
  expect(flow.issue).toContain('已排队');
  expect(writes).toEqual([]);
  flow.draft.selected = [7997];
  expect(flow.issue).toBe('');
  flow.go(6);
  await flushPromises();
  expect(flow.step).toBe(6);
  expect(flow.issue).toBe('');
});

it('后台库完成后自动重读清单和房间，进度变化不会反复刷新或修改勾选', async () => {
  const { flow, status } = await setup();
  const db = useDbnumsStore();
  vi.useFakeTimers();
  const read = vi.spyOn(db, 'loadDbnums');
  flow.draft.selected = [8012];
  status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [queued] } });
  await flushPromises();
  status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [{ ...queued, state: 'running' }] } });
  await flushPromises();
  expect(flow.issue).toContain('正在生成');
  status.acceptSnapshot(snap());
  await flushPromises();
  expect(read).not.toHaveBeenCalled();
  expect(flow.issue).toContain('暂时无法确认');
  expect(flow.recommendation.ids).toEqual([]);
  await flow.generate();
  expect(writes).toEqual([]);
  flow.draft.selected = [7997];
  expect(flow.issue).toBe('');
  flow.draft.selected = [8012];
  status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [], recent: [{ dbnum: 8012, ok: true }] } });
  await flushPromises();
  expect(read).toHaveBeenCalledTimes(1);
  expect(flow.waitingCatalog).toBe(true);
  read.mockImplementation(async () => { db.list = db.list.map(d => ({ ...d, initialized: true })); });
  response = { state: 'ok', generation: 'v1', rooms: [room], owed_dbnums: [] };
  await vi.advanceTimersByTimeAsync(2100);
  await flushPromises();
  expect(flow.roomRows).toHaveLength(1);
  expect(flow.draft.selected).toEqual([8012]);
  expect(flow.missing).toEqual([]);
  expect(flow.issue).toBe('');
  expect(writes).toEqual([]);
});

it('队列失败后可手动重试，过期状态不会被当作可生成', async () => {
  const { flow, status } = await setup();
  flow.draft.selected = [8012];
  status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [queued] } });
  await flushPromises();
  status.acceptSnapshot({ ...snap(), sample_health: { id: 1, age_ms: 80000, consecutive_failures: 1 } });
  await flushPromises();
  expect(flow.issue).toBeTruthy();
  expect(flow.recommendation.ids).toEqual([]);
  status.acceptSnapshot({ ...snap(), jobs_summary: { rows: [], recent: [{ dbnum: 8012, ok: false }] } });
  await flushPromises();
  expect(flow.issue).toBe('');
  expect(flow.missing).toEqual([8012]);
  expect(writes).toEqual([]);
});

it('生成完成但清单延迟时只读重试，同步后自动放行', async () => {
  const { flow } = await setup();
  const db = useDbnumsStore();
  flow.draft.jobId = '42';
  flow.draft.selected = [8012];
  db.initJob = { id: 42, kind: 'init', state: 'done', init: { entries: [{ dbnum: 8012, state: 'succeeded' }] } };
  vi.useFakeTimers();
  await flushPromises();
  expect(flow.waitingCatalog).toBe(true);
  const load = vi.spyOn(db, 'loadDbnums').mockImplementation(async () => {
    db.list = db.list.map(d => ({ ...d, initialized: true }));
  });
  await vi.advanceTimersByTimeAsync(2000);
  await flushPromises();
  expect(flow.issue).toBe('');
  expect(flow.missing).toEqual([]);
  expect(load).toHaveBeenCalledTimes(1);
  expect(writes).toEqual([]);
});

it('清单长期不一致时有界重试，手动重试后退出向导取消计时', async () => {
  const { flow, ui } = await setup();
  const db = useDbnumsStore();
  vi.useFakeTimers();
  flow.draft.jobId = '42';
  flow.draft.selected = [8012];
  db.initJob = { id: 42, kind: 'init', state: 'done', init: { entries: [{ dbnum: 8012, state: 'succeeded' }] } };
  const load = vi.spyOn(db, 'loadDbnums');
  await flushPromises();
  await vi.advanceTimersByTimeAsync(100000);
  expect(flow.issue).toContain('仍未同步');
  expect(load).toHaveBeenCalledTimes(8);
  await flow.refresh();
  ui.switchView('overview');
  await flushPromises();
  load.mockClear();
  await vi.advanceTimersByTimeAsync(5000);
  expect(load).not.toHaveBeenCalled();
  expect(writes).toEqual([]);
});

it.each(['HTTP 401', 'site_access.login', '写入需要有效的普华登录授权'])('授权失败 %s 后保留选库，已有模型可读，确认仅重试失败库', async error => {
  const { flow, ui, status } = await setup();
  const db = useDbnumsStore();
  flow.draft.jobId = '91';
  db.initJob = { id: 91, kind: 'init', state: 'done', exit_code: 7, init: { entries: [
    { dbnum: 7997, state: 'already_initialized', model_verdict: 'in_sync' },
    { dbnum: 8000, state: 'blocked', error: error + ' test-private-message' }
  ] } };
  response = { ...response, owed_dbnums: [8000] };
  status.acceptSnapshot(snap());
  await flow.refresh();
  expect(flow.draft.selected).toEqual([7997, 8000]);
  expect(flow.waitingCatalog).toBe(false);
  expect(flow.syncSummary).toContain('1/2');
  expect(flow.loginFailed).toEqual([8000]);
  expect(flow.retry).toEqual([8000]);
  expect(JSON.stringify(localStorage)).not.toContain('test-private-message');
  flow.go(6);
  await flushPromises();
  const replace = vi.fn();
  const tab = { location: { replace }, document: document.implementation.createHTMLDocument(''), opener: window };
  vi.spyOn(window, 'open').mockReturnValue(tab as unknown as Window);
  flow.openPreview();
  expect(new URL(replace.mock.calls[0][0]).searchParams.get('dbnums')).toBe('7997');
  flow.showPanel(5);
  await flushPromises();
  flow.draft.selected.push(8012);
  const confirm = vi.spyOn(ui, 'askConfirm').mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  await flow.generate();
  const message = confirm.mock.calls[0][0];
  expect(message).toEqual(expect.objectContaining({ body: expect.stringContaining('8000') }));
  expect(JSON.stringify(message)).not.toMatch(/7997|8012/);
  expect(writes).toEqual([]);
  await flow.generate();
  expect(writes).toEqual([[8000]]);
  expect(flow.draft.selected).toEqual([7997, 8000, 8012]);
});

it('确认重试期间任务被替换，不能重放上一轮写入', async () => {
  const { flow, ui } = await setup();
  const db = useDbnumsStore();
  flow.draft.jobId = '92';
  db.initJob = { id: 92, kind: 'init', state: 'done', init: { entries: [
    { dbnum: 8000, state: 'blocked', error: 'HTTP 401' }
  ] } };
  vi.spyOn(ui, 'askConfirm').mockImplementation(async () => {
    db.initJob = { id: 95, kind: 'init', state: 'done', init: { entries: [] } };
    return true;
  });
  await flow.generate();
  expect(writes).toEqual([]);
});
