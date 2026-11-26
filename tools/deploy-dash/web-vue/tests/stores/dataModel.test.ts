// 数据管理页（ADR-109）的纯函数：stores/dataModel.ts。
// 写法的期望值和代理那边（deploy-agent/src/surreal_cbor.rs 的单测）一致，那边实测过库能读回。
import { describe, expect, it } from 'vitest';
import {
  NotWritable, cellText, columnsOf, createStatement, deleteStatement, groupTables, isWriteStatement, leadWord, nextSort, offsetOf, objectOf,
  pushHistory, recordContent, recordIdOf, sameRecord, selectsWithoutLimit, splitStatements, stringLiteral, surql, tableIdent, toCsv, toPlain,
  updateStatement
} from '../../src/stores/dataModel';

const rec = (q: string) => ({ $surreal: 'record', q, v: q });
const dt = (v: string) => ({ $surreal: 'datetime', q: `d"${v}"`, v });
const row = {
  id: rec('pe:13292_1'),
  name: '/1RX-RM01',
  owner: rec('pe:13292_0'),
  modified: dt('2026-11-26T06:17:13.500Z'),
  weight: { $surreal: 'decimal', q: '12.50dec', v: '12.50' },
  scale: { $surreal: 'float', q: '1f', v: 1 },
  ratio: 0.25,
  tags: ['pipe', '中文'],
  gone: { $surreal: 'none', q: 'NONE', v: null }
};

describe('SurrealQL 写法', () => {
  it('字符串用双引号和 JSON 那一套转义，中文和表情原样', () => {
    expect(stringLiteral('a"b\\c\nd\te\u0001f/g中文😀')).toBe('"a\\"b\\\\c\\nd\\te\\u0001f/g中文😀"');
  });

  it('特殊值用代理给的写法，普通值自己写，键不是标识符就加引号', () => {
    expect(surql(row)).toBe(
      '{ id: pe:13292_1, name: "/1RX-RM01", owner: pe:13292_0, modified: d"2026-11-26T06:17:13.500Z", weight: 12.50dec, scale: 1f, ratio: 0.25, tags: ["pipe", "中文"], gone: NONE }'
    );
    expect(surql({ 'a b': 1, true: 2, _ok: 3, '9x': null, '': [] })).toBe('{ "a b": 1, "true": 2, _ok: 3, "9x": NULL, "": [] }');
    expect(surql({})).toBe('{}');
  });

  it('包了一层的对象（用户数据里本身就有 $surreal 键）还原成对象', () => {
    const wrapped = { $surreal: 'object', o: { $surreal: 2, 'a b': 1 } };
    expect(surql(wrapped)).toBe('{ "$surreal": 2, "a b": 1 }');
    expect(toPlain(wrapped)).toEqual({ $surreal: 2, 'a b': 1 });
    expect(objectOf(wrapped)).toEqual({ $surreal: 2, 'a b': 1 });
  });

  it('写不回去的值抛 NotWritable；只显示时写成给人看的文字', () => {
    const odd = { x: { $surreal: 'unknown', v: 'NaN' } };
    expect(() => surql(odd)).toThrow(NotWritable);
    expect(surql(odd, { lenient: true })).toBe('{ x: ‹NaN› }');
    expect(() => recordContent({ id: rec('pe:1'), odd: { $surreal: 'unknown', v: '标签 49 的值' } })).toThrow(/写不回去/);
  });

  it('分行时短的仍在一行，长的每项一行、两格缩进', () => {
    expect(surql({ a: 1 }, { pretty: true })).toBe('{ a: 1 }');
    const long = surql(row, { pretty: true });
    expect(long.split('\n')[0]).toBe('{');
    expect(long).toContain('\n  owner: pe:13292_0,\n');
    expect(long.endsWith('\n}')).toBe(true);
  });

  it('表名不是简单标识符就用 ⟨…⟩，里面的 ⟩ 和 \\ 转义', () => {
    expect([tableIdent('pe'), tableIdent('odd table'), tableIdent('中'), tableIdent('a⟩b\\c')]).toEqual(['pe', '⟨odd table⟩', '⟨中⟩', '⟨a\\⟩b\\\\c⟩']);
  });
});

describe('显示', () => {
  it('格子：记录、时间、小数、字节、对象、数组各有各的短写法', () => {
    expect(cellText(rec('pe:1'))).toBe('pe:1');
    expect(cellText(dt('2026-11-26T06:17:13.500Z'))).toBe('2026-11-26T06:17:13.500Z');
    expect(cellText(row.weight)).toBe('12.50dec');
    expect(cellText(row.scale)).toBe('1f');
    expect(cellText({ $surreal: 'bytes', q: 'x', v: [0, 1, 2] })).toBe('字节 ×3');
    expect(cellText(row.tags)).toBe('[2 项]');
    expect(cellText({ a: 1, b: 2 })).toBe('{2 个字段}');
    expect(cellText(null)).toBe('NULL');
    expect(cellText(undefined)).toBe('');
    expect(cellText('一\n行')).toBe('一 行');
    expect(cellText('x'.repeat(200)).length).toBe(80);
    expect(cellText({ $surreal: 'unknown', v: 'NaN' })).toBe('‹NaN›');
  });

  it('JSON 看法把特殊值换成 SurrealDB 的 JSON 写法', () => {
    expect(toPlain(row)).toEqual({
      id: 'pe:13292_1', name: '/1RX-RM01', owner: 'pe:13292_0', modified: '2026-11-26T06:17:13.500Z', weight: '12.50', scale: 1, ratio: 0.25,
      tags: ['pipe', '中文'], gone: null
    });
    expect(recordIdOf(row.owner)).toBe('pe:13292_0');
    expect(recordIdOf('pe:13292_0')).toBe(null);
  });

  it('列：id、in、out 在前，字段定义和这一页的键合起来按名字排', () => {
    expect(columnsOf([{ out: 1, b: 1, id: 1 }, { A: 1, in: 2 }], ['dbnum', 'tags[*]', 'a.b'])).toEqual(['id', 'in', 'out', 'A', 'b', 'dbnum']);
    expect(columnsOf([1, 'x'])).toEqual([]);
  });

  it('列头点击循环：升序 → 降序 → 不排；换一列从升序开始', () => {
    const a = nextSort(null, 'name');
    expect(a).toEqual({ col: 'name', dir: 'asc' });
    const b = nextSort(a, 'name');
    expect(b).toEqual({ col: 'name', dir: 'desc' });
    expect(nextSort(b, 'name')).toBe(null);
    expect(nextSort(b, 'noun')).toEqual({ col: 'noun', dir: 'asc' });
  });

  it('表清单分组：置顶在前，再是普通表、关系表、视图；搜索不分大小写', () => {
    const t = (name: string, kind: string) => ({ name, kind, define: '' });
    const tables = [t('pe', 'normal'), t('pe_owner', 'relation'), t('pe_stats', 'view'), t('USER', 'normal'), t('odd', 'something_new')];
    const groups = groupTables(tables, '', ['USER']);
    expect(groups.map((g) => [g.key, g.rows.map((r) => r.name).join(',')])).toEqual([['pinned', 'USER'], ['normal', 'pe,odd'], ['relation', 'pe_owner'], ['view', 'pe_stats']]);
    expect(groupTables(tables, 'PE_', []).flatMap((g) => g.rows.map((r) => r.name))).toEqual(['pe_owner', 'pe_stats']);
  });
});

describe('语句', () => {
  it('按分号切，字符串、⟨…⟩、括号、注释里的分号不算，空语句和只有注释的不要', () => {
    const sql = 'RETURN "a;b";\n  -- 注释;不算\nSELECT * FROM pe:⟨a;b⟩ WHERE x = { a: ";" };;\n/* ; */ ;\nRETURN 1';
    const parts = splitStatements(sql);
    expect(parts.map((p) => p.text)).toEqual(['RETURN "a;b"', '-- 注释;不算\nSELECT * FROM pe:⟨a;b⟩ WHERE x = { a: ";" }', 'RETURN 1']);
    expect(parts[0].start).toBe(0);
    expect(sql.slice(parts[2].start, parts[2].start + 8)).toBe('RETURN 1');
  });

  it('开头词和写语句：跳过注释和括号', () => {
    expect(leadWord('-- x\n (select * from pe)')).toBe('SELECT');
    expect(['DELETE pe:1', 'update pe:1 set a = 1', 'DEFINE TABLE x', 'RELATE a->b->c'].every(isWriteStatement)).toBe(true);
    expect(['SELECT * FROM pe', 'INFO FOR DB', 'RETURN 1', 'LET $x = 1'].some(isWriteStatement)).toBe(false);
  });

  it('只读时没有 LIMIT 的 SELECT 要问一句；取一条、数总数、字符串里的 LIMIT 不算', () => {
    const sql = [
      'SELECT * FROM pe',
      'SELECT * FROM pe LIMIT 10',
      'SELECT * FROM ONLY pe:1',
      'SELECT * FROM pe:13292_0',
      'SELECT count() FROM pe GROUP ALL',
      "SELECT * FROM pe WHERE name = 'LIMIT 5'",
      'INFO FOR DB'
    ].join(';\n');
    expect(selectsWithoutLimit(sql)).toEqual(['SELECT * FROM pe', "SELECT * FROM pe WHERE name = 'LIMIT 5'"]);
  });

  it('行列换成位置，超出就落在最近的合法位置', () => {
    const text = 'RETURN 1;\nSELEC nope;';
    expect(offsetOf(text, 2, 1)).toBe(10);
    expect(text.slice(offsetOf(text, 2, 1), offsetOf(text, 2, 6))).toBe('SELEC');
    expect(offsetOf(text, 1, 99)).toBe(9);
    expect(offsetOf(text, 9, 1)).toBe(text.length);
  });

  it('编辑、新建、删除生成的语句', () => {
    const content = recordContent(row);
    expect(content).not.toContain('pe:13292_1');
    expect(content).toContain('owner: pe:13292_0');
    expect(updateStatement('pe:13292_1', content + '\n')).toBe(`UPDATE pe:13292_1 CONTENT ${content};`);
    expect(createStatement('odd table', '{ v: 1.5dec }')).toBe('CREATE ⟨odd table⟩ CONTENT { v: 1.5dec };');
    expect(deleteStatement(['pe:1', 'pe:⟨123⟩'])).toBe('DELETE pe:1, pe:⟨123⟩;');
  });

  it('同一条记录两次读到：键的先后不算，值变了就是变了', () => {
    expect(sameRecord({ a: 1, b: rec('pe:1') }, { b: rec('pe:1'), a: 1 })).toBe(true);
    expect(sameRecord({ a: 1 }, { a: 2 })).toBe(false);
  });
});

describe('历史与导出', () => {
  it('历史：同样的挪到最前，最多留 50 条，空的不记', () => {
    let list = pushHistory([], 'SELECT 1', 1);
    list = pushHistory(list, 'SELECT 2', 2);
    list = pushHistory(list, '  SELECT 1  ', 3);
    expect(list.map((h) => h.sql + '@' + h.at)).toEqual(['SELECT 1@3', 'SELECT 2@2']);
    expect(pushHistory(list, '   ', 4)).toBe(list);
    for (let i = 0; i < 60; i++) list = pushHistory(list, 'Q' + i, i);
    expect(list.length).toBe(50);
    expect(list[0].sql).toBe('Q59');
  });

  it('CSV：带 BOM，特殊值按 JSON 写法，含逗号引号换行的加引号', () => {
    const csv = toCsv([row, { id: rec('pe:2'), name: 'a,"b"\nc' }], ['id', 'name', 'tags', 'modified']);
    const lines = csv.split('\r\n');
    expect(lines[0]).toBe('\uFEFFid,name,tags,modified');
    expect(lines[1]).toBe('pe:13292_1,/1RX-RM01,"[""pipe"",""中文""]",2026-11-26T06:17:13.500Z');
    expect(lines[2], '格子里的换行在引号里，缺的列是空格').toBe('pe:2,"a,""b""\nc",,');
    expect(csv.endsWith('\r\n')).toBe(true);
  });
});
