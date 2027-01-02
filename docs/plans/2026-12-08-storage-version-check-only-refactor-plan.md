# 重构计划：彻底移除 `storage_upgrade`，统一以 `aios_core` 为唯一版本来源并仅做启动版本检验

> 日期：2026-12-08
> 状态：**已落实代码、测试与文档修改，待独立复审最终通过**
> 依据：用户拍板——「`storage_upgrade` 都可以去掉了，只保留版本检验」；「数据库的版本信息应该是在 `aios-core` 里面定义，服务启动的时候就做版本检查保证兼容」。

---

## 1. 背景与收口目标

1. 此前虽在启动路径停止了自动触发升级，但 `gen-model` 与 `rs-server` 仍残留 `storage_upgrade` 模块、`POST /api/v1/storage-version/upgrade`、`POST /api/metadata/database/upgrade`、进度账表及前端升级进度条/按钮，导致代码复杂度与运维心智负担居高不下。
2. 此次彻底删除两仓全部 `storage_upgrade` 实现，只保留基于 `aios_core::model_storage` 与 `aios_core::function` 单一真相源的启动期版本检验与全新空库写版本逻辑。

---

## 2. 目标架构与职责边界

| 组件 | 唯一权威 / 职责 | 启动行为 | 不兼容处置 |
|---|---|---|---|
| `aios_core::model_storage` & `aios_core::function` | 定义全局唯一的 `MODEL_STORAGE_VERSION` 与 `CURRENT_SCHEMA_VERSION` | 由库与双服务共同引用 | 版本常驻 `storage_version:current` |
| `gen-model` (`aios-database`) | 维护与校验 `storage_version:current`（已删除 `storage_upgrade` 与 HTTP 升级接口） | 写 `pe` 前核对版本；仅当无 `version` 且无 `pe` 行时立即写入（瞬态失败由 `run_batch_worker` 主循环无门槛重试） | 记录日志与 `/health.storage_version`（仅含 `expected / stored / caught_up / shape / rebuild`），不清空或覆盖已有数据 |
| `rs-server` | 启动硬校验 `storage_version:current.version` 与 `schema_version`（已删除 `storage_upgrade` 与 `metadata/database/upgrade`） | 严格模式下校验不一致直接拒绝启动 | 退出并报错（含 `MODEL_STORAGE_VERSION_MISMATCH` / `SURREAL_SCHEMA_MISMATCH`） |
| `deploy-dash` (`stack.rs`) | 展示精确版本不兼容原因并门控首次自动暂停 | `pending_initial_pause` 等待 `caught_up && startup_settled` | 优先报版本不兼容与改名留底方案，已移除 `upgrade` 状态解析 |
| `scripts/stack/stack.ps1` & `linux/stack.sh` | 一键起停编排与状态诊断 | `stored != null` 时优先保留 `old`/`newer` 判断 | 已移除 `upgrading`/`upgrade-failed` 状态与 `upgradeRequired` 依赖 |
| `rs-server/web/metadata` | 元数据只读库版本看板 | 展示 `架构 stored/expected`、`兼容/不兼容` 状态与库水位表 | 已移除 `upgrade()` 动作、进度条与升级按钮 |

---

## 3. 重构实施清单

1. **`gen-model` 核心与服务端**：
   - 将启动空库落标与版本检验函数合入 [storage_version_reconcile.rs](../../src/data_interface/storage_version_reconcile.rs)，删除 `src/data_interface/storage_upgrade.rs` 与 `mod.rs` 导出。
   - 更新 `bootstrap.rs`、`startup_reconcile.rs`、`batch_worker/runner.rs`、`batch_worker.rs`、`batch_worker/tests/part2.rs`、`manual_update.rs` 与 `fast_delete.rs`（移除升级清库路径）。
   - 从 `crates/aios-server` 移除 `/api/v1/storage-version/upgrade` 路由与 `/health.storage_version` 的 `upgrade` / `upgrade_required` 字段，同步清理 `python/aios_client.py`。
2. **`rs-server` 服务端与前端**：
   - 删除 `rs-server/src/storage_upgrade.rs`，将 `aios_database_url()` 并入 `db_mode.rs`，新增 `verify_startup_versions()`，清理 `StorageUpgradeMode` / `StartupDecision`。
   - 清理 `main.rs`、`plant_ui.rs`、`datacenter/`、`metadata_web/{mod.rs,database.rs,tests.rs}`（移除 `/api/metadata/database/upgrade` 路由与 `upgrade` 状态）。
   - 同步精简 `web/metadata/src/api/database.ts`、`DatabasePanel.vue`、`TopBar.vue` 与 Vitest 单测。
3. **运维面板、脚本与文档**：
   - 清理 `deploy-dash` `stack.rs`、`scripts/stack/{stack.ps1,linux/stack.sh}` 及其测试。
   - 更新 [ADR-091](../adr/ADR-091-model-storage-version-is-per-dbnum-and-old-data-is-regenerated.md)、[web-service-api.md](../specs/web-service-api.md) 与本计划。

---

## 4. 验收门禁

1. `gen-model` 全仓关键检查：`forge --llvm check --lib --bin aios-database -p aios-server` 无错误；`storage_version_reconcile`、`batch_worker::tests::part2`、`fast_delete::tests`、`aios-server --lib` 全部通过。
2. `PYTHONPATH=python python -m pytest python/tests/test_client_offline.py`、全量 Stack 测试（`scripts/stack/tests/Run-StackTests.ps1`）、`bash -n scripts/stack/linux/stack.sh` 与 `scripts/check_repo_invariants.py` 全部通过。
3. `deploy-dash` 与 `deploy-dash-agent` 的 `data::stack::tests` 全部通过。
4. `rs-server`：`forge --llvm check --bin rs-server`、`db_mode::tests`、`metadata_web::`、`datacenter_read_set_guard_test` 与 `npx vitest run tests/unit/database.test.ts tests/unit/database-panel.test.ts` 全部通过。
5. `thermo-nuclear-review` 独立审查通过（`VERDICT: APPROVE`）。
