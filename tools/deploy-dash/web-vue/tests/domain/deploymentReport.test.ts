import { expect, it } from 'vitest';
import { deploymentReport } from '../../src/domain/deploymentReport';
import type { useDeploymentStore } from '../../src/stores/deploymentStore';

type Flow = ReturnType<typeof useDeploymentStore>;
const clock = new Date('2026-12-17T02:05:30Z');
const room = { refno: '234_1', room_num: 'R01', panel_count: 1, name: '' };

function fixture(changes: Partial<Flow> = {}) {
  return {
    project: { name: '样例工程', code: 1516, mdb: 'ALL', dir: 'private-dir', password: 'private-password' },
    services: [{ name: 'backend', state: 'ok', reason: 'private-reason' }, { name: 'private-service', state: 'failed' }],
    draft: { selected: [123, 456] },
    picked: [{ dbnum: 123, initialized: true, pieces: 10 }, { dbnum: 456, initialized: true, pieces: 0 }],
    missing: [],
    roomRows: [room, room, room, room], previews: [{}],
    quality: { noPanel: [{ ...room, room_num: 'R02' }], unknown: [{ ...room, room_num: 'R03' }], unmatched: [{ ...room, room_num: 'R04' }] },
    panels: { ready: 3, total: 4 },
    preview: { room, dbnums: [123] }, coverage: [456],
    receipt: { state: 'ready', loaded: 2, total: 3 }, opened: true, confirmed: true,
    message: 'private-log', ...changes
  } as unknown as Flow;
}

it('按当前抽查出具报告，区分缺口和未覆盖库，保留真实零值', () => {
  const report = deploymentReport(fixture(), clock);
  for (const field of [
    clock.toISOString(), '样例工程', '1516', 'ALL', '服务就绪  1/2', '构件数 0', '构件数合计  10',
    '在册房间 4 间', '可预览 1 间', '无登记面板  1 间    R02', '统计未知  1 间    R03',
    '所选库无关联构件  1 间    R04', '未就绪 1 个', '目标房间  R01', '已显示关联构件  2/3',
    '该房间未覆盖的库  456', '已确认抽查模型和在册总数'
  ]) expect(report).toContain(field);
  expect(report).not.toContain('private');
});

it('缺数据或校验未通过的报告不声称已确认，也不透传错误或路径', () => {
  const report = deploymentReport(fixture({
    picked: [{ dbnum: 123, initialized: true, pieces: null }],
    project: { name: 'private/path', mdb: 'ALL\nprivate-value' },
    panels: null, roomRows: [], issue: 'private-error'
  }), clock);
  expect(report).toContain('构件数合计  未知');
  expect(report).toContain('456  清单中未找到');
  expect(report).toContain('房间清单不可用');
  expect(report).toContain('面板就绪  未知');
  expect(report).toContain('人工核对  未确认');
  expect(report).not.toContain('private');
});

it('报告列出未就绪面板的房间编号和其他关联库，不导出路径', () => {
  const row = { ...room, missing_panel_refnos: ['234_44'], member_counts_by_dbnum: { '891': 2 } };
  const report = deploymentReport(fixture({
    roomRows: [row], quality: { unmatched: [row], unknown: [], noPanel: [] },
    issue: 'private-log'
  }), clock);
  expect(report).toContain('R01 (234_1)    未就绪面板 234_44');
  expect(report).toContain('R01 (234_1)    关联库 891');
  expect(report).toContain('人工核对  未确认');
  expect(report).not.toContain('private');
});

it('区分加载失败和等待人工确认', () => {
  const failed = deploymentReport(fixture({ receipt: { state: 'failed', loaded: 0, total: 3 } }), clock);
  expect(failed).toContain('加载失败');
  expect(failed).toContain('人工核对  未确认');
  const pending = deploymentReport(fixture({ confirmed: false }), clock);
  expect(pending).toContain('已显示模型');
  expect(pending).toContain('人工核对  未确认');
});
