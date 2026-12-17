import { expect, it } from 'vitest';
import { collabLagText, collabLagTotals } from '../../src/domain/collabPlan.js';
import { liveMerge } from '../../src/domain/collabLive.js';
import { topoEdgeState } from '../../src/domain/collabTopo.js';

it('清单缺失、过期、解析错误和拒收均不能显示为零滞后', () => {
  const valid = { location: 'B', lag: [], behind_count: 0, outcome: 'ok', stale: false };
  for (const items of [[], [{ ...valid, stale: true, age_secs: 82 }], [{ ...valid, parse_error: true }], [{ ...valid, outcome: 'rejected' }]]) {
    const peers = { items };
    expect(collabLagText(peers, ['b'])).not.toBe('0 / 0');
    expect(collabLagTotals([{ snap: { peers }, expected: ['b'] }]).behind).toBeNull();
    const [edge] = topoEdgeState([{ kind: 'download', from: 'A', to: 'B' }], [{ location: 'A', peers }, { location: 'B', inbox: {} }]);
    expect(edge.state).toBe('warn');
  }
  expect(collabLagText({ items: [valid] }, ['b'])).toBe('0 / 0');
  expect(collabLagText({ items: [valid] }, ['c'])).toBe('缺少清单');
});

it('同一文件重新下载时，重置上次尝试的进度与落盘状态', () => {
  const group = { members: [{ location: 'A' }, { location: 'B' }] };
  const frame = (attempt: number, stage: string, bytes_done: number, prev?: unknown) =>
    liveMerge(group, [{ location: 'B', caps: ['collab.activity.v1'], activity: {
      location: 'B', queued: 0, published: [], landed: [],
      in_flight: { inbox_id: 'record', attempt, from: 'A', dbnum: 17, sesno: 2, stage, bytes_done, bytes_total: 100 }
    } }], 1000, prev);
  for (const stage of ['download', 'verify', 'swap']) {
    const prior = frame(1, stage, 96);
    const next = frame(2, 'download', 4, prior);
    expect(next.nodeLive.B).toMatchObject({ state: 'downloading', percent: 4 });
  }
});
