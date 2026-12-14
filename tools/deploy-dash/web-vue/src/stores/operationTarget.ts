// \u5199\u64CD\u4F5C\u7684\u76EE\u6807\u7ED1\u5B9A\uFF1A\u786E\u8BA4\u3001\u9884\u68C0\u3001\u7B49\u5F85\u4EFB\u52A1\u8FD9\u4E9B\u5F02\u6B65\u6B65\u9AA4\u8DE8\u8D8A\u7684\u65F6\u95F4\u91CC\uFF0C\u670D\u52A1\u5668\u3001\u7AD9\u70B9\u6216\u4EE3\u7406\u5B9E\u4F8B\u90FD\u53EF\u80FD\u6362\u6389\u3002
// \u7EAA\u5143\u53EA\u589E\u4E0D\u51CF\uFF0C\u6240\u4EE5 A\u2192B\u2192A \u56DE\u5230\u539F\u5904\u4E5F\u5224\u4F5C\u5931\u6548\u3002\u8FD9\u91CC\u4E0D\u4FDD\u5B58\u4EE4\u724C\uFF0C\u6B63\u5F0F\u63D0\u4EA4\u65F6\u7531\u8C03\u7528\u5904\u7528 target.base \u4E0E target.site \u663E\u5F0F\u6307\u5B9A\u3002
import { watch } from 'vue';
import { hostOf } from '../domain/core.js';
import { useFleetStore } from './fleetStore';
import { useStatusStore } from './statusStore';
import { useUiStore, type ConfirmOptions } from './uiStore';

export interface OperationTarget {
  base: string;
  site: string;
  epoch: number;
  agentInstance: string | null;
  serverLabel: string;
  siteLabel: string;
}

export class TargetChanged extends Error {
  constructor() {
    super('\u64CD\u4F5C\u76EE\u6807\u5DF2\u7ECF\u53D8\u5316\uFF0C\u539F\u64CD\u4F5C\u5DF2\u4F5C\u5E9F');
    this.name = 'TargetChanged';
  }
}

export const isTargetChanged = (e: unknown): e is TargetChanged => e instanceof TargetChanged;

function currentInstance(): string | null {
  const st = useStatusStore().lastStatus;
  return st && typeof st.instance === 'string' && st.instance ? st.instance : null;
}

export function captureTarget(): OperationTarget {
  const fleet = useFleetStore();
  const base = fleet.activeBase;
  const site = fleet.curSite;
  return {
    base,
    site,
    epoch: fleet.epoch,
    agentInstance: currentInstance(),
    serverLabel: base ? String(hostOf(base)) : String(fleet.pageHost || '\u672C\u673A'),
    siteLabel: site || '\u9ED8\u8BA4\u7AD9\u70B9'
  };
}

export function isTargetCurrent(t: OperationTarget): boolean {
  const fleet = useFleetStore();
  if (fleet.epoch !== t.epoch || fleet.activeBase !== t.base || fleet.curSite !== t.site) return false;
  // \u4EE3\u7406\u91CD\u542F\u540E\u5B9E\u4F8B\u53F7\u4F1A\u53D8\uFF0C\u65E7\u786E\u8BA4\u5BF9\u5E94\u7684\u662F\u91CD\u542F\u524D\u7684\u72B6\u6001
  const inst = currentInstance();
  return t.agentInstance === null || inst === null || inst === t.agentInstance;
}

export function assertTargetCurrent(t: OperationTarget): void {
  if (!isTargetCurrent(t)) throw new TargetChanged();
}

export function targetLine(t: OperationTarget, extra = ''): string {
  return '\u670D\u52A1\u5668 ' + t.serverLabel + ' \u00B7 \u7AD9\u70B9 ' + t.siteLabel + (extra ? ' \u00B7 ' + extra : '');
}

/** \u786E\u8BA4\u6846\u91CC\u5199\u660E\u670D\u52A1\u5668\u4E0E\u7AD9\u70B9\uFF1B\u7B49\u5F85\u671F\u95F4\u76EE\u6807\u4E00\u53D8\u5C31\u5F53\u4F5C\u53D6\u6D88\u5E76\u5173\u6389\u786E\u8BA4\u6846 */
export async function confirmForTarget(t: OperationTarget, options: ConfirmOptions & { targetExtra?: string }): Promise<boolean> {
  if (!isTargetCurrent(t)) return false;
  const ui = useUiStore();
  const { targetExtra, ...rest } = options;
  const line = targetLine(t, targetExtra);
  let settled = false;
  const stop = watch(() => isTargetCurrent(t), (ok) => {
    if (!ok && !settled) ui.settleConfirm(false);
  });
  try {
    const ok = await ui.askConfirm({ ...rest, body: line + (rest.body ? '\n\n' + rest.body : '') });
    settled = true;
    return ok && isTargetCurrent(t);
  } finally {
    settled = true;
    stop();
  }
}

/** \u6B63\u5F0F\u63D0\u4EA4\u65F6\u7528\u7684 api \u53C2\u6570\uFF1A\u663E\u5F0F\u5199\u660E\u539F\u7AD9\u70B9\uFF0C\u670D\u52A1\u5668\u7531 ApiTarget.base \u6307\u5B9A\u5E76\u4FDD\u6301\u7EAA\u5143\u7ED1\u5B9A */
export function targetApi(t: OperationTarget): { site: string; target: { base: string; bind: true } } {
  return { site: t.site, target: { base: t.base, bind: true } };
}
