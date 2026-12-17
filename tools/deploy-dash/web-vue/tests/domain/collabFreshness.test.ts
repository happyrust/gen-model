import { expect, it } from 'vitest';
import { brokerPresentation } from '../../src/views/collab/statusModel';
import { convergence, collabLagText, collabLagTotals } from '../../src/domain/collabPlan.js';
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

it('只用同端口、同账号的托管进程判断组中继，独立连接和断线分开显示', () => {
  const group = { group_id: 'qa', broker: { port: 1883, username: 'collab-qa' } };
  const st = { running: true, port: 1883, accounts: [{ group_id: 'qa', username: 'collab-qa' }] };
  expect(brokerPresentation(group, st, 2).managed).toBe(true);
  expect(brokerPresentation(group, { ...st, running: false, desired: 'stopped' }, 0).text).toBe('已停止');
  expect(brokerPresentation(group, { ...st, running: false, desired: 'running' }, 0).text).toBe('启动异常');
  for (const other of [{ ...st, port: 9000 }, { ...st, accounts: [] }, { ...st, port_owner: { name: 'other' } }]) {
    expect(brokerPresentation(group, other, 0)).toMatchObject({ managed: false, text: '待确认' });
    expect(brokerPresentation(group, other, 2)).toMatchObject({ managed: false, text: '独立连接' });
  }
});

it('部分清单有效时保留已知滞后和覆盖数，历史成员不能代替在组成员', () => {
  const current = { location: 'B', outcome: 'ok', stale: false, behind_count: 2, lag: [{ lag: 5 }] };
  const old = { ...current, location: 'old', stale: true };
  const peers = { total: 2, warnings: [], items: [current, old] };
  const entries = [{ snap: { peers }, expected: ['B', 'C'] }];
  expect(collabLagTotals(entries)).toMatchObject({ behind: 2, valid: 1, total: 2, issue: '缺少清单' });
  expect(collabLagText(peers, ['b'])).toBe('2 / 5');
  const st = { location: 'A', active: true, publisher: { state: 'connected' }, subscriber: { state: 'connected' } };
  expect(convergence([st], [peers], 1, ['A']).ok).toBe(true);
  expect(convergence([{ ...st, pending_activation: true }], [peers], 1, ['A']).ok).toBe(false);
  expect(convergence([st, { ...st, location: 'C' }], [peers, peers], 2, ['A', 'C']).ok).toBe(false);
});
