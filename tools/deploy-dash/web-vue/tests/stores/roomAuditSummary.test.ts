import { describe, expect, it } from 'vitest';
import { runCoverage, runReasons } from '../../src/stores/roomAuditStore';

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
