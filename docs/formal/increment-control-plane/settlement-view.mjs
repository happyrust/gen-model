export const title = "模型完成判定与跨库确认";
export function state(v) {
  if (v.staleClear) return "旧确认错误清空新交接";
  if (!v.pending) return v.generation === 0 ? "无交接" : "已确认并保留代号";
  if (v.execution === "idle") return "等待处理";
  if (v.execution === "unresolved") return "未决元素保留";
  if (v.generation !== v.consumed) return "新交接待重放";
  if (!v.durable) return "等待提交";
  if (!v.rootsMatch) return "根身份不符";
  if (v.stamped && !v.roomStamp) return "几何完成，房间待核对";
  if (v.geometry && !v.stamped) return "指定范围完成";
  if (v.execution === "retired") return "已确认退役";
  return v.stamped ? "提交成功" : "保留欠账";
}
export function step(action) {
  return ({
    Publish: "写入新交接", Execute: "接手当前代", Commit: "核对执行结果和水位",
    Acknowledge: "确认同一代", Restart: "重启后复核", Done: null,
  })[action];
}
