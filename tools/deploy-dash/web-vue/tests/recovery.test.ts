import { describe, expect, it } from 'vitest';
import { collabInboxWord } from '../src/domain/collabPlan.js';
import { liveFallback, liveMerge } from '../src/domain/collabLive.js';

describe('协同接收证据', () => {
  it('结算与隔离记录不可当成已落盘', () => {
    for (const [state, label] of [['settlement_pending', '待结算'], ['quarantined', '已隔离']]) {
      expect(collabInboxWord({ state }).text).toBe(label);
      const snap = liveFallback({ location: 'b', inbox: { items: [{ state, dbnum: 20, location: 'a' }] } }, []);
      expect(snap.landed[0].outcome).toBe(state);
    }
  });
  it('时间候选不展示为已完成', () => {
    const now = Date.now();
    const row = { location: 'b', activity: { landed: [{ from: 'a', dbnum: 6000, sesno: 50, outcome: 'landed', finished_at: new Date(now).toISOString(), increment: { state: 'done', task_id: 'guess', basis: 'time_candidate' } }] } };
    const merged = liveMerge({ members: [{ location: 'a' }, { location: 'b' }] }, [row], now, {});
    expect(merged.items[0].receivers[0].increment).toMatchObject({ state: 'unknown', task_id: null });
  });
});
