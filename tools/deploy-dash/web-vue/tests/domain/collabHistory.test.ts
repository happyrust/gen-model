// 成员同步记录和组上操作逐个结果的纯函数（src/domain/collabHistory.ts，手写，不在照搬的分片里）。
import { describe, expect, it } from 'vitest';
import { collabMemberKey } from '../../src/domain/collabPlan.js';
import { eventsMissing, eventsPath, historyRows, inboxPath, mergeAfter, opOutcome, relayWordAt } from '../../src/domain/collabHistory';

const at = (y: number, mo: number, d: number, h: number, mi: number, s = 0) => new Date(y, mo - 1, d, h, mi, s).toISOString();

describe('同步记录', () => {
  it('请求路径：按事件类、库号、对端筛，往前翻带 before，追新带 after', () => {
    expect(eventsPath({ group: 'all', dbnum: '', peer: '' }, {})).toBe('/v1/collab/events?limit=100');
    expect(eventsPath({ group: 'fail', dbnum: '7001', peer: 'site-a' }, { before: 40 })).toBe('/v1/collab/events?limit=100&kind=attempt_failed%2Cdead%2Csettle_failed&dbnum=7001&peer=site-a&before=40');
    expect(eventsPath({ group: 'landed', dbnum: '', peer: '' }, { after: 57 })).toBe('/v1/collab/events?limit=100&kind=landed%2Cskipped%2Csuperseded&after=57');
    expect(inboxPath('dead')).toBe('/v1/collab/inbox?limit=200&state=dead');
    expect(inboxPath('')).toBe('/v1/collab/inbox?limit=200');
  });
  it('每条事件写成人看的一行：时间带日期，事件类是中文，库号、会话号、第几次、说明和详情', () => {
    const rows = historyRows([
      { id: 42, ts: at(2026, 12, 5, 1, 2, 3), kind: 'attempt_failed', direction: 'in', peer: 'site-a', dbnum: 7001, file_name: 'scb7001_0001', sesno: 12, attempt: 3, outcome: 'retry', message: '下载失败，30 秒后重试', detail: 'clone_failed: HTTP 403' },
      { id: 43, ts: at(2026, 12, 5, 1, 5), kind: 'published', direction: 'out', peer: null, dbnum: null, file_name: 'scb7997_0001', sesno: null, attempt: null, outcome: 'ok', message: '已广播', detail: null },
      { id: 44, ts: 'x', kind: 'brand_new', direction: 'local', message: '' }
    ]);
    expect(rows.map((r) => [r.clock, r.word.text, r.word.cls, r.peer, r.db, r.ses, r.attempt, r.message, r.detail].join('|'))).toEqual([
      '12-05 01:02:03|下载失败，等重试|warn|site-a|库 7001|会话 12|第 3 次|下载失败，30 秒后重试|clone_failed: HTTP 403',
      '12-05 01:05:00|已发布|ok|—|scb7997_0001|||已广播|',
      '—|brand_new|off|—|||||'
    ]);
  });
  it('追新：新来的按旧到新给，插到最前面，已经有的不重复', () => {
    const list = [{ id: 5 }, { id: 4 }];
    expect(mergeAfter(list, [{ id: 5 }, { id: 6 }, { id: 7 }]).map((e) => e.id)).toEqual([7, 6, 5, 4]);
  });
  it('后端没有这个接口（404 或 not_found）才算老版本；别的错误照常报', () => {
    expect(eventsMissing({ status: 404, code: 'not_found' })).toBe(true);
    expect(eventsMissing({ status: 400, code: 'not_found' })).toBe(true);
    expect(eventsMissing({ status: 501, code: 'collab_unsupported' })).toBe(true);
    expect(eventsMissing({ status: 400, code: 'collab_unsupported' })).toBe(true);
    expect(eventsMissing({ status: 502, code: 'backend_down' })).toBe(false);
    expect(historyRows([{ id: 1, ts: '', kind: 'settle_failed' }])[0].word).toEqual({ cls: 'bad', text: '收尾没写成，成了死信（可重试）' });
    expect(eventsMissing(null)).toBe(false);
  });
});

describe('中继停了从什么时候起', () => {
  it('人停的写上停的时间；没有时间或不是停着的照旧', () => {
    expect(relayWordAt({ configured: true, active: false, intent: 'stopped', intent_changed_at: at(2026, 12, 5, 1, 2) })).toEqual({ cls: 'off', text: '已停止（12-05 01:02 起）' });
    expect(relayWordAt({ configured: true, active: false, intent: 'stopped' }).text).toBe('已停止');
    expect(relayWordAt({ configured: true, active: true, intent: 'active', intent_changed_at: at(2026, 12, 5, 1, 2) }).text).toBe('在跑');
  });
});

describe('组上操作逐个成员的结果', () => {
  const A = { origin: 'http://a', site: 'A', location: 'site-a' };
  const B = { origin: 'http://b', site: 'B', location: 'site-b' };
  const plan = { members: [A, B] };
  const kA = collabMemberKey(A);
  const kB = collabMemberKey(B);
  it('只列这次有步骤的成员；没做成的写失败的那一步和原因，记下来给重试', () => {
    const steps = [{ phase: 'member', op: 'push', member: kA }, { phase: 'member', op: 'push', member: kB }];
    const result = { ok: false, steps: [{ op: 'push', member: kA, ok: true }], members: { [kA]: { ok: true, failedOp: '', message: '' }, [kB]: { ok: false, failedOp: 'push', message: '服务器返回 HTTP 502' } } };
    const out = opOutcome('推送', result, plan, steps);
    expect(out.title).toBe('推送');
    expect(out.failed).toEqual([kB]);
    expect(out.rows.map((r) => [r.name, r.word, r.cls, r.step, r.message].join('|'))).toEqual(['site-a|完成|ok|推送|', 'site-b|失败|bad|推送|服务器返回 HTTP 502']);
    expect(opOutcome('推送', result, plan, [steps[1]]).rows.map((r) => r.name)).toEqual(['site-b']);
  });
});
