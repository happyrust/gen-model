export const title = "同库模型请求的合并与派发";
export const state = (v) => {
  if (v.runningFloor !== 2) return "模型执行中";
  if (v.runningData) return "数据提交中";
  if (v.reinitialize) return v.queuedFloor === 2 ? "待重初始化" : "重初始化及模型待执行";
  if (v.queuedData && v.queuedFloor !== 2) return "数据与模型待执行";
  if (v.queuedData) return "数据待执行";
  if (v.queuedFloor !== 2) return v.enabled ? "模型待执行" : "模型暂停";
  return "空闲";
};
export const step = (action, from, to) => {
  switch (action) {
    case "Reinitialize": return "重初始化保留模型请求";
    case "SwitchStage": return to.enabled ? "恢复建模" : "暂停建模";
    case "Dispatch": return !from.enabled ? "仅派发数据" : "派发";
    case "Retire": return to.queuedFloor !== 2 ? "数据已覆盖，保留模型工作" : "数据已覆盖";
    case "YieldWindow": return "冻结窗让出，后继保留数据与模型";
    case "Finish": return "完成当前任务";
    case "Enqueue":
      if (from.queuedFloor !== to.queuedFloor) return to.queuedData && !from.queuedData ? "收到混合请求" : "收到模型请求";
      return "收到数据窗";
    case "Absorb": return "在范围内合并";
    default: return action;
  }
};
