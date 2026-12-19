# 监控部署「队列停滞」误报治理与口径修正计划

## 1. 背景与根因

现场截图显示：左侧服务 `4/4 正常`，**「增量同步 已暂停」**，顶部有 2 个排队任务（库 `30525`、`30511`），但监控面板却报 **`部分异常`**、**`近 24 小时失败 68 次`**，且每条都精确每隔 **5 分钟** 刷出一行光秃秃的 `队列停滞`（还带着无效的「查看 Hex」按钮）。

代码核查确认这是 **3 个叠加缺陷** 共同导致的：

1. **后端看门狗把“预期内的正常等待/静止”记成了 `queue_stall`**
   - `crates/aios-increment/src/stall.rs`（`WARN_AFTER_SECS = 60`、`REPEAT_AFTER_SECS = 300`）每 30s 巡检一次所有非 `running` 行。
   - 当前 `classify()` 仅在“所有门都开且已有任务在跑”的普通 `queued` 行上返回空；但以下**完全正常、预期不该出队**的状态都会返回非空 `reasons`，导致每 5 分钟向 `logs/queue-stalls-YYYY-MM-DD.jsonl` 持续刷屏：
     - `paused == true`（人工暂停增量同步）→ `queue_paused`
     - `row.state == "held"`（Spec 041 重扫挂起）→ `held_until_real_trigger`
     - `!auto_work_armed`（ADR-048 `startup_autorun=false` 待机模式）→ `auto_work_not_armed`
     - `!data_incremental`（配置关闭数据增量）→ `data_incremental_disabled`
     - `blocked_by_phase` 且 **`has_running_row == true`**（前置阶段库正在正常跑，下游阶段正常排队）→ `blocked_by_phase:<phase>`
     - **遗漏了库连接门**：Spec 043 明确约定库连接断开/落定期「行留在队里、不记失败」，但 `inspect_stalls()` 未传入 `LinkGateState`，连接断开超 60s 会误报 `dispatcher_not_claiming_eligible_row`。
   - **暂停恢复后的计时毛刺**：当前用 `TaskEntry.created_at` 算 `wait_secs`，任务暂停 2 小时后再恢复，瞬间就会满足 `wait_secs >= 60`。

2. **监控代理把每 5 分钟一条的诊断心跳直接计入「近 24 小时失败」**
   - `tools/deploy-dash/deploy-dash/src/data/stack.rs` 的 `fetch_failure_log()` 优先读合并接口 `/api/v1/error-log?limit=200`，`failure_rows()` 将每一条 `event == "queue_stall"` 都当作 1 次失败放进 `failures_24h`。
   - 2 个暂停中的库 × 每 5 分钟一条 × 几小时 = 68 次失败，直接把总览状态拉红成「部分异常」。

3. **前后端字段名未对齐 + 前端误给「查看 Hex」**
   - 后端 `stall.rs` 写入的是数组字段 **`"reasons": ["queue_paused"]`**，没有 `message`/`reason`/`detail`/`summary`。
   - `stack.rs::failure_rows()` 只读 `message`/`reason`/`detail`/`summary`，全部读空后统一回退成 `"队列停滞"`，具体原因被吞掉。
   - `tools/deploy-dash/web-vue/src/components/pops/FailListPop.vue`（及 `EssentialDetailPop.vue`）只判 `r.dbnum > 0` 就渲染「查看 Hex」，但 `queue_stall` 并非二进制解析失败（无 `failure_id`）。

---

## 2. 已确认的产品口径

1. **真实「队列停滞」告警在「近 24 小时失败」中的呈现方式**：**同库合并去重，计入失败清单** —— 每个库在近 24 小时内最多保留最新 1 条真实停滞告警，带可读中文原因；既能及时拉警报，也不会按 5 分钟刷出几十条。
2. **历史 `queue-stalls-*.jsonl` 中的预期等待记录**：**代理侧过滤** —— 升级 `deploy-dash` 后对历史落盘记录中仅含预期等待原因码（`queue_paused`、`held_until_real_trigger`、`auto_work_not_armed`、`data_incremental_disabled`）的 `queue_stall` 直接过滤，立即恢复正常，无需手动删日志或等 24 小时。

---

## 3. 详细改动方案

### 3.1 后端看门狗降噪与语义对齐

涉及文件：
- `crates/aios-increment/src/stall.rs`
- `crates/aios-increment/src/control_plane.rs`
- `src/data_interface/increment_host.rs`

具体改动：
1. **收紧 `classify()` 判定（仅报真实异常停滞）**
   - 新增入参：`link_open: bool`（是否处于 `LinkGateState::Open`）与 `pause_exempt: bool`（该行是否属于暂停豁免项，如 `node_generate` / `essential` / `manual_reinit` / `startup` / `prerequisite`）。
   - **预期等待直接跳过（返回空 `Vec`，且清除该行在 `StallWatchState` 中的计时起点）**：
     - `row.state == "held"`（重扫挂起）
     - `!data_incremental`（配置关闭增量）
     - `!auto_work_armed`（`startup_autorun=false` 待机）
     - `paused && !pause_exempt`（人工暂停增量同步，且该行非暂停豁免任务）
     - `!link_open`（库连接断开或落定期，Spec 043）
     - `has_running_row && worker_alive`（已有任务正在执行：无论当前行是同阶段 `queued` 还是跨阶段 `blocked_by_phase`，均属正常排队）
   - **保留真实异常告警**：
     - `!worker_alive` → `worker_not_alive`
     - `blocked_by_phase: Some(phase)` 且 `!has_running_row` → `blocked_by_phase:<phase>`（保留 `health.rs` 注释里的核心场景：前置阶段如 `8191` 失败/park 导致下游 `30999` 彻底卡住且队列空闲）
     - 所有门都开着（或该行暂停豁免）、`!has_running_row`、无阶段阻塞、等待 ≥ 60s 仍无人认领 → `dispatcher_not_claiming_eligible_row`
2. **修正计时起点，消除暂停/断链恢复瞬间的误触发**
   - `StallWatchState` 按 `eligible_since` 计时：行处于上述预期等待态时从 `first_seen` 移除；仅当行进入“理应可派发或异常停滞”态后才开始累计 `wait_secs`，避免暂停 2 小时恢复后首秒误报。
3. **补齐可读 `message` 字段（向后兼容老代理/老面板）**
   - 写 `queue-stalls-*.jsonl` 时保留 `"reasons": [...]` 数组，同时新增可读中文 `"message"` 字段（如 `"后台工作线程已停止"`、`"被前置阶段（目录）阻塞且无任务在跑"`、`"可运行任务长时间未被派发"`），老版本 `deploy-dash` 也能直接展示准确原因。
4. **宿主机接入库连接状态与暂停豁免**
   - `IncrementHost::inspect_and_record_stalls()` 调用 `self.link_gate_state()` 传入 `self.plane.inspect_stalls(...)`。
   - `BatchControlPlane::inspect_stalls()` 在锁内复用 `PauseExemptions::of(&inner.queue, &inner.meta)` 计算每行 `pause_exempt` 与 `matches!(link, LinkGateState::Open)`。

### 3.2 监控代理（`deploy-dash`）解析、过滤与去重

涉及文件：
- `tools/deploy-dash/deploy-dash/src/data/stack.rs`
- （如协议层需显式区分类型，可选在 `tools/deploy-dash/deploy-dash-proto/src/status.rs` 增补可选字段；默认不破坏 schema 1 兼容性）

具体改动：
1. **解析真实的 `reasons` 数组并翻译为可读中文**
   - `failure_rows()` 读取 `queue_stall` 时，优先级：`message` / `reason` / `detail` / `summary` → `reasons[]`（按内置映射表翻译为中文，用「；」拼接）→ 兜底 `"队列停滞"`。
   - 映射表覆盖：`worker_not_alive`、`dispatcher_not_claiming_eligible_row`、`blocked_by_phase:<phase>`，以及老版本可能出现的 `queue_paused`、`held_until_real_trigger`、`auto_work_not_armed`、`data_incremental_disabled`。
2. **过滤历史预期等待记录并对同库真实停滞去重**
   - 当 `event == "queue_stall"` 且 `reasons` 非空且全部属于预期等待集合（`queue_paused`、`held_until_real_trigger`、`auto_work_not_armed`、`data_incremental_disabled`）时直接跳过。
   - 保留真实停滞记录时按 `dbnum` 去重：同一库在近 24 小时内只保留时间最新的 1 条 `queue_stall`（`batch_failure` 不去重，按原样保留）。

### 3.3 前端弹窗（「查看 Hex」按场景显隐）与产物同步

涉及文件：
- `tools/deploy-dash/web-vue/src/components/pops/FailListPop.vue`
- `tools/deploy-dash/web-vue/src/components/pops/EssentialDetailPop.vue`
- `tools/deploy-dash/deploy-agent/src/dashboard.html`（由 `web-vue` `npm run build` 生成）
- 文档同步：`tools/deploy-dash/docs/DASHBOARD-DESIGN.md`、`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`

具体改动：
1. 在 `FailListPop.vue` 与 `EssentialDetailPop.vue` 中：
   - 保持对老后端无 `id` 的 `batch_failure` 记录兼容（仍显示「查看 Hex」）；
   - 对 `queue_stall` 行（`message` 以 `队列停滞` 开头）隐藏「查看 Hex」按钮，避免引导用户去看毫无关系的二进制文件头。
2. 构建 `web-vue` 并同步更新内嵌的 `tools/deploy-dash/deploy-agent/src/dashboard.html`。

---

## 4. 验证与测试计划

1. **后端状态机单测（`crates/aios-increment`）**
   - `cargo test -p aios-increment stall`
   - 覆盖用例：
     - `paused = true`（非豁免行）等待 > 60s → 不输出 `queue_stall`；
     - `paused = true`（豁免行如 `node_generate` / `essential`）但 `!worker_alive` 或无人认领 → 仍输出 `queue_stall`；
     - `row.state == "held"`、`!auto_work_armed`、`!data_incremental`、`!link_open` → 均不输出 `queue_stall`；
     - `blocked_by_phase = Some("catalogue")` 且 `has_running_row = true` → 不输出（正常排队）；
     - `blocked_by_phase = Some("catalogue")` 且 `has_running_row = false` → 输出 `blocked_by_phase:catalogue` + 可读 `message`；
     - 暂停 1 小时后恢复，首轮 tick（< 60s）不误报。
2. **宿主与接口测试**
   - `cargo test --lib increment_host` / `cargo test --lib batch_failure_log`
3. **监控代理单测（`tools/deploy-dash`）**
   - `cargo test -p deploy-dash failure_rows`（或整个 `deploy-dash` 包单测）
   - 覆盖真实后端 `reasons: [...]` JSON 解析、中文翻译、历史 `queue_paused` 过滤、同库去重（或排除）逻辑。
4. **前端单测与构建校验（`tools/deploy-dash/web-vue`）**
   - `npm run test`、`npm run build`、`npm run check`
   - 补充 `FailListPop.vue` 单测：`batch_failure`（含无 `id` 老记录）显示「查看 Hex」，`queue_stall` 不显示「查看 Hex」。
5. **仓库守卫**
   - `python3 scripts/check_repo_invariants.py`

---

## 5. 不在本次范围内

- 不修改 `/api/v1/error-log` 的文件合并架构（真实停滞与批次失败仍统一落盘以便离线排障）。
- 不调整增量同步开关本身的暂停/恢复语义（`PauseExemptions` 与 Spec 041/043 保持不变）。
