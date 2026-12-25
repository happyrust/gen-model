export const title = "aios-increment 增量控制面阶段屏障与模型门禁状态流转";

export const colors = {
  Discovery: "blue",
  Data: "teal",
  Blocked: "pink",
  Model: "purple",
  Ready: "tan",
};

export const group = (v) => {
  if (v.status === "discovering") return "Discovery";
  if (v.status === "blocked" || (v.desiRowState === "retired" && !v.dataReady)) return "Blocked";
  if (v.modelReady) return "Ready";
  if (v.modelInFlight || v.status === "data_ready") return "Model";
  return "Data";
};

export const state = (v) => {
  if (v.epoch === 0) return "启动前空闲";
  if (v.desiRowState === "retired" && !v.dataReady) return "数据窗已结清且前置阶段未完成";
  if (v.status === "blocked") {
    return v.metaPending > 0 ? "Meta未完却标为Design阻断" : "Design阶段阻断";
  }
  if (v.modelReady && v.modelInFlight) return "全量模型运行中却已标就绪";
  if (v.status === "discovering") return "扫描发现中";
  if (v.modelReady) return "模型与后处理已就绪";
  if (v.modelInFlight) return "全量模型重建中";
  if (v.modelOnly && v.dataReady) return "数据已追平且待整库重算";
  if (v.dataReady) return "数据面就绪";
  if (v.currentPhase === "meta") return "Meta阶段执行中";
  if (v.wholeDue) return "设计库窗口附带整库重算";
  if (v.currentPhase === "design") return "Design阶段执行中";
  return "其他过渡态";
};

export const step = (action, from, to) => {
  switch (action) {
    case "BeginDiscovery":
      return "开启新一轮扫描";
    case "InstallMetaAndDesignManifest":
      return "装载Meta+Design清单并入队";
    case "InstallEmptyManifest":
      return "装载空清单直接就绪";
    case "AdoptStaleRows":
      return "新轮次接管旧排队批次";
    case "CompleteMetaPhase":
      return "Meta阶段完成";
    case "DispatchAndFinishDesign":
      return "派发并完成Design批次";
    case "OverlayWholeModel":
      return "合并整库请求并保留原轮次";
    case "KeepModelAfterCoveredWindow":
      return "仅结清数据窗";
    case "DispatchStandaloneModel":
      return "独立模型任务完成";
    case "RetireCoveredDesignWindow":
      return "收口已覆盖的Design窗口";
    case "MarkDesignWholePhaseFailed":
      return "标记Design整阶段失败阻断";
    case "BeginFullModel":
      return "启动全量模型重建";
    case "EndFullModel":
      return "结束全量模型重建";
    case "MarkModelReady":
      return "标记模型阶段就绪";
    case "Done":
      return null;
    default:
      return action;
  }
};
