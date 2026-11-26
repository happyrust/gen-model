// 项目管理页（ADR-108）的纯函数：stores/projectModel.ts。
// 每条对应旧网页 tests/web-unit.js 里「项目管理」那一组的一条断言，名字和期望值一样；页签位置、任务名、队列放行那三条
// 在 tests/components/shell.test.ts、tests/domain 与 tests/components/queue.test.ts 里。
import fs from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  projAttrRows, projDefaultLib, projElementsPath, projElemNoteTexts, projLibState, projReinitText, projTime, projUnavailableText,
  type ProjLib, type ProjMeta
} from '../../src/stores/projectModel';

const st = (l: ProjLib, paused: boolean) => projLibState(l, paused).key;
const lib = (o: Partial<ProjLib>): ProjLib =>
  Object.assign({ dbnum: 8191, db_type: 'SYST', initialized: true, applied_sesno: 1512, file_latest_sesno: 1512, queue: [], write_state: { status: 'finished' } }, o);
const fixture = (name: string) => JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', name), 'utf8'));

describe('必备数据库此刻的状态', () => {
  it('已入库', () => {
    expect(st(lib({}), false)).toBe('ok');
  });

  it('未入库（水位 0）', () => {
    expect(st(lib({ initialized: false, applied_sesno: 0 }), false)).toBe('missing');
  });

  it('落后几个会话', () => {
    expect(projLibState(lib({ applied_sesno: 1456 }), false).text).toBe('落后 56 个会话');
  });

  it('被排除', () => {
    expect(st(lib({ excluded: true }), false)).toBe('excluded');
  });

  it('正在重新初始化', () => {
    const running = lib({ queue: [{ state: 'running', intent: 'reinitialize' }] });
    expect(st(running, false) + '|' + projLibState(running, false).text).toBe('running|正在重新初始化');
  });

  it('上次没写完', () => {
    expect(st(lib({ write_state: { status: 'writing' } }), false)).toBe('torn');
  });

  it('暂停中：人工重新初始化与首载照样走，增量等打开增量同步', () => {
    const manual = { state: 'queued', intent: 'reinitialize', reinit_trigger: 'manual', start_sesno: 1 };
    const firstLoad = { state: 'queued', intent: 'apply_window', start_sesno: 1 };
    const incr = { state: 'queued', intent: 'apply_window', start_sesno: 1457 };
    expect([st(lib({ queue: [manual] }), true), st(lib({ queue: [firstLoad] }), true), st(lib({ queue: [incr] }), true), st(lib({ queue: [incr] }), false)].join())
      .toBe('queued,queued,held,queued');
  });

  it('库里比文件新（文件回退）算异常，文件会话不知道时不算', () => {
    expect([st(lib({ applied_sesno: 1600 }), false), st(lib({ applied_sesno: 1600, file_latest_sesno: 0 }), false)].join()).toBe('anomaly,ok');
  });

  it('协议样例（暂停中）：SYST 已入库、COMM 人工重新初始化照样走、DICT 首载在跑', () => {
    const sample: ProjMeta = fixture('project-meta.json');
    expect((sample.libraries || []).map((l) => st(l, !!sample.queue_paused)).join()).toBe('ok,queued,running');
  });
});

describe('选库与属性', () => {
  it('默认选 SYST，没有就第一个没被排除的', () => {
    expect([
      projDefaultLib([{ dbnum: 8001, db_type: 'DICT' }, { dbnum: 8191, db_type: 'SYST' }]),
      projDefaultLib([{ dbnum: 8001, db_type: 'DICT', excluded: true }, { dbnum: 8002, db_type: 'DICT' }]),
      projDefaultLib([])
    ].join()).toBe('8191,8002,');
  });

  it('属性 名称、类型、父在前，其余按键名', () => {
    expect(projAttrRows({ ZED: 1, NAME: '/A', DESC: 'd', TYPE: 'USER', LIST: ['a', 'b'], OWNER: '8191_1' }).map((r) => r[0] + '=' + r[1]).join(' '))
      .toBe('NAME=/A TYPE=USER OWNER=8191_1 DESC=d LIST=a, b ZED=1');
  });
});

describe('重新初始化的确认框', () => {
  const libs = [lib({}), lib({ dbnum: 8001, db_type: 'DICT' }), lib({ dbnum: 9, db_type: 'SYST', excluded: true })];

  it('确认框 单库标题、不提暂停', () => {
    const one = projReinitText(libs, [8191], false);
    expect(one.title + '|' + one.body.includes('暂停')).toBe('重新初始化 SYST 8191？|false');
  });

  it('确认框 全部不含被排除的，暂停时说清照样执行', () => {
    const all = projReinitText(libs, null, true);
    expect(all.title + '|' + all.body.includes('库：SYST 8191、DICT 8001') + '|' + all.body.includes('人工点的重新初始化照样执行'))
      .toBe('重新初始化全部 2 个必备数据库？|true|true');
  });
});

describe('元素页与显示', () => {
  it('写入时间按本机时区显示：后端的 UTC 与 +08:00 同一刻显示相同，精确到分；解不开原样给', () => {
    expect([
      projTime('2026-11-26T05:29:20.131747800Z') === projTime('2026-11-26T13:29:20+08:00'),
      /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/.test(projTime('2026-11-26T05:29:20.131747800Z')),
      projTime('不是时间'),
      projTime(null)
    ].join('|')).toBe('true|true|不是时间|');
  });

  it('元素页说明：隐去的、截短的各一句，都没有就不写', () => {
    expect([
      projElemNoteTexts({ redacted: ['PASEXT', 'PASS'], truncated: ['UCURD'] }).join('|'),
      projElemNoteTexts({ redacted: [], truncated: [] }).length,
      projElemNoteTexts(null).length
    ].join('#')).toBe('已隐去 PASEXT、PASS（口令一类的属性不出服务器）|UCURD 的值太长，只显示开头（数组前 64 项、文字前 2000 字）#0#0');
  });

  it('元素页的查询串', () => {
    expect(projElementsPath(8191, 'USER', 'a b', 50, 0)).toBe('/v1/project/elements?dbnum=8191&noun=USER&q=a+b&start=50&limit=50');
  });

  it('读不到时的话', () => {
    expect([projUnavailableText({ state: 'backend_down' }), projUnavailableText({ state: 'error', reason: '超时' })].join('|'))
      .toBe('后端没在跑：先一键启动|读不到必备数据：超时');
  });
});
