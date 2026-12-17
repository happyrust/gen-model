import { expect, it } from 'vitest';
import { collabPollActivate } from '../../src/domain/collabPlan.js';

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
