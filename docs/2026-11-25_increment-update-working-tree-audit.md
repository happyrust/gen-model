# 增量更新链路工作树审核（2026-11-25）

- 审核对象：`gen-model` 模型增量更新链路的**当前工作树**。分支 `refactor`，HEAD `5d950b0d4`，加未提交改动（88 个已跟踪文件，+14718 / -1460，另有一批未跟踪文件）。
- 方法：静态源码审核。对照 `docs/diagrams/2026-11-24-increment-update-flow.drawio` 走主链路，逐个读主链路文件的未提交 diff，再回源文件核对上下文。没有编译，没有跑测试，没有起服务。
- 行号取自 2026-11-25 的工作树，之后会漂移；符号名是稳定锚。
- 覆盖面见 §1。房间重初始化、模型树数据源、G3 分组三条线的改动没有细审。
- 修复计划：`.planning/2026-11-25-increment-audit-fixes/task_plan.md`。

---

## 0. 结论摘要

两枚水位的推进顺序和连续性闸（ADR-092 D2）没有发现会错盖的地方。有一处在少见条件下会静默留下旧数据（N1），其余是健壮性和口径问题。

| # | 严重度 | 一句话 | 核实程度 |
|---|---|---|---|
| N1 | 中高 | MERGE CHANGES 的基锚滑动在水位落在被并区间中间时不完备：已入库又被抵消的改动不进差分，库和模型停在中间态，没有任何报错 | 读代码推出，未复现 |
| N2 | 中 | 并行根枚举里开库失败是 panic 不是错误；`map_init` 的开库次数随任务分段增长，且不经过远端 I/O 闸 | 代码已核对 |
| N3 | 中 | `DirectSchema::shared()` 把首次失败永久缓存，这次有 15 处调用换成了它 | 代码已核对 |
| N4 | 低 | `SERIAL_FINISH_UNITS` 分支不可达，函数注释与代码对不上 | 代码已核对 |
| N5 | 低 | 回执的 `model_base_sesno` 与实际基锚不再相同；预览左端不看模型水位 | 代码已核对 |
| N6 | 低 | `pause_release` 分不出「暂停前就在跑」和「暂停后放行」，与字段注释不符 | 代码已核对 |
| N7 | 提示 | `scan_index` 多建两张全量表，`scan_index_cached` 常驻 6 份，大库是几百 MB | 估算 |
| N8 | 提示 | 房间边四句删除按解引用谓词写，注释说不会全表扫，需要 EXPLAIN 确认 | 推断 |
| W1 | 工程 | 工作树混着七条线，夹着大面积纯 rustfmt 重排；按源码文本断言的测试要重跑 | — |
| W2 | 工程 | 仓库根有 0 字节的 `NUL` 文件（Windows 保留名） | — |
| V1 | — | 并行枚举判据、#167 快道、位姿属性判定、连续性闸等，核对后未发现问题 | 代码已核对 |

严重度口径：中高 = 后果是静默的数据不一致，但触发条件少见；中 = 失败形状或恢复方式比改动前差；低 = 不影响结果；提示 = 需要确认的成本或口径。

---

## 1. 审核范围

| 工作线 | 主要文件 | 本次 |
|---|---|---|
| MERGE CHANGES 滑动 | `increment_pipeline.rs`、`manual_update.rs`（预览）、`e3d_collector.rs` | 已审 |
| 窗口规划性能（INC-I02） | `window_root_plan.rs`、`e3d_model_service.rs` 的 `scan_index*`、`direct_store.rs`、`frozen_source.rs`、`generation_root.rs` | 已审 |
| 文件事件快道（#167） | `increment_manager.rs` | 已审，新增测试略读 |
| 调度与收尾 | `batch_scheduler.rs`、`batch_worker.rs`、`batch_queue.rs`；`task_end.rs` 未改，核对用 | 已审 |
| 影响面判定与级联 | `model_update_plan.rs`、`model_impact.rs`、`structural_connection.rs` | 已审，主要是新增测试 |
| 清库与回退 | `fast_delete.rs`、`helper.rs` | 已审 |
| 开关与启动 | `options.rs`、`lib.rs` | 已审 |
| 房间重初始化（Spec 036） | `room_reinit.rs`、`room_load.rs`（新文件）、`room_resident.rs`、`room_topology.rs`、`room_model.rs`、`room_anchor_sync.rs`、`room_recompute.rs` | 未审。新增约 6700 行；`room_recompute.rs` 只看了接口变化 |
| 模型树数据源 | `db_tree.rs`（新文件）、`handlers.rs` 的 tree 接口、`direct_tree.rs` | 未审 |
| G3 分组规则 | `group_membership.rs`、`group_exec.rs`、`scosel.rs`、`scosel_eval.rs` | 未审 |
| 接口层 | `handlers.rs`（+1021） | 只看了 `dbnum_model_rebuild`、`dbnum_model_ensure` 里的三处互斥检查 |
| 测试与脚本 | `tests/`、`scripts/`、`tests/fixtures/` | 未审，只读了 `ams7741-merge-window.json` |

---

## 2. N1 · MERGE CHANGES 基锚滑动在水位落在被并区间中间时不完备

### 2.1 相关代码

- `src/data_interface/e3d_collector.rs:118-146`，`resolve_window_anchors`：数据窗的基锚取「起点前最近的留存会话」。这是原有行为。
- `src/data_interface/e3d_collector.rs:151-157`，`retained_sesno_at_or_before`：这次新增。
- `src/data_interface/increment_pipeline.rs:1134-1160`，`apply_one`：这次新增，把模型计划的基锚滑到不晚于水位的最近留存会话。
- `src/data_interface/manual_update.rs:5284-5297`：这次新增，预览用同一判据。
- `src/data_interface/e3d_collector.rs:704-713`：候选来自基锚与目标两端的索引差分。
- `src/data_interface/e3d_collector.rs:829-837`：`Modified` 候选在基侧与目标侧内容相同时只记 `unchanged_rewrites`，不出操作。

### 2.2 问题

记滑到的留存会话为 R，水位为 S，窗口右端为 T，R < S < T。两个半边做的都是 R 与 T 两端的差分，但库里是 S 时刻的状态，不是 R 时刻的。差分只在下面两种情况下够用：库的状态恰好等于 R 时刻的状态；或者 R 到 S 之间库已经应用的改动，在 S 之后没有被抵消。

R 到 S 之间已经入库、S 之后又被抵消掉的改动不会出现在差分里。以 `increment-change-types.md` 里那条链为例（留存 1、237、238、262、263，水位 200）：

- 会话 150 新建一个 EQUI 并生成了模型，会话 220 把它删了。会话 1 和会话 263 里都没有这个元素，差分里没有它，库里的 `pe` 行和模型行会一直留着。
- 会话 150 改了某个元素的 POS，会话 220 改回原值。差分把它判成位置变了、内容相同，不出操作，库和模型停在会话 150 的位置。

模型半边同理：`roots_S` 取自会话 R，`roots_T` 取自会话 T，先增后删的根两头都不在，进不了 `delete` 桶。

### 2.3 为什么以前不会这样

按这次新增的注释（`increment_pipeline.rs:1135-1138`），改动前水位被并掉时 `DbSet@S` 的 Exact 打开会报错，整窗停跑。数据半边虽然会滑动，但模型计划先失败，属性也不落库。改动后两个半边都放行。

ModelOnly 那条路没有变：`reconcile_startup_window` 开窗失败时退到全部根按过期重排（`window_root_plan.rs:3067-3080`）。

### 2.4 现有用例为什么没测到

- `tests/increment_replay/cases/ams7741-merge-window.json`（INC-T04）：初始化到会话 2 之后直接把三枚水位 seed 成 75。库里实际是会话 2 的状态，正好等于滑到的基锚，是差分够用的那种情况。
- `a_merged_base_session_slides_the_window_open`、`a_merged_model_floor_slides_to_the_retained_anchor`：只钉锚点怎么算。
- `docs/specs/incr-gen-audit-aux/increment-change-types.md:260`，CT-W6 行写「被并变化重报不丢」。这句话对水位之后的变化成立，没有覆盖水位之前已入库、之后被抵消的变化。

### 2.5 触发条件与核实程度

要同时满足：服务落后于文件；落后期间有人做了 MERGE CHANGES，把水位所在会话并掉；被并区间里水位前后的改动有相互抵消的。服务一直追平时做 MERGE 不会触发。

这一条是读代码推出来的，没有复现。

2026-11-25 补记：用离线夹具测试 `tests/merge_window_midpoint.rs` 在 ams7741 上试过，复现不出来。这条链从会话 2 到 91 的净差分碰到了库里全部 20 个元素，没有「窗口没碰到」的元素，所以测不到；它不是反证。要复现，需要一条带抵消改动的 MERGE 链。

### 2.6 建议

先补一条这个形状的回放用例，确认问题存在。修法有两个方向：水位会话不在链上时不滑动，直接判整库重建；或者保留滑动，把库里 `sesno > R` 的行并进候选，按 T 端重写或删除。取舍见修复计划。

---

## 3. N2 · 并行根枚举里开库失败是 panic

位置：`src/data_interface/window_root_plan.rs:1386-1482`，`enumerate_generation_roots_parallel`，这次新增。

- `build_local` 里是 `open_pinned_set(...).expect("pin db for root enumeration")`（1402 行）。引导句柄 `bootstrap`（1404 行）和 `map_init` 的每个分段都走它。
- 规划跑在 `spawn_blocking` 里（`build_model_update_plan_from_window`，2498-2560 行），panic 会被 `map_err` 成 `window root planning task failed`，进程不会死。但 `apply_one` 那里是整窗失败，原因只剩 panic 文本；ModelOnly 那条路退成整库重排。
- 原来的串行路径用的是调用方已经打开的 `base` 和 `target`，开库错误走 `Result`。

附带两点：

- `map_init` 的初始化函数按 rayon 的任务分段调用，不是按线程。挂起单元不少于 64 个，开库次数最多能到这个数。
- 这些读不经过 `remote_io_permits`。这次的 #167 改动专门要求快道上的远端 I/O 都过闸，窗口规划这边的并发度却由 rayon 线程数决定。项目文件在共享盘上时值得量一下。

建议：`build_local` 返回 `Result`，在分段闭包里把错误传出来；量一次实际开库次数和耗时，再决定要不要限制分段或过闸。

---

## 4. N3 · `DirectSchema::shared()` 把首次失败永久缓存

位置：`src/data_interface/direct_store.rs:556-567`。`OnceLock` 里存的是 `Result<Arc<DirectSchema>, String>`，文档注释写明「首调失败把错误信息钉住，之后照旧报」。

`shared()` 在 HEAD 已经存在。这次的变化是调用面：15 处从 `open_from_env()` 换成了它。

| 文件 | 处数 |
|---|---|
| `fast_model/e3d_model_service.rs`（含 `E3dModelService::from_current`） | 5 |
| `data_interface/element_attributes.rs` | 3 |
| `data_interface/e3d_collector.rs` | 2 |
| `data_interface/mdb_membership.rs`、`model_dbnum_ensure.rs`、`model_refresh.rs`、`on_demand_db.rs`、`read_through.rs` | 各 1 |

另外 `enumerate_generation_roots_parallel` 的新代码也调它。

以前一次打开失败，下次调用还能成功。现在首调失败后，这些路径在进程重启之前全部失败。如果模板目录可能放在网络盘上，或者首调可能发生在配置就绪之前，建议只缓存成功结果。

---

## 5. 次要问题

### N4 · `SERIAL_FINISH_UNITS` 分支不可达

`window_root_plan.rs:1411` 的循环条件是 `!frontier.is_empty() && frontier.len() < PARALLEL_TARGET_UNITS`。循环退出时前沿要么为空，要么不少于 64。1451 行的 `frontier.len() <= SERIAL_FINISH_UNITS`（8）不会成立。

小树实际是前沿展开阶段自己走完的，结果没错。函数注释里「树太小、前沿走尽了还凑不够宽度时余下的走原串行 DFS」和代码对不上。

### N5 · 回执的 `model_base_sesno` 与实际基锚不再相同

- `manual_update.rs:6422-6428` 的注释写它与 `apply_one` 内部算出的 `base_sesno`「逐位相同」，值是用 `model_plan_base_sesno` 重新算的未滑动值。`apply_one` 现在会在这之后再滑一次。
- 连续性闸（`task_end.rs:136-144`）拿回执值和库上 `model_sesno` 比，`base <= model_sesno` 才盖。滑动只会让实际左端更早、覆盖更宽，所以闸仍然安全，不会跳盖。问题只在任务历史里记的左端不是实际用的那个。
- 预览（`manual_update.rs:5284`）的左端是 `start - 1`，不看模型水位；执行用的是 `model_plan_base_sesno(start, model_floor)`。模型落后时预览报的单元会比执行少。这个差异在 HEAD 就有，不是这次引入的。
- 预览读会话链失败用 `.ok()` 吞掉（`manual_update.rs:5288-5297`），没有 warning。

### N6 · `pause_release` 对在跑的行分不出先后

`batch_scheduler.rs:1437-1458`。暂停时，带 `node_origin` 的在跑行一律标 `node_generate`，阶段早于带标记排队行的在跑行一律标 `prerequisite`。代码没有记录这一行出队时队列是否处于暂停，所以暂停前就在跑的行也会被标上。`RowNotes::pause_release` 的字段注释写的是「暂停前已经在跑的普通行都没有」。只影响面板文案。

### N7 · 索引的内存

`SourceIndex` 多了 `locations` 和 `noun_hashes` 两张全量表（`e3d_model_service.rs:1316` 起），`scan_index`（5866 行起）每次都建。`scan_index_cached`（5910 行起）常驻 6 份，注释估一份几十 MB。

四个调用点（`window_root_plan.rs:1711`、`1717`，`room_resident.rs:1556`，`room_topology.rs:972`）都带明确会话号。历史会话不可变，缓存键（规范路径、文件戳、会话号）成立。需要确认的只是大库占满 6 格时几百 MB 的常驻内存在不在预算内。

### N8 · 房间边删除谓词

`fast_delete.rs:387-400` 新增了按 `out.dbnum` 删 `room_relate` 和 `room_panel_relate` 的两句，`render_model_face_wipe` 和 `render_model_face_verify` 同步。`render_rollback` 不删 `pe` 行（同文件 319 行起的文档），所以两端解引用都有效，逻辑成立。

注释说这种写法「不退化成边表全扫」。按我对 SurrealDB 的理解，`in.dbnum`、`out.dbnum` 这类解引用谓词用不上索引，四句都是全表扫。回退和清库是低频路径，影响不大，建议跑一次 EXPLAIN，把结果写进注释。

---

## 6. 工作树

### W1 · 多条线混在一起，夹着大面积格式重排

88 个文件的未提交改动里至少有七条线：增量测试收口、#167 快道、MERGE CHANGES、INC-I02 性能、房间重初始化、G3 分组、模型树数据源。

其中有大面积纯 rustfmt 重排。`manual_update.rs` 的 +128 / -88 里只有预览那十几行是逻辑；`window_root_plan.rs` 的 `std::thread::scope` 块约 150 行只是缩进变化。

仓库里有不少按源码文本断言的测试（`include_str!` 加 `contains`，有的断言串里带换行和缩进，例如 `window_root_plan.rs:4594`）。格式重排后要整体跑一遍。

建议格式化单独提交，各条线分开提交。

### W2 · 仓库根的 `NUL` 文件

`git status` 里有未跟踪的 `NUL`，0 字节。这是 Windows 保留设备名，`git add -A` 会出错。

---

## 7. V1 · 核对过、未发现问题的部分

- **并行枚举的判据**与 `enumerate_from_seeds`（`generation_root.rs:628-674`）逐项一致：claim 的时机、DBMETA / DBMDAT 整支剪除、发射条件、`inside_delivery` 的传递、成员顺序。每个 WORL 根各用一份 claim 集，与串行的 `enumerate_generation_roots_in_subtree` 相同。
- **#167 快道的三处改动**：`try_remote_io` 让读头线程异常变成整轮报错；探针缓存只在 `DirtySweepVerdict::Done` 时推进；只有遮蔽记录时经 `merge_shadowed` 并入活动 epoch。
- **位姿属性判定**：`structural_connection.rs` 的 `is_placement_attr` 改用 `PLACEMENT_ATTRIBUTES` 加字典 DCHC=3。字典里 DCHC=3 共 3 条（`model_impact.rs:348` 的注释），按现有测试就是 POS、ORI、BFORI，与原名单等价。
- **连续性闸**：`task_end.rs:139-144`。N5 里说明了滑动之后它为什么仍然安全。
- **ModelOnly 开窗退化留声**：`batch_worker.rs:3873-3882` 把 `planned.degraded` 写进任务 warnings。
- **数据半边与模型半边的基锚判据一致**：都是起点前最近的留存会话。

---

## 8. 未覆盖与后续

- 房间重初始化、模型树数据源、G3 分组三条线没有审。
- N1 需要用例复现后才能定级。
- N2 的开库次数、N7 的内存、N8 的查询计划都需要实测。
- 修复顺序和需要拍板的选择见 `.planning/2026-11-25-increment-audit-fixes/task_plan.md`。

---

## 9. 处置结果（2026-11-25 当天）

过程与数字见修复计划 §8，这里只列结论。没有动 git。

| # | 处置 | 验证 |
|---|---|---|
| N1 | 已修。数据水位、或落后的模型水位不在会话链上时，执行体在冻结点判整库清空重建；`apply_one` 的基锚改由 `model_plan_base_on_chain` 落到链上 | 两条单测；L2 回放 INC-T04 改成三步后连绿两次。原始形状（被并区间里有被抵消的改动）仍然没有数据能复现 |
| N2 | 已修，开库失败返回错误。开库次数量了：ams7997 上 66 次，等于每个挂起单元开一次 | 单测加 live 测试 |
| N3 | 已修，只长期缓存成功，失败冷却 30 秒 | 单测 |
| N4 | 已删不可达分支 | ams7741、ams7997 串并行对拍 |
| N5 | 随 N1 收掉：回执的模型左端与 `apply_one` 的基锚同源；预览读链失败出 warning。预览左端不看模型水位没改 | 单测里的接线钉；回放步 1 模型水位正常盖到 76 |
| N6 | 只改了注释 | 无 |
| N7 | 量了：约 92 字节 / 元素；ams7997 是 15.4 MiB，335 万元素的库是 292 MiB。缓存格数没动 | live 测试 |
| N8 | 确认是整表扫，改了注释 | `docs/evidence/2026-11-25-room-edge-delete-explain.md` |
| W1 | 交了文件清单与提交顺序 | 修复计划 §9 |
| W2 | 给了删除命令，没有执行 | 修复计划 §9.4 |

补记两条审核当时没看出来的：

- §2 把 `apply_one` 里的滑动只当成「水位被并掉」的处理。它同时还管着一种正常形状：水位在链上，下一窗的左端是被并区间之后的第一个留存会话，算术上的 `start - 1` 不在链上。N1 的第一版修法把滑动整段换成报错，L2 回放里这种窗口直接失败停跑，之后才改成现在的写法。
- N5 说连续性闸「仍然安全」是对的。但在上面那种正常形状下，回执带的算术基锚会让闸白白拒盖一次模型水位，要靠后面的 ModelOnly 补。现在回执带的是落到链上的值。
