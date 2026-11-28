# Implementation Plan — Spec 047 异地协同拓扑与同步实况

- **Spec**: `specs/047-collab-topology-live/spec.md`
- **设计稿**: `specs/047-collab-topology-live/design/S15–S25`

## 1. 模块划分与并行边界

| 工作线 | 目录范围 | 依赖 |
|---|---|---|
| M0 规范 | `specs/047-collab-topology-live/`、`specs/046-collab-networking/spec.md`、`CONTEXT.md` | — |
| M1 网页静态拓扑与组状态改版 | `tools/deploy-dash/web/build/{j2-collab-topo.js,j-collab.js,a2-extra.css,b-body.html,build.js}`、`tools/deploy-dash/tests/web-unit.js` | M0 |
| M2a 后端 activity | `src/relay/{activity.rs,cba.rs,file_sync.rs,inbox.rs,mod.rs}`、`src/web_service/collab.rs` | M0 |
| M2b 代理与协议 | `tools/deploy-dash/deploy-dash-proto/src/collab.rs`、`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`、`tools/deploy-dash/deploy-agent/src/{collab.rs,server.rs}`、`tools/deploy-dash/deploy-agent/tests/collab_api.rs` | M0 |
| M3 同步实况 | `tools/deploy-dash/web/build/{j3-collab-live.js,j2-collab-topo.js,j-collab.js,a2-extra.css,build.js}`、`tools/deploy-dash/tests/web-unit.js` | M1 + M2 |
| M4 入口与 4 步向导改版 | `tools/deploy-dash/web/build/{j-collab.js,a2-extra.css}`、`tools/deploy-dash/tests/web-unit.js` | M1 |
| M5 验收与文档 | `tools/deploy-dash/docs/DASHBOARD-DESIGN.md`、`changelog.md`、`specs/047-collab-topology-live/acceptance/` | M1–M4 |

M1、M2a、M2b 互不修改同一文件，可三条线并行实施。

## 2. 关键实现要点

1. **后端 `src/relay/activity.rs`**：
   - 全局 `Mutex<Option<InFlightActivity>>`（按需克隆返回，不持锁跨越 await），提供 `begin(inbox_row)`、`set_stage(stage)`、`set_bytes(done, total)`、`finish(inbox_id)` 与 `InFlightGuard`（Drop 自动清理，避免异常/panic 残留）。
   - `CloneOptions` 新增 `pub progress: Option<Arc<dyn Fn(u64, Option<u64>) + Send + Sync>>`（或专用 `CloneProgress` 原子计数器结构，无动态分发且保持 `Clone` trait）。`clone_from_archive` 先把种子复用字节计入，或按远端需拉取的总块大小/已拉块大小回调更新。
   - `activity` 路由用只读连接（`LedgerDb::open_read_only` 或 `SQLITE_OPEN_READ_ONLY` + busy timeout）查 `e3d_sync_ledger` 与 `relay_inbox`，避免与写入抢锁。
2. **网页增量更新（不打断 CSS 动画）**：
   - 拓扑容器独立挂载，节点按 `data-node-key`、连线按 `data-edge-key` 复用 DOM / SVG 元素，只更新属性与文字，不整段重写 `innerHTML`。
   - 所有新增 CSS 类必须在 `a2-extra.css` 中定义（`build.js` 会校验未定义样式类和 AST 作用域）。
3. **构建与测试纪律**：
   - 每次修改网页后运行 `node tools/deploy-dash/web/build/build.js --write` 与 `node tools/deploy-dash/tests/web-unit.js`。
   - 所有 Rust 编译和测试必须经 `D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1`。
