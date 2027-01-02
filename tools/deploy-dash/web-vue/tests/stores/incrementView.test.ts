import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useDbnumsStore } from '../../src/stores/dbnumsStore';
import { nameBatches } from '../../src/stores/nameDiffModel';
import { useFleetStore } from '../../src/stores/fleetStore';
import IncrementView from '../../src/views/queue/IncrementView.vue';

function open() {
  const requests: URLSearchParams[] = [];
  const answer = (q: URLSearchParams) => {
    const byName = q.get('by_name') === 'true';
    const byUnit = q.get('by_unit') === 'true';
    const report = {
      ...(q.get('ignore_coordinate_roundoff') === 'true' ? { hidden_coordinate_roundoff: 1 } : {}),
      dbnum: Number(q.get('dbnum')), a: Number(q.get('a') || (q.get('from') === '11' ? 10 : 7)), b: Number(q.get('b') || 10), by_name: byName, by_unit: byUnit, sites: [
        { name: '/A', refno: '8000/1' },
        { name: '/A', refno: '8000/3', paired_refno: '8000/1' },
        { name: '/NEW', refno: '8000/4', previous_name: '/OLD' },
      ],
      total: byName ? 1 : 101, modified: 1, added: 0, deleted: 0, hidden_renumbered: byName ? 2 : 0,
      items: [{ name: byUnit ? '/UNIT' : '/MEMBER', noun: 'BOX', category: 'modified', reasons: ['尺寸变化'], new_refno: '8000/2' }],
      next_cursor: byName || q.get('cursor') === '100' ? null : 100, warnings: []
    };
    return { status: 200, ok: true, text: async () => JSON.stringify({ state: 'ok', report }) };
  };
  const fetch = vi.fn(async (url: string) => {
    if (url.includes('/v1/dbnums')) return {
      status: 200, ok: true, text: async () => JSON.stringify({ dbnums: [
        { dbnum: 8000, db_type: 'DESI' }, { dbnum: 7997, db_type: 'DESI' },
        { dbnum: 1234, db_type: 'CATA' }, { dbnum: 8001, db_type: 'DESI', not_in_project: true },
      ] })
    };
    const q = new URL(url, location.href).searchParams;
    requests.push(q);
    return answer(q);
  });
  vi.stubGlobal('fetch', fetch);
  const wrapper = mount(IncrementView, {
    props: { dbnums: [8000], batches: [{ key: 'batch', dbnum: 8000, from: 8, to: 10, ok: true }] }
  });
  return { wrapper, requests, fetch, answer };
}

beforeEach(() => {
  setActivePinia(createPinia());
  localStorage.clear();
  history.replaceState(null, '', '/');
});
afterEach(() => vi.unstubAllGlobals());

it('同名重建的 SITE 可选择两端或指定参考号，改名节点显示旧名', async () => {
  const { wrapper, requests } = open();
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  const options = wrapper.findAll('#iv-sites option');
  expect(options.map(o => o.attributes('value'))).toEqual(['8000/1', '/A', '8000/3', '8000/4']);
  expect(options[1].text()).toBe('同名两端 8000/1 → 8000/3');
  expect(options[3].text()).toBe('/OLD → /NEW');
  for (const choice of [options[1], options[0], options[2]]) {
    const value = choice.attributes('value');
    await wrapper.get('[list=iv-sites]').setValue(value);
    await wrapper.get('form').trigger('submit');
    await flushPromises();
    expect(requests.at(-1)?.get('site')).toBe(value);
  }
  wrapper.unmount();
});

it('保留已入库的部分完成批次，排除初始化、补模型和未应用的窗口', async () => {
  const { wrapper, requests } = open();
  const partial = { dbnum: 8000, ok: false, data_applied: true, intent: '增量', start_sesno: 8, end_sesno: 10 };
  const batches = nameBatches([
    partial, { ...partial, start_sesno: 1 }, { ...partial, intent: '补模型' },
    { ...partial, ok: true, data_applied: false, start_sesno: 9 },
    { ...partial, data_applied: undefined, start_sesno: 6 },
    { ...partial, ok: true, data_applied: undefined, start_sesno: 7 },
  ]);
  expect(batches[0].ok).toBe(false);
  await wrapper.setProps({ batches });
  expect(wrapper.findAll('select option').map(o => o.text())).toEqual([
    '最近一次保存', '批次 8 – 10 · 数据已入库，任务部分完成', '批次 7 – 10'
  ]);
  await wrapper.get('select').setValue(batches[0].key);
  await flushPromises();
  expect(requests[0].get('from')).toBe('8');
  expect(wrapper.text()).toContain('101 个构件');
  await wrapper.get('select').setValue(batches.at(-1)!.key);
  await flushPromises();
  expect(wrapper.get('[role=alert]').text()).toContain('筛选条件不一致');
  wrapper.unmount();
});

it('批次取首个保存的前一条，翻页和切换查看方式沿用已解析会话', async () => {
  const { wrapper, requests } = open();
  await wrapper.get('select').setValue('batch');
  await flushPromises();
  expect(requests[0].get('from')).toBe('8');
  expect(requests[0].has('a')).toBe(false);
  expect(wrapper.text()).toContain('101 个构件');
  expect(wrapper.get('.iv-summary .iv-pager').text()).toContain('下一页');
  await wrapper.findAll('.iv-pager button')[1].trigger('click');
  await flushPromises();
  expect(requests[1].get('cursor')).toBe('100');
  const [name, unit] = wrapper.findAll('input[type=checkbox]');
  await name.setValue(true);
  await flushPromises();
  expect(wrapper.text()).toContain('已隐藏纯换号 2 条');
  expect(requests).toHaveLength(3);
  expect(requests[2].get('by_name')).toBe('true');
  expect(requests[2].get('by_unit')).toBe('true');
  expect(requests[2].get('cursor')).toBe('0');
  expect((unit.element as HTMLInputElement).checked).toBe(true);
  expect((unit.element as HTMLInputElement).disabled).toBe(true);
  expect(wrapper.text()).toContain('1 个交付单元');
  expect(wrapper.get('tbody').text()).toContain('/UNIT');
  await name.setValue(false);
  await flushPromises();
  expect(wrapper.text()).toContain('101 个构件');
  expect((unit.element as HTMLInputElement).checked).toBe(false);
  expect((unit.element as HTMLInputElement).disabled).toBe(false);
  expect(wrapper.text()).not.toContain('纯换号 2 条');
  expect(requests.slice(1).every(q => q.get('a') === '7' && q.get('b') === '10' && !q.has('from'))).toBe(true);
  wrapper.unmount();
});

it('错误时间不发请求，SITE 和时间分别编码，换库和切站作废旧请求', async () => {
  const { wrapper, requests, fetch, answer } = open();
  const [since, until] = wrapper.findAll('input[type=datetime-local]');
  await since.setValue('2026-12-02T08:00');
  await until.setValue('2026-12-01T08:00');
  await wrapper.get('form').trigger('submit');
  expect(wrapper.get('[role=alert]').text()).toContain('开始时间');
  expect(requests).toHaveLength(0);
  await until.setValue('2026-12-03T08:00');
  await wrapper.get('[list=iv-sites]').setValue('/主厂房 A&B');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  expect(requests[0].get('site')).toBe('/主厂房 A&B');
  expect(requests[0].get('since')).toBe(new Date('2026-12-02T08:00').toISOString());
  expect(requests[0].get('until')).toBe(new Date('2026-12-03T08:00').toISOString());
  let finish!: () => void;
  fetch.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(answer(requests[0])); }));
  await wrapper.get('form').trigger('submit');
  await wrapper.get('[list=iv-dbs]').setValue('8001');
  expect((wrapper.get('[list=iv-sites]').element as HTMLInputElement).value).toBe('');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  finish();
  await flushPromises();
  expect(wrapper.text()).toContain('DB 8001');
  useFleetStore().epoch++;
  await flushPromises();
  expect(wrapper.find('tbody').exists()).toBe(false);
  expect((wrapper.get('[list=iv-dbs]').element as HTMLInputElement).value).toBe('');
  wrapper.unmount();
});

it('翻页或切换口径时拒绝其他会话的结果', async () => {
  const { wrapper, requests, fetch, answer } = open();
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  const response = answer(requests[0]);
  const wrong = JSON.parse(await response.text());
  wrong.report.a = 5;
  fetch.mockResolvedValueOnce({ ...response, text: async () => JSON.stringify(wrong) });
  await wrapper.findAll('.iv-pager button')[1].trigger('click');
  await flushPromises();
  expect(wrapper.get('[role=alert]').text()).toContain('筛选条件不一致');
  expect(wrapper.find('tbody').exists()).toBe(false);
  wrapper.unmount();
});

it('连续勾选时保持同一会话，迟到的旧结果不覆盖最新勾选，主动查询重新解析', async () => {
  const { wrapper, requests, fetch, answer } = open();
  await wrapper.get('select').setValue('');
  await flushPromises();
  let finish!: () => void;
  fetch.mockImplementationOnce((url: string) => new Promise(resolve => {
    const q = new URL(url, location.href).searchParams;
    requests.push(q);
    finish = () => resolve(answer(q));
  }));
  const [name, unit] = wrapper.findAll('input[type=checkbox]');
  await unit.setValue(true);
  await name.setValue(true);
  await flushPromises();
  expect(requests.slice(1).map(q => [q.get('a'), q.get('b')])).toEqual([['7', '10'], ['7', '10']]);
  finish();
  await flushPromises();
  expect(wrapper.text()).toContain('1 个交付单元');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  expect(requests[3].has('a')).toBe(false);
  wrapper.unmount();
});

it('项目设计库与批次库合并去重，查看列表不影响设计库页的勾选', async () => {
  const dbs = useDbnumsStore();
  dbs.selected.add(7890);
  const { wrapper } = open();
  await flushPromises();
  expect(wrapper.findAll('#iv-dbs option').map(o => o.attributes('value'))).toEqual(['7997', '8000']);
  expect([...dbs.selected]).toEqual([7890]);
  wrapper.unmount();
});

it('切回最近一次保存清空时间条件，不发送上次会话', async () => {
  const { wrapper, requests } = open();
  const [since, until] = wrapper.findAll('input[type=datetime-local]');
  await since.setValue('2026-12-01T08:00');
  await until.setValue('2026-12-02T08:00');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  expect((wrapper.get('select').element as HTMLSelectElement).value).toBe('time');
  await wrapper.get('select').setValue('');
  await flushPromises();
  expect(requests).toHaveLength(2);
  for (const key of ['since', 'until', 'from', 'a', 'b']) expect(requests[1].has(key)).toBe(false);
  expect((since.element as HTMLInputElement).value).toBe('');
  expect((until.element as HTMLInputElement).value).toBe('');
  wrapper.unmount();
});

it('先勾按名称再选已应用批次只列变化单元，取消时保留先前的单元选择', async () => {
  const { wrapper, requests } = open();
  const [name, unit] = wrapper.findAll('input[type=checkbox]');
  await unit.setValue(true);
  await flushPromises();
  await name.setValue(true);
  await flushPromises();
  await wrapper.get('select').setValue('batch');
  await flushPromises();
  expect(requests).toHaveLength(3);
  expect(Object.fromEntries(requests[2])).toMatchObject({
    from: '8', b: '10', by_name: 'true', by_unit: 'true', cursor: '0'
  });
  expect(wrapper.get('tbody').text()).toContain('/UNIT');
  expect(wrapper.get('tbody').text()).not.toContain('/MEMBER');
  await name.setValue(false);
  await flushPromises();
  expect((unit.element as HTMLInputElement).checked).toBe(true);
  expect((unit.element as HTMLInputElement).disabled).toBe(false);
  expect(wrapper.text()).toContain('101 个交付单元');
  wrapper.unmount();
});

it('坐标尾差是可选筛选，保持会话，自动跟随时沿用，切回参考号恢复精确比较', async () => {
  const { wrapper, requests } = open();
  const boxes = () => wrapper.findAll('input[type=checkbox]');
  expect(boxes()).toHaveLength(2);
  await boxes()[0].setValue(true);
  await flushPromises();
  expect(boxes()).toHaveLength(3);
  expect(requests[0].has('ignore_coordinate_roundoff')).toBe(false);
  await boxes()[2].setValue(true);
  await flushPromises();
  expect(Object.fromEntries(requests[1])).toMatchObject({
    a: '7', b: '10', by_name: 'true', by_unit: 'true', ignore_coordinate_roundoff: 'true', cursor: '0'
  });
  expect(wrapper.text()).toContain('已隐藏坐标尾差 1 条');
  expect(wrapper.text()).toContain('已隐藏纯换号 2 条');
  await wrapper.setProps({ batches: [{ key: 'new', dbnum: 8000, from: 11, to: 14, ok: true }] });
  await flushPromises();
  expect(Object.fromEntries(requests[2])).toMatchObject({ from: '11', b: '14', ignore_coordinate_roundoff: 'true' });
  await boxes()[0].setValue(false);
  await flushPromises();
  expect(requests).toHaveLength(4);
  expect(requests[3].has('ignore_coordinate_roundoff')).toBe(false);
  expect(boxes()).toHaveLength(2);
  expect(wrapper.text()).not.toContain('已隐藏坐标尾差');
  await boxes()[0].setValue(true);
  await flushPromises();
  expect((boxes()[2].element as HTMLInputElement).checked).toBe(false);
  wrapper.unmount();
});

it('旧服务未确认尾差筛选时清表并提示，取消可恢复', async () => {
  const { wrapper, fetch, answer } = open();
  await wrapper.get('input[type=checkbox]').setValue(true);
  await flushPromises();
  fetch.mockResolvedValueOnce(answer(new URLSearchParams('dbnum=8000&by_name=true&by_unit=true')));
  const box = wrapper.findAll('input[type=checkbox]')[2];
  await box.setValue(true);
  await flushPromises();
  expect(wrapper.text()).toContain('坐标尾差筛选未生效');
  expect(wrapper.find('tbody').exists()).toBe(false);
  await box.setValue(false);
  await flushPromises();
  expect(wrapper.text()).toContain('/UNIT');
  wrapper.unmount();
});

it('按名称时拒绝服务返回的构件明细', async () => {
  const { wrapper, fetch, answer } = open();
  await flushPromises();
  fetch.mockResolvedValueOnce(answer(new URLSearchParams('dbnum=8000&by_name=true&by_unit=false')));
  await wrapper.get('input[type=checkbox]').setValue(true);
  await flushPromises();
  expect(wrapper.get('[role=alert]').text()).toContain('筛选条件不一致');
  expect(wrapper.find('tbody').exists()).toBe(false);
  wrapper.unmount();
});

it('按名称用同库最近已入库批次替换单次保存，切回参考号仍可对照同一范围', async () => {
  const { wrapper, requests } = open();
  const batch = { key: 'batch', dbnum: 8000, from: 8, to: 10, ok: true };
  await wrapper.setProps({ batches: [
    { ...batch, key: 'other', dbnum: 7333, to: 100 },
    { ...batch, key: 'failed', applied: false, to: 99 },
    { ...batch, ok: false, applied: true }, { ...batch, key: 'older', to: 9 },
  ] });
  await wrapper.get('[list=iv-sites]').setValue('/A');
  await wrapper.get('form').trigger('submit');
  await flushPromises();
  expect(requests[0].has('b')).toBe(false);
  const name = wrapper.get('input[type=checkbox]');
  await name.setValue(true);
  await flushPromises();
  expect(requests).toHaveLength(2);
  expect(Object.fromEntries(requests[1])).toMatchObject({
    from: '8', b: '10', by_name: 'true', by_unit: 'true', cursor: '0', site: '/A',
  });
  expect(requests[1].has('a')).toBe(false);
  expect((wrapper.get('select').element as HTMLSelectElement).value).toBe('auto');
  expect(wrapper.get('tbody').text()).toContain('/UNIT');
  await name.setValue(false);
  await flushPromises();
  expect(Object.fromEntries(requests[2])).toMatchObject({ a: '7', b: '10', by_name: 'false', by_unit: 'false' });
  expect((wrapper.get('select').element as HTMLSelectElement).value).toBe('batch');
  wrapper.unmount();
});

it('先勾名称再到达回执时只随新批次查一次，旧请求和历史淘汰不会使会话倒退', async () => {
  const { wrapper, requests, fetch, answer } = open();
  await wrapper.setProps({ batches: [] });
  await flushPromises();
  const batch = { key: 'batch', dbnum: 8000, from: 8, to: 10, ok: true };
  const next = { ...batch, key: 'next', from: 11, to: 13, ok: false, applied: true };
  let finish!: () => void;
  fetch.mockImplementationOnce((url: string) => new Promise(resolve => {
    const q = new URL(url, location.href).searchParams;
    requests.push(q);
    finish = () => resolve(answer(q));
  }));
  await wrapper.get('input[type=checkbox]').setValue(true);
  await flushPromises();
  expect(requests[0].has('from')).toBe(false);
  await wrapper.setProps({ batches: [batch] });
  await flushPromises();
  expect(wrapper.text()).toContain('会话 7 → 10');
  await wrapper.setProps({ batches: [batch, next] });
  await flushPromises();
  await wrapper.setProps({ batches: [{ ...next }, batch] });
  await wrapper.setProps({ batches: [batch] });
  finish();
  await flushPromises();
  expect(requests.map(q => q.get('from'))).toEqual([null, '8', '11']);
  expect(requests.every(q => !q.has('a') && q.get('by_unit') === 'true')).toBe(true);
  expect(wrapper.text()).toContain('会话 10 → 13');
  await wrapper.get('[list=iv-sites]').setValue('/A');
  await wrapper.setProps({ batches: [{ ...next, to: 14 }] });
  await flushPromises();
  expect(requests).toHaveLength(3);
  expect(wrapper.find('tbody').exists()).toBe(false);
  wrapper.unmount();
});

it('手选保存、批次或时间区间优先，可切回自动跟随', async () => {
  const { wrapper, requests } = open();
  const batch = { key: 'batch', dbnum: 8000, from: 8, to: 10, ok: true };
  const next = { ...batch, key: 'next', from: 11, to: 13 };
  await wrapper.get('input[type=checkbox]').setValue(true);
  await flushPromises();
  for (const key of ['', 'batch', 'time']) {
    await wrapper.setProps({ batches: [batch] });
    if (key === 'time') {
      await wrapper.get('input[type=datetime-local]').setValue('2026-12-01T08:00');
      await wrapper.get('form').trigger('submit');
    } else {
      await wrapper.get('select').setValue(key);
    }
    await flushPromises();
    const count = requests.length;
    await wrapper.setProps({ batches: [next, batch] });
    await flushPromises();
    expect(requests).toHaveLength(count);
    expect(requests.at(-1)?.get('from')).toBe(key === 'batch' ? '8' : null);
    expect(requests.at(-1)?.has('since')).toBe(key === 'time');
    await wrapper.get('select').setValue('auto');
    await flushPromises();
    expect(requests.at(-1)?.get('from')).toBe('11');
    expect(requests.at(-1)?.has('since')).toBe(false);
  }
  wrapper.unmount();
});
