# 043 库连接断了、入库任务两分钟内失败：实施计划

**Spec**: `specs/043-db-link-loss-fail-fast/spec.md`（Approved）  
**Status**: Approved（2026-11-20，待定事项按推荐定；P0 只核实，各阶段改产品代码前、提交前仍先问用户）。
2026-11-20 G0：顶层口径维持 (a)；落定时间 30 → 180 秒；入库路径改为整段包 `on_link`；探活懒启动、不动 `lib.rs`（证据
`docs/evidence/2026-11-20-spec043-db-link-loss.md`）。  
**代码位置**按 HEAD `986921e7d`；行号是约数，以函数名为准。

## Constitution Check

| 原则 | 本计划怎么守 |
|---|---|
| I 水位是承诺 | 不碰水位推进的路径。新加的出路「库连接已断时不清库就失败」只在写入标记仍是 `writing` 时走，水位不动；库回来以后靠写入标记与开工前清残留整库重来（US5 实测）。 |
| II 一条规则只有一份实现 | 探活一个函数（常驻与 `/health` 共用）；「库连接已断」一个错误类型、一个判别函数；派发门一处，各种意图的批次共用。 |
| III 静默失效是最高级缺陷 | 本计划就是修它。每个新出口在任务行、失败账、日志三处出声；判定断开与恢复各写一行。 |
| IV 队列任务可消费、可收口、可复活 | 等库的行不出队、不计失败，恢复后照常消费；失败的那一行照现有账本收口、照现有办法解除。 |
| V 标识只用真值 | 不涉及。 |
| VI 不变量由可执行的守护看住 | 每条新不变量配测试（列在各阶段）；回归测试要做到「退回旧写法就红」。 |

## Complexity Tracking

| 新增 | 为什么不能更简单 |
|---|---|
| 常驻探活（一个后台任务） | 只在某笔超时之后探一次，也能让 lane 提前收尾，但发现时间受那一笔的期限支配（30 – 180 s），而且派发门需要一个「此刻连没连着」的常驻状态。每 5 秒一句 `RETURN 1` 的开销可以忽略。 |
| 写者的「发一笔」可注入 | 现有测试只用 `mem://`，模拟不出「请求挂着不回」；不可注入就写不出 SC-011 的回归测试。 |

## 前置事实（计划用到、规格里没细写的）

- lane 现在的纪律是「失败不中断消费：队列必须被排空，否则生产者卡在 `send` 上永远收不了尾」（`persist_writer.rs` 模块注释）。
  本计划加一个例外：库连接已断时写者停收、丢掉接收端，生产者的 `send` 立刻得到错误。生产者那头已经认这个错误：
  `dispatch_chunk` 把 `send` 失败当成「写者退出」上抛，`stream_baseline` 随之中止（`baseline_ingest.rs`）；目录依赖的
  `send_async` 同样上抛。
- 数据半边一错，`try_join` 丢掉模型半边（`dbnum_initialize.rs` `initialize` 的注释：生产端下一次 hand-off 自己停）。
- 已读到的入库路径上的读写库（不是全部，P0 T002 走查定稿）：
  - 外壳 `manual_update.rs` `initialize_dbnum_baseline_in`：`scan_and_check_file_on`、`DbnumState::applied_sesno_on`、
    `baseline_counts_on`、有残留时 `fast_delete::wipe_dbnum_for_reinit_on`、`clear_model_face_before_initial`；
  - `dbnum_initialize.rs` `initialize`：`mark_initialization_writing_on`、`parse_error::flush_on`、`baseline_counts_on`、
    `task_end::commit_task_end_on`、失败出口 `baseline_ingest::wipe_after_failure_on`；
  - 流里（`baseline_ingest.rs` `stream_frozen_into_on`）：`pe_batch::retire_event_on`、`UdaKeyMap::load_on`、
    `cata_dependency::resolve_dependency_rows_on`（内含 `cata_closure.rs` `load_dbnum_files_from_watermark_on`）；
  - P0 补查（证据 §1.1）：worker 的失败回执与失败账不碰库；`converge_tree_after_persist`、
    `schedule_frozen_source_replacement`、`refresh_room_reference_before_task` 本体不直接碰库。
- `/health` 现场探活在 `handlers.rs` 约 1494 – 1517 行；库断分支约 1593 行起，顶层按 `core["status"] == "ready"` 报 `ok`。
- `src/data_interface/cata_dependency.rs` 里有别人未提交的 3 行改动（+1 / −2），动它之前先看清、只提本功能的块。

## 设计

### 1. 库连接状态（新模块 `src/sul_db_link.rs`，FR-001 – FR-003）

- `probe_once(db) -> Result<Duration, ProbeMiss>`：`tokio::time::timeout(2 s, db.query("RETURN 1"))`。`/health` 的现场探活改调它，
  `handlers.rs` 那一段只留结果拼装。
- 常驻任务：第一次取进程那一份状态时懒启动（`OnceLock`），落盘形态才起，mem 形态永远算连着（A4）。不在
  `lib.rs` `connect_configured_store` 里起：那个文件有别人未提交的改动；派发器在 worker 启动时就会取状态，等于启动即起。每 `PROBE_EVERY`（5 s）探一次；连续 `DOWN_AFTER`（3）次没回 →
  `Down { since: 第一次没回的时刻, misses }`；任何一次回来 → `Up { since, last_ok_at }`；起步是 `Unknown`。
- 状态放在 `tokio::sync::watch`。对外：`current()`、`until_down()`（已断就立刻就绪）、`until_settled()`（连着，并且距最近一次恢复
  已过 `SETTLE`（180 s））。客户端会在重连后发出断线期间排着的请求（证据 §2），单笔事务我们给的期限最长
  180 s，落定时间不短于它。
- 状态变化写日志（断开 warn、恢复 info）；断开那一下调 `surreal_retry::record_sul_db_disconnect`。
- 判定口径写成纯函数（输入：上一状态 + 这一次探活结果 + 时刻；输出：新状态），不连库就能测。
- 测试接缝：`LinkHandle`（包一个 watch 接收端）。生产用进程那一份；测试用 `LinkHandle::manual()` 手动翻状态。lane、有界包装、
  派发门都收 `LinkHandle`，不直接读全局。
- 这几个数（探活间隔、每次期限、连败次数、落定时间）先写成常量，不进 `DbOption.toml`；T004 实测后若现场需要调，
  再问用户要不要加配置项。

### 2. 「库连接已断」错误与有界包装（同一模块）

- `LinkLost { since, misses, what }`，文字「库连接已断（自 <since>，探活连续 <misses> 次没回）：<what>」。
- `is_link_lost(&anyhow::Error)`：顺着错误链 downcast，全仓只有这一处判别。
- `on_link(link, what, future)`：`select!` 在「调用完成」与 `until_down()` 之间取先到的；后者先到就返回 `LinkLost`。
  不加新的期限、不重试（规格边界 Never）。

### 3. 写入 lane（`src/data_interface/persist_writer.rs`，FR-010、FR-013、FR-014）

- `spawn_writer_on(…, link)`、`Lane::spawn_on(…, link)`。
- 「发一笔」抽成可注入的函数：生产就是现在 `attempt_once` 里 `db.query(sql)` 那一段；测试注入永不返回的 future 模拟断开。
- `attempt_once`：请求与 `link.until_down()` 竞速，后者先到 → `Attempt::LinkLost`；`execute_job` 遇到它立刻返回，不再按超时重试。
- 写者循环：取下一笔前已断开，同样处理。遇到 `LinkLost`：记一笔失败（样例就是那句「库连接已断」），`outcome.link_lost` 记下；
  把队里现有的非阻塞取出、计入 `outcome.abandoned`；丢掉接收端，结束。`summary`、`failure` 带上这两项。
- 模块注释那条纪律改写：失败照常排空；库连接已断时例外，写者停收，生产者 `send` 失败。
- 语句错误、冲突、超时的处理不变。

### 4. 入库路径与失败出口（FR-011 – FR-013）

- 整段包（G0 定，取代逐处包）：`manual_update.rs` `initialize_dbnum_baseline_in` 改成外壳 + 内层，外壳只做
  `on_link(link, "整库初始化", 内层(…))`。这样门、开写、两半、收尾、失败出口里的等待，连同下层函数里的，都在一层里；
  逐处包要动几十处、还盖不到下层。源码钉：外壳函数体是 `on_link(`。不包 worker 的 `execute_frozen_batch`：
  那会把增量窗口与只生成模型的批次一起包进来，属「先问」。`manual_update.rs` 有别人未提交的改动，动之前先协调。
- 裁决（`dbnum_initialize.rs`）：两半的结果、两条 lane 的账、解析失败落库，任一处是「库连接已断」→ 新的出口：不清库，
  `log::error!` 一行，`bail!` 写明「写入标记仍是 writing，库恢复后整库重来」与停在哪一步（当前的任务步骤名）。
- `wipe_and_bail` 遇到「库连接已断」不清库；清库途中断开由外壳那一层接住，原因并成一句。
- `baseline_ingest::ingest_file`（单 lane 版）：lane 竞速同 §3，失败出口遇到「库连接已断」不清库；它的调用方不在
  整库初始化这条路上，不整段包。
- worker 把初始化的 `Err` 变成失败回执、记失败账：T002 已确认这一段不读写库。

### 5. 派发门（`src/data_interface/batch_worker.rs` 派发处，T006 定位到行；FR-020 – FR-022）

- 取下一行之前：先判暂停（照旧），再判库连接：不是「连着并已落定」就不取；`select!` 等 `until_settled()` 或原有的唤醒源，不轮询。
  041 放行的节点批次同样过这道门。
- 门的判定写成纯函数（暂停 / 放行 / 库连接状态 → 开不开、为什么）。
- 队列快照的行加 `waiting_on_link: { since }`（没有就不出这个键）；人工执行、节点确认入队的回执在库不是 `up` 时加一句。
- 面板「增量任务」页显示「等库连接恢复（自 HH:MM:SS）」（`tools/deploy-dash/deploy-dash/src/` 渲染队列行的那一处，T006 定位）。

### 6. 健康信息（`src/web_service/handlers.rs`，FR-030、FR-031）

- `sul_db.link`：`{ state, since, misses, last_ok_at, settled }`。
- 顶层 `status`：这一次现场探活没回（现有库断分支），或常驻状态是 `down` → `degraded`（待定事项 1，G0 维持 (a)：
  plant3d-web 与 plant-ui 都不读顶层，只影响本仓库的使用方）。其它分项不动。

### 7. 进度（FR-040、FR-041）

- `cata_closure.rs`：`dependency_index` 那一声提到读库之前。
- `WriteJob` 加一个「段」标记（元素 / 目录依赖）；lane 对目录依赖段另计写成笔数；`persist_dependency_closure` 渲完时设总笔数；
  `ingest_progress.rs` 加 `dependency_total` / `dependency_done` 并抄进任务行。数据进度条的口径不变。
- 面板「增量任务」页在数据进度条下显示「目录依赖 a / b 笔」，只在有总笔数时出现（待定事项 4 选 (a) 时）。

## 实施阶段与阶段门

### P0 核实与基线（不改产品代码）

走查入库路径上每一处读写库；核实客户端在断开与重连时怎么处理在途与排队的请求（A6）；在隔离环境实测入库时的探活耗时（A2）；
查另两个仓库看不看顶层 `status`（A5）；留底；ADR-104 草稿。
**G0**：结果报给用户；与假设不符（尤其 A2、A6）先改规格与计划。
2026-11-20 已报已定（见文首 Status）；T004 探活实测与 A6 停库小实验未做，等隔离环境空出来，P1 的 G1 之前做。
后来在 P6 之后做了（2026-11-20 晚，证据 §3.1、§3.2）：常驻探活每次期限 2 → 4 秒，`/health` 现场探活仍 2 秒，
其余数字不变，仍是常量；A6 小实验属实。

### P1 库连接状态与健康信息（US3）

设计 §1、§6。**G1**：单测过；隔离环境停库 / 起库各一次，`/health` 的 `link` 与顶层对得上。

### P2 写入 lane 遇断开提前收尾（US1 的 lane 部分）

设计 §3。**G2**：回归测试过，并确认退回旧写法会红（临时退回跑一次，记进证据）。

### P3 入库路径有界、失败出口（US1、US5）

设计 §2、§4。**G3**：源码钉与单测过；隔离环境数据三成处停库一轮，任务两分钟内失败（先看一眼，完整三轮在 P6）。

### P4 派发门（US2）

设计 §5。**G4**：门的纯函数与源码钉过；部署面板测试与检查过。

### P5 进度（US4）

设计 §7。**G5**：分段计数单测过。

### P6 端到端、文档、提交

隔离环境跑 SC-001 – SC-010；写 `docs/specs/web-service-api.md`、ADR-104 定稿、041 F001 勾掉；证据收齐。
**G6**：逐条报结果，问用户提不提交、要不要出包。

## 验收对照

| SC | 哪一步 | 怎么验 |
|---|---|---|
| SC-001 – SC-004 | P6 | `measure-p4.ps1` 的停库参数（数据三成 / 95%、模型三成）各三轮；读任务行、失败账、后端日志 |
| SC-005 | P6 | 排两个库，第一个中途停库，看第二个；起库后看它开工、做完 |
| SC-006 | P1、P6 | 停库后按时读 `/health`（`health-after-kill.ps1`），起库后再读 |
| SC-007 | P0、P6 | 不停库三轮，探活耗时与状态变化日志 |
| SC-008 | P6 | 停库失败 → 起库 → 人工执行；另一轮重启后端；各表行数对照干净跑 |
| SC-009 | P5、P6 | 任务行与面板截图 |
| SC-010 | P6 | 与改动前交替重计 |
| SC-011 | P1 – P5 | 单测与源码钉 |

## 有意改动的现有断言

- `persist_writer.rs` 模块注释「失败不中断消费：队列必须被排空」加上库连接已断的例外。现有测试
  `continue_keeps_writing_after_a_failure`、`a_statement_error_is_recorded_and_stop_writing_skips_the_rest` 不改（语句错误仍照原规矩）。
- `/health` 库断分支的顶层 `ok` → `degraded`；若有测试钉着旧口径，P1 列出并改。
- `dbnum_initialize.rs` 的源码顺序测试（写入标记先于起 lane）保留。

## 风险

- **误判**（库慢当成断）→ 入库白白失败。缓解：P0 实测定数、SC-007、状态变化有日志可查。
- **重连后执行断开前排着的写**（A6）→ 若在下一次开工清库之后才落，会混进旧数据。P0 源码核实属实（证据 §2）。缓解：落定 180 秒；US5 实测。
  这个风险现在就有（超时之后那笔写也可能在重连后落库），不是本计划引入的。
- 丢掉接收端的那一刻，正卡在 `send` 上的那一笔可能进了通道又随接收端一起丢掉：`abandoned` 可能少计一笔，账上写「至少」。
- 派发门挡的是所有数据批次：库长时间断开时整条队列都停。这是想要的（库不在，什么也做不成），面板上要说清（FR-021）。

## 提交方式

同 041：每阶段一份补丁（对着 P0 留底导），用临时索引提交（`output\spec041\commit-patch.ps1` 的做法），只提本功能的块，不推送；
每次提交前问用户。

## 本期不做

同规格「非目标」。
