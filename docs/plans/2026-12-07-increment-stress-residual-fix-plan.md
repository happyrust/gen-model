# 模型增量更新压测与独立审查遗留项修复计划

本计划汇总本轮压测验收与独立 `thermo-nuclear-review` 复审（`VERDICT: PASS_WITH_MINOR`）后剩余的可选与已知边界项，供在 Plannotator 中审阅、勾选范围并批复后实施。

## 背景与现状

- 三层压测（控制面高频合批、多线程宿主机与 5000 根规划、3 条实库 L2 实时回放）及首轮审查发现的 `M1`、`M2`、`L1`、`L2`（公开入口加锁）、`L3` 均已完成修复并通过实测验证。
- 当前工作区未提交、未推送，独立复审与控制面形式化检验共保留 4 组边界与改进项（`P0` 至 `P3`），均已定位到确切源码行与复现路径。

---

## 修复项清单

### P0. `L4`：`BehindRunning` 退化为 `initial_load` 时的左端归一化与单测补全（低风险，~15 分钟）

- **问题根因**：
  - 当首次建库（`applied == 0`）或 ADR-021 幽灵水位下，前驱 `db-1`（`1..=727`）正在运行时，新保存 `728` 以 `BehindRunning` `ApplyWindow` 入队为 `db-2`（任务表窗口 `728..=728`）。
  - 若 `db-1` 失败，`db-2` 运行时走 `src/data_interface/manual_update.rs:3168-3228` 的 `initial_load`，返回 `DataBatchResult { start_sesno: 0, end_sesno: 728, status: BatchStatus::Applied }`。
  - `src/data_interface/batch_worker/runner.rs:771` 直接传入 `batch.start_sesno == 0`，被 `TaskRegistry::sync_applied_window` 的 `if start_sesno > 0` 跳过，导致 `db-2.start_sesno` 停留在 `Some(728)` 并残留旧 `start_sesno_time`，`link_supersession` 无法把 `db-1` 标记为 `superseded_by = Some("db-2")`。
- **修改方案**：
  1. `src/data_interface/batch_worker/runner.rs:771`：对 `batch.start_sesno == 0 && batch.end_sesno > 0` 将同步给 `sync_applied_window` 的左端归一化为 `(1, None)`（已核对全仓 `BatchStatus::Applied` 构造点，该形态唯一对应 `initial_load` 覆盖 `1..=end_sesno`；对既有 `start_sesno = Some(1)` 的 `Reinitialize` 行无影响）。
  2. `src/data_interface/task_registry.rs`：新增回归单测，覆盖 `BehindRunning` `ApplyWindow`（`728..=728`）以 `initial_load`（`start_sesno == 0, end_sesno == 728`）收口时拉低左端至 `Some(1)`、清空旧 `start_sesno_time` 并链接失败前驱 `db-1`。
  3. `crates/aios-increment/tests/stress_control_plane.rs:648-649`：在 `reset_batch_failure(dbnum)` 后补齐 `assert!(plane.batch_failure_parked(dbnum, 100).is_none())`。
- **验证方式**：
  - `forge test -p aios-database --lib task_registry`
  - `forge test -p aios-increment --test stress_control_plane`

---

### P1. 修复 `aios-increment` 控制面 3 项未关闭的形式化检验（BMC）缺陷（中价值，~45 分钟）

`crates/aios-increment/tests/formal_control_plane_bmc.rs` 中存在 3 个标记 `#[ignore = "open formal finding"]` 的真实协议状态机缺陷，本项可一次性收口并解除忽略：

1. **BMC-1：`bmc_model_ready_safety_under_full_model_inflight`**
   - **根因**：`crates/aios-increment/src/phase.rs:964-977` 的 `mark_model_ready()` 未检查 `!self.model_in_flight`，允许整库模型仍在执行（`model_in_flight == true`）时将 `model_ready` 置为 `true`；同时 `begin_startup_reconcile()` / `begin_startup_rooms()` 在清除 `model_ready` 时未同步将 `InitializationStatus::ModelReady` 回退为 `DataReady`。
   - **修法**：在 `mark_model_ready()` 增加 `!self.model_in_flight` 守卫；在 `open_model_phase()` 清除 `self.model_ready = false`；在 `begin_startup_reconcile()` 与 `begin_startup_rooms()` 若 `self.status == InitializationStatus::ModelReady` 则回退为 `DataReady`。
2. **BMC-2：`bmc_whole_phase_blocker_preserves_earlier_phase`**
   - **根因**：`crates/aios-increment/src/phase.rs:734-749` 的 `mark_failed()` 在 `blocker.blocks_whole_phase()` 分支直接将 `self.current_phase = Some(phase)`，若更早阶段（如 `Meta`）仍有待跑任务或阻断器，会把 `current_phase` 错误后移到 `Design`。
   - **修法**：先执行 `self.blockers.push(blocker)` 与 `failed += 1`，再统一通过 `self.recompute_barrier()` 计算 `current_phase`（始终取最早活跃/受阻阶段），仅当 `current_is_blocked` 为真时将 `status` 置为 `InitializationStatus::Blocked`。
3. **BMC-3：`bmc_retire_covered_window_keeps_phase_in_sync`**
   - **根因**：`crates/aios-increment/src/control_plane.rs:1117-1158` 的 `retire_covered_window()` 从队列移除已覆盖的排队项后，未像 `finish()`（L1166-1173）那样调用 `inner.phase.reconcile_pending(epoch_id, pending)`，导致活动队列已空而 `PhaseCoordinator` 仍停留在 `status=running`、`data_ready=false`、`rescan_requested=false` 的假活态。
   - **修法**：在 `retire_covered_window()` 移除排队项后，按当前 `epoch_id` 重建 pending 列表并调用 `inner.phase.reconcile_pending(epoch_id, pending)`。
- **验证方式**：
  - 移除 `crates/aios-increment/tests/formal_control_plane_bmc.rs` 上 3 处 `#[ignore]`。
  - 运行 `forge test -p aios-increment --test formal_control_plane_bmc`（5/5 通过）及 `forge test -p aios-increment --lib --tests` 全量回归。

---

### P2. `L2` 遗留项：将 `TaskHistory::record` 同步写盘移出 `effect_order_lock`（低风险，~20 分钟）

- **问题根因**：
  - `src/data_interface/increment_host.rs:278-279` 在持有全局 `effect_order_lock` 期间调用 `self.tasks.finish(...)`。
  - 非测试构建下 `TaskRegistry::finish` 会执行 `record_history(entry)`，触发同步目录创建、文件追加写与 `flush`，违背 `src/data_interface/task_registry.rs:1118`「落盘账本在锁外写」的原则。
- **修改方案**：
  1. `src/data_interface/task_registry.rs`：拆出 `pub fn finish_in_memory(&self, task_id: &str, state: TaskState, result: serde_json::Value) -> Option<(TaskEntry, Option<serde_json::Value>)>` 与 `pub fn record_finished_entry(entry: &TaskEntry)`，原有 `finish()` 内部先调 `finish_in_memory` 再在锁外写盘和发事件（对外行为不变）。
  2. `src/data_interface/increment_host.rs`：`apply_task_effects` 处理 `ControlEffect::FinishTaskSucceeded` 时只调用 `finish_in_memory`，将产出的 `TaskEntry` 带到 `effect_order_lock` 外的 `apply_non_task_effects` 中调用 `TaskRegistry::record_finished_entry`。
- **验证方式**：
  - `forge test -p aios-database --lib increment_host`
  - `forge test -p aios-database --lib task_registry`

---

### P3. L2 统一产物复核与实机 E3D 宏清单边界（按需，~10 分钟）

- **统一产物复核**：在完成所选代码修复并重新编译 `aios-database.exe` 后，补跑一遍 `replay_ams8000_stress_room_structure_burst_merge`（约 8 分钟），与 `freeze_race_rollback_storm`、`multi_db_concurrent_burst` 共同构成同一版二进制的全量 L2 实测验收。
- **实机 E3D 宏清单**：`scripts/e3d/increment_suite/manifest.d/T7-stress.json` 包含 8 条依赖本地运行 E3D 3.1 TTY 与 `output/increment-suite/local.json` 的草稿用例，无头环境无法自动执行。

---

## 需决策事项

:::question-multi
本轮修复计划希望纳入哪些修复项？

P0、P1、P2 均为纯代码与单元/形式化测试可快速验证的明确缺陷（总改动量小，预计 1 小时内闭环）；P3 额外包含约 8 分钟的实库房间结构连跳 L2 重跑。

- [x] P0：修复 L4（initial_load 左端归一化）并补齐单测
- [x] P1：修复 3 项 BMC 形式化控制面缺陷并解除 ignore
- [x] P2：将 TaskHistory 同步写盘移出 effect_order_lock
- [ ] P3：最新二进制重跑 replay_ams8000_stress_room_structure_burst_merge

Recommended: P0：修复 L4（initial_load 左端归一化）并补齐单测, P1：修复 3 项 BMC 形式化控制面缺陷并解除 ignore and P2：将 TaskHistory 同步写盘移出 effect_order_lock
:::

:::question
是否需要在本轮纳入 T7-stress.json 的本地 E3D 3.1 实机宏执行？

当前机器未运行 E3D 3.1 交互进程且缺少 output/increment-suite/local.json。三层自动化压测与离线便携契约已覆盖核心增量更新逻辑。

- [x] 暂不纳入，维持无头 L1/L2 与离线便携基线
- [ ] 纳入，待本地启动 E3D 3.1 并配置 local.json 后推进实机录制

Recommended: 暂不纳入，维持无头 L1/L2 与离线便携基线
:::

:::question
所选修复完成并通过独立复审后，如何处理 Git 工作区？

当前仓库与既有工作区改动均未提交、未推送，且保留 stash@{0}。

- [ ] 保持工作区未提交、未推送
- [x] 仅将本轮修复内容做一次本地提交（不推送）

Recommended: 保持工作区未提交、未推送
:::
