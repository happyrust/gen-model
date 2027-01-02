import { describe, expect, it } from 'vitest';
import { canStopSingleService } from '../../src/domain/status.js';

describe('canStopSingleService', () => {
  it('认代理实际报的 jobs.stop_single', () => {
    expect(canStopSingleService({ caps: ['jobs', 'jobs.stop_single'] })).toBe(true);
  });

  it('兼容旧能力名', () => {
    expect(canStopSingleService({ caps: ['service.stop'] })).toBe(true);
    expect(canStopSingleService({ caps: ['single_stop'] })).toBe(true);
  });

  it('代理没报这项能力时不让单停', () => {
    expect(canStopSingleService({ caps: ['jobs', 'jobs.cancel'] })).toBe(false);
  });
});
