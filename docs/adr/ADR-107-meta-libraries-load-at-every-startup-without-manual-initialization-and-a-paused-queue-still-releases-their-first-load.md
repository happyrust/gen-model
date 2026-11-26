# ADR-107：Meta 库（SYST 等）不等手动初始化——每次启动都把从没入过库的那几个放进库里，队列暂停时也放行它们的首载

- 状态：**已接受**（2026-11-26）。计划 `docs/plans/2026-11-26-meta-data-at-startup-plan.md` 经用户在 Plannotator 里审过，两道选择题都定了推荐项。
- 日期：2026-11-26
- 修订：
  - `CONTEXT.md`「初始化准入门」——原写「SYS meta 不豁免——全新部署由一次手动全范围执行引导」，改为 Meta 库豁免。
  - ADR-011 第 9 条（暂停是操作意图）与 ADR-103 决策 3（暂停时只放行节点带出的那一库）——再加一个例外：Meta 库的首载。
- 沿用：ADR-025（阶段屏障：系统库先于设计库）、ADR-078 / ADR-085（MDB 声明来自主项目 SYS，启动时读文件、只存进程内）、
  ADR-058 D8（SYS 元数据由初始化与增量两条常规路负责，不另开引导）。
- 编号：动笔前复查过，ADR-105 在 origin/refactor（协同中继）、ADR-106 在 `feat/048-deploy-dash-vue`（部署面板 Vue 版）。

## 背景

- 用户 2026-11-26 要求：每次部署面板的站点启动后，就把 SYST 等必备数据初始化进数据库。
- 代码本意是「服务启动的首轮重扫把 SYS 元数据当普通库入队首载」（`data_interface/mod.rs`、`manual_update.rs` 里
  `initialize_project_sys_metadata` 的注释），监听限定、调试限定、MDB 范围三道门也都不挡 SYS 元数据。
- 但初始化准入门（2026-09-09 引入，`automatic_discovery_admits`）不看库类型。部署包 `stack.toml` 的 `[init] auto_new = false`
  经 `stack.ps1` 写成后端 `auto_initialize_new_dbnums = false`，新站点启动时 SYST 与设计库一起被判成「等待手动初始化」、
  不入队。现场日志（`_scratch\pbs-rehearsal-r2` 后端）：「[init] 18 个库从未初始化，本轮自动发现不入队
  （auto_initialize_new_dbnums=false …）」。于是 SYST 只会在有人手动执行某个库时「随批」落库。服务不报错，
  因为 MDB 声明启动时直接读 SYS 文件、只在进程内。
- 初始化过的站点另有一道：面板「增量同步」关着（队列持久化暂停，`queue_control:main`）时，启动重扫排进去的
  SYST 窗口一直不出队。面板代理的默认站点（8482）：SYST 水位 1456、文件 1512，那一行从 11-22 16:36 排到
  11-26，`blocked_by_phase = meta`。

## 决策

1. **范围是 Meta 阶段整组**（`DataPhase::of_db_type(..) == Meta`：SYST、DICT、COMM、MISC、GLB、GLOB），不只 SYST。DICT 是
   设计库解析的硬前置（`UdaKeyMap`）；手动执行时这一组本来就永远随批；三道范围门豁免的也是这一组。CATA 不在内：
   启动重扫里它是「目录观察」，按依赖入库（ADR-078 D6、ADR-095 D7）。用户 2026-11-26 选定。
2. **准入门豁免 Meta 库**：`automatic_discovery_admits(db_type, initialized, auto_initialize_new_dbnums, already_queued)`，Meta
   一律准入。全部自动发现路（启动重扫 / 周期对账 / 文件事件 / scope-refresh / 共享盘重挂）都经它，改一处全覆盖。
   `/dbnums` 逐行的 `awaiting_manual_initialization` 复用同一个判定；`/health` 的快照随之不再收 Meta 库。设计库照旧受
   `auto_initialize_new_dbnums` 约束，部署包 `auto_new = false` 的本意（大设计库不随启动全量解析）不变。
3. **暂停只放行首载**（用户 2026-11-26 选定）：Meta 库从没应用过的首载窗口（`ApplyWindow`、左端 1，
   `batch_queue::is_essential_first_load`）在队列暂停时照样出队，行注记 `pause_release = essential`；初始化过的 Meta 库的
   增量窗口、回退重建（`Reinitialize`）与设计库行仍听暂停；暂停标志本身不动。
4. **首载走现成的路**：入队后由 worker 冻结点的 `needs_initial_load` → `initialize_dbnum_baseline` 接管，与手动执行
   同一个基线，不新开 SYS 引导（`sys_metadata_has_no_bootstrap_of_its_own` 钉着）。
5. **暂停中照做换阶段重扫**：Meta 首载跑完，协调器转入 `discovering` 并要求重扫；这一轮重扫本在空闲轮里，暂停时
   空闲轮不跑。worker 主循环在「队列暂停且协调器要重扫」（`InitializationCoordinator::rescan_requested`，只看不取）时
   照做 `rescan_for_phase_or_scope`：重扫只发现、入队，暂停照旧只挡出队；空闲轮其余的活照旧不做。不这样做，暂停
   着的新站点启动会卡在「等 Meta → Design 数据清单」（没有阻断，180 秒降级也不触发）——真机对照里发现、
   当场修掉。

## 没做的

- `startup_autorun = false` 时不放行：那种形态下初始化清单停在「等触发」（`AwaitingTrigger`），阶段闸要求清单在跑，
  放行就得改清单状态的语义；python / CI 夹具（`DbOption-ci.toml` 等）正靠它保证「启动不跑任何批次」。
  部署包生成的站点配置一律 `startup_autorun = true`。
- 内存库（read-through）：按设计不摄入数据，启动重扫整段跳过。
- 不改部署包取值（`auto_new` 仍为 false），只改说明；`/health` 的 `auto_initialize_new_dbnums` 与 `stack.ps1` 的播报字样不动。

## 后果

- 新站点首启多跑 Meta 首载：样例工程 17 个库，2026-11-26 真机对照合计约 11 秒（SYST 8191 本身 0.3 秒）；ADR-103 的 P0
  实测是「17 个系统库 19 秒」。重启时已是最新，不重做。
- 某个 Meta 库读不动（DICT 文件坏、被 E3D 占着）时 Meta 阶段 blocked，之后手动初始化的设计库也过不了阶段闸——
  与此前手动执行「永远随批」时一样；启动等待「受阻且无批次在跑 180 秒降级」照旧。
- 队列暂停时也会有批次在跑（Meta 首载）。部署面板队列表写「放行」，提示「系统库、字典库还没入过库：
  增量同步暂停时也先把它们放进库里」。

## 实施记录（2026-11-26）

- 代码：`increment_manager.rs`（准入门）、`batch_queue.rs`（`is_essential_first_load`）、`batch_scheduler.rs`（`PauseExemptions`、派发门、
  行注记）、`web_service/handlers.rs`（`/dbnums` 名单）、`initialization_phase.rs`（`rescan_requested`）、`batch_worker.rs`
  （暂停中的换阶段重扫）；部署面板 `web/build/e2-queue.js` 与重新拼装的 `dashboard.html`。
- 提交（`fix/meta-data-at-startup-0.1.55`，起点 `pbs/acceptance-0.1.55` 的 `a33e41ac1`）：`4686233d0` 准入门与暂停放行，
  `2a3a6a7cb` 文档，`082592f51` 暂停中的换阶段重扫；同样的提交摘到了本地 `refactor` 上的 `fix/meta-data-at-startup`。
- 验证见 `docs/evidence/2026-11-26-meta-data-at-startup.md`。
