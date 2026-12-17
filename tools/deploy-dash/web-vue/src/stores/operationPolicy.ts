// \u670D\u52A1\u64CD\u4F5C\u6743\u9650\uFF1A\u9996\u9875\u5168\u5C40\u6309\u94AE\u3001\u670D\u52A1\u884C\u3001\u66F4\u591A\u83DC\u5355\u3001\u95EE\u9898\u4FEE\u590D\u3001\u4EFB\u52A1\u5FEB\u6377\u64CD\u4F5C\u3001\u5347\u7EA7\u5F39\u7A97\u548C\u5B9E\u9645\u6267\u884C\u51FD\u6570\u5171\u7528\u8FD9\u4E00\u4EFD\u5224\u65AD\uFF0C
// \u540C\u4E00\u5FEB\u7167\u3001\u540C\u4E00\u670D\u52A1\u3001\u540C\u4E00\u52A8\u4F5C\u5F97\u5230\u7684\u7981\u7528\u539F\u56E0\u5FC5\u987B\u4E00\u81F4\u3002\u5237\u65B0\u3001\u91CD\u8FDE\u3001\u8BCA\u65AD\u4E0D\u7ECF\u8FC7\u8FD9\u91CC\uFF0C\u4EFB\u4F55\u72B6\u6001\u4E0B\u90FD\u53EF\u7528\u3002
import { activeJob, cancellableInit, canStopSingleService, hasProc, jobLabel, singleStopDisabledTip } from '../domain/status.js';
import type { ApiData } from '../services/apiClient';

export type OperationKind =
  | 'up' | 'down' | 'start' | 'stop' | 'restart'
  | 'upgrade' | 'rollback' | 'rebuild_rooms' | 'watchdog_resume';

export interface OperationDecision {
  allowed: boolean;
  reasonCode?: string;
  message?: string;
  requiresConfirm: boolean;
  cancelInitFirst: boolean;
}

export interface PolicyInput {
  /** loading / ok / stale / error / token */
  conn: string;
  /** \u6CA1\u6709\u65B0\u7684\u6210\u529F\u91C7\u6837\uFF0C\u6216\u91C7\u6837\u8FDE\u7EED\u5931\u8D25 */
  sampleExpired: boolean;
  status: ApiData | null;
  agentInfo: ApiData | null;
}

const CONFIRM: Record<OperationKind, boolean> = {
  up: false, down: true, start: false, stop: true, restart: true,
  upgrade: true, rollback: true, rebuild_rooms: true, watchdog_resume: false
};

const deny = (reasonCode: string, message: string): OperationDecision =>
  ({ allowed: false, reasonCode, message, requiresConfirm: false, cancelInitFirst: false });

export function decideOperation(kind: OperationKind, input: PolicyInput, svc?: string): OperationDecision {
  const st = input.status;
  if (input.conn === 'token') return deny('token_invalid', '\u9700\u8981\u8BBF\u95EE\u4EE4\u724C');
  if (input.conn === 'error' || input.conn === 'loading' || !st) return deny('agent_offline', '\u73B0\u5728\u62FF\u4E0D\u5230\u72B6\u6001');
  if (input.conn === 'stale') return deny('agent_offline', '\u4EE3\u7406\u6CA1\u6709\u56DE\u5E94\uFF0C\u72B6\u6001\u53EF\u80FD\u662F\u65E7\u7684');
  if (input.sampleExpired) return deny('sample_stale', '\u91C7\u6837\u8FC7\u671F\uFF0C\u670D\u52A1\u72B6\u6001\u672A\u77E5');
  const job = activeJob(st);
  const initCancel = cancellableInit(job);
  if (job && !initCancel) return deny('job_running', '\u6B63\u5728\u8DD1\uFF1A' + jobLabel(job));
  if (!job && st.lock && st.lock.held) return deny('external_lock', '\u53E6\u4E00\u4E2A ' + (st.lock.command || '\u547D\u4EE4') + ' \u5728\u8DD1\uFF0C\u7B49\u5B83\u7ED3\u675F\u540E\u624D\u80FD\u542F\u505C');
  if (initCancel && (kind === 'upgrade' || kind === 'rollback' || kind === 'rebuild_rooms')) {
    return deny('job_running', '\u6B63\u5728\u8DD1\uFF1A' + jobLabel(job));
  }
  const s = svc ? ((st.services || []) as ApiData[]).find((x) => x.name === svc) || null : null;
  if ((kind === 'stop' || (kind === 'restart' && s && hasProc(s))) && !canStopSingleService(input.agentInfo)) {
    return deny('stop_unsupported', singleStopDisabledTip(input.agentInfo));
  }
  return {
    allowed: true,
    message: initCancel ? '\u4F1A\u5148\u53D6\u6D88\u6B63\u5728\u8DD1\u7684\u751F\u6210\u6A21\u578B' : undefined,
    requiresConfirm: initCancel || CONFIRM[kind],
    cancelInitFirst: initCancel
  };
}
