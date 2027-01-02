import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useFleetStore } from '../../src/stores/fleetStore';
import { databases, verificationCsv, useVerificationStore } from '../../src/stores/verificationStore';

const res = (data: unknown) => ({ ok: true, status: 200, text: async () => JSON.stringify(data) });
const policy = { enabled: false, revision: 4, dbnums: [8000], number: 0.01 };
const settings = { project: 'AMS', mdb: '/ALL', durable: true, rvm_verify: true, data_face: 'ingest', rvm_increment_verify: policy };
const key = 'c'.repeat(64);
const calls: Array<[string, RequestInit]> = [];
const job = { job_key: key, status: 'different', attempt: 1 };
beforeEach(() => {
  calls.length = 0;
  localStorage.clear();
  history.replaceState(null, '', '/');
  setActivePinia(createPinia());
  vi.stubGlobal('fetch', async (url: string, o: RequestInit) => {
    calls.push([url, o]);
    if (url.endsWith('/settings')) return res({ ...settings, rvm_increment_verify: o.method ? JSON.parse(String(o.body)) : policy });
    if (url.endsWith('/retry')) return res({ attempt: 2 });
    if (url.includes(key)) return res({ job, attempt: 1, attempts: [job], items: [], total: 0 });
    return res({ items: [job], total: 1 });
  });
});
afterEach(() => vi.unstubAllGlobals());
describe('增量校核', () => {
  it('开关按版本保存，保留容差，校验并去重库号', async () => {
    const v = useVerificationStore();
    await v.load(true);
    expect(v.dbs).toBe('8000');
    expect(databases('0')).toBe(null);
    v.dbs = '8000, 8001，8000';
    await v.save(true);
    expect(calls[2][1].method).toBe('PUT');
    expect(JSON.parse(String(calls[2][1].body))).toEqual({ ...policy, enabled: true, dbnums: [8000, 8001] });
    v.dbs = 'NaN';
    await v.save(true);
    expect(calls).toHaveLength(3);
  });
  it('批次和明细分页筛选，重验发往原批次', async () => {
    const v = useVerificationStore();
    v.query.dbnum = '8000';
    v.query.status = 'different';
    await v.load(true, 1);
    expect(calls[1][0]).toMatch(/dbnum=8000.*status=different.*offset=25/);
    await v.open(key);
    v.filters.field = 'A&B';
    await v.open(key, 1);
    expect(calls[3][0]).toContain('field=A%26B');
    await v.retry();
    expect(calls.filter(c => c[1].method === 'POST').map(c => c[0])).toEqual(['/v1/increment-verifications/' + key + '/retry']);
  });
  it('只看差异保留 false 参数，缺证筛选在关闭时清除', async () => {
    const v = useVerificationStore();
    await v.load(true);
    await v.open(key);
    v.filters.gap = 'false';
    await v.open(key, 1);
    expect(calls.at(-1)?.[0]).toContain('gap=false');
    v.filters.gap = 'true';
    await v.open(key, 1);
    expect(calls.at(-1)?.[0]).toContain('gap=true');
    v.close();
    expect(v.filters.gap).toBe('');
  });
  it('库号编辑不合法时仍能关闭，保留已生效范围', async () => {
    const v = useVerificationStore();
    await v.load(true);
    v.dbs = 'bad draft';
    await v.save(false);
    expect(JSON.parse(String(calls[2][1].body))).toEqual(policy);
  });
  it('服务切换到非持久化模式时不展示上一轮数据', async () => {
    const v = useVerificationStore();
    await v.load(true);
    await v.open(key);
    vi.stubGlobal('fetch', async () => res({ ...settings, durable: false }));
    await v.load(true);
    expect(v.disabled).toBe(true);
    expect(v.detail).toBeNull();
    expect(v.jobs).toHaveLength(0);
  });
  it('切换站点后丢弃在途结果和原项目设置', async () => {
    const v = useVerificationStore(), fleet = useFleetStore();
    await v.load(true);
    let resolve = (_v: unknown) => {};
    vi.stubGlobal('fetch', () => new Promise(r => { resolve = r; }));
    const pending = v.open(key);
    fleet.switchTarget('', undefined, 'next');
    resolve(res({ job, attempt: 1 }));
    await pending;
    expect([v.settings, v.detail, v.jobs.length, v.key, v.error]).toEqual([null, null, 0, '', '']);
  });
  it('CSV 保护公式并保留多行值', () => {
    const csv = verificationCsv([{ refno: '=1/2', noun: 'EQUI', reason: ' @cell', field: 'DESC', expected: '多行\n数据',
      actual: 'a,b', rebuilt: null, category: 'storage', diagnosis: 'persistence', gap: false }]);
    expect(csv).toContain("'=1/2");
    expect(csv).toContain("' @cell");
    expect(csv).toContain('"多行\n数据"');
    expect(csv).toContain('"a,b"');
    expect(csv).toContain('有差异');
    const gap = verificationCsv([{ refno: '', noun: '', category: 'attributes', field: 'TTY', reason: '未配置',
      expected: null, actual: null, rebuilt: null, diagnosis: 'unverified', gap: true }]);
    expect(gap).toContain('缺证');
    expect(gap).not.toContain('无法归因');
  });
});
