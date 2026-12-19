// 成员的同步记录（中继事件，GET /v1/collab/events，能力 collab.events.v1）、中继停了从什么时候起、组上操作逐个成员的结果。
// 手写的纯函数，不在照搬的旧分片里（旧页面没有这些）。
import { collabMemberKey, collabOpLabel, collabRelayWord } from './collabPlan.js';
import { parseTs } from './core.js';

type Loose = any;
export interface Word { cls: string; text: string }

export const EVENTS_CAP = 'collab.events.v1';
export const HISTORY_LIMIT = 100;

/** 事件类分组：页面上的筛选按钮。kinds 为空就是不筛 */
export const HISTORY_GROUPS: { key: string; label: string; kinds: string }[] = [
  { key: 'all', label: '全部', kinds: '' },
  { key: 'fail', label: '失败/死信', kinds: 'attempt_failed,dead,settle_failed' },
  { key: 'landed', label: '落地', kinds: 'landed,skipped,superseded' }

];

/** 收件箱按状态筛（后端 /inbox?state= 认的几种） */
export const INBOX_STATES: { key: string; label: string }[] = [
  { key: '', label: '全部' }, { key: 'dead', label: '死信' }, { key: 'pending', label: '待处理' }, { key: 'running', label: '传输中' }, { key: 'done', label: '已完成' }, { key: 'settlement_pending', label: '待结算' }, { key: 'quarantined', label: '已隔离' }
];

const KIND_WORD: Record<string, Word> = {
  quarantined: { cls: 'bad', text: '已隔离，等待核对' },
  settlement_pending: { cls: 'warn', text: '正在核对换入文件' },
  enqueued: { cls: 'off', text: '收到，排队下载' },
  attempt_failed: { cls: 'warn', text: '下载失败，等重试' },
  dead: { cls: 'bad', text: '成了死信' },
  landed: { cls: 'ok', text: '已落盘' },
  skipped: { cls: 'off', text: '跳过' },
  superseded: { cls: 'off', text: '被更新的会话取代' },
  retried: { cls: 'warn', text: '重新排队' },
  token_refreshed: { cls: 'off', text: '换了新的下载地址' },
  settle_failed: { cls: 'bad', text: '收尾没写成，成了死信（可重试）' },
  rejected: { cls: 'warn', text: '拒收' },
  publish_failed: { cls: 'bad', text: '发布失败' },
  published: { cls: 'ok', text: '已发布' },
  publish_skipped: { cls: 'off', text: '没有发布' },
  foreign_edit: { cls: 'warn', text: '本站改过的外库副本被覆盖' }
};

const pad2 = (n: number): string => (n < 10 ? '0' : '') + n;
/** 月-日 时:分（:秒）：同步记录跨好几天，只写时刻分不清是哪天 */
function stamp(s: string, sec: boolean): string {
  const t = parseTs(s);
  if (isNaN(t)) return '';
  const d = new Date(t);
  return pad2(d.getMonth() + 1) + '-' + pad2(d.getDate()) + ' ' + pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + (sec ? ':' + pad2(d.getSeconds()) : '');
}

export interface HistoryFilter { group: string; dbnum: string; peer: string }

export function eventsPath(f: HistoryFilter, page: { before?: number; after?: number }, limit = HISTORY_LIMIT): string {
  const q = ['limit=' + limit];
  const g = HISTORY_GROUPS.find((x) => x.key === f.group);
  if (g && g.kinds) q.push('kind=' + encodeURIComponent(g.kinds));
  if (f.dbnum) q.push('dbnum=' + encodeURIComponent(f.dbnum));
  if (f.peer) q.push('peer=' + encodeURIComponent(f.peer));
  if (page.before != null) q.push('before=' + page.before);
  if (page.after != null) q.push('after=' + page.after);
  return '/v1/collab/events?' + q.join('&');
}

export function inboxPath(state: string): string {
  return '/v1/collab/inbox?limit=200' + (state ? '&state=' + encodeURIComponent(state) : '');
}

export function historyRows(events: Loose[]): Loose[] {
  return (events || []).map((e: Loose) => ({
    id: e.id,
    clock: stamp(e.ts, true) || '—',
    word: KIND_WORD[e.kind] || { cls: 'off', text: String(e.kind || '未知') },
    peer: e.peer || '—',
    db: e.dbnum != null ? '库 ' + e.dbnum : (e.file_name || ''),
    ses: e.sesno != null ? '会话 ' + e.sesno : '',
    attempt: e.attempt != null ? '第 ' + e.attempt + ' 次' : '',
    message: e.message || '',
    detail: e.detail || ''
  }));
}

/** 追新：list 是新到旧，newer 是 after= 拿回来的（旧到新） */
export function mergeAfter(list: Loose[], newer: Loose[]): Loose[] {
  const have = new Set(list.map((e) => e.id));
  return (newer || []).filter((e) => !have.has(e.id)).reverse().concat(list);
}

/** 这个成员还没有同步记录：老代理回 404 / not_found；新代理转到老后端时回 501 / collab_unsupported */
export function eventsMissing(err: Loose): boolean {
  return !!err && (err.status === 404 || err.code === 'not_found' || err.status === 501 || err.code === 'collab_unsupported');
}

/** 中继的状态词；人停的写上从什么时候停的（代理报的 intent_changed_at） */
export function relayWordAt(status: Loose): Word {
  const w: Word = collabRelayWord(status);
  const at = status && status.intent === 'stopped' ? stamp(status.intent_changed_at, false) : '';
  return at ? { cls: w.cls, text: w.text + '（' + at + ' 起）' } : w;
}

/** 组上操作（启停推拉、移出）逐个成员的结果：只列这次有步骤的成员；failed 是没做成的成员，给「重试没做成的」 */
export function opOutcome(title: string, result: Loose, plan: Loose, steps: Loose[]): { title: string; rows: Loose[]; failed: string[] } {
  const keys = new Set((steps || []).map((x: Loose) => x.member).filter(Boolean));
  const rows: Loose[] = [];
  const failed: string[] = [];
  ((plan && plan.members) || []).forEach((m: Loose) => {
    const key = collabMemberKey(m);
    if (!keys.has(key)) return;
    const info = (result.members || {})[key] || { ok: false, skipped: true };
    const done = (result.steps || []).filter((x: Loose) => x.member === key).slice(-1)[0];
    const mine = (steps || []).filter((x: Loose) => x.member === key).slice(-1)[0];
    if (!info.ok && !info.skipped) failed.push(key);
    rows.push({
      key, name: m.location || m.site || '', cls: info.skipped ? 'dis' : info.ok ? 'ok' : 'bad', word: info.skipped ? '未执行' : info.ok ? '完成' : '失败',
      step: collabOpLabel(info.ok ? (done || mine).op : (info.failedOp || mine.op)), message: info.skipped ? '前序步骤未通过' : info.ok ? '' : String(info.message || '没做成')
    });
  });
  if (result.brokerError) rows.push({ key: 'broker', name: '中继', cls: 'bad', word: '失败',
    step: collabOpLabel(result.brokerError.op), message: result.brokerError.message });
  if (result.releasePending?.length) rows.push({ key: 'release', name: '站点预留', cls: 'warn', word: '待释放',
    step: '自动释放', message: result.releasePending.join('、') + ' 未确认释放，预留最长 5 分钟' });
  return { title, rows, failed };
}
