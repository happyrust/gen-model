import { mount, flushPromises, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';
import HistoryArchiveView from '../../src/views/HistoryArchiveView.vue';
import { useHistoryArchive } from '../../src/stores/historyArchive';
import { useUiStore } from '../../src/stores/uiStore';
import { useFleetStore } from '../../src/stores/fleetStore';

const response = (data: unknown, status = 200) => ({
  status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(data)
});
const row = { dbnum: 8000, enabled: true, state: 'ready', generation: 'current-1', latest_sesno: 727, archived_sesno: 724, gaps: 1, bytes: 1024 };
const record = { id: 'archive-01', action: 'backfill', dbnum: 8000, state: 'running', done: 1, total: 2 };
const versions = [{ dbnum: 8000, generation: 'old-1', first_sesno: 5, last_sesno: 724, sessions: 337, current: false, revision: 'old', sites: [{ name: '/1RX03-EQUI', refno: '24384/22399', noun: 'SITE' }] }];
let state: { enabled: boolean; offline: boolean; dbnums: typeof row[]; jobs: typeof record[] };
let view: VueWrapper | undefined;
const sent: [string, string, string][] = [];
const open = async () => {
  view = mount(HistoryArchiveView);
  await flushPromises();
  return view;
};

beforeEach(() => {
  localStorage.clear();
  setActivePinia(createPinia());
  useFleetStore();
  useUiStore().curView = 'history-archive';
  sent.length = 0;
  state = { enabled: true, offline: false, dbnums: [row, { ...row, enabled: false, dbnum: 7997, generation: '', state: 'disabled' }], jobs: [] };
  vi.stubGlobal('fetch', vi.fn(async (url: string, init: RequestInit) => {
    sent.push([url, init.method || 'GET', String(init.body || '')]);
    if (url.endsWith('/status')) return response(state);
    if (url.endsWith('/generations')) return response({ generations: versions });
    return response({ ...record, dbnum: JSON.parse(String(init.body)).dbnum ?? 8000 }, 202);
  }));
});

afterEach(() => {
  view?.unmount();
  view = undefined;
  useHistoryArchive().stop();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('历史归档管理', () => {
  it('区分源库、已应用与可补录范围，缺失证据不显示追平', async () => {
    Object.assign(state.dbnums[0] = { ...row }, { applied_sesno: 726, pending_apply: 1, gaps: 1, reconcile_error: '文件身份不一致' });
    const w = await open();
    expect(w.text()).toContain('已应用至');
    expect(w.text()).toContain('726');
    expect(w.text()).toContain('待应用');
    expect(w.text()).toContain('文件身份不一致');
    expect(w.text()).not.toContain('已追平');
    Object.assign(state.dbnums[0], { pending_apply: null, gaps: null, reconcile_error: null });
    await useHistoryArchive().refresh();
    expect(w.text()).toContain('待补录：待核对');
    expect(useHistoryArchive().locked).toBe(false);
    Object.assign(state.dbnums[0], { gaps: -1 });
    await useHistoryArchive().refresh();
    expect(useHistoryArchive().locked).toBe(true);
  });

  it('读取当前库进度和完整世代，按指定世代校验或备份', async () => {
    const w = await open();
    expect(w.text()).toContain('待补录 1 次');
    expect(w.text()).toContain('1 KiB');
    expect(w.text()).toContain('old-1');
    expect(w.text()).toContain('/1RX03-EQUI');
    expect(sent.map(x => x[0])).toEqual(['/v1/history-archive/status', '/v1/history-archive/generations']);
    vi.spyOn(useUiStore(), 'askConfirm').mockResolvedValue(true);
    const history = w.findAll('.panel-card').at(-1)!;
    await history.findAll('button')[0].trigger('click');
    await flushPromises();
    expect(sent.filter(x => x[1] === 'POST')).toEqual([['/v1/history-archive/jobs', 'POST', JSON.stringify({ dbnum: 8000, action: 'verify', generation: 'old-1' })]]);
    expect(w.text()).toContain('archive-01');
    await w.findAll('.link-btn')[1].trigger('click');
    expect(w.text()).not.toContain('old-1');
    await w.find('button.primary').trigger('click');
    await flushPromises();
    expect(sent.filter(x => x[1] === 'POST')[1][2]).toBe(JSON.stringify({ dbnum: 7997, action: 'initialize' }));
  });

  it('运行时防止重复启动，控制动作绑定到任务编号', async () => {
    state.jobs = [record];
    const w = await open();
    expect(w.find('button.primary').attributes('disabled')).toBeDefined();
    const ui = useUiStore();
    const yes = vi.spyOn(ui, 'askConfirm').mockResolvedValue(false);
    const archive = useHistoryArchive();
    await archive.control(archive.jobs[0], 'pause');
    expect(sent.filter(x => x[1] === 'POST')).toHaveLength(0);
    yes.mockResolvedValue(true);
    state.jobs = [{ ...record, state: 'paused' }];
    await archive.control(archive.jobs[0], 'pause');
    expect(sent.filter(x => x[1] === 'POST')[0]).toEqual(['/v1/history-archive/jobs/archive-01/control','POST','{"action":"pause"}']);
    expect(w.text()).toContain('继续');
    await archive.control(archive.jobs[0], 'resume');
    await archive.control(archive.jobs[0], 'cancel');
    expect(yes).toHaveBeenLastCalledWith(expect.objectContaining({ body: expect.stringContaining('停用该库的自动补录') }));
    expect(sent.filter(x => x[1] === 'POST').map(x => JSON.parse(x[2]).action)).toEqual(['pause','resume','cancel']);
  });

  it('切换站点后放弃旧确认，重新读取新站点', async () => {
    await open();
    const store = useHistoryArchive();
    const ui = useUiStore();
    const old = store.submit('rebuild');
    useFleetStore().switchSite('alpha');
    ui.settleConfirm(true);
    await old;
    await nextTick();
    await flushPromises();
    expect(sent.some(x => x[1] === 'POST')).toBe(false);
    expect(sent.at(-1)?.[0]).toBe('/v1/sites/alpha/history-archive/generations');
  });

  it('关闭归档不读取世代，离线状态锁定写操作', async () => {
    state.enabled = false;
    const w = await open();
    expect(sent).toHaveLength(1);
    expect(w.text()).toContain('尚未启用');
    state.offline = true;
    await useHistoryArchive().refresh();
    expect(w.text()).toContain('仅供离线回放');
    expect(w.find('button.primary').attributes('disabled')).toBeDefined();
    await useHistoryArchive().submit('backup');
    expect(sent.some(x => x[1] === 'POST')).toBe(false);
  });

  it('只读代理可查看，但不发送任何归档命令', async () => {
    Object.assign(state, { read_only: true });
    const w = await open();
    expect(w.text()).toContain('仅允许查看归档');
    expect(w.find('button.primary').attributes('disabled')).toBeDefined();
    const archive = useHistoryArchive();
    await archive.submit('rebuild');
    expect(sent.some(x => x[1] === 'POST')).toBe(false);
  });

  it('旧任务已完成不代表新水位已追平', async () => {
    state.dbnums = [{ ...row, state: 'succeeded', latest_sesno: 1214, archived_sesno: 4, gaps: 1210 }];
    Object.assign(state.dbnums[0], { applied_sesno: 1214, pending_apply: 0 });
    const w = await open();
    expect(w.find('tbody .st-pill').text()).toBe('待补录');
    state.dbnums = [{ ...state.dbnums[0], gaps: 0, archived_sesno: 1214 }];
    await useHistoryArchive().refresh();
    expect(w.find('tbody .st-pill').text()).toBe('已追至水位');
    Object.assign(state.dbnums[0], { gaps: null });
    await useHistoryArchive().refresh();
    expect(w.find('tbody .st-pill').text()).toBe('待核对');
  });

  it('取消后的缓存和冷启动都不进入待补录合计', async () => {
    state.dbnums = [{ ...row, enabled: false, state: 'cancelled', gaps: 1 }];
    const w = await open();
    expect(w.text()).toContain('待补录 0 次');
    expect(w.findAll('tbody tr')[0].findAll('td')[5].text()).toBe('—');
    Object.assign(state.dbnums[0], { gaps: null });
    await useHistoryArchive().refresh();
    expect(w.text()).toContain('待补录 0 次');
    state.dbnums.push({ ...row, dbnum: 8, gaps: 3 });
    await useHistoryArchive().refresh();
    expect(w.text()).toContain('待补录 3 次');
    Object.assign(state.dbnums[1], { gaps: null });
    await useHistoryArchive().refresh();
    expect(w.text()).toContain('待补录：待核对');
  });

  it('维护失败不覆盖库水位，优先使用同次快照中的世代', async () => {
    state.dbnums = [{ ...row, state: 'failed' }];
    Object.assign(state.dbnums[0], { coverage: 'pending' });
    Object.assign(state, { generations: versions });
    const w = await open();
    expect(w.find('tbody .st-pill').text()).toBe('待补录');
    expect(w.text()).toContain('old-1');
    expect(w.text()).toContain('备份全工程');
    expect(sent).toHaveLength(1);
  });

  it('维护期间保留只读进度，维护结束后解除锁定', async () => {
    Object.assign(state, { read_only: true, maintenance_active: true });
    const w = await open();
    expect(w.text()).toContain('维护期间仅可查看');
    expect(useHistoryArchive().locked).toBe(true);
    Object.assign(state, { read_only: false, maintenance_active: false });
    await useHistoryArchive().refresh();
    expect(useHistoryArchive().canStart).toBe(true);
  });

  it('执行中的校验、备份和小文件合并不可中断', async () => {
    state.jobs = ['verify','backup','compact'].map((action, i) => ({ ...record, action, id: 'j-' + i }));
    const w = await open();
    expect(w.text()).toContain('执行期间不可中断');
    expect(w.findAll('button').some(e => e.text() === '暂停')).toBe(false);
    const archive = useHistoryArchive();
    await archive.control(archive.jobs[0], 'cancel');
    expect(sent.some(x => x[1] === 'POST')).toBe(false);
  });

  it('服务数据不完整时不允许操作', async () => {
    state.jobs = [{ ...record, id: 'bad/job' }];
    const w = await open();
    expect(w.text()).toContain('数据不完整');
    expect(useHistoryArchive().locked).toBe(true);
  });

  it('失败时禁用陈旧数据并允许重试，离开页面后忽略迟到的响应', async () => {
    const w = await open();
    const store = useHistoryArchive();
    vi.mocked(window.fetch).mockResolvedValueOnce(response({message:'服务中断'}, 502) as Response);
    await store.refresh();
    expect(w.find('[role="alert"]').text()).toContain('服务中断');
    expect(store.canStart).toBe(false);
    await store.refresh();
    expect(store.canStart).toBe(true);
    let finish!: (r: Response) => void;
    vi.mocked(window.fetch).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
    const old = store.refresh();
    store.stop();
    finish(response(state) as Response);
    await old;
    expect(store.status).toBeUndefined();
  });
});

it('初始化失败与未配置分开显示，原始异常不回显', async () => {
  Object.assign(state, { enabled: false, configured: true, startup_error: 'DO_NOT_RENDER_INTERNAL_DETAIL' });
  const w = await open();
  expect(w.text()).toContain('历史归档启动失败');
  expect(w.text()).not.toContain('DO_NOT_RENDER_INTERNAL_DETAIL');
  expect(w.text()).not.toContain('尚未启用');
  expect(useHistoryArchive().locked).toBe(true);
});
