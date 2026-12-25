// 房间页的用例（规范 048 M3，接替旧分片 d2-rooms.js 的后一半）。旧单测 tests/web-unit.js 分段 10 里「改写」「文本」的那些搬到这里，
// 用例名照抄，期望值除了旧页面才有的写法（内联的 onclick）也照抄。旧用例看的是假的页面元素，这里挂上真的 RoomsView、
// 用真的 roomsStore，看画出来的页面：画出来的标记（房间行、说明区的一条、页面上的字）；读清单（进页、刷新、出错、老面板服务、401、
// 连发两次、切换服务器）；过期与自动重读（syncRoomsView）和分批画；后端停过又起来；欠账清了；被状态推翻。
// 请求是假的：/v1/rooms 的每一次都等用例给答复（什么时候回、回什么由用例定），别的请求直接回空对象；
// 分批画排在后面的活（requestAnimationFrame）由用例一个个放行。一个 describe 是旧单测里的一段连续场景，里面的用例按次序跑、共用一个页面。
// 规则面板和「所在库」弹层的画法是新加的用例，在文件最后。
import fs from 'node:fs';
import path from 'node:path';
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import AppPopover from '../../src/components/common/AppPopover.vue';
import TopHeader from '../../src/components/layout/TopHeader.vue';
import { fmtClock } from '../../src/domain/core.js';
import { roomsRows } from '../../src/domain/rooms.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore } from '../../src/stores/roomsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';
import RoomSummaryCard from '../../src/views/overview/RoomSummaryCard.vue';
import RoomsView from '../../src/views/rooms/RoomsView.vue';

type Data = Record<string, any>;
interface Req {
  url: string;
  path: string;
  resolve: (r: unknown) => void;
  reject: (e: unknown) => void;
}

// 答复的样例就是协议夹具里那一份（和 Rust 那边的测试同一份）：5 间房，含同号不同库、没有名称、库号读不出、构件数读不出
const sample: Data = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'rooms.json'), 'utf8'));
const rows = roomsRows(sample.rooms);
const clock: string = fmtClock(Date.parse(sample.at));
const raw = (refno: string, room_num: string, name: string | null, dbnum: number | null, panel_count: number | null, member_count: number | null) =>
  ({ refno, room_num, name, dbnum, panel_count, member_count });
const unknownAll = sample.rooms.map((r: Data) => ({ ...r, member_count: null }));
const none = (state: string, reason: string) => ({ schema: 1, state, reason, rooms: [], counts: 'unknown', owed_dbnums: null, at: null });

const svcs = (up: boolean) => [{ name: 'database', state: 'ok', pid: 11 }, { name: 'backend', state: up ? 'ok' : 'stopped', pid: up ? 4242 : 0 }];
const stat = (b: Data | null, up?: boolean) => ({ services: svcs(up !== false), backend: b });
const idleAt = (g: string) => ({ room_status: 'ready', room_generation: g });
const running = (g: string) => ({ room_status: 'ready', room_generation: g, room_reinit: { state: 'running', stage: 'mesh-warm' } });

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
const flush = async () => { await new Promise((r) => setTimeout(r, 0)); await nextTick(); };

/** 挂上房间页：假的请求、排着的分批画、一套新的 store。切换目标时只挂了房间页那一个钩子（和旧单测只调 resetRooms 一样） */
function openPage() {
  localStorage.clear();
  history.replaceState(null, '', '/');
  const reqs: Req[] = [];
  const frames: (() => void)[] = [];
  vi.stubGlobal('fetch', (url: string) => {
    const p = String(url).replace(/^https?:\/\/[^/]+/, '');
    // 计算复核区自己读 /v1/rooms/audit（roomAuditStore 有自己的用例），不排进房间清单这条队
    if (!p.startsWith('/v1/rooms') || p.startsWith('/v1/rooms/audit')) return Promise.resolve(json({}));
    return new Promise((resolve, reject) => { reqs.push({ url: String(url), path: p, resolve, reject }); });
  });
  vi.stubGlobal('requestAnimationFrame', (fn: () => void) => { frames.push(fn); return frames.length; });
  vi.stubGlobal('innerHeight', 900);
  const pinia = createPinia();
  setActivePinia(pinia);
  const rooms = useRoomsStore();
  const status = useStatusStore();
  const fleet = useFleetStore();
  const ui = useUiStore();
  fleet.onTargetSwitch({ resetForTarget: rooms.resetForTarget });
  ui.curView = 'rooms';
  const w: VueWrapper = mount(RoomsView, { global: { plugins: [pinia] }, attachTo: document.body });

  const asked = () => reqs.map((r) => r.path);
  const req = () => reqs[reqs.length - 1];
  const ok = async (r: Req, res: unknown) => { r.resolve(json(res)); await flush(); };
  // 给数字就是那个 HTTP 状态码；给错误对象就是请求没发出去（连不上）
  const no = async (r: Req, e: number | Error) => { if (typeof e === 'number') r.resolve(json({}, e)); else r.reject(e); await flush(); };
  const frame = async () => { const fn = frames.shift(); if (fn) fn(); await flush(); };
  /** 喂一次状态；不给就是「状态没了」 */
  const push = async (b?: Data | null, up?: boolean) => {
    status.lastStatus = b === undefined ? null : stat(b, up);
    rooms.syncRoomsView();
    await flush();
  };
  const trs = () => w.findAll('#rooms-body tr').length;
  const notesText = () => w.find('#rooms-notes').html({ raw: true }).replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
  const text = (sel: string) => w.find(sel).text();
  const hidden = (sel: string) => w.find(sel).classes().includes('hidden');
  const table = () => w.find('#rooms-table').element as HTMLElement;
  return { w, reqs, frames, rooms, status, fleet, ui, asked, req, ok, no, frame, push, trs, notesText, text, hidden, table };
}
type Page = ReturnType<typeof openPage>;
const leave = (p: Page | undefined) => { if (p) p.w.unmount(); vi.unstubAllGlobals(); };

// =====================================================================================================================
// 画出来的标记
// =====================================================================================================================
describe('房间页画出来的标记', () => {
  let p: Page;
  beforeAll(async () => {
    p = openPage();
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), sample);
  });
  afterAll(() => leave(p));
  const rowOf = (refno: string) => p.w.findAll('#rooms-body tr').find((tr) => tr.findAll('td')[2].text() === refno)!;
  // v-if 没画出来的那一支在开发构建里留一个注释占位；页面契约不算注释（走查录的结构也不记）
  const bare = (html: string) => html.replace(/<!--[\s\S]*?-->/g, '');
  const cellHtml = (refno: string, i: number) => bare(rowOf(refno).findAll('td')[i].html({ raw: true }));

  it('房间行 名称为空、库号读不出写「—」', () => {
    expect((cellHtml(rows[2].refno, 1) === '<td><span class="cell-muted">—</span></td>') + '|' + (cellHtml(rows[3].refno, 3) === '<td class="cell-mono"><span class="cell-muted">—</span></td>')).toBe('true|true');
  });
  it('房间行 构件数读不出写「未知」、是 0 就写 0', () => {
    expect((cellHtml(rows[4].refno, 5) === '<td class="num cell-muted">未知</td>') + '|' + (cellHtml(rows[2].refno, 5) === '<td class="num">0</td>')).toBe('true|true');
  });
  it('房间行 文字要转义', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { ...sample, rooms: [raw('1_<i>', 'R<1>', 'a&b', 1, 1, 1)] });
    expect(bare(p.w.find('#rooms-body tr').html({ raw: true })).includes('R&lt;1&gt; ↗</button></td><td>a&amp;b</td><td class="cell-mono cell-muted">1_&lt;i&gt;</td>')).toBe(true);
  });
  it('房间号按钮：按这一行的编号在 plant-ui 房间树里打开；没有编号的行房间号是字不是按钮', async () => {
    const opened: string[] = [];
    vi.stubGlobal('open', (url: string) => { opened.push(url); return null; });
    p.status.lastStatus = { services: [], urls: { backend: 'http://10.0.0.5:5391/ui' } };
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { ...sample, rooms: [raw('7_1', 'A101', '/A', 1, 1, 1), raw('', 'B202', '/B', 1, 1, 1)] });
    await p.w.find('#rooms-body tr button.link-btn').trigger('click');
    const second = p.w.findAll('#rooms-body tr')[1].findAll('td')[0];
    p.status.lastStatus = null;
    expect([opened.join(), second.find('button').exists(), second.text()].join('|')).toBe('http://10.0.0.5:5391/ui?tab=room_tree&room=7_1|false|B202');
  });
  it('说明区的一条 色调、转义、「重试」、另起一行的话', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { schema: 1, state: 'error', reason: '<x>', rooms: [] });
    const html = p.w.find('#rooms-notes .rooms-note').html({ raw: true });
    const before = p.reqs.length;
    await p.w.find('#rooms-notes .rooms-note button.link-btn').trigger('click');
    await flush();
    expect([
      html.startsWith('<div class="rooms-note bad"><div>读取出错：&lt;x&gt; <button type="button" class="link-btn">重试</button></div>'),
      html.endsWith(`<div class="rooms-note-sub">下面是 ${clock} 读到的清单</div></div>`),
      (p.reqs.length - before) + ':' + p.req().path
    ].join('|')).toBe('true|true|1:/v1/rooms?fresh=1');
  });
  it('房间页 构件数的口径写在页面上（列头的注）', () => {
    const note = '按库里的归属关系去重后数，不含管道分支本身和直管段，与前端房间树上的数同一口径';
    expect([p.w.find('#rooms-head .th-info').attributes('data-tip') === note, p.w.find('#rooms-count-note').text().includes(note)].join('|')).toBe('true|true');
  });
});

describe('房间页的入口', () => {
  beforeAll(() => { vi.stubGlobal('fetch', async () => json({})); });
  afterAll(() => vi.unstubAllGlobals());
  it('房间页 页签排在「设计库」后面', async () => {
    localStorage.clear();
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const w = mount(TopHeader, { global: { plugins: [pinia] } });
    const views = w.findAll('#view-tabs .seg-btn').map((t) => t.attributes('data-view'));
    await w.find('#view-tabs [data-view=rooms]').trigger('click');
    expect([views[views.indexOf('dbnums') + 1], w.find('#view-tabs [data-view=rooms]').text(), ui.curView].join('|')).toBe('rooms|房间|rooms');
    w.unmount();
  });
  it('房间卡片 房间数那一段是按钮，点了到「房间」页', async () => {
    localStorage.clear();
    const pinia = createPinia();
    setActivePinia(pinia);
    const ui = useUiStore();
    const status = useStatusStore();
    status.lastStatus = stat({ room_status: 'ready', room_rooms: 12, room_panels_ready: 40, room_panels_total: 40 });
    const w = mount(RoomSummaryCard, { global: { plugins: [pinia] } });
    await nextTick();
    const btn = w.find('#room-counts');
    await btn.trigger('click');
    expect([btn.element.tagName, ui.curView].join('|')).toBe('BUTTON|rooms');
    w.unmount();
  });
});

// =====================================================================================================================
// 取数：进页读一次、刷新带 fresh、出错留旧清单、老面板服务的两条路、401、切换服务器不串
// =====================================================================================================================
describe('房间页取数', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));

  it('loadRooms 进页：发一次请求、不带 fresh，页面先写「正在读取…」', async () => {
    p.rooms.enterRooms();
    await flush();
    expect([p.asked().join(' '), p.text('#rooms-summary'), p.notesText()].join('|')).toBe('/v1/rooms|正在读取…|正在读取…');
  });
  it('loadRooms 读成：5 行、摘要、欠账提示，表露出来', async () => {
    await p.ok(p.req(), sample);
    expect([p.trs(), p.text('#rooms-summary'), p.notesText(), p.hidden('#rooms-table')].join('|'))
      .toBe(`5|共 5 间 · 有构件 3 间 · 无构件 1 间 · 构件数未知 1 间 · 读取于 ${clock}|有 1 个库的房间归属还没重算，下面的构件数可能不全 库号 8000|false`);
  });
  it('loadRooms 读成：表上方写着构件数的口径', () => {
    expect(p.hidden('#rooms-count-note')).toBe(false);
  });
  it('搜索后没有行：表里写「没有符合的房间」，旁边写「匹配 0 / 5 间」', async () => {
    await p.w.find('#rooms-filter').setValue('zzz');
    expect([p.w.find('#rooms-body').text().includes('没有符合的房间'), p.text('#rooms-match')].join('|')).toBe('true|匹配 0 / 5 间');
    await p.w.find('#rooms-filter').setValue('');
  });
  it('loadRooms 刷新：带 fresh=1；读的时候旧清单还在，摘要后面写「正在读取…」', async () => {
    p.rooms.loadRooms(true);
    await flush();
    expect([p.asked()[1], p.trs(), p.text('#rooms-summary').endsWith(' · 正在读取…')].join('|')).toBe('/v1/rooms?fresh=1|5|true');
  });
  it('loadRooms 读取出错：写原因、给「重试」，旧清单留着并写明读取时间', async () => {
    await p.no(p.req(), 500);
    const retry = p.w.find('#rooms-notes button.link-btn');
    expect([p.notesText().startsWith(`读取出错：服务器返回 HTTP 500 重试 下面是 ${clock} 读到的清单`), retry.exists() && retry.text() === '重试', p.trs()].join('|')).toBe('true|true|5');
  });
  it('loadRooms 连不上面板服务：照实写，旧清单还在', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.no(p.req(), new TypeError('Failed to fetch'));
    expect(p.notesText().startsWith('读取出错：连不上 10.0.0.5:8600 重试') + '|' + p.trs()).toBe('true|5');
  });
  it('后端不给构件数：列头旁的说明露出，两项功能停用，行照常、按房间号排，构件数一列全是「—」', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { ...sample, counts: 'unsupported', counts_reason: '后端版本较旧，不提供构件数', owed_dbnums: null, rooms: unknownAll });
    p.rooms.setOnlyEmpty(true);
    p.rooms.sortBy('members');
    p.rooms.sortBy('members');
    await nextTick();
    const only = p.w.find('#rooms-only-empty').element as HTMLInputElement;
    const body = p.w.findAll('#rooms-body tr');
    expect([
      p.hidden('#rooms-counts-off'), only.disabled, only.checked, p.w.find('#rooms-sort-members').attributes('aria-disabled') === 'true',
      body.map((tr) => tr.findAll('td')[2].text()).join(' '), body.filter((tr) => tr.findAll('td')[5].text() === '—').length
    ].join('|')).toBe('false|true|false|true|24381_410 24381_355 24381_100 24382_100 24381_230|5');
  });
  it('后端不给构件数：表上方不写构件数的口径（没有数可说）', () => {
    expect(p.hidden('#rooms-count-note')).toBe(true);
    p.rooms.setOnlyEmpty(false);
    p.rooms.sortBy('num');
  });
  it('loadRooms 未通过：只写原因，旧清单不留、表收起来、表里没有行', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { schema: 1, state: 'blocked', reason: '重新生成房间模型失败', rooms: [], counts: 'unknown', owed_dbnums: null, at: sample.at });
    expect([p.notesText(), p.hidden('#rooms-table'), p.trs() ? 'rows' : '', p.text('#rooms-summary')].join('|')).toBe('房间模型初始化未通过 重新生成房间模型失败|true||');
  });
  it('loadRooms 后端没有房间清单接口', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { schema: 1, state: 'backend_too_old', reason: '后端版本较旧，没有房间清单接口', rooms: [] });
    expect(p.notesText()).toBe('这个版本的后端不提供房间清单');
  });
  it('loadRooms 老的面板服务没有这个端点（404）', async () => {
    p.rooms.loadRooms(false);
    await flush();
    await p.no(p.req(), 404);
    expect(p.notesText()).toBe('那台服务器上的面板服务版本较旧，不提供房间清单');
  });
  it('loadRooms 能力表里没有 rooms：不发请求，直接写那句话', async () => {
    p.rooms.resetForTarget();
    p.fleet.agentInfo = { schema: 1, caps: ['status.long_poll', 'dbnums'] };
    const before = p.reqs.length;
    p.rooms.loadRooms(false);
    await flush();
    expect((p.reqs.length - before) + '|' + p.notesText()).toBe('0|那台服务器上的面板服务版本较旧，不提供房间清单');
  });
  it('loadRooms 401：这一页不改口（令牌的事由现有逻辑管）', async () => {
    p.fleet.agentInfo = { schema: 1, caps: ['dbnums', 'rooms'] };
    p.rooms.resetForTarget();
    p.rooms.loadRooms(false);
    await flush();
    await p.no(p.req(), 401);
    expect([p.rooms.peek().last, p.rooms.peek().loading, p.notesText()].join('|')).toBe('|false|');
  });
  it('loadRooms 连着发两次：只认后发的那次，先发的晚到也不盖', async () => {
    p.rooms.loadRooms(false);
    await flush();
    const first = p.req();
    p.rooms.loadRooms(true);
    await flush();
    const second = p.req();
    await p.ok(second, { ...sample, rooms: sample.rooms.slice(0, 3) });
    await p.ok(first, sample);
    expect(p.trs()).toBe(3);
  });
  it('loadRooms 不认识的结果：读不到房间清单 + 原因 + 重试，旧清单留着', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { schema: 1, state: 'something_new', reason: '新的原因', rooms: [] });
    expect(p.notesText().startsWith('读不到房间清单：新的原因 重试 下面是') + '|' + p.trs()).toBe('true|3');
  });
  it('loadRooms 答复读不懂：照实写，不卡在「正在读取」', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), { ...sample, rooms: [{ refno: 'x_1' }, null] });
    expect(p.notesText().startsWith('读取出错：面板服务的答复读不懂 重试') + '|' + p.rooms.peek().loading).toBe('true|false');
  });

  // 切换服务器（FR-034、SC-006）：请求没回来就切了，上一台的结果丢掉
  let stale: Req;
  let current: Req;
  it('resetRooms 清单、按库筛选、只看无构件清掉，页面上没有上一台的行，排序留着', async () => {
    p.rooms.loadRooms(false);
    await flush();
    stale = p.req();
    p.rooms.toggleLib('7997');
    p.rooms.setOnlyEmpty(true);
    p.rooms.sortBy('members');
    p.rooms.sortBy('members');
    p.fleet.switchTarget('http://10.0.0.9:8600');
    await nextTick();
    const s = p.rooms.peek();
    expect([s.list, s.last, s.libs.size, s.onlyEmpty, p.trs(), p.text('#rooms-summary'), s.sort, s.desc].join('|')).toBe('||0|false|0||members|true');
  });
  it('切换服务器 上一台的答复晚到：丢掉，页面上没有它的行，这一台的读取还在等', async () => {
    p.rooms.sortBy('num');
    p.rooms.loadRooms(false);
    await flush();
    current = p.req();
    await p.ok(stale, sample);
    expect([p.trs(), p.rooms.peek().list, p.rooms.peek().loading].join('|')).toBe('0||true');
  });
  it('切换服务器 这一台的答复：照常显示，请求发给的是这一台', async () => {
    await p.ok(current, { ...sample, rooms: sample.rooms.slice(0, 2), owed_dbnums: [] });
    expect(p.trs() + '|' + current.url.replace(/\/v1\/.*$/, '')).toBe('2|http://10.0.0.9:8600');
  });
});

// =====================================================================================================================
// 过期与自动重读（syncRoomsView）：喂一串状态，看什么时候读、读几次；接着是上千行的分批画
// =====================================================================================================================
describe('房间页过期与自动重读、分批画', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));
  const gen = (g: string, list?: unknown[]) => ({ ...sample, generation: g, ...(list ? { rooms: list } : {}) });

  it('syncRoomsView 还没读过这一页：状态来了不读、也不记标记', async () => {
    p.ui.curView = 'overview';
    await p.push(idleAt('g1'));
    expect(p.reqs.length + '|' + p.rooms.peek().want).toBe('0|false');
  });
  it('syncRoomsView 进页读到的代号和状态一致：就读这一次（不带 fresh），不标过期', async () => {
    p.ui.curView = 'rooms';
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), gen('g1'));
    expect([p.asked().join(' '), p.hidden('#rooms-stale')].join('|')).toBe('/v1/rooms|true');
  });
  it('syncRoomsView 和这一页有关的几样没变：不读、不动页面', async () => {
    p.w.find('#rooms-summary').element.textContent = '没有被重写';
    const ver = p.rooms.ver;
    await p.push(idleAt('g1'));
    expect(p.reqs.length + '|' + p.text('#rooms-summary')).toBe('1|没有被重写');
    expect(p.rooms.ver).toBe(ver);
  });
  it('syncRoomsView 一趟重新初始化在跑：不读，写「完成后自动更新」，旧清单留着并标「已过期」', async () => {
    await p.push(running('g1'));
    expect([p.reqs.length, p.notesText().startsWith(`正在重新初始化，完成后自动更新 下面是 ${clock} 读到的清单`), p.hidden('#rooms-stale'), p.trs()].join('|')).toBe('1|true|false|5');
  });
  it('syncRoomsView 在忙期间代号变了也不读', async () => {
    await p.push(running('g2'));
    expect(p.reqs.length).toBe(1);
  });
  it('syncRoomsView 忙转闲：读一次，要新的（fresh=1）', async () => {
    await p.push(idleAt('g2'));
    expect(p.reqs.length + '|' + p.asked()[1]).toBe('2|/v1/rooms?fresh=1');
  });
  it('syncRoomsView 读回来代号对上了：不再读，过期标记收起，行换成新的', async () => {
    await p.ok(p.req(), gen('g2', sample.rooms.slice(0, 4)));
    expect([p.reqs.length, p.hidden('#rooms-stale'), p.trs()].join('|')).toBe('2|true|4');
  });
  it('syncRoomsView 换代了（没看到忙的那一段）：标「已过期」并读一次', async () => {
    await p.push(idleAt('g3'));
    expect(p.reqs.length + '|' + p.hidden('#rooms-stale')).toBe('3|false');
  });
  it('syncRoomsView 读回来代号还不等：不再自动读（不打转），过期标记留着', async () => {
    await p.ok(p.req(), gen('g2'));
    expect(p.reqs.length + '|' + p.hidden('#rooms-stale')).toBe('3|false');
  });
  it('syncRoomsView 同一个代号只自动读一次：状态再变也不读', async () => {
    await p.push({ ...idleAt('g3'), room_funnel: { candidates: 1, keyword_hits: 1, compliant: 1 } });
    await p.push(idleAt('g3'));
    expect(p.reqs.length).toBe(3);
  });
  it('syncRoomsView 代号又变了：再读一次', async () => {
    await p.push(idleAt('g4'));
    expect(p.reqs.length).toBe(4);
    await p.ok(p.req(), gen('g4'));
  });
  it('syncRoomsView 不在这一页：不读，只记「该重读」', async () => {
    p.ui.curView = 'overview';
    await p.push(running('g4'));
    await p.push(idleAt('g5'));
    expect(p.reqs.length + '|' + p.rooms.peek().want).toBe('4|true');
  });
  it('syncRoomsView 进页：读一份新的（fresh=1），标记放下', async () => {
    p.ui.curView = 'rooms';
    p.rooms.enterRooms();
    await flush();
    expect(p.asked()[4] + '|' + p.rooms.peek().want).toBe('/v1/rooms?fresh=1|false');
    await p.ok(p.req(), gen('g5'));
  });
  it('syncRoomsView 后端停了：不读，写「后端没有运行」，旧清单留着、不标过期', async () => {
    await p.push(null, false);
    expect([p.reqs.length, p.notesText().startsWith(`后端没有运行，读不到房间清单 下面是 ${clock} 读到的清单`), p.hidden('#rooms-stale'), p.trs()].join('|')).toBe('5|true|true|5');
  });
  it('syncRoomsView 后端起来了、房间模型在装载：不读，写「房间模型正在初始化」', async () => {
    await p.push({ room_status: 'loading' });
    expect(p.reqs.length + '|' + p.notesText().startsWith('房间模型正在初始化，完成后自动更新 下面是')).toBe('5|true');
  });
  it('syncRoomsView 装载完（代号没变）：也读一次', async () => {
    await p.push(idleAt('g5'));
    expect(p.reqs.length).toBe(6);
    await p.ok(p.req(), gen('g5'));
  });
  it('syncRoomsView 状态没了：不读，照上次读到的显示', async () => {
    await p.push();
    expect(p.reqs.length + '|' + p.trs()).toBe('6|5');
  });
  it('读到「后端没有运行」：旧清单留着', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    expect(p.notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + p.trs()).toBe('true|5');
  });
  it('syncRoomsView 上次读到「后端没有运行」，状态说它起来了：读一次', async () => {
    await p.push(idleAt('g6'));
    expect(p.reqs.length).toBe(8);
    await p.ok(p.req(), gen('g6'));
  });
  it('syncRoomsView 读取出错之后状态没变：不自动重试，等手动「重试」', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.no(p.req(), new TypeError('Failed to fetch'));
    await p.push(idleAt('g6'));
    expect(p.reqs.length + '|' + p.notesText().startsWith('读取出错：连不上 10.0.0.5:8600 重试')).toBe('9|true');
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), gen('g6'));
  });

  // 自动重读发出去还没回来就切了服务器：结果被丢，新服务器上不串、也不多读
  let mine: Req;
  it('切换服务器 自动重读的答复晚到：丢掉', async () => {
    await p.push(idleAt('g7'));
    const late = p.req();
    p.status.lastStatus = null;
    p.fleet.switchTarget('http://10.0.0.9:8600');
    p.rooms.loadRooms(false);
    await flush();
    mine = p.req();
    await p.ok(late, gen('g7'));
    expect([p.reqs.length, p.trs(), p.rooms.peek().list].join('|')).toBe('12|0|');
  });
  it('切换服务器 新服务器的状态来了、进页那次还在读：不另发', async () => {
    await p.push(idleAt('other-1'));
    expect(p.reqs.length).toBe(12);
  });
  it('切换服务器 新服务器的清单：一行，不标过期，没有多读', async () => {
    await p.ok(mine, gen('other-1', sample.rooms.slice(0, 1)));
    expect([p.trs(), p.hidden('#rooms-stale'), p.reqs.length].join('|')).toBe('1|true|12');
  });
  it('syncRoomsView 进页那次停在 401：状态通了补读一次（不带 fresh）', async () => {
    p.status.lastStatus = null;
    p.rooms.resetForTarget();
    p.rooms.loadRooms(false);
    await flush();
    await p.no(p.req(), 401);
    await p.push(idleAt('other-1'));
    expect(p.reqs.length + '|' + p.asked()[13]).toBe('14|/v1/rooms');
  });
  it('syncRoomsView 补读回来：照常显示', async () => {
    await p.ok(p.req(), gen('other-1'));
    expect(p.trs()).toBe(5);
  });

  // 上千行分批画：头一批 300 行立刻写进去，其余每批 400 行排在后面补；补到一半又要画别的，旧的那一轮自己停下
  const many = Array.from({ length: 1000 }, (_, i) => raw('9_' + i, 'R' + (i + 1), '/N' + i, i % 2 ? 7997 : 8000, 1, i % 3));
  let staleFrame: () => void;
  it('分批画 几行的清单一次写完，不排后面的活', () => {
    expect(p.frames.length).toBe(0);
  });
  it('分批画 1000 行：先写进去 300 行，排了一次补画；摘要按整份清单算', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), gen('other-1', many));
    expect([p.trs(), p.frames.length, p.text('#rooms-summary').startsWith('共 1000 间 · ')].join('|')).toBe('300|1|true');
  });
  it('分批画 补一批：700 行，接着排下一批', async () => {
    await p.frame();
    expect(p.trs() + '|' + p.frames.length).toBe('700|1');
  });
  it('分批画 补到一半、内容没变又画一次：不动，不重新排', async () => {
    p.rooms.setTerm(p.rooms.term);
    await nextTick();
    expect(p.trs() + '|' + p.frames.length).toBe('700|1');
  });
  it('分批画 补完：1000 行，不再排', async () => {
    await p.frame();
    expect(p.trs() + '|' + p.frames.length).toBe('1000|0');
  });
  it('分批画 换了排序：又从头一批 300 行起，排在最前的是 R1000', async () => {
    p.rooms.sortBy('num');
    await nextTick();
    expect([p.trs(), p.frames.length, p.w.find('#rooms-body tr').text().includes('9_999')].join('|')).toBe('300|1|true');
  });
  it('分批画 补到一半换了搜索词：表里只有新的 12 行，不另排', async () => {
    await p.w.find('#rooms-filter').setValue('r10');
    staleFrame = p.frames.shift()!;
    expect([p.trs(), p.frames.length, p.text('#rooms-match')].join('|')).toBe('12|0|匹配 12 / 1000 间');
  });
  it('分批画 旧的那一轮轮到了：不再往表里补', async () => {
    staleFrame();
    await flush();
    expect(p.trs() + '|' + p.frames.length).toBe('12|0');
  });

  // 滚动位置：条件变了回到表顶上从头看；条件没变、只是清单读了新的，头一批一直写到眼下看着的那一行
  it('分批画 内容和条件都没变又画一次：滚动位置不动', async () => {
    p.table().scrollTop = 4000;
    p.rooms.setTerm('r10');
    await nextTick();
    expect(p.table().scrollTop).toBe(4000);
  });
  it('分批画 换了条件（清掉搜索词）：表滚回顶上，头一批还是 300 行', async () => {
    await p.w.find('#rooms-filter').setValue('');
    expect([p.table().scrollTop, p.trs(), p.frames.length].join('|')).toBe('0|300|1');
  });
  it('分批画 补完 1000 行', async () => {
    await p.frame();
    await p.frame();
    expect(p.trs() + '|' + p.frames.length).toBe('1000|0');
  });
  it('分批画 条件没变、清单读了新的：滚动位置不动，头一批写到眼下看着的那一行', async () => {
    // 人滚到了表的深处：表身顶上在窗口上方 23000 px，1000 行共高 40000（平均行高 40），窗口高 900 → 眼下看到第 598 行，头一批写 599 行
    const body = p.w.find('#rooms-body').element as HTMLElement;
    p.table().scrollTop = 23200;
    Object.defineProperty(body, 'offsetHeight', { configurable: true, get: () => 40000 });
    Object.defineProperty(body, 'getBoundingClientRect', { configurable: true, value: () => ({ top: -23000 }) });
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), gen('other-1', many.map((r) => ({ ...r, member_count: 7 }))));
    expect([p.table().scrollTop, p.trs(), p.frames.length].join('|')).toBe('23200|599|1');
  });
  it('分批画 接着补一批：999 行，还排着一批', async () => {
    await p.frame();
    expect(p.trs() + '|' + p.frames.length).toBe('999|1');
    const body = p.w.find('#rooms-body').element as HTMLElement;
    Reflect.deleteProperty(body, 'offsetHeight');
    Reflect.deleteProperty(body, 'getBoundingClientRect');
  });
  it('分批画 切换服务器：表清空', async () => {
    p.fleet.switchTarget('');
    await nextTick();
    expect(p.trs()).toBe(0);
  });
  it('分批画 切换服务器：排着的那一批轮到了也不往表里写', async () => {
    await p.frame();
    expect(p.trs() + '|' + p.frames.length).toBe('0|0');
  });
});

// =====================================================================================================================
// 后端停过又起来（T504 终测时查出的一处）：停着的时候读到的「后端没有运行」不能一直留在页面上。
// 要害是第一组：这个代号已经自动读过一次、装载得快没看到「在忙」、代号也没变——「忙转闲」和「换代」两条都不触发。
// =====================================================================================================================
describe('房间页：后端停过又起来', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));
  const gen = (g: string) => ({ ...sample, generation: g });
  const push = (b: Data | null, up?: boolean) => p.push(b, up);

  it('停过又起来 铺垫：进页读一次、忙转闲自动读一次，这个代号记成自动读过', async () => {
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), gen('h1'));
    await push(idleAt('h1'));
    await push({ room_status: 'loading' });
    await push(idleAt('h1'));
    await p.ok(p.req(), gen('h1'));
    expect(p.asked().join(' ') + '|' + p.rooms.peek().autoGen).toBe('/v1/rooms /v1/rooms?fresh=1|h1');
  });
  it('停过又起来 停着的时候点刷新：写「后端没有运行」，旧清单留着', async () => {
    await push(null, false);
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    expect(p.notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + p.trs()).toBe('true|5');
  });
  it('停过又起来 进程起来了、还没报房间状态：先不读（读了也是「没有运行」）', async () => {
    await push(null, true);
    expect(p.reqs.length).toBe(3);
  });
  it('停过又起来 报出房间状态（没看到忙的那一段、代号没变、这个代号自动读过）：读一次，要新的', async () => {
    await push(idleAt('h1'));
    expect(p.reqs.length + '|' + p.asked()[3]).toBe('4|/v1/rooms?fresh=1');
  });
  it('停过又起来 读回来：「后端没有运行」那句话没有了，清单照常，不标过期', async () => {
    await p.ok(p.req(), gen('h1'));
    expect([p.notesText().includes('后端没有运行'), p.trs(), p.hidden('#rooms-stale')].join('|')).toBe('false|5|true');
  });
  it('停过又起来 之后状态不变：不再读', async () => {
    await push(idleAt('h1'));
    expect(p.reqs.length).toBe(4);
  });
  it('停过又起来 起来以后在装载：不读，写「房间模型正在初始化」', async () => {
    await push(null, false);
    await push({ room_status: 'loading' });
    expect(p.reqs.length + '|' + p.notesText().startsWith('房间模型正在初始化，完成后自动更新 下面是')).toBe('4|true');
  });
  it('停过又起来 中间看到了在忙：闲下来时一共只读一次（两个记号一起放下）', async () => {
    await push(idleAt('h1'));
    expect([p.reqs.length, p.rooms.peek().wasBusy, p.rooms.peek().wasDown].join('|')).toBe('5|false|false');
    await p.ok(p.req(), gen('h1'));
  });
  it('停过又起来 停着的时候没读过、代号没变：后端重启过，也读一份新的', async () => {
    await push(null, false);
    await push(idleAt('h1'));
    expect(p.reqs.length + '|' + p.asked()[5]).toBe('6|/v1/rooms?fresh=1');
    await p.ok(p.req(), gen('h1'));
  });
  it('停过又起来 不在这一页：不读，只记「该重读」', async () => {
    p.ui.curView = 'overview';
    await push(null, false);
    await push(idleAt('h1'));
    expect(p.reqs.length + '|' + p.rooms.peek().want).toBe('6|true');
  });
  it('停过又起来 进页：读一份新的（fresh=1）', async () => {
    p.ui.curView = 'rooms';
    p.rooms.enterRooms();
    await flush();
    expect(p.reqs.length + '|' + p.asked()[6]).toBe('7|/v1/rooms?fresh=1');
    await p.ok(p.req(), gen('h1'));
  });
  it('停过又起来 起来以后房间是「已关闭」（报不出代号）：也读一次', async () => {
    await push(null, false);
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    await push({ room_status: 'disabled' });
    expect(p.reqs.length).toBe(9);
  });
  it('停过又起来 读回来写的是房间没有启用，不是「后端没有运行」', async () => {
    await p.ok(p.req(), none('disabled', '房间计算已关闭'));
    expect(p.notesText().startsWith('这个后端没有启用房间计算') + '|' + p.notesText().includes('后端没有运行')).toBe('true|false');
  });
  it('停过又起来 状态不变：不再读', async () => {
    await push({ room_status: 'disabled' });
    expect(p.reqs.length).toBe(9);
  });
  it('停过又起来 切换服务器：「停过」的记号清掉', () => {
    p.fleet.switchTarget('http://10.0.0.9:8600');
    expect(p.rooms.peek().wasDown).toBe(false);
  });
});

// =====================================================================================================================
// 欠着重算的库由有变无（T504 终测时查出的另一处）：后台把房间归属补算完，代号不变、补算期间状态也不报「在忙」，
// 清单上那句「构件数可能不全」和没补全的数不能一直留着。只在「清完」那一下读一次，欠账数一点点变少的过程不读。
// =====================================================================================================================
describe('房间页：欠账清了', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));
  const list = (g: string, owed: number[]) => ({ ...sample, generation: g, owed_dbnums: owed });
  const at = (g: string, owed: number) => ({ room_status: 'ready', room_generation: g, ...(owed ? { room_owed_dbnums: owed } : {}) });
  const push = (b: Data | null, up?: boolean) => p.push(b, up);

  it('欠账清了 读到的清单带着欠账提示，只读了进页那一次', async () => {
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), list('k1', [7997, 8000]));
    await push(at('k1', 2));
    expect(p.notesText().includes('有 2 个库的房间归属还没重算') + '|' + p.asked().join(' ')).toBe('true|/v1/rooms');
  });
  it('欠账清了 欠着的库少了一个、还没清完：不读', async () => {
    await push(at('k1', 1));
    expect(p.reqs.length).toBe(1);
  });
  it('欠账清了 清完了（代号没变、没看到在忙）：读一次，要新的', async () => {
    await push(at('k1', 0));
    expect(p.reqs.length + '|' + p.asked()[1]).toBe('2|/v1/rooms?fresh=1');
  });
  it('欠账清了 读回来：那句提示没有了，记号放下', async () => {
    await p.ok(p.req(), list('k1', []));
    expect(p.notesText().includes('还没重算') + '|' + p.rooms.peek().wasOwed).toBe('false|false');
  });
  it('欠账清了 之后状态不变：不再读', async () => {
    await push(at('k1', 0));
    expect(p.reqs.length).toBe(2);
  });
  it('欠账清了 清单读完以后才欠上（比如有库重新生成了模型）：不读', async () => {
    await push(at('k1', 3));
    expect(p.reqs.length).toBe(2);
  });
  it('欠账清了 这批欠账也清完：读一次（构件数可能变了）', async () => {
    await push(at('k1', 0));
    expect(p.reqs.length + '|' + p.asked()[2]).toBe('3|/v1/rooms?fresh=1');
    await p.ok(p.req(), list('k1', []));
  });
  it('欠账清了 欠着的时候房间忙过一段、闲下来时也清完了：一共只读一次', async () => {
    await push(at('k1', 2));
    await push({ ...at('k1', 2), room_edge_recompute_in_flight: true });
    await push(at('k1', 0));
    expect([p.reqs.length, p.rooms.peek().wasBusy, p.rooms.peek().wasOwed].join('|')).toBe('4|false|false');
    await p.ok(p.req(), list('k1', []));
  });
  it('欠账清了 欠着的时候后端停了、起来以后不欠了：一共只读一次', async () => {
    await push(at('k1', 2));
    await push(null, false);
    await push(at('k1', 0));
    expect([p.reqs.length, p.rooms.peek().wasDown, p.rooms.peek().wasOwed].join('|')).toBe('5|false|false');
    await p.ok(p.req(), list('k1', []));
  });
  it('欠账清了 状态里暂时没有后端的健康信息（欠账数读成 0）：不当成清完了，不读', async () => {
    await push(at('k1', 2));
    await push(null, true);
    expect(p.reqs.length + '|' + p.rooms.peek().wasOwed).toBe('5|true');
  });
  it('欠账清了 健康信息回来、还欠着：不读', async () => {
    await push(at('k1', 2));
    expect(p.reqs.length).toBe(5);
  });
  it('欠账清了 这才清完：读一次', async () => {
    await push(at('k1', 0));
    expect(p.reqs.length).toBe(6);
    await p.ok(p.req(), list('k1', []));
  });
  it('欠账清了 不在这一页：不读，只记「该重读」', async () => {
    p.ui.curView = 'overview';
    await push(at('k1', 1));
    await push(at('k1', 0));
    expect(p.reqs.length + '|' + p.rooms.peek().want).toBe('6|true');
  });
  it('欠账清了 进页：读一份新的', async () => {
    p.ui.curView = 'rooms';
    p.rooms.enterRooms();
    await flush();
    expect(p.reqs.length + '|' + p.asked()[6]).toBe('7|/v1/rooms?fresh=1');
    await p.ok(p.req(), list('k1', []));
  });
  it('欠账清了 切换服务器：「欠过」的记号清掉', async () => {
    await push(at('k1', 4));
    p.fleet.switchTarget('http://10.0.0.9:8600');
    expect(p.rooms.peek().wasOwed).toBe(false);
  });
});

// =====================================================================================================================
// 上次的答复是「初始化中」或「后端没有运行」，而状态说后端在跑、房间不在忙：那句话被更新的状态推翻了。
// 状态里没看到忙、没看到停的时候（初始化很短，正好落在两次状态之间），「忙转闲」「停转起」都不触发，靠这一条。
// 同一份状态只为它读一次：面板服务的答复和状态一直对不上时不会来回读。
// =====================================================================================================================
describe('房间页：被状态推翻', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));
  const gen = (g: string) => ({ ...sample, generation: g });
  const init = () => none('initializing', '房间模型正在装载（clear），稍后重试');
  const degraded = () => ({ ...idleAt('m1'), room_status: 'degraded' });
  const push = (b: Data | null, up?: boolean) => p.push(b, up);

  it('被状态推翻 读的那一下正赶上初始化（状态里没看到忙）：写「正在初始化」，不马上再读', async () => {
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), init());
    expect(p.notesText().startsWith('房间模型正在初始化，完成后自动更新') + '|' + p.reqs.length).toBe('true|1');
  });
  it('被状态推翻 下一次状态说后端在跑、房间不在忙：那句话过时了，读一次，要新的', async () => {
    await push(idleAt('m1'));
    expect(p.reqs.length + '|' + p.asked()[1]).toBe('2|/v1/rooms?fresh=1');
  });
  it('被状态推翻 读回来还是「初始化中」、状态也没变：不再读（同一份状态只读一次）', async () => {
    await p.ok(p.req(), init());
    await push(idleAt('m1'));
    expect(p.reqs.length).toBe(2);
  });
  it('被状态推翻 状态变了一下（房间状态不同了）：再读一次', async () => {
    await push(degraded());
    expect(p.reqs.length).toBe(3);
  });
  it('被状态推翻 读成了：清单出来，那句话没有了，记号放下', async () => {
    await p.ok(p.req(), gen('m1'));
    expect([p.trs(), p.notesText().includes('正在初始化'), p.rooms.peek().autoSig].join('|')).toBe('5|false|');
  });
  it('被状态推翻 刷新时面板服务答「后端没有运行」（状态里没看到它停）：照写，旧清单留着', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    expect(p.notesText().startsWith('后端没有运行，读不到房间清单 下面是') + '|' + p.reqs.length).toBe('true|4');
  });
  it('被状态推翻 下一次状态说后端在跑、房间不在忙：读一次', async () => {
    await push(degraded());
    expect(p.reqs.length + '|' + p.asked()[4]).toBe('5|/v1/rooms?fresh=1');
  });
  it('被状态推翻 两边一直对不上：状态每变一次最多读一次，不来回读', async () => {
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    await push(degraded());
    await push(idleAt('m1'));
    expect(p.reqs.length).toBe(6);
  });
  it('被状态推翻 状态不再变：停下', async () => {
    await p.ok(p.req(), none('backend_down', '后端没有运行'));
    await push(idleAt('m1'));
    expect(p.reqs.length).toBe(6);
  });
  it('被状态推翻 别的答复（未通过）不算被推翻：不读，记号放下', async () => {
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), none('blocked', '缺房间树'));
    await push(idleAt('m1'));
    expect(p.reqs.length + '|' + p.rooms.peek().autoSig).toBe('7|');
  });
  it('被状态推翻 不在这一页：不读，只记「该重读」', async () => {
    p.ui.curView = 'overview';
    p.rooms.loadRooms(true);
    await flush();
    await p.ok(p.req(), init());
    await push(idleAt('m1'));
    expect(p.reqs.length + '|' + p.rooms.peek().want).toBe('8|true');
  });
  it('被状态推翻 切换服务器：记号清掉', () => {
    p.ui.curView = 'rooms';
    p.fleet.switchTarget('http://10.0.0.9:8600');
    expect(p.rooms.peek().autoSig + '|' + p.rooms.peek().want).toBe('|false');
  });
});

// =====================================================================================================================
// 新加的：规则面板和「所在库」弹层的画法
// =====================================================================================================================
describe('房间规则面板（房间页那一套）', () => {
  let p: Page;
  beforeAll(() => { p = openPage(); });
  afterAll(() => leave(p));
  const input = (id: string) => p.w.find('#' + id).element as HTMLInputElement;

  it('内联样式和旧页面一字不差；开关带着 checked 属性、勾着', () => {
    expect([
      p.w.find('#rooms-rule-panel').attributes('style'),
      p.w.find('#rooms-rule-panel .cfg-section-title').attributes('style'),
      p.w.find('#rm-room-preview .table-scroll').attributes('style'),
      p.w.find('#rm-room-enabled').attributes('checked'),
      input('rm-room-enabled').checked
    ].join('|')).toBe('margin:0 0 12px 0|display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap|max-height:260px||true');
  });
  it('读到房间配置：五栏和开关照配置填，配置里没写的用后端当前生效的规则补', async () => {
    p.status.lastStatus = stat({ room_status: 'ready', room_rule: { key_words: ['-RM'], room_noun: 'FRMW', panel_depth: 2, extract_rule: '', name_rule: '^R\\d+$' } });
    p.rooms.takeConfigRooms({ enabled: true, key_words: ['-RX', '-RY'], room_noun: 'SBFR' });
    await nextTick();
    expect(['rm-room-keywords', 'rm-room-noun', 'rm-room-panel-depth', 'rm-room-extract-rule', 'rm-room-name-rule'].map((id) => input(id).value).join('|')).toBe('-RX, -RY|SBFR|2||^R\\d+$');
  });
  it('关掉开关：五栏和预览、重新初始化置灰，「保存房间规则」还能点，下面那句跟着变', async () => {
    const before = p.w.find('#rm-room-note').text();
    input('rm-room-enabled').checked = false;
    await p.w.find('#rm-room-enabled').trigger('change');
    const off = ['rm-room-keywords', 'rm-room-noun', 'rm-room-panel-depth', 'rm-room-extract-rule', 'rm-room-name-rule', 'rm-btn-room-preview', 'rm-btn-room-save', 'rm-btn-room-save-reinit']
      .map((id) => (p.w.find('#' + id).element as HTMLInputElement).disabled);
    expect([off.join(','), before !== p.w.find('#rm-room-note').text()].join('|')).toBe('true,true,true,true,true,true,false,true|true');
    input('rm-room-enabled').checked = true;
    await p.w.find('#rm-room-enabled').trigger('change');
  });
  it('点预设：五栏照预设填，提示可以预览', async () => {
    await p.w.find('#rm-preset-r-code').trigger('click');
    await nextTick();
    expect([['rm-room-keywords', 'rm-room-noun', 'rm-room-panel-depth', 'rm-room-extract-rule', 'rm-room-name-rule'].map((id) => input(id).value).join('|'), p.w.find('#rm-room-save-msg').text(), p.w.find('#rm-room-save-msg').classes().join(' ')].join(' / '))
      .toBe('-R-|FRMW|2|-R-([^-]+)|^[A-Z0-9]+[·.]\\d+$ / 已填入「-R- 编码模式」，可点「预览房间号」查看匹配效果 / form-msg field-msg');
  });
  it('收起规则配置：面板藏起来，按钮改口「展开规则配置」；再点还原', async () => {
    await p.w.find('#rooms-rule-btn').trigger('click');
    const shut = [p.hidden('#rooms-rule-panel'), p.text('#rooms-rule-btn')].join(':');
    await p.w.find('#rooms-rule-btn').trigger('click');
    expect(shut + '|' + [p.hidden('#rooms-rule-panel'), p.text('#rooms-rule-btn')].join(':')).toBe('true:展开规则配置|false:收起规则配置');
  });
});

describe('「所在库」弹层', () => {
  let p: Page;
  let pop: VueWrapper;
  let off: () => void;
  beforeAll(async () => {
    p = openPage();
    off = p.ui.installGlobalListeners();
    pop = mount(AppPopover, { attachTo: document.body });
    p.rooms.enterRooms();
    await flush();
    await p.ok(p.req(), sample);
  });
  afterAll(() => { off(); pop.unmount(); leave(p); });
  const opts = () => pop.findAll('.rooms-lib-opt').map((b) => [b.attributes('data-lib'), b.find('.rooms-lib-name').text(), b.find('.rooms-lib-n').text(), b.attributes('aria-checked')].join(':')).join(',');

  it('清单里出现过的库各一项，带间数，「未知」在最后；弹层是菜单', async () => {
    await p.w.find('#rooms-lib-btn').trigger('click');
    await nextTick();
    expect([pop.find('#pop').attributes('role'), pop.find('.pop-title').text(), opts()].join(' / '))
      .toBe('menu / 只看这些库的房间（可多选） / 7997:7997:3 间:false,8000:8000:1 间:false,?:未知:1 间:false');
  });
  it('勾一项：弹层不关，那一项勾上，表只剩这个库，按钮写「已选 1」', async () => {
    await pop.find('.rooms-lib-opt[data-lib="8000"]').trigger('click');
    await nextTick();
    expect([pop.find('#pop').classes().includes('hidden'), opts(), p.trs(), p.text('#rooms-lib-label')].join(' / '))
      .toBe('false / 7997:7997:3 间:false,8000:8000:1 间:true,?:未知:1 间:false / 1 / 所在库 · 已选 1');
  });
  it('「不按库筛」：筛选清掉，弹层关上', async () => {
    await pop.find('.pop-item').trigger('click');
    await nextTick();
    expect([pop.find('#pop').classes().includes('hidden'), p.trs(), p.text('#rooms-lib-label')].join(' / ')).toBe('true / 5 / 所在库');
  });
});
