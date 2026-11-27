// 方案 §3.5 的 S3：store 的异步动作写状态之前统一过这一层。
// 旧代码在每个 await 后面手写「服务器或站点换过了就 return」；现在 apiClient 在答复过期时抛 StaleResponse，由这里收掉。
import { isStale } from '../services/apiClient';

/**
 * 跑一个异步动作。
 * - 目标已经切换、答复作废：静静结束，返回 undefined。这不是出错。
 * - 别的错误：给了 onError 就交给它（返回值当作结果），没给就照常抛出。
 *   旧代码里「读不到就保持原样」的地方，在调用处用 onError 写明，不在动作里手写空的 catch。
 */
export async function guarded<T>(run: () => Promise<T>, onError?: (e: unknown) => T | undefined | void): Promise<T | undefined> {
  try {
    return await run();
  } catch (e) {
    if (isStale(e)) return undefined;
    if (onError) return onError(e) as T | undefined;
    throw e;
  }
}

/** 用在 guarded 的 onError 上：这个动作读不到就保持原样，不提示（和旧实现一致的地方才用） */
export const keepAsIs = (): undefined => undefined;
