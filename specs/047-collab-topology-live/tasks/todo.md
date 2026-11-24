# Task Breakdown — Spec 047 异地协同拓扑与同步实况

**Spec**: `specs/047-collab-topology-live/spec.md`  
**Plan**: `specs/047-collab-topology-live/tasks/plan.md`  
任务号从 T401 起。

## M0 — 规范
- [x] **T401** 新开 `feat/047-collab-topology`，写 `spec.md`、`tasks/plan.md`、`tasks/todo.md`，导出 S15–S25 到 `design/`，更新 046 第 11 节与 `CONTEXT.md`。

## M1 — 组状态新版式 + 静态拓扑（S20–S23）
- [x] **T402** 新增 `tools/deploy-dash/web/build/j2-collab-topo.js` 纯函数 `topoLayout`、`topoEdges`、`topoEdgeState`，在 `web-unit.js` 加单测（含 8 成员 4 机器无重叠、超限提示）。
- [x] **T403** 组状态页按 S20–S23 改版：指标卡、列表/拓扑切换（记住选择）、SVG 连线 + HTML 节点按 key 更新、点线详情条、右列最近同步与组定义、移出/轮换/解散对话框与通知。

## M2 — 后端 activity + 代理与协议
- [x] **T404** 后端 `src/relay/activity.rs`、`cba.rs` 字节进度、`file_sync.rs` 阶段上报、`src/web_service/collab.rs` 新增 `GET /api/v1/collab/activity`（含发布台账、落盘记录与增量状态关联）及接口测试。
- [x] **T405** 协议与代理：`deploy-dash-proto/src/collab.rs` 加 `CAP_COLLAB_ACTIVITY` 与夹具；`deploy-agent/src/collab.rs` 加转发、mock 与 `setup_mode_fallback` 字段；`collab_api.rs` 测试；`PROTOCOL.md` 补节。

## M3 — 同步实况（S24–S25）
- [x] **T406** 新增 `tools/deploy-dash/web/build/j3-collab-live.js` 纯函数 `liveMerge`、`liveEvents`、`livePollMs`、`liveFallback` 及 `web-unit.js` 单测。
- [x] **T407** 拓扑实况动效与联动：紫点广播、蓝虚线流动与百分比、绿完成 10 秒淡出、红失败、节点活动行、右栏「正在同步」五段进度、底部实况条与近 10 分钟时间轴、降级与 `prefers-reduced-motion`。

## M4 — 入口与 4 步向导改版（S15–S19）
- [x] **T408** 入口总览（协同组卡、可组网工程表、broker 主机卡）与 4 步向导（第 2 步并入实时校验和「将组成的网」拓扑预览），重跑 046 向导走查。

## M5 — 验收与文档
- [x] **T409** 本机门禁：`web-unit.js`、`build.js --check`、Rust 测试（经构建锁）、`mission-gate.ps1`。
- [x] **T410** 腾讯云沙盒验收：新包双站真实 TTY 创建/修改/删除三轮 + 大文件全量（109 MB `ams7000_0001` 采到 90 个单调递增百分比），写 `specs/047-collab-topology-live/acceptance/cloud-tty-live-2026-11-24.md`，更新 `DASHBOARD-DESIGN.md` 与 `changelog.md`。
