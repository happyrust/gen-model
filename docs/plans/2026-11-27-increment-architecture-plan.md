# 增量更新架构改进：队列行、房间半边、联动更新、水位行、dbnum 任务、观察分析、暂存 seam（开发计划）

- 日期：2026-11-27
- 状态：已批准，尚未实施。第 1 轮的六个问题，用户都选了推荐答案；第 2 轮用户整体点了批准，没有逐题作答，也没有批注，三个问题按文稿里写明的约定算作推荐答案。开工等用户另外发话。
- 需求原话：「使用 improve architecture skill 分析当前的增量更新有哪些可以优化的」之后：「全部都要考虑。目前我们先使用 plannatator 详细规划出重构方案。」
- 我的理解：给 11-27 那次架构审核的七个候选定一份重构开发计划：按什么顺序做，每一期改哪些文件，怎么验收，出了问题怎么退。这份文档只是计划，不含代码改动。
- 范围：`src/data_interface/` 下增量更新这条链（发现、队列、dbnum 任务、窗口选根、收尾），加上 `src/fast_model/`、`src/web_service/`、`python/src/` 里被牵到的调用方。每一期都不改行为：HTTP 接口、任务回执的 JSON、`DbOption.toml` 的开关、环境变量、控制台和日志的行文，一律不变。
- 代码基线：主线 `origin/refactor` @ `38c7d5457`。文中路径都从仓库根写起；行号按这个基线，是脚本用 `git show` 读出来的。每一期开工前按最新的主线重对一遍。
- 核对方式：行号、函数名、调用处的计数由只读脚本按基线提交读出；附录的测试清单也是脚本生成的。文件路径用 `sigmap verify-plan` 核对过：引用的 71 个文件里，报缺失的 9 个都是本计划要新建的，另有一条「范围偏大」的提醒。sigmap 用的是主工作区的索引，比主线旧，行号不在它的核对之内。
- 评审记录：分两轮在 Plannotator 里审过，文稿和结果在仓库根的 `.context/plan/` 目录下（`.context/plan/increment-arch-round-1.md`、`.context/plan/increment-arch-round-2.md` 和各自的 `-result.json`，不进版本库）；架构审核报告也存了一份在那里（`.context/plan/increment-arch-review.html`）。定下的点汇总在第 9 节。

## 1. 要达成什么

1. 排一条队列行只用说意图。17 个字段怎么填、三种 ModelOnly 怎么区分，只写在一处。
2. 房间半边有自己的 interface。任务在开工和收尾各问它一次；准入链只拼一处，任务和欠账清扫器共用。
3. 加一路级联不用改窗口选根；同一个修法不再在三个文件里各写一遍。
4. 写水位行的语句只在一个 module 里渲染，写完内存镜像一定作废。
5. dbnum 任务的阶段顺序只写在一处，能在任务的 interface 上测，不再靠读源码文本来钉。
6. 「入不入队、按什么意图」的裁决只有一份，自动重扫、人工执行、预览、冻结点复核共用。
7. 暂存窗口退役后剩下的那个 seam 拆掉。

这七条来自 11-27 架构审核的七个候选：

| 编号 | 候选 | 在本计划里 |
|---|---|---|
| 01 | 房间半边收成一个 deep module | 第 2 期 |
| 02 | 给 dbnum 任务一个自己的 module | 第 5 期，做到「立成独立 module」，不做「依赖传入」 |
| 03 | 联动更新收到一个 seam 后面 | 第 3 期，两步都做 |
| 04 | 观察分析只留一份 | 第 6 期，只收裁决；ADR-035 的收集层仍按它自己的计划做 |
| 05 | 队列行按意图造 | 第 1 期 |
| 06 | 水位行只留一个写者 | 第 4 期 |
| 07 | 拆掉暂存 seam | 第 7 期，接着 spec 035 的 P3 收尾 |

## 2. 现状（只读核对）

| 环节 | 现在的样子 | 位置 |
|---|---|---|
| 队列行 | `DiscoveredBatch` 有 17 个字段，生产代码里手写它的地方有 13 处，分在 8 个文件；三种 ModelOnly 只靠 `model_start_sesno` 取哪个数来区分 | `src/data_interface/batch_scheduler.rs:37`；手写处见 4.1 |
| 房间半边 | 开工六步在两个执行体里各写一遍；准入链在两个执行体和欠账清扫器里各拼一遍，共三份；收尾的分派和盖章在 `src/data_interface/batch_worker.rs` | `src/data_interface/batch_worker.rs:3549`、`:4167`、`:3125`；`src/data_interface/room_recompute.rs:2370` |
| 联动更新 | 三路级联各有同名的方法，没有共同的 trait；窗口选根有 36 行按名字点它们；#329 同一个修法在三个文件各写了一遍，共加 609 行 | `src/data_interface/window_root_plan.rs:750`、`:1538`、`:2096` |
| 水位行 | 9 个文件各自拼 SQL 写 `dbnum_watermark`；写完作废内存镜像靠各处自己记，17 处调用分在 7 个文件，另有两处写完不作废 | 见 4.4 的表 |
| dbnum 任务 | 一个任务经过三个文件里的一串函数；`execute_frozen_batch` 用 6 个局部布尔串起各阶段；数据半边挂在 `AiosDBManager` 上却不用它的字段 | `src/data_interface/batch_worker.rs:1549`、`:2043`；`src/data_interface/manual_update.rs:5954` |
| 观察分析 | 同一套入队裁决在四处各走一遍；`discover_batch` 有两份几乎一样的；「开 epoch、装清单、入队」的收口有两份 | `src/data_interface/increment_manager.rs:6957`、`:9070`、`:9414`、`:9178`；`src/data_interface/manual_update.rs:5427`、`:5182` |
| 暂存 seam | `staging/` 还有 7 个文件、4,045 行；`active_data_db()` 恒返全局库，生产代码仍有 15 个文件、45 处引用这个目录 | `src/data_interface/staging/mod.rs:48` |
| 测试 | 本计划要动的文件里，有 159 条测试用 `include_str!` 读源码文本再断言；`src/data_interface/batch_worker.rs` 46 条，`src/data_interface/manual_update.rs` 34 条，`src/data_interface/increment_manager.rs` 33 条 | 附录 |

## 3. 已知限制（影响取舍，先说清）

1. **主工作区有一大批主线上没有的改动。** `D:\work\plant-code\old\gen-model` 的本地 `refactor` 停在 `b38334d05`，比主线少 205 个提交；另有 88 个已跟踪文件没提交（+15,200 / −1,479 行）和一批新文件，内容是房间重新初始化（spec 036，任务表 52 条全勾）和增量测试用例两条线。它们改的正是本计划要搬的文件，所以排成第 0 期，先落地。
2. **读源码文本的测试有 159 条。** 函数一搬家它们就红，哪怕行为没变。评审时定的办法是逐期列清单：能在新 interface 上写成行为测试的就替换，写不成的改到新位置，清单随那一期的 PR 给用户过目。
3. **在飞的分支不少。** 定计划时，相对主线还没合入、近 14 天动过的本地分支有 59 条（不含 wip 和备份），其中 19 条改到 `src/data_interface/batch_worker.rs`，17 条改到 `src/data_interface/window_root_plan.rs`，17 条改到 `src/data_interface/increment_manager.rs`，8 条改到 `src/data_interface/room_recompute.rs`，7 条改到 `src/data_interface/manual_update.rs`。这个数偏大，里面有汇总分支和发版分支。
4. **本机的编译和回放有前提。** 默认的 `D:\Rust\target` 被常驻的开发服务占着，每一期的工作树要用单独的 `CARGO_TARGET_DIR`。L2 回放要本机的真项目目录做影子根，全档判绿的墙钟下限是 1,000 秒。
5. **第 7 期有一处在 vendor 里。** `spawn_with_staged_io` 转给 `aios_core::staging::spawn_with_staging_reads`，后者在 old-aios-core，不在本仓。按 `Cargo.toml` 钉的版本核过：没有暂存读上下文时它就是 `tokio::spawn`。剩下一处确认见 4.7 的 7.2。
6. **这次不做依赖传入。** 当前任务号、当前窗口、冻结源那几个环境取用，和 `src/data_interface/batch_worker.rs` 里 30 处 `::global()`，本计划不动。

## 4. 方案

七个候选分七期，加上最前面的第 0 期。每一期都不改行为。

| 期 | 候选 | 做什么 | 新文件 | 主要改的文件 | 先后 | 读源码的测试 |
|---|---|---|---|---|---|---|
| 0 | | 主工作区那批改动落地 | | | 最先 | |
| 1 | 05 | 队列行按意图造 | | `src/data_interface/batch_scheduler.rs` 和 8 个手写它的文件 | 无 | 6 |
| 2 | 01 | 房间半边 | `src/data_interface/task_rooms.rs` | `src/data_interface/batch_worker.rs`、`src/data_interface/room_recompute.rs` | 无 | 20 |
| 3 | 03 | 联动更新 | `src/data_interface/cascade.rs` | `src/data_interface/window_root_plan.rs` 和三个级联文件 | 无 | 12 |
| 4 | 06 | 水位行 | `src/data_interface/watermark_row.rs` | 9 个写水位的文件 | 在第 5 期之前 | 10 |
| 5 | 02 | dbnum 任务 | `dbnum_task/` | `src/data_interface/batch_worker.rs`、`src/data_interface/manual_update.rs` | 在第 2、4 期之后 | 71 |
| 6 | 04 | 观察分析只收裁决 | `src/data_interface/discovery.rs` | `src/data_interface/increment_manager.rs`、`src/data_interface/manual_update.rs` | 在第 1、5 期之后 | 61 |
| 7 | 07 | 暂存 seam | `src/data_interface/statement_check.rs` | 删 `staging/`，改 `src/fast_model/` 下 8 个文件 | 无，随时 | 2 |

「读源码的测试」是附录里归到这一期的条数；一条测试钉了几期的函数，就在几期里各算一次。第 6 期排在第 5 期之后，是因为两期都要动 `src/data_interface/manual_update.rs`：第 5 期把 `execute_one_dbnum` 搬走，第 6 期再收它里面的冻结点复核。第 2 期和第 3、4 期不抢文件，可以同时做。

### 4.0 第 0 期：主工作区那批改动落地

这批改动由用户那边落到主线（第 2 轮 Q1）。落完以后，本计划按那时的主线把行号重对一遍，再开第 1 期。

### 4.1 第 1 期：队列行按意图造（候选 05）

**现在。** `DiscoveredBatch`（`src/data_interface/batch_scheduler.rs:37`–`76`）有 17 个字段。生产代码里手写它的地方有 13 处，分在 8 个文件：

| 意图 | 手写处 | 各处真正不同的 |
|---|---|---|
| 开窗 | `src/data_interface/increment_manager.rs:9150`（`discover_batch`）、`:9478`（`discover_batch_on`）、`src/data_interface/manual_update.rs:5815`（`enqueue_from_scan`） | 水位、文件最新会话、上一次观察值 |
| 重建 | `src/data_interface/increment_manager.rs:9037`（`reinit_batch`）、`src/data_interface/batch_worker.rs:6001`（`schedule_frozen_source_replacement`）、`src/data_interface/startup_reconcile.rs:172`（`schedule_reinitialize`），以及 `src/data_interface/manual_update.rs:5815` 的人工重新解析那一支 | 谁要求的、窗口右端 |
| 续跑 | `src/data_interface/batch_worker.rs:3990`（`window_remainder_batch`） | 接着上一段提交到的会话 |
| ModelOnly，追平 | `src/data_interface/startup_reconcile.rs:563`、`:892` | 起点是模型水位 |
| ModelOnly，整库重排 | `src/data_interface/generator_reconcile.rs:128`、`src/data_interface/model_rebuild.rs:114` | 起点恒为 0 |
| ModelOnly，只带名单 | `src/data_interface/cross_db_handoff.rs:131`、`src/data_interface/model_coverage.rs:2118` | 名单、目录落款；起点等于文件最新 |

三种 ModelOnly 只靠 `model_start_sesno` 取哪个数来区分。执行侧再用 `whole_library_model_only`（`src/data_interface/batch_worker.rs:3438`）把「起点不大于 0」解回「整库重排」。「只带名单」的行起点等于右端，在 `batch_queue::enqueue` 里区间不成立（`src/data_interface/batch_queue.rs:257`），是 `BatchScheduler::enqueue` 里专门的一支（`src/data_interface/batch_scheduler.rs:605`–`634`）在名单或落款非空时给它排一条退化区间的行。这些都是调用方现在必须知道的约定。

**做完以后。**

- `src/data_interface/batch_scheduler.rs` 里每种意图一个构造函数。调用方只给这种意图真正要的那几样（库号、文件、水位或名单），其余字段怎么填只写在构造函数里。
- 「起点不大于 0 就是整库重排」这句判定和构造函数放在一起，`src/data_interface/batch_worker.rs` 改成问队列行。
- 13 处字面量全部换成调构造函数。

**改哪些文件。**

| 文件 | 改什么 |
|---|---|
| `src/data_interface/batch_scheduler.rs` | 六个构造函数（开窗、重建、续跑、追平、整库重排、只带名单）；`FrozenBatch` 上加「是不是整库重排」的判定；`DiscoveredBatch` 加 `PartialEq`，给对照测试用；文件头注释改掉两句过时的话（见 4.8 第 4 条） |
| `src/data_interface/increment_manager.rs`（`:9037`、`:9150`、`:9478`） | 三处换成构造函数 |
| `src/data_interface/manual_update.rs`（`:5815`） | 这一处同时出开窗和重建两种，拆成两支，各调各的构造函数 |
| `src/data_interface/batch_worker.rs`（`:3990`、`:6001`、`:3438`） | 两处换成构造函数；`whole_library_model_only` 的两个调用方改成问队列行 |
| `src/data_interface/startup_reconcile.rs`（`:172`、`:563`、`:892`）、`src/data_interface/generator_reconcile.rs`（`:128`）、`src/data_interface/model_rebuild.rs`（`:114`）、`src/data_interface/cross_db_handoff.rs`（`:131`）、`src/data_interface/model_coverage.rs`（`:2118`） | 各换成构造函数 |

**三个要点。**

1. **值逐字段不变。** 每一处先写一条对照测试：旧字面量和新构造函数造出来的行逐字段相等，绿了再换。全部换完，对照测试里的旧字面量删掉，留下「每个构造函数造出什么」的断言。
2. **两处整库重排的填法不一样，照原样各自保留。** `src/data_interface/generator_reconcile.rs:128` 把水位和文件最新会话都填成应用水位，`src/data_interface/model_rebuild.rs:114` 都填成文件最新会话。构造函数把这个数当参数收，不替它们统一。见 4.8 第 1 条。
3. **不碰 `BatchScheduler::enqueue`**（`src/data_interface/batch_scheduler.rs:575`，291 行）的合并、冻结、吸收逻辑。

**受影响的测试。** 附录第 1 期 6 条。它们钉的是「只入队、不改库」「只读水位和账本」这类规矩，例如 `rebuild_enqueues_one_model_only_task_and_never_mutates_the_database`、`the_reconcile_only_enqueues_model_only_tasks_and_never_mutates_the_database`。换成构造函数以后多半不用动，开工时逐条确认。

**验收。**

- 新单测：每个构造函数一条，断言 17 个字段。
- `batch_scheduler`、`batch_queue`、`startup_reconcile`、`generator_reconcile`、`model_coverage`、`cross_db_handoff`、`model_rebuild` 现有的用例不改就过。
- 第 7.1 节的门全过。

**退路。** 一个 PR。没有落库格式的变化，回退这个 PR 就回到原样。

### 4.2 第 2 期：房间半边（候选 01）

**现在。**

- 开工六步在两个执行体里各写一遍：对齐房间参照（`refresh_room_reference_before_task`）、冻计算器（`TaskRoomCalculator::freeze`）、读 durable 对齐（`durable_alignment`）、停放链（`parked_for_task`）、换代段（`swaps_for_task`）、ACK 代号（`acked_roots_for_task`）。位置是 `src/data_interface/batch_worker.rs:3549`–`3572` 和 `:4167`–`4201`。
- 两处各自在末尾调 `request_for_task`（`:3632`、`:4345`），再把请求、开工时的房间代号、冻好的计算器放进 `DataBatchTaskResult` 的三个字段（`:1120`、`:1125`、`:1130`），带到收尾段。
- 收尾段在 `execute_frozen_batch` 里（阶段名 `rooms`，`:2295`）：`run_room_recompute`（`:3125`）分派到定向（`run_targeted_room_recompute`，`:3233`，转手给 `room_recompute::recompute_targeted_for_library`，`src/data_interface/room_recompute.rs:2019`）或整库（`run_room_only_recompute`，`:2962`），得到 `RoomRecomputeVerdict`（`:2894`），再由 `task_room_generation_stamp`（`:3381`）定盖不盖房间代号。
- 欠账清扫器自己拼第三份准入链：`plan_debt_sweep_scope`（`src/data_interface/room_recompute.rs:2370`）和 `recompute_dbnum_room_edges_for_debt_sweep`（`:2404`）。

**做完以后。**

- 新文件 `src/data_interface/task_rooms.rs` 就是房间半边。任务在开工时问它一次，拿到一个句柄；模型半边从句柄借计算器；收尾时把句柄交回去，换回一个结论：房间算齐没有，这个库的房间代号盖不盖、盖成哪一代。
- 准入链只拼一处，任务和欠账清扫器都调它。
- `DataBatchTaskResult` 的三个房间字段并成一个句柄。
- `src/data_interface/batch_worker.rs` 里不再出现 `room_recompute::`、`room_reverse::` 和 `RoomRecomputeVerdict`。约 500 行搬走。

**改哪些文件。**

| 文件 | 改什么 |
|---|---|
| `src/data_interface/task_rooms.rs`（新） | 开工六步；准入链唯一的一份；收尾的分派（定向、定不了退整库、整库）、停放槽的清与留、判决和盖章代号。从 `src/data_interface/batch_worker.rs` 搬来：`RoomRecomputeVerdict`（`:2894`）、`library_generation_roots`（`:2942`）、`run_room_only_recompute`（`:2962`）、`settle_room_recompute_failures`（`:3067`）、`run_room_recompute`（`:3125`）、`run_targeted_room_recompute`（`:3233`）、`task_room_generation_stamp`（`:3381`）、`room_generation_stamp_of`（`:3412`） |
| `src/data_interface/batch_worker.rs` | 两个执行体的开工六步各换成一次调用；两处 `request_for_task` 去掉；收尾段的房间那一段换成一次调用；`DataBatchTaskResult`（`:1100`）的三个字段并成一个 |
| `src/data_interface/room_recompute.rs` | `plan_debt_sweep_scope`（`:2370`）和 `recompute_dbnum_room_edges_for_debt_sweep`（`:2404`）改用同一份准入链。`durable_alignment`（`:215`）、`acked_roots_for_task`（`:576`）、`scope_for_task`（`:622`）、`swaps_for_task`（`:714`）、`parked_for_task`（`:724`）、`request_for_task`（`:746`）的调用方只剩 `src/data_interface/task_rooms.rs` |
| `src/fast_model/model_db_adapter.rs` | 逻辑不改。`TaskRoomCalculator`（`:1006`）、`required_room_generation`（`:1500`）、`refresh_room_reference_before_task`（`:1516`）的调用方只剩 `src/data_interface/task_rooms.rs` |
| `src/data_interface/mod.rs` | 登记新模块 |

**四个要点。**

1. **句柄在数据半边之后才造。** 走不走房间半边要看数据落库了没有（`room_half_applies`，`src/data_interface/batch_worker.rs:4388`），所以句柄仍在执行体里造，随结果带到收尾段，只是从三个字段变成一个。
2. **「不适用」也是一种句柄。** Meta 批次、模型半边让位、开关关着，开工都返回一个空句柄，收尾对它直接给「不算、不盖」。现在这些情况散在 `if room_half`、`TaskRoomCalculator::Disabled` 和几个 `Option` 里。
3. **整库重排的 ModelOnly 不再重算一遍**这条例外（`src/data_interface/batch_worker.rs:3626` 一带）跟着搬进收尾，由句柄自己知道是哪种任务。
4. **日志和告警逐字不变。** 搬的函数里有十几句控制台输出和告警，原样带走。

**受影响的测试。** 附录第 2 期 20 条。

- 8 条是借两个执行体的函数体切片，断言别的规矩（写入标记、SYST 重读、会话预算、收尾那一笔），例如 `the_write_marker_lands_before_the_first_write_and_after_the_rollback`。房间半边搬走不改它们的断言，只要切片用的起止函数还在。
- 5 条钉的是这一期不搬的函数（`recompute_targeted_for_library`、`snapshot_rooms_after`、`durable_tube_hits` 等），不受影响。
- 直接钉房间编排的 7 条要处理：`only_a_task_that_speaks_for_the_whole_library_stamps_the_durable_room_generation`、`the_whole_library_eligibility_is_decided_in_one_place`、`meta_batches_skip_the_room_half`、`the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end`、`the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer`、`the_library_recompute_reads_back_the_durable_geometry_of_roots_outside_the_projection`、`debt_sweep_targeted_execution_shares_core_and_clears_only_consumed_parked_after_stamp`。前三条和「退整库」那一条，下面的新行为测试能替掉；其余改到新位置。

**验收。**

- 新行为测试，用 `mem://` 库和现有的投影夹具，只从 `src/data_interface/task_rooms.rs` 的开工和收尾进出：
  - 开关关着：开工给空句柄，收尾给「不算」，不读库；
  - Meta 批次：同上；
  - ModelOnly 任务带着 PANE 变化：收尾发出房间重算。这就是 `src/data_interface/batch_worker.rs:3626` 的注释里漏过的那一条；
  - 整库重排的 ModelOnly：收尾不重算，盖章代号取开工时那一代；
  - 定向定不了：退整库，结论和现在一致；
  - 同一组输入，任务和欠账清扫器拼出的范围相同。
- `src/data_interface/room_recompute.rs`、`src/data_interface/room_reverse.rs` 现有的用例不改就过；`src/data_interface/batch_worker.rs` 里直接调 `run_room_recompute`、`run_targeted_room_recompute` 的用例搬到新位置，断言不改。
- L2 回放里的 `ams8000-equi-room-cross` 必须绿。

**退路。** 分三个提交：先加 `src/data_interface/task_rooms.rs`，只让 ModelOnly 执行体用它；再换窗口执行体；最后换欠账清扫器。任何一步有问题，回退到上一个提交，行为都是完整的。

### 4.3 第 3 期：联动更新（候选 03）

**现在。**

- `WindowRootSources`（`src/data_interface/window_root_plan.rs:750`）按名字持有三路级联：`structural_connection`（`:773`）、`cable_endpoint`（`:778`）、`design_reference`（`:785`）。
- 三个类型各有同名的方法 `off`、`collect`、`expand_touched`、`summary_line`（`src/data_interface/structural_connection.rs:478`、`:529`、`:550`、`:561`；`src/data_interface/cable_endpoint.rs:666`、`:744`、`:756`、`:767`；`src/data_interface/reverse_reference.rs:1196`、`:1311`、`:1361`、`:1378`），没有共同的 trait。
- 窗口选根的生产代码里有 36 行按名字点它们，分在 `collect`（`src/data_interface/window_root_plan.rs:1538`）、`rigid_motion_cascade_off`（`:1990`）、`cascaded_roots`（`:2001`）、`cross_db_cascade_elements`（`:2041`）、`no_model_only_cascades_off`（`:2054`）、`impact`（`:2096`），还有三条计时和三句摘要（`:2574`–`2576`）。
- 「变化的元素怎么展开成级联的起点」三路各算各的。11-20 的 `96a8c4d57`（#329）要让容器和设备的位姿变化沿属主展开到子孙，在三个文件里各写了一遍，共加了 609 行。

**做完以后。**

- 新文件 `src/data_interface/cascade.rs` 给级联定一个 interface：是哪一路、开没开、命中了哪些根、要交给别的库的元素、退化原因、读不出的计数、摘要那一句。三路各实现一遍，各自的统计字段原样留在各自的类型里。
- `WindowRootSources` 持有一个级联集合。上面六个方法改成问集合，不再按名字点。
- 第二步：起点的展开收成一份，三路从同一份起点里各取自己认的类型。单独一个 PR，#329 的用例不改就过才合。

**改哪些文件。**

| 文件 | 改什么 |
|---|---|
| `src/data_interface/cascade.rs`（新） | 级联的 trait；集合：根的并集、跨库元素、哪几路关着、三路是不是全开、退化原因、三句摘要（顺序固定）、各路计时；并行收集三路的那一段从 `collect` 搬来 |
| `src/data_interface/window_root_plan.rs` | `WindowRootSources` 的三个字段换成一个集合；`collect`、`impact`、`cascaded_roots`、`cross_db_cascade_elements`、`no_model_only_cascades_off`、`rigid_motion_cascade_off` 改成问集合；`:2574`–`2576` 的三句摘要改成向集合要 |
| `src/data_interface/structural_connection.rs`、`src/data_interface/cable_endpoint.rs`、`src/data_interface/reverse_reference.rs` | 各实现一遍 trait。第一步不改逻辑；第二步把各自展开起点的代码换成用共用的那一份 |
| `src/fast_model/unit_publish_cascade_target_tests.rs`、`src/bin/cross_root_reference_census.rs` | 前者有 25 处按字段名取三路的结果，后者 1 处。集合提供「按路取回具体类型」的方法，这些地方只改取法 |

**三个要点。**

1. **三句摘要的文字和先后不变。** 它们会进任务的告警。
2. **三个开关各管各的，不合并。** 「三路全开才分桶」（`no_model_only_cascades_off`）和「设计引用没开就不走刚体便宜路」（`rigid_motion_cascade_off`，只看第三路）两条规则原样保留，只是改成问集合。`src/options.rs` 不动。
3. **第二步要对拍。** #329 带来的三组用例必须不改就过；另加一条：同一个位姿变化喂给三路，展开出的起点相同。

**受影响的测试。** 附录第 3 期 12 条。直接钉三路的是 `d10_refuses_to_classify_unless_all_three_cascades_are_on`、`cross_db_cascade_elements_carry_the_supports_a_changed_component_hands_off`、`the_metadata_gate_is_wired_through_plan_update_with_behind_its_switch`；前两条可以换成下面的行为测试，第三条改到新位置。其余几条钉的是 `build_model_update_plan_from_window` 里别的规矩，不受影响。

**验收。**

- 新行为测试：给集合加一个只在测试里用的假级联。选根要把它的根并进受影响的集合，把它的跨库元素交出去；它关着时「三路全开」为假；它报退化时，凭证前移被放弃。
- `increment_cases_registry`、四个离线增量用例（`pipe26229_increment`、`equi_increment`、`hvac_bran_increment`、`ctray_increment`）和 `model_impact` 不改就过。
- 第 7.1 节的门全过。

**退路。** 第一步、第二步各一个 PR，第二步可以单独回退。

### 4.4 第 4 期：水位行（候选 06）

**现在。** 写 `dbnum_watermark:{dbnum}` 这一行的语句，由 9 个文件各自拼：

| 文件 | 函数 | 写的是 |
|---|---|---|
| `src/data_interface/increment_tail.rs` | `render_watermark_advance`（`:78`）、`render_model_root_observation`（`:94`），还有 `:192`、`:194` 两句 | 应用水位、根的观测、空基线凭据 |
| `src/data_interface/task_end.rs` | `render_watermark_update`（`:123`–`225`） | 模型水位、库级目录落款、房间代号；ADR-092 的连续性闸在这里 |
| `src/data_interface/dbnum_state.rs` | `advance_applied`（`:1849`） | 应用水位 |
| `src/data_interface/fast_delete.rs` | `render_rollback`（`:417`）、`render_model_face_wipe`（`:726`）、`render_delete_phases`（`:806`、`:817`） | 回退、清模型面、整库清空 |
| `src/data_interface/room_recompute.rs` | `stamp_dbnum_room_generation`（`:1898`） | 房间代号 |
| `src/fast_model/model_db_adapter.rs` | `stray_room_generation_statement`（`:1427`） | 游离的房间代号 |
| `src/web_service/handlers.rs` | `clear_room_rebuild_edges_on`（`:1081`） | 所有库的房间代号清空 |
| `src/data_interface/window_repair.rs` | `repair_committed_window`（`:276`） | 应用水位（维护工具） |
| `src/data_interface/staging/lifecycle.rs` | `:284` | 提交令牌（随第 7 期删除） |

写完要作废内存镜像，现在靠各处自己记：17 处调用，分在 7 个文件。上表最后两行写完不作废。

**做完以后。**

- 新文件 `src/data_interface/watermark_row.rs` 拥有水位行：写这一行的语句只在这里渲染。每个渲染函数交回两样：语句，和「提交后要作废哪个库的镜像」。调用方把语句拼进自己的事务，提交成功后调一次「已提交」。
- `src/web_service/` 和 `src/fast_model/` 不再自己拼这张表的 SQL。
- 加一条护栏测试：生产代码里只有 `src/data_interface/watermark_row.rs` 出现写这张表的语句。仓库里已经有同样做法的护栏（`src/data_interface/mod.rs` 里的 `legacy_pdms_io_guard`）。

**改哪些文件。** 上表前 8 个文件，每个文件里列出的函数搬进 `src/data_interface/watermark_row.rs`，原处改成调用；`src/data_interface/dbnum_state.rs` 里镜像作废的入口（`:1510` 一带）收成只给 `src/data_interface/watermark_row.rs` 用。`src/data_interface/staging/lifecycle.rs` 不动，等第 7 期删。

**四个要点。**

1. **SQL 文本逐字不变。** 现有用例钉着渲染结果，例如 `src/data_interface/task_end.rs` 的尾事务用例和 `direct_window_replay_parity`。
2. **事务的边界不变。** 语句仍由原来的事务带着提交，这一期只搬渲染和作废。
3. **连续性闸跟着 `render_watermark_update` 一起搬，条件不改。**
4. **`src/data_interface/window_repair.rs:276` 写完不作废镜像，照原样保留。** 见 4.8 第 2 条。

**受影响的测试。** 附录第 4 期 10 条，都钉在 `src/data_interface/fast_delete.rs` 的清库函数、`commit_task_end_on`、`model_coverage_current` 上，断言的是清库顺序和读法，搬渲染函数多半不影响。另有 `src/web_service/room_rebuild_regression_tests.rs` 里 3 处按 `"UPSERT dbnum_watermark:"` 在源码里找位置的断言（`:101`、`:134`、`:230`），房间代号那一句搬走以后要改成断言行为。

**验收。**

- 新行为测试，用 `mem://` 库：每种事实写一次，再读这一行和镜像，两边一致；连续性闸挡下和放行各一条；整库清空以后镜像里没有这个库。
- `task_end`、`fast_delete`、`increment_tail`、`dbnum_consistency`、`direct_window_replay_parity` 现有的用例不改就过。
- 第 7.1 节的门全过。

**退路。** 每个文件一个提交，共 8 个，哪一个都能单独回退。

### 4.5 第 5 期：dbnum 任务（候选 02）

**什么时候开工。** 第 1 到 4 期照常做；这一期等用户说可以了再开，开工前再数一遍还没合入、又改到 `src/data_interface/batch_worker.rs` 和 `src/data_interface/manual_update.rs` 的分支（第 2 轮 Q3）。定计划时这样的分支分别有 19 条和 7 条。

**现在。**

- 一个任务从出队到收尾经过：`run_one_batch`（`src/data_interface/batch_worker.rs:1549`，410 行）→ `execute_frozen_batch`（`:2043`，481 行）→ `execute_frozen_batch_body`（`:4097`，279 行）或 `execute_model_only_body`（`:3492`，169 行）→ `AiosDBManager::execute_one_dbnum`（`src/data_interface/manual_update.rs:5954`，645 行）→ `IncrementPipeline::apply_one`（`src/data_interface/increment_pipeline.rs:1094`，308 行）→ `run_unit_worklist`（`src/data_interface/batch_worker.rs:5000`，465 行）→ `task_end::commit_task_end_on`（`src/data_interface/task_end.rs:290`）。
- `execute_frozen_batch` 里的阶段依次是 `write_marker`（`:2145`）、执行体、`durable_pending`（`:2261`）、`rooms`（`:2295`）、`rooms_after`（`:2342`）、`task_end`（`:2363`、`:2373`），由 6 个局部布尔串起来。
- `execute_one_dbnum` 挂在 `AiosDBManager` 上，但没用它的任何字段，只调了 `Self::stage`。
- `src/data_interface/batch_worker.rs` 有 46 条测试读源码文本，其中 13 条钉在 `execute_frozen_batch` 上；`src/data_interface/manual_update.rs` 有 10 条钉在 `execute_one_dbnum` 上。

**做完以后。**

- 新目录 `dbnum_task/`：
  - `src/data_interface/dbnum_task/mod.rs` 是唯一的入口：冻结批次进，任务结果出。阶段顺序只写在这里。
  - `src/data_interface/dbnum_task/data_half.rs`：现在的 `execute_one_dbnum`。
  - `src/data_interface/dbnum_task/model_half.rs`：两个执行体合用的那一套，加上 `run_unit_worklist` 和它下面的 `run_single_unit`、`run_rigid_motion_units`、`run_unit_publish_units`、`run_model_side_actions`，以及刷盘栅栏那几个。
  - `src/data_interface/dbnum_task/closing.rs`：刷盘栅栏之后到收尾那一笔。6 个布尔收成一个收尾状态。
  - 房间半边是第 2 期的 `src/data_interface/task_rooms.rs`。
- `src/data_interface/batch_worker.rs` 只剩出队循环、panic 隔离、失败记账与停放、空闲轮、存活心跳和日志行的渲染。约 3,000 行搬出。
- 回执类型改名：`ManualUpdateStatus` → `TaskStatus`，`ManualUpdateEvent` → `TaskEvent`，`ManualUpdateProgress` → `TaskProgress`。JSON 不变。这几个类型在 `src/data_interface/` 以外没有引用。

**分五步，每步一个 PR。**

| 步 | 内容 | 说明 |
|---|---|---|
| 5.1 | 模型半边收成一份，仍在 `src/data_interface/batch_worker.rs` 里 | 两个执行体里「模型侧动作 → 并工作单 → `run_unit_worklist` → 补刷 AABB」换成同一个函数；两边的差别（工作项从哪来、失败怎么并进状态）变成参数 |
| 5.2 | 建 `dbnum_task/`，把 `execute_frozen_batch`、两个执行体、模型半边的函数、`TaskEnv`（`src/data_interface/batch_worker.rs:1993`）原样搬过去 | 纯搬家，不改一行逻辑。读源码的测试在这一步改路径 |
| 5.3 | `execute_one_dbnum` 从 `src/data_interface/manual_update.rs` 搬成 `src/data_interface/dbnum_task/data_half.rs` 里的函数 | 10 个参数里的 3 个出参，连同返回值的两样，换成一个结果 |
| 5.4 | 收尾判定收成一处 | 6 个布尔换成一个值；三种出路（初始化自己已经收尾、断库停下留着标记、正常收尾）各写一段 |
| 5.5 | 改名 | 旧名留一期别名，下一期删 |

**四个要点。**

1. **5.2 的提交里只有移动和 `use` 路径。** 在飞的分支变基时，能拿它对照着把自己的改动挪到新位置。
2. **环境信息这一期不动。** 当前任务号、当前窗口、冻结源那几个取用（`active_task_id` 等，`src/data_interface/batch_worker.rs:135`–`172`）和 30 处 `::global()` 都留着。评审时定的是「立成独立 module」，没选「依赖传入」（第 9 节）。
3. **失败注入和延迟钩子原样搬。** `injected_data_batch_failure`（`:1479`）、`delay_before_registry_finish`（`:1513`）、`delay_before_equip_derived`（`:2780`）是 L2 回放在用的。
4. **5.4 之后才换测试。** 到这一步，「水位只在根都刷盘之后盖」「收尾那一笔只发一次」才能在任务的 interface 上测。

**受影响的测试。** 附录第 5 期 71 条，是七期里最多的。

- 5.2、5.3 只改 `include_str!` 的路径和切片用的函数名，断言不动。
- 5.4 之后，钉顺序的那几条换成行为测试。候选是：`the_task_stamps_model_sesno_only_after_its_roots_are_durable`、`the_durable_barrier_is_outside_the_catch_up_gate_and_the_stamp_is_inside`、`commit_task_end_is_called_once_per_task`、`the_write_marker_lands_before_the_first_write_and_after_the_rollback`、`the_task_end_writes_race_the_link_and_a_link_loss_stop_skips_them`、`the_rooms_after_snapshot_is_taken_after_the_durable_fence`。换之前把完整清单给你过目。
- 钉「退役的名字不得出现」的那些（例如 `execute_frozen_batch_body_has_no_staging_fork`）只改路径。

**验收。**

- 5.1 到 5.3：`cargo test --lib` 现有的用例只改路径就过；L2 全档绿。L2 的断言本来就比任务回执，这三步的回执必须逐字段和改之前一样。
- 5.4 的新行为测试，用 `mem://` 库和一个假的模型半边：
  - 有根没刷齐：水位不盖，写入标记收成 `finished`，任务是 `Partial`；
  - 初始化自己收了尾：收尾那一笔不再发；
  - 断库停下：写入标记留 `writing`；
  - 截断窗口：余量排回队列，模型水位不盖到文件最新；
  - 上面每种情况，收尾那一笔各发了几次。
- 第 7.1 节的门全过。

**退路。** 每步一个 PR。5.2 是纯搬家，它之后的任何一步回退，都不影响前面的。

### 4.6 第 6 期：观察分析只收裁决（候选 04）

**现在。**

- 同一套裁决（读判词 → 落观察 → 异常分流 → 定意图 → 查数据支撑）在四处各走一遍：自动重扫（`scan_and_check_file_on`，`src/data_interface/increment_manager.rs:6957`，加上 `discover_batch` `:9070`）、人工执行（`enqueue_from_scan`，`src/data_interface/manual_update.rs:5427`，495 行）、预览（`preview_one_dbnum`，`src/data_interface/manual_update.rs:5182`）、冻结点复核（`execute_one_dbnum` 的前半段，`src/data_interface/manual_update.rs:5954` 起）。
- `discover_batch`（`src/data_interface/increment_manager.rs:9070`，101 行）和 `discover_batch_on`（`:9414`，85 行）几乎逐行相同，只差用全局的库还是传进来的库。
- 「开 epoch、装清单、入队、收养过期行」的收口有两份：`enqueue_discovered`（`src/data_interface/increment_manager.rs:9178`，229 行）和 `enqueue_from_scan` 的末段（`src/data_interface/manual_update.rs:5873` 起）。
- `src/data_interface/increment_manager.rs` 有 33 条测试读源码文本，全部是对整个文件断言。

**做完以后。** 新文件 `src/data_interface/discovery.rs`：

- 一个裁决函数。文件观察进，判词和去向出：跳过并说原因、阻断并说原因、已经追平、按某种意图入队、清库重建、走基线。四个触发方都调它，各自只管自己的差别：人工的子集勾选和重新解析，自动的准入门和停放复核，预览不落观察也不入队，冻结点决定清不清库。
- 一个收口函数。在活动闸里开 epoch、装清单、入队、收养过期行，一口气做完。
- ADR-035 管的收集层不动：`collect_dir_sweep_facts`（`src/data_interface/increment_manager.rs:6262`）和 `sweep_dirs` 里走目录的部分原样。

**分四步，每步一个 PR。**

| 步 | 内容 |
|---|---|
| 6.1 | 合并 `discover_batch` 和 `discover_batch_on` |
| 6.2 | 抽出裁决函数，自动重扫和人工执行的入队先用上 |
| 6.3 | 两份收口合成一份 |
| 6.4 | 预览和冻结点复核改用同一个裁决函数 |

**四个要点。**

1. **四处的差别是有意的，不抹平。** 6.2 开工时先把每一处现在的判定列成表（看哪些条件、按什么顺序、出什么结果），表放进 PR 说明；裁决函数照表实现，差别用「谁在问」这个参数表达。
2. **回执里的文字不变。** 人工执行回执的 `warnings`、`blocked`、`unselected`，自动路径的控制台输出，仍由调用方按裁决结果里的原因拼，拼法照旧。
3. **落观察的时机不变。** 例如「同号多文件先挡，再落观察」。
4. **入队用第 1 期的构造函数。**

**受影响的测试。** 附录第 6 期 61 条：`src/data_interface/increment_manager.rs` 的 33 条，`src/data_interface/manual_update.rs` 里钉 `preview_manual_update` 的 7 条、钉 `enqueue_manual_update` 的 5 条，等等。6.1 和 6.3 之后，对整个文件断言的那些要逐条看是不是还成立。

**验收。**

- 新的表驱动行为测试，用 `mem://` 库。一行一个场景：追平、落后、回退、同号多文件、库类型变了、换了路径、空基线、幽灵水位、人工重新解析、没勾选、不在范围里。列是四个触发方各自应得的结果。
- `project_paths`、`batch_queue`、`batch_scheduler`、`dbnum_state` 现有的用例不改就过。
- L2 回放里的 `ams8000-equi-data-fail-park`、`t4-whole-library-retry-limit`、`db8000-two-delete` 必须绿。

**退路。** 四步四个 PR，各自能单独回退。

### 4.7 第 7 期：暂存 seam（候选 07）

**现在。** `staging/` 有 7 个文件、4,045 行。生产代码引用它的地方：

| 引用的东西 | 处数 | 在哪 | 它现在做什么 |
|---|---|---|---|
| `active_data_db()` | 19 | `src/data_interface/helper.rs`、`src/data_interface/mesh_purge.rs`，`src/fast_model/` 下的 `src/fast_model/aabb_refresh.rs`、`src/fast_model/gen_model.rs`、`src/fast_model/manifold_bool.rs`、`src/fast_model/mesh_generate.rs`、`src/fast_model/pdms_inst.rs`、`src/fast_model/room_model.rs` | 恒返 `aios_core::SUL_DB.clone()`（`src/data_interface/staging/mod.rs:48`） |
| `spawn_with_staged_io` | 17 | `src/fast_model/` 下的 `src/fast_model/concurrency.rs`、`src/fast_model/gen_model.rs`、`src/fast_model/pdms_inst.rs` | 转给 `aios_core::staging::spawn_with_staging_reads`（`src/data_interface/staging/write_context.rs:266`） |
| `active_staging_writes()` | 3 | `src/data_interface/on_demand_model.rs`、`src/fast_model/pdms_inst.rs` | 生产路径上恒空 |
| `replay_safe` 的校验和估行 | 2 | `src/data_interface/pe_batch.rs`、`src/fast_model/manifold_bool.rs` | 还在干活 |
| `query_valid_insts` | 1 | `python/src/exec_api.rs` | 还在干活，python 绑定在用 |
| `lifecycle::resource_snapshots_for` | 1 | `src/data_interface/batch_worker.rs:1927` | 给失败记录填 `staging` 一格，现在恒空 |
| `write_context::DeferredSpatialMutations` | 1 | `src/fast_model/aabb_tree.rs` | 一个类型 |

剩下的引用都在测试里：有几条测试只是借暂存库当 `mem://` 载体。

**做完以后。** `staging/` 目录删掉。生产代码直接拿 `SUL_DB`。写语句的校验和估行搬到新文件 `src/data_interface/statement_check.rs`。spec 035 任务表里的 T112 勾掉。

**分五步，每步一个 PR。**

| 步 | 内容 |
|---|---|
| 7.1 | `active_data_db()` 的 19 处换成 `aios_core::SUL_DB.clone()` |
| 7.2 | `spawn_with_staged_io` 的 17 处。它转给的 `aios_core::staging::spawn_with_staging_reads` 在没有暂存读上下文时就是 `tokio::spawn`（定义在 old-aios-core 的 rs_surreal 目录下 staging 模块第 92 行，按 `Cargo.toml` 钉的 `3a3df626` 核过）；gen-model 的生产代码不开暂存窗口。还差一处要确认：old-aios-core 里有两处自己开读上下文（同一目录下 direct 模块第 460 行、inst 模块第 333 行），生成链不在它们里面跑，就换成 `tokio::spawn`；否则留一个薄函数，搬到 `src/fast_model/concurrency.rs` |
| 7.3 | `active_staging_writes()` 的 3 处分支删掉；`DeferredSpatialMutations` 按 `src/fast_model/aabb_tree.rs` 里的用法搬过去或删掉 |
| 7.4 | `replay_safe` 搬成 `src/data_interface/statement_check.rs`；`query_valid_insts` 搬到 `src/data_interface/helper.rs`，`python/src/exec_api.rs` 改引用；`resource_snapshots_for` 去掉，失败记录里的 `staging` 一格保留、恒为空 |
| 7.5 | 删 `staging/` 余下的文件和只测它的用例；借它当载体的测试改用 `table_parity`（`src/data_interface/mod.rs:318`）；更新 spec 035 的任务表 |

**两个要点。**

1. **7.2 单独一步。** old-aios-core 那一头已经只读核过大半（见上表），剩下的一处确认放在这一步开工时做。
2. **失败记录的 JSON 不变。** `staging` 一格留着，值是空的。要不要删这一格，以后单独定。

**受影响的测试。** 附录第 7 期 2 条，钉的都是「退役的名字不得出现」，目录删了它们照样成立。

**验收。**

- `src/` 和 `python/src/` 的生产代码里搜不到 `staging::`。
- python 绑定的离线用例（CI 里 `python-bindings` 那个 job 的 `python -m pytest -m offline`）过。
- 第 7.1 节的门全过。

**退路。** 五步五个 PR。7.5 之前目录还在，前四步哪一步都能单独回退。

### 4.8 不在本计划里

核对时顺带看到四处问题。重构不改行为，所以只记在这里，要不要各开 issue 由用户定。

1. **整库重排的队列行，两处填法不一样。** `src/data_interface/generator_reconcile.rs:128` 把 `applied_sesno`、`file_latest_sesno`、`previous_observed_sesno` 都填成应用水位；`src/data_interface/model_rebuild.rs:114` 都填成文件最新会话。两处都是起点为 0 的 ModelOnly。入队时，ModelOnly 行的左端是起点加 1，右端是填进来的 `file_latest_sesno`，左端大于右端就判成已覆盖、不入队（`src/data_interface/batch_queue.rs:232`–`259`）。所以在应用水位为 0 的库上，两种填法结果不同：前一种不入队，后一种入队。任务真正的目标会话在冻结点重新取文件最新，不看这个数。两处是不是各自有意如此，我判断不了。
2. **有两处写了水位行却不作废内存镜像。** `src/data_interface/window_repair.rs:276`（`repair_committed_window`）和 `src/data_interface/staging/lifecycle.rs:284`。后一处随第 7 期删除。前一处只被独立的维护程序 `src/bin/db_window_repair.rs` 调用，不在服务进程里跑，它自己用不着作废；但服务开着的时候跑它，服务里的镜像不会知道水位被改过。
3. **`discover_batch` 和 `discover_batch_on` 是两份几乎一样的代码。** 这一条在第 6 期的 6.1 里处理；它不用等第 6 期也能单独合并。
4. **`src/data_interface/batch_scheduler.rs` 的文件头注释过时了。** 第 8 行还写着「durable 语义在水位与 `model_update_pending` 表上」，那张表已经随 ADR-065、ADR-071 退役；第 5 到 6 行写着手动和自动「都只调 `BatchScheduler::enqueue`，除此再无第二个入口」，现在造队列行的地方有 13 处。这一条随第 1 期顺手改，只改注释。

另外三件事这次明确不做：

- **依赖传入。** 把 `AiosDBManager` 和全局取用换成从入口传进来，是候选 02 的第三档，评审时没选。
- **ADR-035 的收集层。** 观察队列、分析层单飞、纪元由分析层安装，仍按 `docs/plans/2026-08-19-watch-observation-analysis-split-plan.md` 做。
- **三个级联开关合并，或改任何配置面。**

## 5. 改动清单

| 文件 | 期 | 改动 |
|---|---|---|
| `src/data_interface/batch_scheduler.rs` | 1 | 六个按意图的构造函数；整库重排的判定；文件头注释 |
| `src/data_interface/startup_reconcile.rs`、`src/data_interface/generator_reconcile.rs`、`src/data_interface/model_rebuild.rs`、`src/data_interface/cross_db_handoff.rs`、`src/data_interface/model_coverage.rs` | 1 | 手写的队列行换成构造函数 |
| `src/data_interface/task_rooms.rs`（新） | 2 | 房间半边：开工、准入链、收尾 |
| `src/data_interface/room_recompute.rs` | 2、4 | 欠账清扫器改用同一份准入链；房间代号那一句搬去 `src/data_interface/watermark_row.rs` |
| `src/data_interface/cascade.rs`（新） | 3 | 级联的 trait 和集合 |
| `src/data_interface/window_root_plan.rs` | 3 | 三个级联字段换成一个集合，六个方法改成问集合 |
| `src/data_interface/structural_connection.rs`、`src/data_interface/cable_endpoint.rs`、`src/data_interface/reverse_reference.rs` | 3 | 各实现一遍 trait；展开起点的代码换成共用的一份 |
| `src/data_interface/watermark_row.rs`（新） | 4 | 写水位行的全部语句和镜像作废 |
| `src/data_interface/increment_tail.rs`、`src/data_interface/task_end.rs`、`src/data_interface/dbnum_state.rs`、`src/data_interface/fast_delete.rs`、`src/data_interface/window_repair.rs`、`src/fast_model/model_db_adapter.rs`、`src/web_service/handlers.rs` | 4 | 写水位的语句改成向 `src/data_interface/watermark_row.rs` 要 |
| `src/data_interface/dbnum_task/mod.rs`、`src/data_interface/dbnum_task/data_half.rs`、`src/data_interface/dbnum_task/model_half.rs`、`src/data_interface/dbnum_task/closing.rs`（新） | 5 | 任务的入口、数据半边、模型半边、收尾 |
| `src/data_interface/batch_worker.rs` | 1、2、5 | 两处队列行；房间编排搬走；任务执行体搬走，只剩出队循环、失败记账、空闲轮 |
| `src/data_interface/manual_update.rs` | 1、5、6 | 一处队列行；`execute_one_dbnum` 搬走；人工执行和预览改用共用的裁决和收口；回执类型改名 |
| `src/data_interface/discovery.rs`（新） | 6 | 裁决函数和收口函数 |
| `src/data_interface/increment_manager.rs` | 1、6 | 三处队列行；`discover_batch` 两份并一份；自动重扫改用共用的裁决和收口 |
| `src/data_interface/statement_check.rs`（新） | 7 | 写语句的校验和估行，从 `src/data_interface/staging/replay_safe.rs` 搬来 |
| `staging/` | 7 | 删除 |
| `src/fast_model/` 下 8 个文件、`src/data_interface/helper.rs`、`src/data_interface/mesh_purge.rs`、`src/data_interface/on_demand_model.rs`、`src/data_interface/pe_batch.rs`、`python/src/exec_api.rs` | 7 | 不再引用 `staging::` |
| `src/data_interface/mod.rs` | 2 到 7 | 登记新模块，摘掉 `staging` |
| `CONTEXT.md` | 2、4 等 | 补「房间半边」「准入链」「队列行」等词条，在哪一期落地就在哪一期补 |
| `docs/adr/` 下 ADR-065、ADR-073 | 2、5 | 实施段各追记一句；不新开 ADR |
| `specs/035-kvmem-retire-direct-window-writeback/tasks.md` | 7 | T112 勾掉 |

## 6. 实施顺序（每步单独提交）

| 步 | 内容 | 依赖 |
|---|---|---|
| 0 | 主工作区那批改动落地 | |
| 1 | 队列行按意图造 | 0 |
| 2a | 加 `src/data_interface/task_rooms.rs`，ModelOnly 执行体先用 | 0 |
| 2b | 窗口执行体改用 | 2a |
| 2c | 欠账清扫器改用，收紧可见性 | 2b |
| 3.1 | 级联的 trait 和集合 | 0 |
| 3.2 | 起点的展开收成一份 | 3.1 |
| 4 | 水位行，每个写者一个提交，共 8 个 | 0 |
| 5.1 | 模型半边收成一份 | 2c |
| 5.2 | 建 `dbnum_task/`，纯搬家 | 5.1、4 |
| 5.3 | 数据半边搬过来 | 5.2 |
| 5.4 | 收尾判定收成一处，换测试 | 5.3 |
| 5.5 | 回执类型改名 | 5.4 |
| 6.1 | 合并 `discover_batch` 和 `discover_batch_on` | 1 |
| 6.2 | 抽出裁决函数，自动和人工的入队先用 | 6.1、5.3 |
| 6.3 | 两份收口合成一份 | 6.2 |
| 6.4 | 预览和冻结点复核改用 | 6.3 |
| 7.1 到 7.5 | 暂存 seam，五步 | 0 |

每一步一个 PR，从那时最新的 `origin/refactor` 开分支和工作树，过了第 7.1 节的门再提。每一期开工前重对三样，列在那一期第一个 PR 的说明里：按那时的主线重对的行号；还没合入、又改到这一期文件的分支；重新生成的这一期的测试清单。

## 7. 验证

### 7.1 自动：每一步都跑的门（与 CI 相同，另加 L2）

和 CI 的 `.github/workflows/windows-tests.yml` 里 gen-model 那个 job 相同，每个 PR 提之前在本机先跑一遍。特性都是 `--no-default-features --features ws,gen_model,manifold,project_hd`。

1. `cargo check --locked --bin aios-database`（特性另加 `http_api`）。
2. `scripts/check-production-no-legacy.ps1`、`scripts/Check-LegacyPdmsIo.ps1`、`scripts/Check-LegacyParsePdmsDb.ps1`。
3. `cargo test --locked --doc`。
4. `cargo test --locked --test pipe26229_increment --test equi_increment --test hvac_bran_increment --test ctray_increment --test model_impact`。
5. `cargo test --locked` 分别跑 `--test db8000_two_delete_fixture`、`--test db_session_fixture_selfcheck`、`--test db8000_session_pairs`、`--test baseline_stream_8000 --test read_through_rows_parity`、`--test increment_cases_registry`。
6. `cargo test --locked --lib`，再把特性里的 `project_hd` 换成 `project_hh` 跑一遍。
7. `python -m unittest discover -s tests/python -p "test_*.py"`。

再加本机的 L2 回放：`pwsh -NoProfile -File scripts/replay/Run-L2Replay.ps1`，跑全档。主线上现在有 9 条用例。

全部七期做完以后，L3 整体跑一次。

### 7.2 各期的验收

每一期的验收条目写在第 4 节各期的「验收」里。汇总如下：

| 期 | 新增的行为测试 | 必须不改就过的 | L2 里必须绿的 |
|---|---|---|---|
| 1 | 每个构造函数一条，断言 17 个字段 | `batch_scheduler`、`batch_queue`、`startup_reconcile` 等现有用例 | 全档 |
| 2 | 从 `src/data_interface/task_rooms.rs` 的开工和收尾进出，六个场景 | `src/data_interface/room_recompute.rs`、`src/data_interface/room_reverse.rs` 现有用例 | `ams8000-equi-room-cross` |
| 3 | 用一个假级联钉住选根 | `increment_cases_registry`、四个离线增量用例、`model_impact` | 全档 |
| 4 | 每种事实写一次，行和镜像一致；连续性闸两条 | `task_end`、`fast_delete`、`increment_tail`、`direct_window_replay_parity` | 全档 |
| 5 | 5.4 的五个收尾场景 | 5.1 到 5.3 只改路径就过 | 全档，回执逐字段不变 |
| 6 | 表驱动：十一个场景乘四个触发方 | `project_paths`、`batch_queue`、`batch_scheduler`、`dbnum_state` 现有用例 | `ams8000-equi-data-fail-park`、`t4-whole-library-retry-limit`、`db8000-two-delete` |
| 7 | 无 | python 绑定的离线用例 | 全档 |

## 8. 风险与回退

| 风险 | 应对 |
|---|---|
| 搬家时顺序或条件走了样 | 每一期先补对照测试或行为测试再搬；每个 PR 过 L2 回放；纯搬家的提交里不夹逻辑改动 |
| 读源码文本的测试大面积变红 | 逐期列清单，每条归到「换成行为测试、改到新位置、不用动」之一，清单随 PR 过目 |
| 和在飞的分支撞车 | 每一期开工前重数分支；一个 PR 只搬一块；第 5 期等用户说可以了再开 |
| 日志或回执的文字被改动，影响面板和脚本 | 搬的函数原样带走输出语句；L2 的断言比的就是回执 |
| 第 7 期换掉 `spawn_with_staged_io` 后行为不等价 | old-aios-core 里的实现已经核过，没有暂存读上下文时等价；7.2 开工时再确认生成链不在它自己开的读上下文里跑，否则留一个薄函数 |
| 主线在某一期中途前进 | 每个 PR 提之前变基到最新主线，重跑第 7.1 节的门 |

回退：每一步都是单独的 PR，没有落库格式或线上协议的变化，回退那个 PR 就回到上一步。各期内部的回退顺序写在第 4 节各期的「退路」里。

## 9. 评审里定下的点

第 1 轮（六题，用户都选了推荐答案）：

1. 主工作区那批没提交的改动先落地，排成第 0 期。
2. 候选 02 做到「立成独立 module」：数据半边从 `src/data_interface/manual_update.rs` 搬过来，收尾判定收成一处，回执类型改名，worker 只剩出队循环。不做「依赖传入」。
3. 候选 04 本计划只收裁决；ADR-035 仍按它自己的计划做。
4. 候选 07 排进来，单独一期。
5. 读源码文本的测试逐期列清单，由用户过目。
6. 每一期合入之前过 CI 那一组，加本机 L2 回放；L3 在全部做完以后整体跑一次。

第 2 轮（三题；用户整体点了批准，没有逐题作答，按文稿里写明的约定算作推荐答案）：

1. 第 0 期由用户那边落。
2. 候选 03 两步都做，第二步单独一个 PR。
3. 第 5 期等一个空档再开，前四期照常做。

没有被批注、按文稿算数的几条：

- 七个候选都排进计划。
- 顺序是 05 → 01 → 03 → 06 → 02 → 04，07 单独排。
- 每一期都不改行为；途中发现现有行为有错，另开 issue。
- 每一期的每一步单独一个分支、一个工作树、一个 PR，不在主工作区里做。
- 新文件的名字：`src/data_interface/task_rooms.rs`、`src/data_interface/cascade.rs`、`src/data_interface/watermark_row.rs`、`dbnum_task/`、`src/data_interface/discovery.rs`、`src/data_interface/statement_check.rs`。
- 不新开 ADR；`CONTEXT.md` 在落地的那一期补词条。
- 失败记录里的 `staging` 一格保留、恒为空。

## 10. 附录：读源码文本的测试清单

基线 `38c7d5457`。下面是本计划要动的文件里，所有用 `include_str!` 读源码再断言的测试，共 159 条。

归期的办法：看测试里用来切源码的函数名（`"fn xxx("` 这样的字符串）。这个函数在哪一期搬家，测试就归哪一期；一条测试钉了几期的函数，就在几期里各列一次。没有函数名、对整个文件断言的，按文件归。

这是机器归的初稿。每一期开工时逐条读过，再定是换成行为测试、改到新位置，还是不用动；定下的清单随那一期的 PR 给你过目。

### 汇总

| 归到 | 测试数 |
|---|---|
| 第 1 期 · 队列行按意图造（候选 05） | 6 |
| 第 2 期 · 房间半边（候选 01） | 20 |
| 第 3 期 · 联动更新（候选 03） | 12 |
| 第 4 期 · 水位行（候选 06） | 10 |
| 第 5 期 · dbnum 任务（候选 02） | 71 |
| 第 6 期 · 观察分析只收裁决（候选 04） | 61 |
| 第 7 期 · 暂存 seam（候选 07） | 2 |
| 钉在留在 worker 循环里的函数上（函数不搬；按整个文件切片的断言可能要改路径） | 17 |
| 钉在本计划不动的函数上（列出来备查） | 11 |

### 第 1 期 · 队列行按意图造（候选 05）

**`src/data_interface/batch_worker.rs`**

- `node_rows_keep_moving_under_pause`（`:9456`）：钉在 `run_batch_worker`、`idle_round`、`requeue_window_remainder`

**`src/data_interface/model_coverage.rs`**

- `stale_catalogue_windows_reach_both_exits_and_the_banner`（`:2191`）：钉在 `reconcile_model_coverage_at_startup_inner`、`reconcile_catalogue_versions`、`collect_stale_catalogue_windows`；读的是 `src/data_interface/startup_reconcile.rs`
- `the_catalogue_reconcile_scopes_stamps_before_grouping_and_never_skips_silently`（`:2474`）：钉在 `reconcile_published_root_stamps`、`enqueue_catalogue_cascade`、`latest_design_version`、`reconcile_model_coverage_at_startup_inner`；读的是 `src/data_interface/startup_reconcile.rs`
- `the_coverage_reader_never_touches_a_per_root_table`（`:2662`）：对整个文件断言

**`src/data_interface/generator_reconcile.rs`**

- `the_reconcile_only_enqueues_model_only_tasks_and_never_mutates_the_database`（`:294`）：对整个文件断言

**`src/data_interface/model_rebuild.rs`**

- `rebuild_enqueues_one_model_only_task_and_never_mutates_the_database`（`:167`）：钉在 `start`

### 第 2 期 · 房间半边（候选 01）

**`src/data_interface/batch_worker.rs`**

- `commit_task_end_is_called_once_per_task`（`:6389`）：钉在 `execute_frozen_batch`、`execute_model_only_body`
- `only_a_task_that_speaks_for_the_whole_library_stamps_the_durable_room_generation`（`:6583`）：钉在 `execute_model_only_body`
- `unresolved_hits_that_no_longer_exist_at_the_target_are_ignored_and_the_rest_block_the_targeted_path`（`:6742`）：钉在 `recompute_targeted_for_library`；读的是 `src/data_interface/room_recompute.rs`
- `stuck_hits_whose_whole_ancestor_chain_still_exists_are_out_of_scope_and_ignored`（`:6812`）：钉在 `recompute_targeted_for_library`；读的是 `src/data_interface/room_recompute.rs`
- `the_whole_library_eligibility_is_decided_in_one_place`（`:6895`）：钉在 `task_catalogue_stamps`、`task_room_generation_stamp`
- `the_session_budget_is_wired_into_execute_and_remainder_requeue`（`:7299`）：钉在 `execute_frozen_batch_body`、`execute_frozen_batch`
- `model_stage_gate_covers_batch_and_idle_consumers`（`:7389`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`idle_round`
- `the_write_marker_lands_before_the_first_write_and_after_the_rollback`（`:7450`）：钉在 `execute_frozen_batch`、`execute_model_only_body`
- `a_syst_batch_rereads_the_mdb_declaration_without_booking_a_derived_sync`（`:7590`）：钉在 `execute_frozen_batch`、`execute_frozen_batch_body`、`batch_regen_is_allowed`
- `execute_frozen_batch_body_has_no_staging_fork`（`:8461`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`hold_staged_model_mutation_roots`、`roots_touched_since`、`staged_settlement_revision`、`staged_commit_metrics`
- `the_rooms_after_snapshot_is_taken_after_the_durable_fence`（`:8743`）：钉在 `run_unit_worklist`、`render_batch_finished_line`、`execute_frozen_batch`、`snapshot_rooms_after`
- `meta_batches_skip_the_room_half`（`:9542`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`
- `committed_dbnum_task_runs_model_phase_inline`（`:9578`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`
- `the_task_end_writes_race_the_link_and_a_link_loss_stop_skips_them`（`:10125`）：钉在 `execute_frozen_batch`、`execute_model_only_body`

**`src/data_interface/room_recompute.rs`**

- `evaluate_alignment_debt_splits_scope_and_recompute_locks_dbnum_task`（`:3774`）：钉在 `recompute_dbnum_room_edges_now`、`apply_targeted_room_update_for_dbnum`、`check_and_init_rooms_at_startup`
- `debt_sweep_targeted_execution_shares_core_and_clears_only_consumed_parked_after_stamp`（`:4070`）：钉在 `sweep_once`、`recompute_dbnum_room_edges_for_debt_sweep`
- `the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end`（`:4199`）：钉在 `build_model_update_plan_from_window`、`execute_frozen_batch_body`、`batch_regen_is_allowed`、`execute_model_only_body`；读的是 `src/data_interface/window_root_plan.rs`、`src/data_interface/batch_worker.rs`、`src/data_interface/manual_update.rs`
- `the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer`（`:5204`）：钉在 `run_room_recompute`、`run_targeted_room_recompute`、`recompute_targeted_for_library`、`run_room_only_recompute`、`recompute_dbnum_room_edges`、`library_generation`；读的是 `src/data_interface/batch_worker.rs`、`src/fast_model/model_db_adapter.rs`
- `the_library_recompute_reads_back_the_durable_geometry_of_roots_outside_the_projection`（`:5482`）：钉在 `run_room_only_recompute`、`settle_partial_coverage`、`rearm_library`、`recompute_dbnum_room_edges`；读的是 `src/data_interface/batch_worker.rs`、`src/fast_model/model_db_adapter.rs`

**`src/data_interface/room_reverse.rs`**

- `the_durable_tube_query_is_not_filtered_by_library`（`:1269`）：钉在 `durable_tube_hits`

### 第 3 期 · 联动更新（候选 03）

**`src/data_interface/window_root_plan.rs`**

- `the_window_planner_reports_delete_coverage_gaps`（`:3296`）：钉在 `build_model_update_plan_from_window`、`collect`、`directly_touched`
- `file_set_builds_stay_inside_the_blocking_planning_task`（`:3571`）：钉在 `build_model_update_plan_from_window`
- `the_window_planner_carries_no_second_collector_arm`（`:3598`）：钉在 `build_model_update_plan_from_window`、`reconcile_startup_window`
- `startup_window_fallback_regenerates_every_target_root_and_says_why`（`:3660`）：钉在 `reconcile_startup_window`
- `d10_refuses_to_classify_unless_all_three_cascades_are_on`（`:4040`）：钉在 `end`、`no_model_only_cascades_off`、`no_model_only`、`collect`
- `cross_db_cascade_elements_carry_the_supports_a_changed_component_hands_off`（`:4378`）：对整个文件断言
- `switching_unit_level_publish_off_leaves_no_hint_and_never_reaches_the_executor`（`:4456`）：钉在 `end`、`build_model_update_plan_from_window`、`collect`、`run_unit_worklist`、`run_unit_publish_units`；读的是 `src/data_interface/manual_update.rs`、`src/data_interface/batch_worker.rs`
- `effective_increment_planner_has_no_legacy_read_route`（`:5554`）：钉在 `build_effective_model_update_plan`
- `the_production_window_plan_does_not_print_the_unexecuted_account`（`:6052`）：对整个文件断言
- `the_metadata_gate_is_wired_through_plan_update_with_behind_its_switch`（`:6124`）：钉在 `collect`、`impact`、`owner_chain_t`

**`src/data_interface/room_recompute.rs`**

- `the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end`（`:4199`）：钉在 `build_model_update_plan_from_window`、`execute_frozen_batch_body`、`batch_regen_is_allowed`、`execute_model_only_body`；读的是 `src/data_interface/window_root_plan.rs`、`src/data_interface/batch_worker.rs`、`src/data_interface/manual_update.rs`

**`src/data_interface/cross_db_handoff.rs`**

- `the_handoff_runs_once_after_the_window_lands_and_never_from_the_planner`（`:431`）：对整个文件断言；读的是 `src/data_interface/manual_update.rs`、`src/data_interface/window_root_plan.rs`

### 第 4 期 · 水位行（候选 06）

**`src/data_interface/fast_delete.rs`**

- `initialize_and_reinitialize_take_the_wipe_path`（`:2413`）：钉在 `rollback_to_watermark`
- `the_model_face_wipe_collects_geometry_before_the_rows_and_purges_after`（`:2693`）：钉在 `wipe_dbnum_model_face`、`wipe_dbnum_model_face_on`
- `the_fast_delete_follow_up_clears_model_rows_the_pe_ranges_never_reached`（`:3503`）：钉在 `delete_dbnum_fast`、`wipe_dbnum_for_reinit`
- `the_upgrade_wipe_collects_mesh_keys_before_the_rows_and_purges_after`（`:3681`）：钉在 `wipe_dbnum_for_upgrade`、`wipe_shared_parse_rows_for_upgrade`
- `the_shared_wipe_forgets_the_catalogue_memo_after_the_rows`（`:3716`）：钉在 `wipe_shared_parse_rows_for_upgrade`、`wipe_shared_parse_rows_on`

**`src/data_interface/model_coverage.rs`**

- `model_gate_is_monotone_reads_the_watermark_and_the_ledger_only`（`:2574`）：钉在 `model_coverage_current`、`library_catalogue_stamps_on`
- `model_gate_early_returns_for_meta_before_source_version`（`:2634`）：钉在 `model_coverage_current`、`library_catalogue_stamps_on`

**`src/data_interface/task_end.rs`**

- `the_tail_retries_past_a_conflict_with_the_flush_epilogue_on_the_same_row`（`:941`）：钉在 `commit_task_end_on`、`commit_task_end_via`

**`src/data_interface/dbnum_state.rs`**

- `seeding_holds_back_only_in_flight_dbnums_and_no_longer_reconciles_pe_with_info`（`:2286`）：钉在 `ensure_increment_state_storage`

**`src/data_interface/write_state.rs`**

- `only_one_statement_writes_finished_and_it_never_creates_the_row`（`:314`）：对整个文件断言

### 第 5 期 · dbnum 任务（候选 02）

**`src/data_interface/batch_worker.rs`**

- `batch_warnings_are_spelled_out_after_the_summary_line`（`:6050`）：钉在 `execute_frozen_batch`
- `room_membership_off_does_not_block_desi_model_settlement`（`:6241`）：对整个文件断言
- `the_task_stamps_model_sesno_only_after_its_roots_are_durable`（`:6265`）：对整个文件断言
- `the_durable_barrier_is_outside_the_catch_up_gate_and_the_stamp_is_inside`（`:6332`）：钉在 `execute_frozen_batch`
- `commit_task_end_is_called_once_per_task`（`:6389`）：钉在 `execute_frozen_batch`、`execute_model_only_body`
- `nothing_outside_the_task_writes_model_sesno`（`:6428`）：对整个文件断言；读的是 `src/fast_model/model_write_behind.rs`、`src/fast_model/model_db_adapter.rs`
- `only_a_task_that_speaks_for_the_whole_library_stamps_the_durable_room_generation`（`:6583`）：钉在 `execute_model_only_body`
- `the_whole_library_eligibility_is_decided_in_one_place`（`:6895`）：钉在 `task_catalogue_stamps`、`task_room_generation_stamp`
- `an_abandoned_root_is_evicted_from_the_projection_and_marked_failed_in_the_ledger`（`:6920`）：钉在 `abandon_undurable_roots`
- `an_abandoned_root_loses_its_stale_model_in_the_window_it_dies`（`:6951`）：钉在 `execute_frozen_batch`、`retire_newly_abandoned_roots`
- `backing_off_roots_skip_generation_without_pushing_their_backoff_further`（`:6990`）：钉在 `run_unit_worklist`
- `a_generation_failure_is_recorded_in_the_process_ledger_not_in_a_table`（`:7064`）：对整个文件断言
- `generation_paths_tell_the_ledger_whose_fault_a_failure_is`（`:7166`）：对整个文件断言
- `the_session_budget_is_wired_into_execute_and_remainder_requeue`（`:7299`）：钉在 `execute_frozen_batch_body`、`execute_frozen_batch`
- `model_stage_gate_covers_batch_and_idle_consumers`（`:7389`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`idle_round`
- `the_write_marker_lands_before_the_first_write_and_after_the_rollback`（`:7450`）：钉在 `execute_frozen_batch`、`execute_model_only_body`
- `every_data_batch_takes_the_exclusive_lane`（`:7560`）：对整个文件断言
- `a_syst_batch_rereads_the_mdb_declaration_without_booking_a_derived_sync`（`:7590`）：钉在 `execute_frozen_batch`、`execute_frozen_batch_body`、`batch_regen_is_allowed`
- `run_one_batch_books_data_failures_through_the_booking_verdict`（`:7961`）：钉在 `run_one_batch`
- `both_data_batch_failure_exits_raise_the_dbnum_scoped_blocker`（`:8373`）：钉在 `run_one_batch_isolated`、`injected_data_batch_failure`、`run_one_batch`
- `execute_frozen_batch_body_has_no_staging_fork`（`:8461`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`hold_staged_model_mutation_roots`、`roots_touched_since`、`staged_settlement_revision`、`staged_commit_metrics`
- `transform_precedes_unit_publish_precedes_regen_in_the_worklist`（`:8587`）：钉在 `run_unit_worklist`、`render_batch_finished_line`、`run_unit_publish_units`
- `the_unit_worklist_uses_the_task_room_calculator_and_fails_fast_when_it_is_unavailable`（`:8650`）：钉在 `run_unit_worklist`、`run_single_unit`、`persist_republished_roots`
- `the_rooms_after_snapshot_is_taken_after_the_durable_fence`（`:8743`）：钉在 `run_unit_worklist`、`render_batch_finished_line`、`execute_frozen_batch`、`snapshot_rooms_after`
- `the_stages_after_the_durable_fence_report_themselves_and_equip_derived_has_a_budget`（`:8799`）：钉在 `execute_frozen_batch`、`refresh_equip_derived`
- `steady_state_batches_take_the_direct_path`（`:8896`）：钉在 `execute_frozen_batch`
- `the_finished_line_carries_window_and_wall_clock`（`:8928`）：钉在 `run_one_batch`
- `the_steps_line_lists_every_step_in_order`（`:8966`）：钉在 `run_one_batch`
- `run_one_batch_hands_the_unit_list_to_all_three_failure_sentences`（`:9281`）：钉在 `run_one_batch`
- `the_finished_line_is_followed_by_the_reason_and_only_for_failures`（`:9332`）：钉在 `run_one_batch`
- `meta_batches_skip_the_room_half`（`:9542`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`
- `committed_dbnum_task_runs_model_phase_inline`（`:9578`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`
- `issue16_preflight_and_stall_visibility_are_pinned`（`:9603`）：钉在 `execute_frozen_batch`
- `the_task_takes_its_in_flight_lock_before_the_write_marker`（`:9709`）：钉在 `execute_frozen_batch`
- `the_task_end_writes_race_the_link_and_a_link_loss_stop_skips_them`（`:10125`）：钉在 `execute_frozen_batch`、`execute_model_only_body`

**`src/data_interface/manual_update.rs`**

- `direct_dbnum_initialization_prepares_catalogue_dependencies_before_scanning_target`（`:6987`）：钉在 `initialize_project_dbnum_baseline`、`initialize_project_sys_metadata`、`prepare_dependency_manifests_for_initialization`；读的是 `src/data_interface/increment_manager.rs`
- `execute_one_dbnum_collects_the_window_exactly_once`（`:7068`）：对整个文件断言
- `execute_receipt_uses_the_collected_session_manifest`（`:7101`）：对整个文件断言
- `baseline_consumes_all_three_scan_gate_outcomes_before_data_work`（`:7131`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `the_baseline_clears_the_model_face_before_an_initial_write`（`:7166`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `the_whole_initialization_races_the_link`（`:7194`）：钉在 `initialize_dbnum_baseline_in`、`initialize_dbnum_baseline_unbounded_in`
- `the_manual_receipt_says_what_the_dispatch_gate_waits_for`（`:7229`）：钉在 `enqueue_from_scan`、`execute_one_dbnum`
- `out_of_scope_cata_duplicates_are_blocked_before_any_observation`（`:7374`）：钉在 `scan_project_candidates`、`record_out_of_scope_cata`、`duplicate_candidate_groups`、`baseline_needs_full_parse`、`preview_one_dbnum`
- `execute_one_dbnum_resolves_the_unit_rollup_exactly_once`（`:7459`）：对整个文件断言
- `the_preview_takes_units_from_the_window_planner_not_a_replayed_partition`（`:7493`）：对整个文件断言
- `the_wipe_waits_for_a_fresh_verdict_inside_the_executor`（`:7969`）：钉在 `execute_one_dbnum`
- `a_zero_session_reinitialize_finishes_before_baseline_or_window_collection`（`:8001`）：钉在 `execute_one_dbnum`
- `scan_paths_never_wipe`（`:8202`）：钉在 `enqueue_manual_update`、`execute_one_dbnum`；读的是 `src/data_interface/increment_manager.rs`
- `the_manual_reinitialize_flag_rides_the_batch_and_the_wipe_is_decided_once`（`:8258`）：钉在 `enqueue_manual_update_with`、`execute_one_dbnum`
- `a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must`（`:8303`）：钉在 `enqueue_`、`execute_one_dbnum`
- `a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted`（`:8353`）：钉在 `enqueue_manual_update_with`、`execute_one_dbnum`、`enqueue_discovered`、`drain_queue_until_empty`；读的是 `src/data_interface/increment_manager.rs`、`src/data_interface/batch_worker.rs`
- `a_design_baseline_uses_deduplicated_fine_grained_roots`（`:8449`）：对整个文件断言；读的是 `src/data_interface/dbnum_initialize.rs`
- `on_demand_baseline_ingests_exactly_the_named_file`（`:8559`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`、`data_half`、`model_half`；读的是 `src/data_interface/dbnum_initialize.rs`
- `partial_baseline_is_rebuilt_before_advancing_watermark`（`:8620`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `ref_rev_is_a_ui_convenience_and_never_answers_root_selection`（`:10164`）：钉在 `apply_one`、`fetch_ref_rev_edges`；读的是 `src/data_interface/window_root_plan.rs`、`src/data_interface/increment_pipeline.rs`
- `the_applied_batch_moves_the_credential_advance_receipt_from_the_success`（`:10415`）：钉在 `failed_window_result`；读的是 `src/data_interface/batch_worker.rs`
- `a_state_read_error_fails_the_batch_instead_of_masking_as_skipped`（`:10569`）：钉在 `execute_one_dbnum`
- `every_execution_stage_is_registered_not_just_printed`（`:10605`）：钉在 `execute_one_dbnum`
- `the_merge_baseline_is_frozen_at_enqueue_not_reread_at_execution`（`:10639`）：钉在 `execute_one_dbnum`、`enqueue_manual_update`
- `every_manual_entry_point_consults_the_shared_block_verdict`（`:11100`）：对整个文件断言

**`src/data_interface/window_root_plan.rs`**

- `switching_unit_level_publish_off_leaves_no_hint_and_never_reaches_the_executor`（`:4456`）：钉在 `end`、`build_model_update_plan_from_window`、`collect`、`run_unit_worklist`、`run_unit_publish_units`；读的是 `src/data_interface/manual_update.rs`、`src/data_interface/batch_worker.rs`

**`src/data_interface/increment_pipeline.rs`**

- `cache_invalidation_extends_to_the_plans_regen_roots`（`:2220`）：对整个文件断言
- `the_collector_has_no_caliber_branch`（`:2687`）：钉在 `collect_window_for_candidate`、`apply`、`collect_session`
- `the_caliber_warning_survives_a_later_apply_error`（`:2729`）：钉在 `apply_with_precollected`、`apply_one`、`invalidate_caches`
- `the_window_has_exactly_one_source_and_no_replay_branch`（`:2771`）：对整个文件断言
- `cache_invalidation_runs_before_the_landing_and_again_after_the_rows_land`（`:2815`）：钉在 `land_increment_window`；读的是 `src/data_interface/mod.rs`
- `skipped_copy_files_leave_a_warning_behind`（`:2851`）：对整个文件断言
- `the_finalize_tail_receives_the_full_pre_persist_plan`（`:3046`）：对整个文件断言
- `every_window_verifies_the_frozen_source_before_any_planner_branch`（`:3211`）：钉在 `apply_one`、`verify_frozen_source`
- `window_planned_plans_skip_the_legacy_liveness_recheck`（`:3252`）：钉在 `apply_one`

**`src/data_interface/room_recompute.rs`**

- `the_room_only_recompute_is_wired_after_the_durable_barrier_and_before_task_end`（`:4199`）：钉在 `build_model_update_plan_from_window`、`execute_frozen_batch_body`、`batch_regen_is_allowed`、`execute_model_only_body`；读的是 `src/data_interface/window_root_plan.rs`、`src/data_interface/batch_worker.rs`、`src/data_interface/manual_update.rs`

### 第 6 期 · 观察分析只收裁决（候选 04）

**`src/data_interface/manual_update.rs`**

- `direct_dbnum_initialization_prepares_catalogue_dependencies_before_scanning_target`（`:6987`）：钉在 `initialize_project_dbnum_baseline`、`initialize_project_sys_metadata`、`prepare_dependency_manifests_for_initialization`；读的是 `src/data_interface/increment_manager.rs`
- `execute_one_dbnum_collects_the_window_exactly_once`（`:7068`）：对整个文件断言
- `execute_receipt_uses_the_collected_session_manifest`（`:7101`）：对整个文件断言
- `baseline_consumes_all_three_scan_gate_outcomes_before_data_work`（`:7131`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `the_baseline_clears_the_model_face_before_an_initial_write`（`:7166`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `the_manual_receipt_says_what_the_dispatch_gate_waits_for`（`:7229`）：钉在 `enqueue_from_scan`、`execute_one_dbnum`
- `the_debug_scope_announces_itself_in_both_receipts`（`:7270`）：钉在 `enqueue_manual_update`、`preview_manual_update`
- `the_watch_scope_announces_itself_in_both_receipts`（`:7303`）：钉在 `enqueue_manual_update`、`preview_manual_update`
- `the_model_type_scope_announces_itself_in_both_receipts`（`:7339`）：钉在 `enqueue_manual_update`、`preview_manual_update`
- `out_of_scope_cata_duplicates_are_blocked_before_any_observation`（`:7374`）：钉在 `scan_project_candidates`、`record_out_of_scope_cata`、`duplicate_candidate_groups`、`baseline_needs_full_parse`、`preview_one_dbnum`
- `execute_one_dbnum_resolves_the_unit_rollup_exactly_once`（`:7459`）：对整个文件断言
- `the_preview_takes_units_from_the_window_planner_not_a_replayed_partition`（`:7493`）：对整个文件断言
- `the_dbnum_report_declares_unreachable_libraries_the_same_way_the_preview_does`（`:7534`）：钉在 `dbnum_statuses`
- `an_excluded_library_names_the_gate_that_kept_it_out`（`:7560`）：钉在 `dbnum_statuses`
- `the_dbnum_row_carries_the_write_marker_as_one_optional_cell`（`:7646`）：钉在 `dbnum_statuses`
- `the_dbnum_row_carries_the_durable_room_alignment_as_one_optional_cell`（`:7702`）：钉在 `dbnum_statuses`
- `the_caught_up_enqueue_gate_requires_data_backing_and_the_empty_credential`（`:7938`）：钉在 `discover_batch`、`enqueue_discovered`；读的是 `src/data_interface/increment_manager.rs`
- `scan_paths_never_wipe`（`:8202`）：钉在 `enqueue_manual_update`、`execute_one_dbnum`；读的是 `src/data_interface/increment_manager.rs`
- `the_manual_reinitialize_flag_rides_the_batch_and_the_wipe_is_decided_once`（`:8258`）：钉在 `enqueue_manual_update_with`、`execute_one_dbnum`
- `a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must`（`:8303`）：钉在 `enqueue_`、`execute_one_dbnum`
- `a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted`（`:8353`）：钉在 `enqueue_manual_update_with`、`execute_one_dbnum`、`enqueue_discovered`、`drain_queue_until_empty`；读的是 `src/data_interface/increment_manager.rs`、`src/data_interface/batch_worker.rs`
- `a_design_baseline_uses_deduplicated_fine_grained_roots`（`:8449`）：对整个文件断言；读的是 `src/data_interface/dbnum_initialize.rs`
- `on_demand_baseline_ingests_exactly_the_named_file`（`:8559`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`、`data_half`、`model_half`；读的是 `src/data_interface/dbnum_initialize.rs`
- `partial_baseline_is_rebuilt_before_advancing_watermark`（`:8620`）：钉在 `initialize_dbnum_baseline_in`、`preview_manual_update`
- `the_merge_baseline_is_frozen_at_enqueue_not_reread_at_execution`（`:10639`）：钉在 `execute_one_dbnum`、`enqueue_manual_update`
- `every_manual_entry_point_consults_the_shared_block_verdict`（`:11100`）：对整个文件断言

**`src/data_interface/increment_manager.rs`**

- `the_sweep_gives_the_initialization_admission_gate_its_own_voice`（`:233`）：对整个文件断言
- `startup_sys_scan_reports_version_evidence_without_blocking`（`:266`）：对整个文件断言
- `project_dabacon_tag_summary_is_pending_before_health_without_blocking_startup`（`:365`）：对整个文件断言；读的是 `src/lib.rs`、`src/data_interface/dabacon_tag_summary.rs`
- `duplicate_dbnum_guard_precedes_scan_record_on_the_shared_sweep`（`:576`）：对整个文件断言
- `the_shared_sweep_gates_on_the_scope_predicate`（`:597`）：对整个文件断言
- `catalogue_manifest_is_selected_before_observation_and_discovery`（`:613`）：对整个文件断言
- `shared_sweep_takes_the_owning_project_from_the_watch_dir`（`:641`）：对整个文件断言
- `every_scope_verdict_test_holds_the_debug_scope_serialisation_lease`（`:1046`）：对整个文件断言
- `the_sweep_keeps_debug_exclusions_out_of_the_scope_bucket`（`:1082`）：对整个文件断言
- `the_sweep_keeps_watch_exclusions_out_of_the_other_two_buckets`（`:1123`）：对整个文件断言
- `the_sweep_names_unseen_declared_design_databases_only_inside_the_scope`（`:1172`）：对整个文件断言
- `the_ingest_sweep_hands_catalogue_sessions_to_the_model_face`（`:1246`）：对整个文件断言
- `a_foreign_project_observation_is_not_persisted_at_all`（`:1316`）：对整个文件断言；读的是 `src/data_interface/dbnum_state.rs`
- `a_failed_directory_enumeration_never_installs_an_empty_manifest`（`:2232`）：对整个文件断言
- `every_scanner_gates_on_the_shared_candidate_predicate`（`:3582`）：对整个文件断言
- `a_remount_rebinds_members_before_the_catch_up_sweep`（`:3651`）：对整个文件断言
- `a_remount_tick_gates_the_replan_behind_plan_health`（`:3670`）：对整个文件断言
- `a_healthy_plan_still_lets_unlisted_dirs_through_the_gate`（`:3696`）：对整个文件断言
- `the_poll_watcher_callback_never_waits_on_the_event_loop`（`:3788`）：对整个文件断言
- `the_poll_thread_death_is_probed_not_inferred`（`:3821`）：对整个文件断言
- `watch_scope_excludes_unwatched_design_before_extract_duplicate_blocking`（`:3834`）：对整个文件断言
- `a_duplicate_dbnum_blocker_is_recorded_on_its_own_phase`（`:3859`）：对整个文件断言
- `file_identity_conflict_policy_is_shared_by_watcher_and_manual_paths`（`:3892`）：对整个文件断言；读的是 `src/data_interface/manual_update.rs`
- `the_auto_path_blocks_by_the_shared_anomaly_verdict`（`:3930`）：对整个文件断言
- `a_failed_sesno_read_is_skipped_not_zeroed_on_the_sweep_path`（`:3972`）：对整个文件断言
- `the_rollback_line_reports_disposition_not_a_presumed_enqueue`（`:4009`）：对整个文件断言
- `a_caught_up_ghost_watermark_becomes_an_initial_load_apply_window`（`:4063`）：对整个文件断言
- `watermark_or_data_backing_read_failure_becomes_a_phase_blocker`（`:4094`）：对整个文件断言
- `a_running_row_no_longer_freezes_discovery_for_the_other_databases`（`:4150`）：对整个文件断言
- `a_batch_parked_between_the_scan_and_the_enqueue_is_not_enqueued_a_second_time`（`:4205`）：对整个文件断言
- `the_native_watcher_callback_is_also_non_blocking`（`:4335`）：对整个文件断言
- `transform_pointer_updates_route_through_execute_model_write`（`:10496`）：对整个文件断言
- `sweep_skips_always_leave_a_phase_blocker`（`:10531`）：对整个文件断言

**`src/data_interface/window_root_plan.rs`**

- `preview_and_execution_share_the_effective_planner_dispatch`（`:3641`）：钉在 `preview_one_dbnum`；读的是 `src/data_interface/increment_pipeline.rs`、`src/data_interface/manual_update.rs`

**`src/data_interface/cross_db_handoff.rs`**

- `the_handoff_runs_once_after_the_window_lands_and_never_from_the_planner`（`:431`）：对整个文件断言；读的是 `src/data_interface/manual_update.rs`、`src/data_interface/window_root_plan.rs`

### 第 7 期 · 暂存 seam（候选 07）

**`src/data_interface/batch_worker.rs`**

- `the_direct_increment_switch_family_stays_retired`（`:8419`）：钉在 `direct_increment_enabled`、`use_staged_increment_window`、`increment_mode`；读的是 `src/web_service/handlers.rs`
- `execute_frozen_batch_body_has_no_staging_fork`（`:8461`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`hold_staged_model_mutation_roots`、`roots_touched_since`、`staged_settlement_revision`、`staged_commit_metrics`

### 钉在留在 worker 循环里的函数上（函数不搬；按整个文件切片的断言可能要改路径）

**`src/data_interface/batch_worker.rs`**

- `the_session_budget_is_the_configured_value_and_honours_the_legacy_name_loudly`（`:7215`）：钉在 `narrow_window_session_budget`
- `dequeue_has_no_pending_spatial_gate`（`:7344`）：钉在 `drain_queue_until_empty`
- `data_stage_gate_precedes_every_shared_queue_dequeue`（`:7372`）：钉在 `drain_queue_until_empty`
- `model_stage_gate_covers_batch_and_idle_consumers`（`:7389`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`idle_round`
- `only_a_capped_out_data_failure_announces_the_park`（`:7677`）：钉在 `note_batch_failure`
- `both_data_batch_failure_exits_raise_the_dbnum_scoped_blocker`（`:8373`）：钉在 `run_one_batch_isolated`、`injected_data_batch_failure`、`run_one_batch`
- `the_direct_increment_switch_family_stays_retired`（`:8419`）：钉在 `direct_increment_enabled`、`use_staged_increment_window`、`increment_mode`；读的是 `src/web_service/handlers.rs`
- `execute_frozen_batch_body_has_no_staging_fork`（`:8461`）：钉在 `execute_frozen_batch_body`、`batch_regen_is_allowed`、`hold_staged_model_mutation_roots`、`roots_touched_since`、`staged_settlement_revision`、`staged_commit_metrics`
- `transform_precedes_unit_publish_precedes_regen_in_the_worklist`（`:8587`）：钉在 `run_unit_worklist`、`render_batch_finished_line`、`run_unit_publish_units`
- `the_rooms_after_snapshot_is_taken_after_the_durable_fence`（`:8743`）：钉在 `run_unit_worklist`、`render_batch_finished_line`、`execute_frozen_batch`、`snapshot_rooms_after`
- `the_idle_round_needs_both_the_pause_and_the_arming_gate`（`:9405`）：钉在 `run_batch_worker`
- `a_requested_phase_rescan_runs_under_pause`（`:9432`）：钉在 `run_batch_worker`
- `node_rows_keep_moving_under_pause`（`:9456`）：钉在 `run_batch_worker`、`idle_round`、`requeue_window_remainder`
- `a_failed_idle_round_backs_off_instead_of_waking_itself`（`:9505`）：钉在 `idle_round`

**`src/data_interface/manual_update.rs`**

- `a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted`（`:8353`）：钉在 `enqueue_manual_update_with`、`execute_one_dbnum`、`enqueue_discovered`、`drain_queue_until_empty`；读的是 `src/data_interface/increment_manager.rs`、`src/data_interface/batch_worker.rs`

**`src/data_interface/batch_scheduler.rs`**

- `the_global_scheduler_feeds_both_arming_sources_in`（`:2182`）：钉在 `global`
- `next_dispatch_reads_pause_then_the_gate_then_picks`（`:2249`）：钉在 `next_dispatch`、`dispatch_gate`

### 钉在本计划不动的函数上（列出来备查）

**`src/data_interface/manual_update.rs`**

- `the_public_merge_reads_the_same_switch_as_the_window_planner`（`:6832`）：钉在 `merge_net_change_details`、`merge_net_change_details_with`
- `ref_rev_is_a_ui_convenience_and_never_answers_root_selection`（`:10164`）：钉在 `apply_one`、`fetch_ref_rev_edges`；读的是 `src/data_interface/window_root_plan.rs`、`src/data_interface/increment_pipeline.rs`

**`src/data_interface/window_root_plan.rs`**

- `the_window_planner_reports_delete_coverage_gaps`（`:3296`）：钉在 `build_model_update_plan_from_window`、`collect`、`directly_touched`
- `d10_refuses_to_classify_unless_all_three_cascades_are_on`（`:4040`）：钉在 `end`、`no_model_only_cascades_off`、`no_model_only`、`collect`
- `switching_unit_level_publish_off_leaves_no_hint_and_never_reaches_the_executor`（`:4456`）：钉在 `end`、`build_model_update_plan_from_window`、`collect`、`run_unit_worklist`、`run_unit_publish_units`；读的是 `src/data_interface/manual_update.rs`、`src/data_interface/batch_worker.rs`

**`src/data_interface/room_recompute.rs`**

- `the_targeted_recompute_falls_back_to_the_whole_library_when_the_reverse_lookup_cannot_answer`（`:5204`）：钉在 `run_room_recompute`、`run_targeted_room_recompute`、`recompute_targeted_for_library`、`run_room_only_recompute`、`recompute_dbnum_room_edges`、`library_generation`；读的是 `src/data_interface/batch_worker.rs`、`src/fast_model/model_db_adapter.rs`

**`src/data_interface/model_coverage.rs`**

- `stale_catalogue_windows_reach_both_exits_and_the_banner`（`:2191`）：钉在 `reconcile_model_coverage_at_startup_inner`、`reconcile_catalogue_versions`、`collect_stale_catalogue_windows`；读的是 `src/data_interface/startup_reconcile.rs`
- `the_catalogue_reconcile_scopes_stamps_before_grouping_and_never_skips_silently`（`:2474`）：钉在 `reconcile_published_root_stamps`、`enqueue_catalogue_cascade`、`latest_design_version`、`reconcile_model_coverage_at_startup_inner`；读的是 `src/data_interface/startup_reconcile.rs`

**`src/data_interface/batch_scheduler.rs`**

- `next_dispatch_reads_pause_then_the_gate_then_picks`（`:2249`）：钉在 `next_dispatch`、`dispatch_gate`

**`src/data_interface/model_update_plan.rs`**

- `the_reroute_runs_before_the_rollup_mask`（`:1445`）：钉在 `build_model_update_plan`
- `the_subtree_scan_covers_every_pose_target`（`:1484`）：钉在 `reroute_derived_geometry_units`、`append_derived_geometry_units`
