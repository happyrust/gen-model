// nameDiffModel 的用例（增量任务页「按名称」一档，ADR-098）：哪些批次能按名称看、请求地址、手工入口怎么校验、
// 应答写成页上的字、比不出来时说什么。样例是 deploy-dash-proto 的 name-diff.json：代理发什么网页就读什么。都是新加的，没有对应的旧断言。
import fs from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  NAME_UNIT_ROWS, nameBaselineText, nameBatches, nameCategoryTone, nameCategoryWord, nameChangeBrief, nameChangeLines, nameDiffPath, nameExtras,
  nameFilterChips, nameManualQuery, namePager, nameQueryTitle, nameRefText, nameRowMatches, nameRulesText, nameSummary, nameUnavailable,
  nameUnitBaseline, nameUnitList, nameUnitRows, nameUnitText,
  type NameReport, type NameRow, type NameUnit
} from '../../src/stores/nameDiffModel';

const fx = JSON.parse(fs.readFileSync(path.join(__dirname, '..', '..', '..', 'deploy-dash-proto', 'tests', 'fixtures', 'name-diff.json'), 'utf8'));
const report: NameReport = fx.report;
const row = (name: string): NameRow => report.rows!.find((r) => r.name === name)!;
const unit = (more: Partial<NameUnit>): NameUnit => ({ refno: '1/2', noun: 'EQUI', name: '/U', category: 'unchanged', ...more });

describe('哪些批次能按名称看', () => {
  it('只留带会话区间的增量批次，顺序照原样；首次导入、整库重建、只生成模型的不要', () => {
    const got = nameBatches([
      { dbnum: 7997, ok: true, intent: '增量', start_sesno: 447, end_sesno: 448, at: '2026-11-19T15:31:00+08:00' },
      { dbnum: 8000, ok: false, intent: '补模型', end_sesno: 39, at: '2026-11-19T14:02:00+08:00' },
      { dbnum: 8001, ok: true, intent: '初始化', start_sesno: 1, end_sesno: 30 },
      { dbnum: 8002, ok: true, intent: '重新解析', start_sesno: 1, end_sesno: 12 },
      { dbnum: 8003, ok: true, intent: '增量', end_sesno: 9 },
      { dbnum: 8003, ok: true, intent: '增量', start_sesno: 1, end_sesno: 9 },
      { dbnum: 8003, ok: true, intent: '增量', start_sesno: 7, end_sesno: 6 },
      { dbnum: 8004, ok: false, intent: '增量', start_sesno: 5, end_sesno: 5 },
      null
    ]);
    expect(got.map((b) => [b.dbnum, b.from, b.to, b.ok, b.key].join(' ')).join(' / '))
      .toBe('7997 447 448 true 7997|447|448|2026-11-19T15:31:00+08:00 / 8004 5 5 false 8004|5|5|');
  });

  it('状态里没有这一格（老代理、还没读到）就是空列表', () => {
    expect([nameBatches(null).length, nameBatches(undefined).length, nameBatches({}).length].join()).toBe('0,0,0');
  });
});

describe('请求地址', () => {
  it('一批增量用 from 和 b，两个会话用 a 和 b，以上一次提资为基准只带库号', () => {
    expect([
      nameDiffPath({ kind: 'window', dbnum: 7997, from: 447, b: 448 }, '', ''),
      nameDiffPath({ kind: 'sessions', dbnum: 8000, a: 787, b: 788 }, '', ''),
      nameDiffPath({ kind: 'published', dbnum: 8000 }, '', '')
    ].join(' ')).toBe('/v1/name-diff?dbnum=7997&from=447&b=448&limit=100 /v1/name-diff?dbnum=8000&a=787&b=788&limit=100 /v1/name-diff?dbnum=8000&limit=100');
  });

  it('按类别筛带 category；点「未修改」把没换号的也要来；翻页带转义过的 cursor', () => {
    const q = { kind: 'sessions', dbnum: 8000, a: 787, b: 788 } as const;
    expect([nameDiffPath(q, 'modified', ''), nameDiffPath(q, 'unchanged', ''), nameDiffPath(q, '', 'n:/A B&c', 50)].join(' '))
      .toBe('/v1/name-diff?dbnum=8000&a=787&b=788&category=modified&limit=100 /v1/name-diff?dbnum=8000&a=787&b=788&category=unchanged&unchanged=all&limit=100 /v1/name-diff?dbnum=8000&a=787&b=788&limit=50&cursor=n%3A%2FA%20B%26c');
  });
});

describe('手工入口', () => {
  it('三个框都填是两个会话比；只填库号是以上一次提资为基准；前后的空白不算', () => {
    expect(JSON.stringify([nameManualQuery(' 8000 ', '787', ' 788').query, nameManualQuery('8000', '', '  ').query]))
      .toBe('[{"kind":"sessions","dbnum":8000,"a":787,"b":788},{"kind":"published","dbnum":8000}]');
  });

  it('填得不对不发请求，说错在哪', () => {
    const errs = [['', '1', '2'], ['x', '', ''], ['0', '', ''], ['8000', '787', ''], ['8000', '', '788'], ['8000', '7.5', '9'], ['8000', '788', '788'], ['8000', '789', '788']]
      .map(([d, a, b]) => { const m = nameManualQuery(d, a, b); return m.query ? 'ok' : m.error; });
    expect(errs.join(' | ')).toBe('先填库号 | 库号要填正整数 | 库号要填正整数 | 两个会话要么都填，要么都不填 | 两个会话要么都填，要么都不填 | 会话号要填正整数 | 基准会话要早于目标会话 | 基准会话要早于目标会话');
  });
});

describe('标题、摘要、基准', () => {
  it('标题写比的是什么', () => {
    expect([
      nameQueryTitle(null), nameQueryTitle({ kind: 'window', dbnum: 7997, from: 447, b: 448 }),
      nameQueryTitle({ kind: 'sessions', dbnum: 8000, a: 787, b: 788 }), nameQueryTitle({ kind: 'published', dbnum: 8000 })
    ].join(' | ')).toBe('按名称对比 | 库 7997 · 批次 447 → 448 | 库 8000 · 会话 787 → 788 | 库 8000 · 以上一次提资为基准');
  });

  it('摘要写各类行数、换号数、用时；以上一次提资为基准时多一个从未提资', () => {
    const published: NameReport = { ...report, baseline: 'published', a: null, counts: { ...report.counts, never_published: 3 }, elapsed_ms: 83000 };
    expect([nameSummary(report), nameSummary(published), nameSummary(null)].join(' | '))
      .toBe('新增 1 · 删除 1 · 修改 1 · 未修改 2 · 换号 2 · 用时 0.8 s | 新增 1 · 删除 1 · 修改 1 · 未修改 2 · 换号 2 · 从未提资 3 · 用时 1 分 23 秒 | ');
  });

  it('两个会话比写基准和目标会话（一批增量的基准是后端解出来的）', () => {
    expect(nameBaselineText(report)).toBe('基准会话 787，目标会话 788');
  });

  it('以上一次提资为基准写目标会话、各种基准来源各几个单元、分几组对比', () => {
    const published: NameReport = {
      ...report, baseline: 'published', a: null, stats: { baseline_groups: 2 },
      units: [
        unit({ baseline_sesno: 700, baseline_source: 'published_sesno' }), unit({ baseline_sesno: 700, baseline_source: 'published_sesno' }),
        unit({ baseline_sesno: 650, baseline_source: 'fingerprint_sesno' }), unit({ baseline_sesno: 650, baseline_source: 'superseded_record' }),
        unit({ baseline_problem: 'no_baseline' }), unit({ baseline_problem: 'baseline_not_on_chain' }), unit({ category: 'added', never_published: true })
      ]
    };
    expect(nameBaselineText(published)).toBe(
      '目标会话 788（这个库现在入库到的会话）；各单元的基准：提资时记的会话 2 个 · 指纹里的会话 1 个 · 接替旧单元 1 个 · 没有基准 1 个 · 基准会话不在会话链上 1 个 · 从未提资 1 个；分 2 组对比'
    );
  });
});

describe('按类别筛的片', () => {
  it('「变化及换号」不写行数，其余写这一类的行数；没有结果时都不写', () => {
    const text = (r: NameReport | null) => nameFilterChips(r).map((c) => `${c.filter || 'all'}:${c.label}${c.rows == null ? '' : ' ' + c.rows}`).join(' ');
    expect([text(report), text(null)].join(' | '))
      .toBe('all:变化及换号 added:新增 1 deleted:删除 1 modified:修改 1 unchanged:未修改 2 | all:变化及换号 added:新增 deleted:删除 modified:修改 unchanged:未修改');
  });

  it('类别的叫法和颜色：新增绿、删除红、修改黄、未修改不着色', () => {
    expect(['added', 'deleted', 'modified', 'unchanged', 'x'].map((c) => nameCategoryWord(c) + ':' + nameCategoryTone(c)).join(' '))
      .toBe('新增:ok 删除:bad 修改:warn 未修改: x:');
  });
});

describe('元素行', () => {
  it('参考号：换了号写旧的到新的，没换写现在的，删除的写旧的', () => {
    expect([
      nameRefText(row('/AIOS-SUITE-BOX-A1')), nameRefText(row('/AIOS-SUITE-EQ-B')),
      nameRefText({ old_refno: '1/2', new_refno: null }), nameRefText({ old_refno: null, new_refno: '1/3' }), nameRefText({})
    ].join(' | ')).toBe('24384/26570 → 24384/26620 | 24384/26580 | 1/2 | 1/3 | —');
  });

  it('所属单元：写单元的名称，自己就是单元的标出来；不在单元里、单元没有名字各有一句', () => {
    const t = (r: NameRow) => { const u = nameUnitText(r); return u.text + (u.own ? '(自己)' : ''); };
    expect([
      t(row('/AIOS-SUITE-BOX-A1')), t(row('/AIOS-SUITE-BRAN-S')),
      t({ ...row('/AIOS-SUITE-BOX-A1'), unit: null, unit_scope: 'no_unit' }), t({ ...row('/AIOS-SUITE-BOX-A1'), unit: null, unit_scope: 'unit_unnamed' }),
      t({ ...row('/AIOS-SUITE-BOX-A1'), unit: null })
    ].join(' | ')).toBe('/AIOS-SUITE-EQ-A | /AIOS-SUITE-BRAN-S(自己) | 不在单元里 | 所在单元没有名字 | —');
  });

  it('变化：改名、同名不同类型、从未提资排在前面，后面是后端给的摘要', () => {
    const many: NameRow = {
      ...row('/AIOS-SUITE-BOX-A1'), renamed_from: '/OLD', noun_changed: true, never_published: true,
      changes: [{ kind: 'attr', text: 'XLEN 从 2000 改成 2500' }, { kind: 'member', text: '第 2 个成员换了' }, { kind: 'attr' }]
    };
    expect([nameChangeLines(row('/AIOS-SUITE-EQ-B')).join('；'), nameChangeLines(many).join('；'), nameChangeLines(row('/AIOS-SUITE-BRAN-S')).length].join(' | '))
      .toBe('改名为 /AIOS-SUITE-EQ-B-RENAMED | 由 /OLD 改名而来；同名不同类型：不配对，旧的算删除、新的算新增；从未提资；XLEN 从 2000 改成 2500；第 2 个成员换了 | 0');
  });

  it('「变化」那一格先写前三条，多出来的写等几条；后端截过的条数后面带加号', () => {
    const texts = ['一', '二', '三', '四'].map((text) => ({ kind: 'attr', text }));
    const base = row('/AIOS-SUITE-BOX-A1');
    expect([
      nameChangeBrief(base), nameChangeBrief(row('/AIOS-SUITE-BRAN-S')), nameChangeBrief({ ...base, changes: texts }),
      nameChangeBrief({ ...base, changes: texts.slice(0, 2), changes_truncated: true })
    ].join(' | ')).toBe('XLEN 从 2000 改成 2500 |  | 一；二；三 等 4 条 | 一；二 等 2+ 条');
  });
});

describe('交付单元', () => {
  it('基准那一格：会话号和来源；基准有问题写问题；从未提资；两个会话比时是空的', () => {
    expect([
      nameUnitBaseline(unit({ baseline_sesno: 700, baseline_source: 'published_sesno' })), nameUnitBaseline(unit({ baseline_sesno: 650, baseline_source: 'fingerprint_sesno' })),
      nameUnitBaseline(unit({ baseline_sesno: 650, baseline_source: 'superseded_record' })), nameUnitBaseline(unit({ baseline_problem: 'no_baseline' })),
      nameUnitBaseline(unit({ baseline_sesno: 900, baseline_problem: 'baseline_not_on_chain' })), nameUnitBaseline(unit({ never_published: true })), nameUnitBaseline(unit({}))
    ].join(' | ')).toBe('会话 700（提资时记的） | 会话 650（指纹里的） | 会话 650（接替旧单元） | 没有基准 | 基准会话不在会话链上 | 从未提资 | ');
  });

  it('属于它的行只写不是 0 的类别', () => {
    expect([nameUnitRows(report.units![1]), nameUnitRows(unit({})), nameUnitRows(unit({ row_counts: { added: 2, deleted: 1, modified: 0, unchanged: 0 } }))].join(' | '))
      .toBe('修改 1 · 未修改 1 |  | 新增 2 · 删除 1');
  });

  it('有变化的、换了号的、基准有问题的排在前面，各自保持原来的顺序；最多画 200 行', () => {
    const units = [unit({ name: '/A' }), unit({ name: '/B', category: 'modified' }), unit({ name: '/C' }), unit({ name: '/D', renumbered: true }), unit({ name: '/E', baseline_problem: 'no_baseline' })];
    const small = nameUnitList({ ...report, units });
    const many = nameUnitList({ ...report, units: Array.from({ length: NAME_UNIT_ROWS + 30 }, (_, i) => unit({ name: '/U' + i, category: i === NAME_UNIT_ROWS + 20 ? 'deleted' : 'unchanged' })) });
    expect([small.total, small.notable, small.shown.map((u) => u.name).join(''), many.total, many.notable, many.shown.length, many.shown[0].name, nameUnitList(null).total].join(' | '))
      .toBe('5 | 3 | /B/D/E/A/C | 230 | 1 | 200 | /U220 | 0');
  });
});

describe('表下面折叠的几样', () => {
  it('重名、别的库里的同名、被跳过的数量、告警', () => {
    const got = nameExtras({
      ...report,
      duplicates: [{ name: '/DUP', side: 'base', refnos: ['1/2', '1/3'] }, { name: '/DUP2', side: 'target', refnos: ['1/4', '1/5'] }],
      same_name_elsewhere: [{ name: '/EQ-NEW', dbnum: 7999, refno: '9/9' }],
      warnings: ['找引用方没做完，改成每个名称都比']
    });
    expect([got.summary, got.duplicates.join('；'), got.elsewhere.join('；'), got.skipped, got.warnings.join('；')].join(' | ')).toBe(
      '重名 2 · 别的库里同名 1 · 告警 1 | /DUP（基准一侧：1/2、1/3）；/DUP2（目标一侧：1/4、1/5） | /EQ-NEW：库 7999 的 9/9 | '
      + '没有名字的元素 1203 个 · 自动命名的元素 35 个 · 没有真实名字的单元 120 个 | 找引用方没做完，改成每个名称都比'
    );
  });

  it('样例里没有重名和告警：都是 0，跳过的数量照写', () => {
    const got = nameExtras(report);
    expect([got.summary, got.duplicates.length, got.warnings.length, nameExtras(null).skipped].join(' | '))
      .toBe('重名 0 · 别的库里同名 0 · 告警 0 | 0 | 0 | 没有名字的元素 0 个 · 自动命名的元素 0 个 · 没有真实名字的单元 0 个');
  });
});

describe('翻页', () => {
  it('只有一页不画；还有下一页时能往后翻；翻到后面能往回翻，最后一页写明', () => {
    const more: NameReport = { ...report, truncated: true, next_cursor: 'c1' };
    const text = (p: ReturnType<typeof namePager>) => (p ? `${p.text} ${p.prevOff ? '-' : '上'}${p.nextOff ? '-' : '下'}` : '无');
    expect([text(namePager(0, 4, report)), text(namePager(0, 100, more)), text(namePager(1, 100, more)), text(namePager(2, 37, report)), text(namePager(0, 0, null))].join(' | '))
      .toBe('无 | 第 1 页 · 本页 100 行 -下 | 第 2 页 · 本页 100 行 上下 | 第 3 页 · 本页 37 行 · 最后一页 上- | 无');
  });
});

describe('比不出来时说什么', () => {
  const text = (res: Parameters<typeof nameUnavailable>[0]) => { const n = nameUnavailable(res); return `${n.text}[${n.tone}${n.retry ? ',重试' : ''}]`; };

  it('后端没有这条接口不算出错：一句平常的话，不给重试', () => {
    expect(text({ state: 'backend_too_old', reason: '后端没有 /api/v1/name-diff' })).toBe('这个后端还不支持按名称对比：升级后端以后再看[]');
  });

  it('后端没在跑是提醒，给重试；代理给了原因就用它的', () => {
    expect([text({ state: 'backend_down' }), text({ state: 'backend_down', reason: '后端正在重启' })].join(' | ')).toBe('后端没在跑：先一键启动[warn,重试] | 后端正在重启[warn,重试]');
  });

  it('后端说这两个会话比不了（没有基准、会话不在链上、库还没入库）：提醒，不给重试', () => {
    expect([
      text({ state: 'error', code: 'INVALID_VERSION_PAIR', reason: '窗口从会话链的第一个会话开始，前面没有可比的基准' }),
      text({ state: 'error', code: 'SESSION_NOT_FOUND' }), text({ state: 'error', code: 'DB_NOT_INGESTED', reason: '这个库还没有入库' })
    ].join(' | ')).toBe('窗口从会话链的第一个会话开始，前面没有可比的基准[warn] | 这两个会话比不了[warn] | 这个库还没有入库[warn]');
  });

  it('其余的算出错：带上原因，给重试；答复是空的也一样', () => {
    expect([text({ state: 'error', code: 'COMPUTATION_TIMEOUT', reason: '超过 300 秒' }), text({ state: 'error' }), text(null), text({ state: 'not_provided' })].join(' | '))
      .toBe('比不出来：超过 300 秒[bad,重试] | 比不出来[bad,重试] | 比不出来[bad,重试] | 这套部署不提供按名称对比[]');
  });
});

describe('规则口径与本地关键字筛选', () => {
  it('规则口径：manifest 带仓名与短提交号，manifest 无清单，stamps_only，缺失返回空', () => {
    const withManifest: NameReport = {
      ...report,
      rules: {
        pure_metadata: 'manifest',
        read_manifest: { repo: 'happyrust/rs-server', commit: 'bea9fdd7a5bfc34ce03e90237590a010469f29dc', path: 'data/datacenter_read_set.json' }
      }
    };
    const manifestBare: NameReport = { ...report, rules: { pure_metadata: 'manifest', read_manifest: null } };
    const noRules: NameReport = { ...report, rules: null };
    expect([nameRulesText(withManifest), nameRulesText(manifestBare), nameRulesText(report), nameRulesText(noRules), nameRulesText(null)].join(' | '))
      .toBe('规则：按提资读取清单跳过纯元数据（happyrust/rs-server@bea9fdd7a5bf） | 规则：按提资读取清单跳过纯元数据 | 规则：仅跳过时间戳与维护字段（未启用提资读取清单） |  | ');
  });

  it('本地筛选：按名称、类型、参考号、所属单元、变化关键字匹配（忽略大小写）和仅换号', () => {
    const box = row('/AIOS-SUITE-BOX-A1');
    const eq = row('/AIOS-SUITE-EQ-B');
    expect([
      nameRowMatches(box, 'box-a1', false),
      nameRowMatches(box, 'XLEN 从 2000', false),
      nameRowMatches(box, '24384/26620', false),
      nameRowMatches(box, '/AIOS-SUITE-EQ-A', false),
      nameRowMatches(eq, 'xlen', false),
      nameRowMatches(box, '', true),
      nameRowMatches(eq, '', true)
    ].join(',')).toBe('true,true,true,true,false,true,false');
  });
});
