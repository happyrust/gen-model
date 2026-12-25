import { describe, expect, it } from 'vitest';
import shared from '../../../../../tests/fixtures/room-audit/verification-v1.json';
import { auditHead, runCoverage, runReasons, v2Acceptance } from '../../src/stores/roomAuditStore';

describe('整库复核证据', () => {
  it('旧报告没有覆盖率时保留未知，零覆盖保留为零', () => {
    expect(runCoverage({})).toBe('未知');
    expect(runCoverage({ root_coverage: 0 })).toBe('0.00%');
    expect(runCoverage({ root_coverage: 817 / 1068 })).toBe('76.50%');
  });
  it('区分超时、深度和未定接触并保留未来的原因', () => {
    expect(runReasons({ reason_counts: { budget_time: 8, budget_depth: 10, unconfirmed_contact: 1, future: 2, budget_cells: 0 } }))
      .toEqual(['细分深度上限 10', '积分时间耗尽 8', 'future 2', '零体积接触未定 1']);
    expect(runReasons({})).toEqual([]);
  });
});

it('V2 通过仅适用于已完整重放的当前版本，试算结果另行复核', () => {
  const run = {
    schema_version: 4, oracle_version: 'winding-union-column-v7', predicate_version: 'room-predicate-exact-mesh-v2.2', status: 'completed', confidence: 'complete', verdict: 'review_required',
    v2_verdict: 'passed', issues: 0, failed_roots: 0, unchecked: 0, observed_failures: 0,
    roots: 1, scanned_roots: 1, processed: 1, root_coverage: 1, provisional_changes: 0,
    distinct_elements: 1, evidence_counts: { root_replay: 1, source_replay: 1, shadow_primary: 1, room_union: 2 }, generation: 'g',
    watermark: { state_revision: 1, model_room_generation: 'g', applied_sesno: 2, model_sesno: 2 }
  };
  expect(v2Acceptance(run)).toBe('V2 归属验收通过');
  const d = { state: 'ok', enabled: true, configured: true, verification_scope: 'diagnostic', last_runs: [run] };
  expect(auditHead(d).text).toContain('下方整库报告');
  expect(auditHead({ ...d, last_error: 'private' }).tone).toBe('warn');
  expect(auditHead({ ...d, problems: 1 }).tone).toBe('bad');
  for (const change of [{ schema_version: 2 }, { schema_version: 3 }, { oracle_version: 'winding-union-column-v6' }, { oracle_version: undefined }, { predicate_version: 'other' }, { status: 'running' }, { legacy_read_only: true }]) {
    expect(v2Acceptance({ ...run, ...change })).toBe('');
  }
  for (const change of [{ distinct_elements: 2 }, { evidence_counts: { ...run.evidence_counts, pair: 1 } }, { unchecked: 1 }, { evidence_counts: {} }, { watermark: {} }, { processed: 0 }, { failed_roots: 1 }]) {
    expect(v2Acceptance({ ...run, ...change })).toBe('V2 归属验收未完成');
  }
  expect(v2Acceptance({ ...run, issues: 1 })).toBe('V2 归属验收未通过');
});

describe('整库复核共用证据', () => {
  it.each(shared.cases)('$name', (sample) => {
    expect(shared.version).toBe(1);
    // 损坏的原件只能由后端识别。面板接收 history 的降级摘要，不自行判读原始明细。
    const view = sample.expect === 'reject'
      ? { run_id: shared.summary.run_id, status: 'corrupt', verdict: 'incomplete' }
      : { ...shared.summary, ...('summary_changes' in sample ? sample.summary_changes : {}),
          legacy_read_only: sample.expect === 'legacy' };
    expect(v2Acceptance(view)).toBe(sample.view);
  });
});
