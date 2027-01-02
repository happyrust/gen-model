import { expect, it } from 'vitest';
import { designTasks, environmentChecks, recommendLibraries } from '../../src/domain/deploymentGuide';

const design = [11, 12, 13, 14].map(dbnum => ({ dbnum, file_size: 16 - dbnum, initialized: dbnum < 13 }));
const room = { refno: '30_1', name: '', room_num: 'R1', panel_count: 1, member_counts_by_dbnum: { 11: 3, 12: 2 } };

it('快速体验优先复用已知关联库，排除待重算及失败库', () => {
  expect(recommendLibraries(design, [room], [], new Set()).ids).toEqual([11, 12]);
  expect(recommendLibraries(design, [room], [12], new Set()).ids).toEqual([11]);
  expect(recommendLibraries(design, [room], [12], new Set([11])).ids).toEqual([14]);
});

it('无统计时说明推荐依据，不将房间所在库作为构件库', () => {
  const result = recommendLibraries(design, [], null, new Set());
  expect(result.ids).toEqual([14]);
  expect(result.reason).toContain('尚未确认');
  expect(recommendLibraries(design.slice(0, 2), [room], null, new Set()).ids).toEqual([]);
  expect(recommendLibraries(design.slice(0, 2), [{ ...room, panel_count: 0 }], [], new Set()).ids).toEqual([]);
});

it('优先已知大小的待生成设计库，无候选时不推测', () => {
  expect(recommendLibraries([{ dbnum: 1, initialized: false }, ...design], [], [], new Set()).ids).toEqual([14]);
  expect(recommendLibraries([{ dbnum: 1, initialized: false, db_type: 'ISOD' }], [], [], new Set()).ids).toEqual([]);
});

it('已验证的关联优先于后台任务，后台含房库优先于小文件，不能用房间库号推断构件归属', () => {
  const tasks = designTasks([{ phase: 'design', state: 'running', dbnum: 13, progress: { units_done: 2, units_total: 7 } }]);
  const located = { ...room, dbnum: 13 };
  expect(recommendLibraries(design, [located], [], new Set(), tasks).ids).toEqual([11, 12]);
  const pending = recommendLibraries(design, [{ ...located, member_counts_by_dbnum: {} }], [], new Set(), tasks);
  expect(pending.ids).toEqual([13]);
  expect(pending.reason).toContain('2 / 7');
  expect(pending.reason).toContain('尚未确认');
  expect(recommendLibraries(design, [], [], new Set(), tasks).ids).toEqual([14]);
  expect(recommendLibraries(design, [located], [13], new Set([11, 12]), tasks).ids).toEqual([14]);
});

it('仅认设计阶段在跑和排队的任务，忽略挂起、结束和系统库，不拿模板做小文件推荐', () => {
  const rows = ['held', 'done', 'running', 'queued', 'running'].map((state, i) =>
    ({ phase: i === 2 ? 'system' : 'design', state, dbnum: i + 1 }));
  expect([...designTasks(rows)]).toEqual([[4, '已排队'], [5, '正在生成']]);
  expect(designTasks(undefined).size).toBe(0);
  const template = { ...design[3], name: '/MDS/TEMPLATES/ORI、/SUPPORT/FRAMES/ORI' };
  expect(recommendLibraries([template, design[2]], [], [], new Set()).ids).toEqual([13]);
  expect(recommendLibraries([template], [], [], new Set()).ids).toEqual([]);
});

const host = { disks: [{ role: 'root,system', free_gb: 3 }], commit_free_gb: 7 };
const services = [{ state: 'ok', port: 1234 }];
it('应用部署盘、内存、端口和目录告警，信息缺失不标绿', () => {
  expect(environmentChecks({ host, services, guard: { min_commit_free_gb: 8 } }, 'denied', [1234]).map(c => c.tone))
    .toEqual(['warn', 'warn', 'warn', 'warn']);
  expect(environmentChecks({}, 'unknown', []).every(c => c.tone === 'unknown')).toBe(true);
  const checks = environmentChecks({ host, services, sample_health: { age_ms: 16000, consecutive_failures: 0 } }, 'readable', []);
  expect(checks.map(c => c.tone)).toEqual(['unknown', 'unknown', 'ok', 'unknown']);
});

it('区分正在运行、配置重复、被占和仍待启动的端口', () => {
  const port = (list: typeof services) => environmentChecks({ services: list }, 'readable', [])[3].tone;
  expect(port(services)).toBe('ok');
  expect(port([...services, ...services])).toBe('warn');
  expect(port([{ ...services[0], state: 'stopped' }])).toBe('unknown');
  const taken = [{ state: 'bad', port: 3210, reason_code: 'port_taken' }];
  expect(port(taken)).toBe('warn');
});
