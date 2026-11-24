// 任务：下任务、任务记录、任务输出、进行中的任务横幅。接替旧分片 c3-actions.js 的 runJob 和 e-jobs.js。
// M1 先做下任务这一段（它的 401 说法属于外壳这一批要移植的用例）；任务记录、输出和横幅在 M2 接进来。
import { defineStore } from 'pinia';
import { JOB_NAME, actErrText, jobIdOf, svcLabel } from '../domain/status.js';
import { api, isStale, type ApiData, type ApiError } from '../services/apiClient';
import { useFleetStore } from './fleetStore';
import { useStatusStore } from './statusStore';
import { useUiStore } from './uiStore';

export const useJobsStore = defineStore('jobs', () => {
  const ui = useUiStore();
  const fleet = useFleetStore();
  const status = useStatusStore();

  /** 这个页面自己下的任务的编号：任务结束时只给自己下的任务弹结果 */
  const myJobs = new Set<string>();

  /**
   * 下一个任务（POST /v1/jobs）。成功返回代理的答复；没做成返回 null，原因用消息条说明。
   * 等答复的时候换了服务器或站点：返回 null，什么都不说。
   */
  async function runJob(kind: string, args?: Record<string, unknown>, confirmReq?: boolean): Promise<ApiData | null> {
    try {
      const res = await api('/v1/jobs', { method: 'POST', body: JSON.stringify({ kind, args: args || {}, confirm: !!confirmReq, note: 'web-dashboard' }) });
      const id = jobIdOf(res);
      if (id != null) myJobs.add(String(id));
      return res;
    } catch (e) {
      if (isStale(e)) return null;
      const err = e as ApiError;
      // 401 也要说：免令牌模式（--no-auth）只放行只读 GET，写操作一律被拒。不说的话，点了按钮看到的就是「点了没反应」。
      // 带了令牌还是 401，是令牌不对（过期、轮换过），不能说成没带令牌。
      const svc = args && args.service ? ' ' + svcLabel(args.service, status.lastStatus).label : '';
      const what = ((JOB_NAME as Record<string, string>)[kind] || kind) + svc;
      if (err && err.status === 401) {
        ui.toast(`${what}没做成：` + (err.hadToken
          ? '令牌无效或已过期，请重新输入令牌'
          : '没有填令牌，写操作要带令牌（run\\gui\\agent.token，页面地址里带 #token= 即可）'), 'bad');
      } else {
        ui.toast(actErrText(what, err, fleet.activeBase, fleet.pageHost), 'bad');
      }
      return null;
    }
  }

  /** 切换目标时：旧目标上下的任务不再跟 */
  function resetForTarget(): void {
    myJobs.clear();
  }

  return { myJobs, runJob, resetForTarget };
});
