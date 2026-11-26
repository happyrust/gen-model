// 设计库页的组件用例（规范 048 M3）。
// 用例名和旧单测 tests/web-unit.js 一样的是移植过来的，期望值照抄：
//   分段 25：「设计库表不展示元件库和系统库」「设计库表只有元件库时写没有设计库」；
//   分段 9：syncRoomGate 七条（门禁那一块跟着状态变）。旧用例看的是「门禁藏没藏、标没标红、那句话、勾藏没藏、重新初始化按钮藏没藏、
//   生成按钮的开关和提示」，这里从画出来的页面上读同样几样。
// 其余是新加的：一行怎么画（对着旧的 renderDbnums 拼的 HTML）、表头排序的标记、读取中和读不到、点一行和勾选框。
import { mount, type VueWrapper } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import DbnumsView from '../../src/views/dbnums/DbnumsView.vue';

type Data = Record<string, unknown>;
/** 画出来的 HTML（不排版；框架留的注释节点不算） */
const htmlOf = (w: { html: (o: { raw: true }) => string }): string => w.html({ raw: true }).replace(/<!--[\s\S]*?-->/g, '');
let mounted: VueWrapper[] = [];

beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal('fetch', async () => new Promise(() => undefined));
});
afterEach(() => {
  for (const w of mounted) w.unmount();
  mounted = [];
  vi.unstubAllGlobals();
});

function open() {
  const pinia = createPinia();
  setActivePinia(pinia);
  const w = mount(DbnumsView, { attachTo: document.body, global: { plugins: [pinia] } });
  mounted.push(w);
  const db = useDbnumsStore();
  const status = useStatusStore();
  const $ = (sel: string) => w.element.querySelector(sel) as HTMLElement;
  const hidden = (id: string) => $('#' + id).classList.contains('hidden');
  const off = (id: string) => ($('#' + id).getAttribute('aria-disabled') === 'true' ? '关：' : '开：') + ($('#' + id).getAttribute('data-tip') || '');
  const body = () => $('#dbnums-body');
  const bodyHtml = () => htmlOf(w.find('#dbnums-body'));
  const ids = () => Array.from(w.element.querySelectorAll('#dbnums-body tr.pick')).map((r) => (r as HTMLElement).dataset.db).join(',');
  return { w, db, status, $, hidden, off, body, bodyHtml, ids };
}
const show = async (db: ReturnType<typeof useDbnumsStore>, list: Data[]) => {
  db.list = list;
  db.loaded = true;
  await nextTick();
};

// =====================================================================================================================
// 表里列什么
// =====================================================================================================================
describe('设计库表', () => {
  it('设计库表不展示元件库和系统库', async () => {
    const { db, bodyHtml } = open();
    await show(db, [
      { dbnum: 1112, db_type: 'DESI', name: '/EQUIP', initialized: false },
      { dbnum: 3, db_type: 'CATA', name: '/CATA', initialized: false },
      { dbnum: 4, db_type: 'SYST', name: '/SYST', initialized: false },
      { dbnum: 7330, db_type: 'ISOD', name: '/ISO', initialized: true, pieces: 2, file_size: 10 }
    ]);
    const html = bodyHtml();
    expect(html.includes('1112') && html.includes('7330') && !html.includes('CATA') && !html.includes('SYST')).toBe(true);
  });
  it('设计库表只有元件库时写没有设计库', async () => {
    const { db, bodyHtml } = open();
    await show(db, [{ dbnum: 3, db_type: 'CATA', name: '/CATA', initialized: false }]);
    expect(bodyHtml().includes('这个工程里没有设计库')).toBe(true);
  });
  it('一行怎么画：勾选框、库号、类型、名称、文件大小、模型（和旧的 renderDbnums 拼的一样）', async () => {
    const { w, db } = open();
    await show(db, [
      { dbnum: 7997, db_type: 'DESI', name: '/1RX-ARCHHB', file_size: 23330816, initialized: true, pieces: 48 },
      { dbnum: 8000, kind: 'DESI', initialized: false }
    ]);
    db.toggle(7997);
    await nextTick();
    const rows = w.findAll('#dbnums-body tr').map(htmlOf);
    expect(rows.join('\n')).toBe([
      '<tr class="pick selected" data-db="7997"><td class="col-check"><input type="checkbox" aria-label="选中库 7997" checked=""></td><td class="cell-mono">7997</td><td>DESI</td><td>/1RX-ARCHHB</td><td class="num">22.3 MB</td><td>已生成 · 48 构件</td></tr>',
      '<tr class="pick" data-db="8000"><td class="col-check"><input type="checkbox" aria-label="选中库 8000"></td><td class="cell-mono">8000</td><td>DESI</td><td>—</td><td class="num">—</td><td><span class="cell-muted">未生成</span></td></tr>'
    ].join('\n'));
  });
  it('还没读到：写「正在读取…」；读不到且手里没有列表：红字写原因；搜不到：写没有符合的库', async () => {
    const { w, db, body } = open();
    const a = body().textContent;
    db.err = '连不上 10.0.0.5';
    await nextTick();
    const b = htmlOf(w.find('#dbnums-body tr'));
    db.err = '';
    await show(db, [{ dbnum: 1, db_type: 'DESI', name: '/A' }]);
    db.query = 'zzz';
    await nextTick();
    expect([a, b, body().textContent].join(' / ')).toBe('正在读取… / <tr><td colspan="6" class="empty-cell bad">读不到设计库列表：连不上 10.0.0.5</td></tr> / 没有符合的库');
  });
  it('表头：正在按哪一列排，那一列的按钮亮起、写方向，所在的格子标 aria-sort；别的列标 none', async () => {
    const { w, db, $ } = open();
    await show(db, [{ dbnum: 2, db_type: 'DESI', name: '/B' }, { dbnum: 1, db_type: 'DESI', name: '/A' }]);
    const head = () => Array.from((w.element as HTMLElement).querySelectorAll<HTMLElement>('#dbnums-head .th-sort')).map((b) => b.dataset.sort + ':' + b.className + ':' + (b.getAttribute('data-dir') || '') + ':' + (b.parentElement as HTMLElement).getAttribute('aria-sort')).join(' ');
    const a = head();
    ($('#dbnums-head [data-sort=name]') as HTMLElement).click();
    await nextTick();
    const b = head();
    ($('#dbnums-head [data-sort=name]') as HTMLElement).click();
    await nextTick();
    expect([a, b, head(), ($('#dbnums-head [data-sort=size]').parentElement as HTMLElement).className].join(' / ')).toBe([
      'dbnum:th-sort active:asc:ascending type:th-sort::none name:th-sort::none size:th-sort::none model:th-sort::none',
      'dbnum:th-sort::none type:th-sort::none name:th-sort active:asc:ascending size:th-sort::none model:th-sort::none',
      'dbnum:th-sort::none type:th-sort::none name:th-sort active:desc:descending size:th-sort::none model:th-sort::none',
      'num'
    ].join(' / '));
  });
});

// =====================================================================================================================
// 勾选
// =====================================================================================================================
describe('勾选', () => {
  it('点一行是反过来；点勾选框按它的勾；勾选数、全选框、生成按钮跟着变', async () => {
    const { db, $, off, ids } = open();
    await show(db, [{ dbnum: 1, db_type: 'DESI' }, { dbnum: 2, db_type: 'DESI' }]);
    ($('#dbnums-body tr[data-db="2"] td.cell-mono') as HTMLElement).click();
    await nextTick();
    const all = $('#dbnum-all') as HTMLInputElement;
    const a = [[...db.selected].join(), $('#dbnum-sel-count').textContent, all.checked, all.indeterminate, off('btn-dbnums-run')].join('|');
    const cb = $('#dbnums-body tr[data-db="1"] input') as HTMLInputElement;
    cb.checked = true;
    cb.dispatchEvent(new Event('change', { bubbles: true }));
    await nextTick();
    const b = [[...db.selected].join(), $('#dbnum-sel-count').textContent, all.checked, all.indeterminate, $('#dbnums-body tr[data-db="1"]').className].join('|');
    expect(ids() + ' / ' + a + ' / ' + b).toBe('1,2 / 2|已选 1 个库|false|true|开： / 2,1|已选 2 个库|true|false|pick selected');
  });
  it('全选框：勾上全选这一屏，取消全不选；超过 2000 个时勾选数标红', async () => {
    const { db, $ } = open();
    await show(db, Array.from({ length: 2001 }, (_, i) => ({ dbnum: i + 1, db_type: 'DESI' })));
    const all = $('#dbnum-all') as HTMLInputElement;
    all.checked = true;
    all.dispatchEvent(new Event('change', { bubbles: true }));
    await nextTick();
    const a = db.selected.size + '|' + $('#dbnum-sel-count').className + '|' + $('#dbnum-sel-count').textContent;
    all.checked = false;
    all.dispatchEvent(new Event('change', { bubbles: true }));
    await nextTick();
    expect(a + ' / ' + db.selected.size + '|' + $('#dbnum-sel-count').className).toBe('2001|card-note field-msg err|已选 2001 个库（单次上限 2000） / 0|card-note');
  });
});

// =====================================================================================================================
// 生成模型前的房间门禁
// =====================================================================================================================
describe('设计库页上的门禁跟着状态走：停在那一页等初始化做完时，状态变了页面要自己变', () => {
  const gateBusy = '房间参照模型正在初始化中，请等待完成后再生成模型';
  const gateBlocked = '房间参照模型初始化未通过，请先执行「重新初始化房间模型」';
  const ready = (rooms: number, panels: number) => ({ room_status: 'ready', room_rooms: rooms, room_panels_ready: panels, room_panels_total: panels });
  const withR = (r: Data) => Object.assign(ready(215, 230), { room_reinit: r });
  const ok = { state: 'succeeded', stage: 'done', started_at: '2026-11-18T14:58:39.647022500+08:00', finished_at: '2026-11-18T15:01:21.489487900+08:00', duration_ms: 161842, cleared: true, rooms: 215, panels: 230, libraries: 29 };
  // 旧用例里勾着 7997（库列表是空的）：勾选数是 1，生成按钮只看门禁
  async function gated() {
    const t = open();
    t.db.list = [{ dbnum: 7997, db_type: 'DESI' }];
    t.db.toggle(7997);
    t.db.list = [];
    await nextTick();
    const look = () => [t.hidden('dbnum-room-gate'), t.$('#dbnum-room-gate').classList.contains('bad'), t.$('#dbnum-room-gate-text').textContent, t.hidden('room-allow-wrap'), t.hidden('btn-dbnum-rebuild'), t.off('btn-dbnums-run')].join('|');
    const set = async (st: Data | null) => { t.status.lastStatus = st; await nextTick(); };
    return { ...t, look, set };
  }

  it('syncRoomGate 回执进行中：门禁露出、不标红、没有忽略缺口的勾、两个按钮都收住', async () => {
    const { look, set } = await gated();
    await set({ backend: withR({ state: 'running', stage: 'mesh-warm' }) });
    expect(look()).toBe(`false|false|${gateBusy}|true|true|关：${gateBusy}`);
  });
  it('syncRoomGate 做完了：门禁自己收起、生成按钮恢复', async () => {
    const { look, set } = await gated();
    await set({ backend: withR({ state: 'running', stage: 'mesh-warm' }) });
    await set({ backend: withR(ok) });
    expect(look()).toBe('true|false||true|false|开：');
  });
  it('syncRoomGate 房间这几样没变：不动页面', async () => {
    const { $, set } = await gated();
    await set({ backend: withR(ok) });
    $('#dbnum-room-gate-text').textContent = '没有被重写';
    await set({ backend: withR(ok) });
    expect($('#dbnum-room-gate-text').textContent).toBe('没有被重写');
  });
  it('syncRoomGate 变成未通过：标红', async () => {
    const { look, set } = await gated();
    await set({ backend: { room_status: 'blocked' } });
    expect(look()).toBe(`false|true|${gateBlocked}|true|false|关：${gateBlocked}`);
  });
  it('syncRoomGate 变成有缺口：给出忽略缺口的勾', async () => {
    const { $, hidden, set } = await gated();
    await set({ backend: { room_status: 'degraded' } });
    expect([hidden('dbnum-room-gate'), $('#dbnum-room-gate').classList.contains('warn'), hidden('room-allow-wrap')].join('|')).toBe('false|true|false');
  });
  it('syncRoomGate 站点关了房间：不挡生成、说明改成不算房间', async () => {
    const { $, hidden, off, set } = await gated();
    await set({ backend: { room_status: 'disabled', room_error: '本站点关了房间' } });
    expect([hidden('dbnum-room-gate'), off('btn-dbnums-run'), $('#dbnum-room-note').textContent].join('|')).toBe('true|开：|本站点没有启用房间计算，生成模型时不算房间关系。');
  });
  it('syncRoomGate 没有状态了：门禁收起', async () => {
    const { look, set } = await gated();
    await set({ backend: { room_status: 'blocked' } });
    await set(null);
    expect(look()).toBe('true|false||true|false|开：');
  });
  it('有缺口时勾上「已知悉」：门禁那句换成可以继续，生成按钮恢复', async () => {
    const { $, off, set } = await gated();
    await set({ backend: { room_status: 'degraded' } });
    const a = off('btn-dbnums-run');
    const box = $('#room-allow-degraded') as HTMLInputElement;
    box.checked = true;
    box.dispatchEvent(new Event('change', { bubbles: true }));
    await nextTick();
    expect(a + ' / ' + $('#dbnum-room-gate-text').textContent + '|' + off('btn-dbnums-run')).toBe('关：房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续 / 房间参照模型存在缺口。勾选确认后可以继续生成。|开：');
  });
});
