export const title = "整库请求和房间核对的重启恢复";
export const state = v => [
  v.requested===v.confirmed ? "重建已清" : v.owner ? "重建在途" : "待重建",
  v.debt===v.stamped ? "房间可见" : v.validated ? "待补算" : "待核对",
].join(" / ");
export const step = action => action;
