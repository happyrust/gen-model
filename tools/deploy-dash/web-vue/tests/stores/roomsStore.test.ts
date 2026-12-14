// roomsStore 的用例（规范 048 M3，接替旧分片 d2-rooms.js 的后一半和 f2-config.js 里房间规则那一段）。
// 旧单测分段 10 里改写的那些看画出来的页面，在 components/rooms.test.ts；这里都是新加的：
// 改签名的 roomsTake、plantUiRoomUrl，房间规则面板发出的请求和写的话，状态和切换目标怎么牏动这一页。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { freshen } from '../helpers/freshStatus';
import { plantUiRoomUrl, roomKeywordsParse, roomsUpdate } from '../../src/domain/config.js';
import { roomsNorm, roomsTake } from '../../src/domain/rooms.js';
import { useFleetStore } from '../../src/stores/fleetStore';
import { useRoomsStore, type RoomRuleForm } from '../../src/stores/roomsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

type Data = Record<string, any>;
const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body) });
let sent: { url: string; o: RequestInit }[];
let answer: (url: string, o: RequestInit) => unknown;

beforeEach(() => {
  localStorage.clear();
  history.replaceState(null, '', '/');
  sent = [];
  answer = () => json({});
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => { sent.push({ url, o: o || {} }); return answer(url, o || {}); });
  setActivePinia(createPinia());
});
afterEach(() => vi.unstubAllGlobals());

const settle = async () => { await new Promise((r) => setTimeout(r, 0)); };
const writes = () => sent.filter((s) => s.o.method && s.o.method !== 'GET').map((s) => s.o.method + ' ' + s.url.replace(/^https?:\/\/[^/]+/, '') + ' ' + s.o.body);
const reads = () => sent.filter((s) => !s.o.method || s.o.method === 'GET').map((s) => s.url.replace(/^https?:\/\/[^/]+/, ''));
const up = (backend: Data | null, more?: Data) => ({ services: [{ name: 'database', state: 'ok', pid: 11 }, { name: 'backend', state: 'ok', pid: 4242 }], backend, ...more });
const sampleRows = [
  { refno: '1_1', room_num: 'A101', name: '/A-RM101', dbnum: 7997, panel_count: 2, member_count: 5 },
  { refno: '1_2', room_num: 'B110', name: '/B-RM110', dbnum: 8000, panel_count: 1, member_count: 0 }
];

// =====================================================================================================================
// 改签名的两个函数
// =====================================================================================================================
describe('记下一次读取的结果（roomsTake，页面状态改成入参）', () => {
  const page = () => ({ list: roomsNorm({ state: 'ok', generation: 'g1', counts: 'ready', rooms: sampleRows }, 0), last: null as Data | null, libs: new Set(['7997', '8000', '1234']) });

  it('读成：换成新清单，按库筛选只留新清单里还有的库', () => {
    const s = page();
    const next = roomsNorm({ state: 'ok', generation: 'g2', counts: 'ready', rooms: sampleRows.slice(0, 1) }, 0);
    roomsTake(s, { state: 'ok', reason: '' }, next);
    expect([s.list === next, s.last!.state, [...s.libs].join(',')].join('|')).toBe('true|ok|7997');
  });
  it('没读成：读取出错时旧清单和筛选留着，未通过时一起清掉', () => {
    const a = page();
    const kept = a.list;
    roomsTake(a, { state: 'fetch', reason: '连不上' }, null);
    const b = page();
    roomsTake(b, { state: 'blocked', reason: '缺房间树' }, null);
    expect([a.list === kept, a.libs.size, a.last!.reason, b.list, b.libs.size].join('|')).toBe('true|3|连不上||0');
  });
});

describe('plant-ui 房间树的地址（plantUiRoomUrl，状态和本页的源改成入参）', () => {
  const origin = 'http://10.0.0.5:8600';
  const rs = (state: string) => ({ services: [{ name: 'rs_server', state, pid: 7 }], urls: { rs_server: 'http://10.0.0.5:5394/', backend: 'http://10.0.0.5:5391/ui' } });

  it('rs-server 起好了：打开它的房间树，带上房间的编号；没给编号就是房间树本身', () => {
    expect([plantUiRoomUrl('24381_100', rs('ok'), origin), plantUiRoomUrl('', rs('ok'), origin)].join(' ')).toBe('http://10.0.0.5:5394/?tab=room_tree&room=24381_100 http://10.0.0.5:5394/?tab=room_tree');
  });
  it('rs-server 没启用：用后端自带的 plant-ui', () => {
    expect(plantUiRoomUrl('9_1', { services: [], urls: { backend: 'http://10.0.0.5:5391/ui' } }, origin)).toBe('http://10.0.0.5:5391/ui?tab=room_tree&room=9_1');
  });
  it('都用不了（没有状态、地址不安全）：空串', () => {
    expect([plantUiRoomUrl('9_1', null, origin), plantUiRoomUrl('9_1', { services: [], urls: { backend: 'javascript:alert(1)' } }, origin)].join('|')).toBe('|');
  });
});

// =====================================================================================================================
// 在 plant-ui 里打开、状态和切换目标
// =====================================================================================================================
describe('房间页和别处的衔接', () => {
  it('在 plant-ui 里打开：有地址就开新窗口（不带来源），没有就弹一句、不开窗口', () => {
    const opened: string[] = [];
    vi.stubGlobal('open', (url: string, target: string, feat: string) => { opened.push([url, target, feat].join(' ')); return null; });
    const rooms = useRoomsStore();
    const ui = useUiStore();
    const status = useStatusStore();
    rooms.openPlantUiRoom('9_1');
    const toast = ui.toasts.map((t) => t.kind + ':' + t.text).join();
    status.lastStatus = { services: [], urls: { backend: 'http://10.0.0.5:5391/ui' } }; freshen(status);
    rooms.openPlantUiRoom('9_1');
    expect(toast + ' / ' + opened.join()).toBe('bad:plant-ui 服务未就绪，请先启动 rs-server 或后端 / http://10.0.0.5:5391/ui?tab=room_tree&room=9_1 _blank noopener,noreferrer');
  });
  it('每次拿到状态都同步房间页：进页那次没读成、停在那儿了，状态一通就补读', async () => {
    const rooms = useRoomsStore();
    const ui = useUiStore();
    const status = useStatusStore();
    ui.curView = 'rooms';
    // 状态轮询只答第一次，以后的都悬着（轮询停在那里）
    let polls = 0;
    answer = (url) => {
      if (url.includes('/v1/status')) return ++polls === 1 ? json({ schema: 1, seq: 1, ...up({ room_status: 'ready', room_generation: 'g1' }) }) : new Promise(() => {});
      return json(url.includes('/v1/rooms') ? { state: 'ok', generation: 'g1', rooms: [] } : {});
    };
    status.restartStatusPoll();
    await settle();
    await settle();
    expect(reads().filter((u) => u.startsWith('/v1/rooms')).join() + '|' + String(rooms.peek().last === null)).toBe('/v1/rooms|false');
  });
  it('切换目标以后：正看着房间页就重读，看着别的页不读', async () => {
    const rooms = useRoomsStore();
    const ui = useUiStore();
    ui.curView = 'overview';
    rooms.afterSwitch();
    await settle();
    const away = reads().filter((u) => u.startsWith('/v1/rooms')).length;
    ui.curView = 'rooms';
    rooms.afterSwitch();
    await settle();
    expect(away + '|' + reads().filter((u) => u.startsWith('/v1/rooms')).join()).toBe('0|/v1/rooms');
  });
  it('读清单时顺带把规则配置读一遍：配置里有 rooms 才填面板，设置页那一块跟着配置显隐', async () => {
    const rooms = useRoomsStore();
    answer = (url) => (url.includes('/v1/config') ? json({ rooms: { enabled: true, key_words: ['-RM'], room_noun: 'FRMW', panel_depth: 2 } }) : json({ state: 'ok', rooms: [] }));
    await rooms.loadRooms(false);
    await settle();
    const f = rooms.panels.rm.fill;
    expect([reads().join(' '), f.seq, f.kw, f.noun, f.depth, rooms.panels.cfg.fill.seq, !!rooms.configRooms].join('|')).toBe('/v1/config /v1/rooms|1|-RM|FRMW|2|1|true');
  });
  it('「所在库」的选项跟着勾选变，「不按库筛」全部取消', async () => {
    const rooms = useRoomsStore();
    answer = (url) => (url.includes('/v1/rooms') ? json({ state: 'ok', counts: 'ready', rooms: sampleRows }) : json({}));
    await rooms.loadRooms(false);
    rooms.toggleLib('8000');
    const one = rooms.libChoices.map((o) => o.key + ':' + o.on).join(',');
    rooms.clearLibs();
    expect(one + ' / ' + rooms.libChoices.map((o) => o.key + ':' + o.on).join(',')).toBe('7997:false,8000:true / 7997:false,8000:false');
  });
});

// =====================================================================================================================
// 房间规则面板：干活那一刻从面板上读规则（登记的读表单），发出去的请求和写在按钮旁的话
// =====================================================================================================================
describe('房间规则面板', () => {
  const form = (more?: Partial<RoomRuleForm>): RoomRuleForm => ({ on: true, kw: '-RM, -RX', noun: 'frmw', depth: '2', extract: '', rule: '^[A-Z]\\d{3}$', ...more });
  function open(f: RoomRuleForm, prefix: 'rm' | 'cfg' = 'rm') {
    const rooms = useRoomsStore();
    const status = useStatusStore();
    const ui = useUiStore();
    rooms.registerPanel(prefix, () => f);
    const msg = () => rooms.panels[prefix].msgCls + '|' + rooms.panels[prefix].msgText;
    return { rooms, status, ui, msg };
  }
  const preview = {
    funnel: { candidates: 5, keyword_hits: 2, compliant: 1 }, rule: { room_noun: 'FRMW', key_words: ['-RM', '-RX'] }, total_matched: 3,
    samples: [{ name: '/1RX-RM01-R972', room_num: 'R972', refno: '24381_100', panels: 3 }],
    rejected: [{ name: '/1RX-RM02', room_num: '', panels: 0, reason: '房间号不合规' }]
  };

  it('读到一份房间配置：两套面板都照它填，配置里没写的几栏用后端当前生效的规则补；给 null 就只记下没有', () => {
    const { rooms, status } = open(form());
    status.lastStatus = up({ room_rule: { key_words: ['-LIVE'], room_noun: 'SBFR', panel_depth: 3, extract_rule: '-R-([^-]+)', name_rule: '' } }); freshen(status);
    rooms.takeConfigRooms({ enabled: false, key_words: [], name_rule: '^X$' });
    const f = rooms.panels.cfg.fill;
    const filled = [f.seq, f.on, f.kw, f.noun, f.depth, f.extract, f.rule, rooms.panels.rm.fill.seq, rooms.panels.cfg.on].join('|');
    rooms.takeConfigRooms(null);
    expect(filled + ' / ' + [rooms.configRooms, rooms.panels.cfg.fill.seq].join('|')).toBe('1|false||SBFR|3|-R-([^-]+)|^X$|1|false / |1');
  });
  it('设置页那一套在没读到房间配置时不算（老代理）；房间页那一套按「开着、没有关键字」算', () => {
    const { rooms } = open(form(), 'cfg');
    rooms.registerPanel('rm', () => form());
    expect(JSON.stringify(rooms.readRoomsForm('cfg')) + ' / ' + JSON.stringify(rooms.readRoomsForm('rm').apiBody))
      .toBe('{"body":{},"apiBody":{},"err":"","changed":false} / {"enabled":true,"key_words":["-RM","-RX"],"room_noun":"FRMW","panel_depth":2,"name_rule":"^[A-Z]\\\\d{3}$"}');
  });
  it('开关变了：下面那句说明跟着重算（只在同步时算，不跟着状态轮询变）', () => {
    const { rooms, status } = open(form());
    rooms.setOn('rm', false);
    const offNote = rooms.panels.rm.note;
    status.lastStatus = up({ room_rule: { room_noun: 'FRMW', panel_depth: 2 } }); freshen(status);
    rooms.setOn('rm', true);
    const onNote = rooms.panels.rm.note;
    status.lastStatus = up({ room_rule: { room_noun: 'SBFR' } }); freshen(status);
    expect([offNote, onNote, rooms.panels.rm.note === onNote].join('|'))
      .toBe('关掉后后端不建房间模型、不算房间归属，房间清单为空；点「保存房间规则」即可生效。|后端当前生效：节点类型 FRMW；面板取房间节点下第 2 层。修改房间规则无需重新部署，保存后点「保存并重新初始化房间模型」即可按新规则重建。|true');
  });
  it('预览：请求体里关键字拆开、节点类型转大写、层数是数；结果摘要、匹配和没通过的节点、按钮旁那句', async () => {
    const { rooms, msg } = open(form({ depth: ' 2 ' }));
    answer = () => json(preview);
    const going = rooms.previewRules('rm');
    const during = msg() + '|' + rooms.panels.rm.previewing;
    await going;
    const v = rooms.panels.rm.preview;
    expect([writes().join(), during, v.shown, v.summary, JSON.stringify(v.rows), msg(), rooms.panels.rm.previewing].join('\n')).toBe([
      'POST /v1/config/rooms/preview {"key_words":["-RM","-RX"],"room_noun":"FRMW","panel_depth":2,"extract_rule":"","name_rule":"^[A-Z]\\\\d{3}$"}',
      'form-msg field-msg|正在扫描模型并预览房间号…|true',
      'true',
      '预览：候选 FRMW 节点 5 个 → 含关键字（-RM, -RX）2 个 → 提取并合规 1 间房（展示前 1 条）',
      '[{"name":"/1RX-RM01-R972","num":"R972","refno":"24381_100","panels":"3","ok":true,"reason":""},{"name":"/1RX-RM02","num":"—","refno":"","panels":"0","ok":false,"reason":"房间号不合规"}]',
      'form-msg field-msg ok|预览完成：共命中 1 间房（不改动现行规则）',
      'false'
    ].join('\n'));
  });
  it('预览：校验没过就写原因、不发请求；请求失败写「预览失败: …」', async () => {
    const bad = form({ depth: '9' });
    const { rooms, msg } = open(bad);
    await rooms.previewRules('rm');
    const want = roomsUpdate({ enabled: true, key_words: [] }, true, roomKeywordsParse(bad.kw), { room_noun: bad.noun, panel_depth: bad.depth, extract_rule: '', name_rule: bad.rule }).err;
    const first = [writes().length, msg() === 'form-msg field-msg err|' + want, !!want].join('|');
    rooms.registerPanel('rm', () => form());
    answer = () => json({ error: '后端没有运行' }, 503);
    await rooms.previewRules('rm');
    expect(first + ' / ' + msg()).toBe('0|true|true / form-msg field-msg err|预览失败: 后端没有运行');
  });
  it('保存房间规则：PUT 的就是读出来的 apiBody，写后端给的那句，再把配置读一遍重填面板', async () => {
    const { rooms, msg } = open(form({ kw: '-RM' }));
    rooms.takeConfigRooms({ enabled: true, key_words: ['-RM'], room_noun: 'FRMW', panel_depth: 2 });
    answer = (url, o) => (o.method === 'PUT' ? json({ ok: true, applied_live: true, message: '房间规则已保存并同步到运行中的后端' }) : json({ rooms: { enabled: true, key_words: ['-RM'], room_noun: 'FRMW', panel_depth: 2, name_rule: '^[A-Z]\\d{3}$' } }));
    const going = rooms.saveRulesOnly('rm');
    const during = [rooms.panels.rm.saving, msg()].join('|');
    await going;
    expect([writes().join(), during, msg(), reads().join(), rooms.panels.rm.fill.rule, rooms.panels.rm.saving].join('\n')).toBe([
      'PUT /v1/config/rooms {"enabled":true,"key_words":["-RM"],"room_noun":"FRMW","panel_depth":2,"name_rule":"^[A-Z]\\\\d{3}$"}',
      'true|form-msg field-msg|正在保存房间规则…',
      'form-msg field-msg ok|房间规则已保存并同步到运行中的后端',
      '/v1/config',
      '^[A-Z]\\d{3}$',
      'false'
    ].join('\n'));
  });
  it('保存失败：写「保存失败: …」，不重读配置', async () => {
    const { rooms, msg } = open(form());
    answer = () => json({ message: '关键字不能为空' }, 400);
    await rooms.saveRulesOnly('rm');
    expect(msg() + '|' + reads().length).toBe('form-msg field-msg err|保存失败: 关键字不能为空|0');
  });
  it('保存并重新初始化：规则没热更新到后端就到此为止；后端没在跑只说启动后生效；后端在跑先问一句再重建', async () => {
    const { rooms, status, ui, msg } = open(form());
    const asked = () => (ui.isModalOpen('confirm-modal') ? ui.confirmBox.title : '');
    answer = () => json({ ok: true, applied_live: false, message: '已写入配置，后端下次启动时生效' });
    await rooms.saveAndReinit('rm');
    const notLive = [msg(), asked()].join('|');
    answer = () => json({ ok: true, applied_live: true });
    status.lastStatus = { services: [{ name: 'backend', state: 'stopped', pid: 0 }], backend: null }; freshen(status);
    await rooms.saveAndReinit('rm');
    const down = msg();
    status.lastStatus = up({ room_status: 'ready' }); freshen(status);
    const down2 = asked();
    void rooms.saveAndReinit('rm');
    await settle();
    expect([notLive, down + '|' + down2, asked()].join(' / '))
      .toBe('form-msg field-msg ok|已写入配置，后端下次启动时生效| / form-msg field-msg ok|房间规则已保存；后端未运行，启动后端后将按新规则初始化| / 重新初始化房间模型？');
  });
  it('快捷预设：五栏和开关照预设填，提示可以预览；不认识的预设不动', () => {
    const { rooms, msg } = open(form({ on: false }));
    rooms.setOn('rm', false);
    rooms.applyPreset('std_rm', 'rm');
    const f = rooms.panels.rm.fill;
    const one = [f.seq, f.on, f.kw, f.noun, f.depth, f.extract, f.rule, rooms.panels.rm.on, msg()].join('|');
    rooms.applyPreset('nope', 'rm');
    expect(one + ' / ' + rooms.panels.rm.fill.seq).toBe('1|true|-RM|FRMW|2||^[A-Z]\\d{3}$|true|form-msg field-msg|已填入「标准 -RM 模式」，可点「预览房间号」查看匹配效果 / 1');
  });
  it('两套面板共用一个「正在预览」：一边在预览时另一边点了不重复发', async () => {
    const { rooms } = open(form());
    rooms.registerPanel('cfg', () => form());
    rooms.takeConfigRooms({ enabled: true, key_words: ['-RM'] });
    answer = () => json(preview);
    const a = rooms.previewRules('rm');
    const b = rooms.previewRules('cfg');
    await Promise.all([a, b]);
    expect(writes().length + '|' + rooms.panels.cfg.msgText).toBe('1|');
  });
  it('切换目标：房间页的状态清掉（旧清单、按库筛选、只看无构件），搜索词和排序留着', async () => {
    const rooms = useRoomsStore();
    const fleet = useFleetStore();
    fleet.onTargetSwitch({ resetForTarget: rooms.resetForTarget });
    answer = (url) => (url.includes('/v1/rooms') ? json({ state: 'ok', counts: 'ready', rooms: sampleRows }) : json({}));
    await rooms.loadRooms(false);
    rooms.setTerm('a1');
    rooms.toggleLib('7997');
    rooms.setOnlyEmpty(true);
    rooms.sortBy('panels');
    fleet.switchTarget('http://10.0.0.9:8600');
    const s = rooms.peek();
    expect([s.list, s.libs.size, s.onlyEmpty, rooms.term, s.sort, rooms.view.summary].join('|')).toBe('|0|false|a1|panels|');
  });
});
