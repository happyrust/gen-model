// 生成模型（init）在跑时启停先取消它：判定、确认框合并、等待超时、其他任务照旧拦着。
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { freshen } from '../helpers/freshStatus';
import { cancellableInit } from '../../src/domain/status.js';
import { useJobsStore } from '../../src/stores/jobsStore';
import { useStatusStore } from '../../src/stores/statusStore';
import { useUiStore } from '../../src/stores/uiStore';

const json = (body: unknown, status = 200) => ({ status, ok: status >= 200 && status < 300, text: async () => JSON.stringify(body), json: async () => body });
let wrote: string[];
let jobState: string;
const snap = (job: unknown) => ({ schema: 1, seq: 1, instance: 'i1', generated_at: new Date().toISOString(), services: [{ name: 'backend', title: '后端', state: 'ok', pid: 10 }], job });

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  wrote = [];
  jobState = 'running';
  vi.stubGlobal('fetch', (url: string, o?: RequestInit) => {
    const method = String((o && o.method) || 'GET');
    const path = url.replace(/^https?:\/\/[^/]+/, '').split('?')[0];
    if (method !== 'GET') wrote.push(method + ' ' + path);
    if (method === 'GET' && path === '/v1/jobs/7') return Promise.resolve(json({ job: { id: 7, kind: 'init', state: jobState } }));
    if (method === 'GET' && path === '/v1/status') return Promise.resolve(json({ schema: 1, seq: 2, instance: 'i1', services: [{ name: 'backend', title: '后端', state: 'ok', pid: 10 }], job: null }));
    return Promise.resolve(json({}));
  });
  setActivePinia(createPinia());
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function setup(job: unknown) {
  const ui = useUiStore();
  const status = useStatusStore();
  const jobs = useJobsStore();
  status.lastStatus = snap(job); freshen(status);
  const asked: string[] = [];
  ui.askConfirm = async (o) => { asked.push(typeof o === 'string' ? o : (o && o.title) || ''); return true; };
  const ran: string[] = [];
  jobs.runJob = (async (kind: string) => { ran.push(kind); return null; }) as typeof jobs.runJob;
  return { ui, status, asked, ran };
}

describe('启停前先取消生成模型', () => {
  it('只有正在跑的 init 算可取消；排队的、别的任务都不算', () => {
    expect(cancellableInit({ kind: 'init', state: 'running' })).toBe(true);
    expect(cancellableInit({ kind: 'init', state: 'queued' })).toBe(false);
    expect(cancellableInit({ kind: 'up', state: 'running' })).toBe(false);
    expect(cancellableInit(null)).toBe(false);
  });

  it('ctx.initCancel 跟着活动任务走；busy 照旧为真', () => {
    const { status } = setup({ id: 7, kind: 'init', state: 'running', label: '生成模型' });
    expect([status.ctx?.busy, status.ctx?.initCancel].join('|')).toBe('true|true');
    status.lastStatus = snap({ id: 8, kind: 'upgrade', state: 'running' }); freshen(status);
    expect([status.ctx?.busy, status.ctx?.initCancel].join('|')).toBe('true|false');
  });

  it('全部停止：只问一次，取消、等它停下，再提交 down', async () => {
    const { status, asked, ran } = setup({ id: 7, kind: 'init', state: 'running' });
    const p = status.confirmDown();
    await vi.advanceTimersByTimeAsync(0);
    jobState = 'cancelled';
    await vi.advanceTimersByTimeAsync(1500);
    await p;
    expect(asked).toEqual(['先取消生成模型，再全部停止？']);
    expect(wrote).toContain('POST /v1/jobs/7/cancel');
    expect(ran).toEqual(['down']);
  });

  it('一键启动：确认框点了取消就什么都不做', async () => {
    const { ui, status, ran } = setup({ id: 7, kind: 'init', state: 'running' });
    ui.askConfirm = async () => false;
    await status.startStack();
    expect([wrote.length, ran.length].join('|')).toBe('0|0');
  });

  it('60 秒没停下：报错并中止，不提交启停', async () => {
    const { ui, status, ran } = setup({ id: 7, kind: 'init', state: 'running' });
    const p = status.restartSingleService('backend');
    await vi.advanceTimersByTimeAsync(62000);
    await p;
    expect(ran).toEqual([]);
    expect(ui.toasts.some((x) => x.kind === 'bad' && x.text.includes('60 秒内没有停下'))).toBe(true);
  });

  it('没有生成模型在跑：走原流程，不调取消', async () => {
    const { status, asked, ran } = setup(null);
    await status.confirmDown();
    expect(asked).toEqual(['全部停止？']);
    expect(wrote).toEqual([]);
    expect(ran).toEqual(['down']);
  });
});

