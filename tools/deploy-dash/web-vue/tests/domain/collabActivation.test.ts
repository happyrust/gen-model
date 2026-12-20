import { expect, it } from 'vitest';
import { collabPollActivate, collabRunSteps, collabRetryPlan } from '../../src/domain/collabPlan.js';

it('旧实例在线或缺少回执时不确认配置生效', async () => {
  const plan = { members: [{ location: 'A', site: 'A' }] };
  const step = { member: 'A', expected_generation: 'new' };
  const poll = (data: object) => collabPollActivate(step, plan, {}, async () => ({ data }), { activateWaitMs: 0 });
  const current = { active: true, running_generation: 'new', config_generation: 'new', pending_activation: false };
  expect(await poll({ active: true })).toBeNull();
  expect(await poll({ ...current, running_generation: 'old' })).toBeNull();
  expect(await poll({ ...current, pending_activation: true })).toBeNull();
  expect(await poll(current)).toMatchObject({ polled: true });
});

it('同站写入回执跨步骤、502 和重试传递，正常响应也必须匹配', async () => {
  const plan = { mode: 'rotate', members: [{ site: 'A', location: 'A', origin: 'A', writeGuard: { protocol: 1 } }] };
  const steps = ['config', 'activate'].map(op => ({ op, phase: 'member', member: 'a|a' }));
  let running = 'old';
  let lost = false;
  const io = { activateWaitMs: 0, call: async ({ op }: { op: string }) => {
    if (op === 'prepare') return { prepared: true, completed: [] };
    if (op === 'verify') return { verified: true };
    if (op === 'release') return { reserved: false };
    if (op === 'config') return { data: { completed: ['config'], saved: true, config: { generation: 'new' } } };
    const status = { active: true, running_generation: running, config_generation: 'new', pending_activation: false };
    if (op === 'activate' && lost) throw Object.assign(new Error('timeout'), { status: 502 });
    return { data: op === 'activate' ? { status, completed: ['config', 'activate'] } : status };
  } };
  const failed = await collabRunSteps(steps, plan, io);
  expect(failed.ok).toBe(false);
  lost = true;
  const retry = collabRetryPlan(plan, failed, 'a|a');
  expect((await collabRunSteps(steps.slice(1), retry, io)).ok).toBe(false);
  running = 'new';
  expect((await collabRunSteps(steps.slice(1), retry, io)).ok).toBe(true);
});
