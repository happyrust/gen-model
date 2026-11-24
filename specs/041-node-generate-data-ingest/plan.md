# 041 节点生成带出解析保存（含入库进度条）实施计划

> **状态**：2026-11-19 起草；同日批准（用户：「按你推荐的方案做。没有明确推荐的，你结合当前情况选最合适的继续，并简要说明理由。」）。
> 规格当天批准后用户又加了一条要求（进度条），规格已相应修订（US5、FR-060 – FR-067、SC-012 – SC-016），那一部分随本计划一并批准；
> 「与规格的出入」D1 – D4 按下文写的处理。任务清单见 [tasks.md](./tasks.md)，它批准之前不改产品代码；没有用户明确确认不提交。
>
> **决策依据**：[spec.md](./spec.md)（2026-11-19 批准；同日修订见其「修订记录」）。沿用 ADR-011（一条数据批次队列；§9 暂停只挡出队）、
> ADR-058 D1 与 ADR-064（元件库不单独进数据批次，按设计库的依赖入库；ADR-064 D7：已入库、两个水位相等且没有批次在跑才读库）、
> ADR-072（任务在写入标记下写、按会话号回滚）、ADR-077（首次导入：解析与生成并行、两条写入通道、一笔收尾）、
> ADR-079（逐根成败只在进程内，模型水位是唯一落盘的模型事实）。本计划新增 ADR-103，并给 ADR-011 追加一节日期修订
> （现有最大号 102，100 已被别处预留，103 没有人用；动笔前再核一次）。
>
> **基线**：分支 `refactor`，HEAD `15cb83596`。工作区有 111 个已跟踪文件带未提交改动、3 个删除、37 个未跟踪条目，暂存区为空；这棵树别人也在改
> （写本计划的当天上午 `handlers.rs` 还在变）。本功能要动的文件里，
> 此刻带着别的任务未提交改动的有：`src/web_service/handlers.rs`（70 处，都不在 `model_generate` / `generate_group_scope` /
> `queue_snapshot` 里）、`src/data_interface/manual_update.rs`（16 处，都不在 `enqueue_manual_update_with` 函数体里）、
> `src/data_interface/batch_queue.rs`（只有 :704 起的一条测试）、`src/data_interface/batch_worker.rs`（:3751、:5355 两处）、
> `src/data_interface/e3d_collector.rs`（6 处，都不在 `stream_baseline` 里）、`scripts/stack/stack.ps1`、`docs/specs/web-service-api.md`、`CONTEXT.md`，以及 `tools/deploy-dash/` 下的面板文件（Spec 036 / 038 的
> 未提交改动）。`batch_scheduler.rs`、`task_registry.rs`、`initialization_phase.rs`、`model_read_route.rs`、`options.rs`、
> `persist_writer.rs`、`dbnum_initialize.rs`、`baseline_ingest.rs` 当前是干净的。下文的行号都是写计划时工作区里的行号，树在变，
> 动手时以函数名为准。别人那段不起作用的补写代码（`root_attribute_backfill.rs` 及其调用）只读不改。
> （2026-11-19 修订：用户定删掉，P2 实测前已删去只属于它的 4 处、不提交，见 spec「已定事项」第 6 项。）
>
> **批准时复核（2026-11-19）**：HEAD 已到 `a22c9fb57`，与远端 `refactor` 同步——其间并入了远端 17 个提交（MBD 与 direct-store 补漏；
> `options.rs` 因此改了 8 行，与本功能无关，仍是干净的），面板一侧 036 / 038 的改动已提交并推送（`029f229d0`、`0140d6bb4`），
> `tools/deploy-dash/` 下现在没有未提交的改动。上面列的后端在飞块数量没变（`handlers.rs` 70 处、`manual_update.rs` 16 处、
> `batch_queue.rs` 1 处、`batch_worker.rs` 2 处、`e3d_collector.rs` 6 处），列为干净的文件仍是干净的；`docs/adr/` 里 ADR-103 仍没有人用。
>
> **实施位置**：共享工作区 `d:\work\plant-code\old\gen-model`。别人会从这棵树编包，所以每一步都做成「改完即可编译、行为自洽」；
> 后端开关的代码缺省是关（见「我自己定的事项」第 1 条），开关关着时每个阶段落地后对外行为都与改动前相同。新逻辑放进新文件
> （`src/data_interface/node_generate_ingest.rs`、`src/data_interface/ingest_progress.rs`），共享文件里只留接线。cargo 一律经编译锁
> （`output\ops\with-build-lock.ps1`，`-Jobs 2`），下文只写 cargo 参数。实测只在隔离环境（独立端口的库、后端、面板）做。

## Constitution Check

- **I 水位是承诺**：节点生成一侧不写 `applied_sesno` / `model_sesno`，也不写任何数据行；水位只由被带出的那条入库批次按现有
  收尾一笔推进。判定只读水位。进度数字是进程内的显示量，不是凭据：失败或中断时停在当时的值，不补满（FR-062）。
- **II 一份实现**：「缺不缺数据」是一个共用谓词（单节点与分组两个入口都调它）；入队走现有入口的同一个函数体，只多一个来源参数；
  「暂停时哪些行可以派发」是队列层的一个纯函数，旧函数是它的包装；进度数字只有任务行一个出处，队列快照与健康信息都是从它读出来再拼。
- **III 静默失效**：本功能的动机。判定结果、动作、每一种「没排」的原因都进回执（明确的取值，不落进「其它」）；查询失败写「没查成」；
  暂停却在跑写进健康信息；系统库失败、设计库没开始写进回执与队列快照；拿不到总数时不画假进度。
- **IV 队列任务**：不新增队列种类，带出的仍是一条普通数据批次（可消费、可收口）；「可复活」按现有规则——重启后内存队列清空，
  没初始化过的库不自动重排，下一次节点生成重新带出（FR-044）。放行标记只在内存里，不改持久化的暂停标志。
- **V 真值**：库号、会话号、任务号、节点号都取真值；判定查不到就是「没查成」，不拿 0 或空串顶替；进度的总数取文件索引条目数与
  枚举出的根数，拿不到就不报这一格。
- **VI 可执行守护**：每条新不变量配测试（见各阶段门）：纯函数测试、源码钉、队列层单元测试；需要真实数据的标 `#[ignore]`，
  结果写进 `docs/evidence/2026-11-19-spec041-node-generate-data-ingest.md`。

运行环境：Windows / PowerShell 5.1；cargo 经编译锁；不用 `cargo clean`。

## Complexity Tracking

1. **与未提交的改动挨着**。`handlers.rs`、`manual_update.rs`、`batch_worker.rs`、`e3d_collector.rs`、`stack.ps1`、接口文档、`CONTEXT.md`
   都带着别人的在飞块；
   面板文件当时带着 Spec 036 / 038 的未提交改动（同一批人的不同任务；2026-11-19 已提交并推送）。处置：动每份文件前先看 `git diff -- <文件>` 的在飞块，不回退、不改写；
   新逻辑放新文件，共享文件只做接线；每个阶段门把我的改动导成补丁存到 `output\spec041\patches\`（不进库）防丢。
2. **改了「暂停」的含义**（ADR-011 §9）。暂停原本是「什么都不出队」，现在多一个例外。处置：例外只由队列层的一个谓词表达，
   持久化的暂停标志、暂停 / 恢复接口、面板开关都不动；ADR-103 与 ADR-011 的修订先写；队列层测试钉住「没有标记的行在暂停时一条都不出队」。
3. **入队入口在源码钉覆盖的区间里**。`enqueue_manual_update_with` 到 `execute_one_dbnum` 之间有一条钉着「激活门内开新一轮、
   顺序、无 `.await`」的测试。处置：函数体整体挪进一个带来源参数的内层函数，仍放在这两个函数之间，钉住的顺序与唯一性不变；
   `DiscoveredBatch`（近 30 处字面量，分在 9 个文件）、`FrozenBatch`、`ManualEnqueueOptions`、`scheduler.enqueue` 的签名都不动。
4. **进度要穿过五层**：写入通道 → 任务行 → 队列快照 → 面板取数与数据格式 → 网页。处置：每层只加可缺省的格子；后端与面板分两个阶段，
   各自能独立验证；面板拿不到数字时按现状显示（FR-067）。
5. **整库入库的代价未知**（A3）。处置：P0 在隔离环境实测用时、峰值内存、扫描耗时，先回报再往下做。

## 前置事实修正

写计划时核对代码得到、规格背景里没写或写得不够准的事实：

1. **首次导入里解析保存与模型生成是同时进行的**（`dbnum_initialize::initialize`：解析 ∥ 生成 ∥ 两条写入通道 → 排空 → 核对 → 一笔收尾），
   不是一前一后。所以进度条是两条并排。
2. **首次导入的模型数量此前只在任务结束时一次写满**（`batch_worker.rs:4507–4516`）；解析保存从来没有数量。任务行过程中只有
   「当前步骤」与时间。增量那一路的模型数量是逐个累加的。
3. **只有系统库随入库批次一起走，元件库不走**（`scan_project_candidates`）。规格里「系统库」的写法是对的。
4. **任务详情每次入队都被整体重写**（`batch_scheduler.rs` 的 `set_detail`）。来源信息必须存在队列行的元数据里，由这段代码每次写出。
5. **`batch_failure_parked` 有副作用**（会清账、会消耗「首次告知」）。判定「这个库是不是连续失败已停」不能调它，要另加一个只读的窥视函数。
6. **人工入口遇到文件回退会自动改成清库重建**。节点来源必须在这里拦下、只报原因（FR-016）。
7. **人工入口在「水位已追平」时会顺手清失败账、放开模型重试**（`release_model_retry`、`reset_batch_failure`）。节点来源不做这两件事（FR-041）。
8. **面板网页是生成物**：改 `tools/deploy-dash/web/build/` 下的源文件，再由 `build.js` 生成 `deploy-agent/src/dashboard.html`，不直接改 html。
9. **模型树前端订阅任务事件并按 `kind` 解析 `task_progress`**（接口文档 §5.3）。所以进度数字不塞进这个事件，本期只走查询接口。

## 与规格的出入（请确认）

- **D1（FR-044 多一种状态）**：库已初始化、增量被带出（情形 (b)）期间后端重启：重启后巡检会把这条增量重新排出来，但它不带放行标记，
  增量同步关着时就排着不跑。库既没被自动接着做完，也不是「回到没入过库」，而是「已初始化、数据版本落后」。下一次对缺行节点生成会
  收编这条排着的行并放行。不把半截当成品、再点一次能带出，这两点与 FR-044 一致；字面上多一种状态。
  **实测（T306，`t306f` / `t306g`）**：重启后排出来的不是这条增量，而是整库重建——启动的写入标记回退（ADR-073 D3）对死在
  写库中途的库一律排 `reinitialize`，不带标记。「已初始化、数据版本落后」、排着不跑、再调新接口收编放行，这几点照旧；做完与
  不中断的增量逐行相同，代价是一次整库重建（样例 378 秒对 13 秒），期间节点的模型记录读空（SC-003，见证据 §9.2）。
- **D2（FR-066 的桌面版）**：面板有网页版和桌面版两个界面。网页版按 FR-066 完整实现（两条进度条）；桌面版只把同一组数字接进现有的
  任务行文字，不加新控件——桌面版的界面改动无法在「不开桌面窗口」的约束下看效果。
- **D3（FR-065 的「共几个」）**：前置系统库的总数按「这次请求带出或并入的系统库批次」算，不含此前已经在队里、与这次无关的批次。
- **D4（SC-009 的等待）**：判定与入队在这次请求里做完再应答，不设人为上限；P0、P2 各量一次，样例工程上多等超过 2 秒就先回报，
  届时的备选是「设上限，超时回执写『还在判』并指向健康信息」。

## 我自己定的事项

依据是批准时那句「没有明确推荐的，你结合当前情况选最合适的继续，并简要说明理由」。不合适的请直接改。

1. **开关**：后端键 `node_generate_data_ingest`（环境变量 `AIOS_NODE_GENERATE_DATA_INGEST`），**代码缺省关**；部署包
   `[init] on_node_generate = true` 显式写开。理由：现有测试、回放脚本、开发配置不受影响；实施期间树上每一步都不改变对外行为。
2. **只对被受理的请求判定**：格式不对、节点不存在、房间模型没就绪被拒（409）、与整库即时任务冲突被拒（409）的请求不判；
   一旦受理，节点生成失败或 120 秒超时照样判、照样带出（A8）。理由：被拒的请求没有「这次生成」可言。
3. **判定和入队与节点生成同时跑**，应答前等它的结果。理由：多等的时间 = 判定比生成多花的那一段，通常是 0。
4. **回执只多一格 `data_ingest`**，里面按库列出（单节点一条，分组每个库一条）。理由：FR-052 只许多一格；分组本来就跨库。
5. **判定的做法**：数据版本 ≤ 0 直接判「从没入库」，不查 `pe`；否则对选中节点和这次的生成根按记录号点查 `pe`（上限 2000 个，
   超出标「已截断」），有缺再区分「水位在、整库没行」与「个别缺行」。理由：点查走主键，量大也快；不扫表。
6. **便宜的检查放在扫描之前**：开关 → 形态 → 水位 → 队列快照 → 失败账（只读）→ 房间门 → 执行范围 → 增量阶段开关，都过了才扫描工程目录。
   理由：绝大多数请求在前几步就有结论，不该为它们付一次目录扫描。
7. **入队走现有入口的函数体，加一个来源参数**。节点来源有五处不同：不清失败账、不放开模型重试、已停的库跳过并带出上次失败、
   文件回退不自动清库重建、每个库给出结构化的结果而不是从告警文字里猜。理由：FR-012（同一道道门）与 FR-016 / FR-041。
8. **要么全排、要么一条不排**：目标库排不出行，或任何一个系统库被阻断 / 回退 / 已停，这次就一行都不排，也不开新一轮初始化。
   理由：只排系统库没有意义，还会留下一个没人收的轮次。
9. **放行标记存在调度器的行元数据里**，不加在批次结构上。暂停时可派发的行 = 带标记的行，或阶段早于某条已排队的带标记行的行
   （即它前面的系统库阶段）。理由：批次结构的字面量有近 30 处、分在 9 个文件，加一个字段要全改一遍；按阶段判前置，系统库阶段做完后
   重扫出来的新系统库行也能走，不会把带标记的设计库行卡死。
10. **暂停时也做「阶段做完后的重扫」**（把空闲轮的第一步抽成共用函数，暂停且有带标记的行在等时也跑）。理由：不跑的话设计库行要等到
    下一次定时巡检才被放进当前阶段。
11. **窗口余量继承标记**：增量按会话预算切窗时，补排的余量行带上原行的标记。理由：否则情形 (b) 只做完第一窗就停在暂停里。
12. **已经排着的无标记行**：队列没暂停且行没挂起 → 回执写「已有批次在排」；队列暂停或行挂起 → 走入队路径并入它并打上标记（不新增行）。
    理由：FR-040 与 FR-020 同时成立。
13. **重启后标记不保留**。理由：见 D1；持久化标记等于多一份要对账的状态，而再点一次就能带出。
14. **进度数字放在任务行**：新增 `data_progress`（`done` / `total` / `unit`）与 `units_failed` 两格，模型数量沿用已有的
    `units_done` / `total_units`。理由：任务行是进度的唯一出处，现有读者（任务接口、历史记录、面板）自动带上。
15. **「已存进库」在写入通道的写者那里数**：每笔事务带上它包含的元素数，写成功才累加；一块里的元素按事务数均摊（块末对齐到实数）。
    理由：这是唯一能说「已经在库里了」的位置；均摊的误差只在块内，块与块之间是准的。
16. **每秒一次把计数抄进任务行**，写者热路径上只动原子计数。理由：不在每笔事务上抢任务表的锁（SC-014）。
17. **不经 WebSocket 推进度**。理由：见前置事实 9；面板本来就是 2 秒读一次。
18. **队列快照里的进度是在接口那一层按任务号合并出来的**，不给队列行结构加字段。理由：队列行的字面量在三个文件里，其中两处是别的模块的测试。
19. **面板对所有在跑的入库任务都画进度条**，节点带出的加来源标记与系统库进度。理由：数字是任务自带的；只多显示，不改行为。

## 设计

### 1. 开关与适用范围（FR-043、FR-051、A5）

`options::node_generate_data_ingest()`，照 `auto_initialize_new_dbnums` 的写法（配置键、环境变量覆盖、纯函数
`effective_*`、测试用覆盖守卫）。只在「落盘（摄入）形态 + 外部持久层」下适用；别的形态回执写 `not_applicable`。开关关：回执写 `disabled`，
其余路径一行不走。

### 2. 判定（FR-001 – FR-005）

新文件 `src/data_interface/node_generate_ingest.rs`，一个入口 `evaluate(dbnum, selected, generation_roots) -> Verdict`：

- `DbnumState::read(dbnum)` 读不到 → `Unknown{reason}`（没查成）。
- `applied_sesno <= 0` → `Missing(NeverIngested)`。
- 否则把选中节点与生成根（去重，上限 2000）拼成记录号列表，一条
  `SELECT VALUE record::id(id) FROM [pe:⟨…⟩,…] WHERE record::exists(id);` 点查。全在 → `Present`；有缺 → `Missing(NodeRowsMissing{checked, missing, truncated})`，
  并用 `dbnum_has_any_pe_row` + `has_data_backing` 区分「水位在、整库没行」（按从没入库处理，对应现有的「按首次导入入队」）。
- 查询出错 → `Unknown{reason}`。拼进 SurrealQL 的记录号只由数字构成，仍过一遍格式校验。
- 只是版本旧（行都在、`file_latest_sesno > applied_sesno`）→ `Present`，回执照样给出两个版本（FR-003）。

文件最新版本取直读树的 `session_fingerprint`（进程里已有，不读盘）。

### 3. 触发与入队（FR-010 – FR-016、FR-040 – FR-042）

**接入点**：`handlers.rs` 的 `model_generate` 与 `generate_group_scope`，在请求被受理、后台生成任务起出去的那一刻，同时起一个判定任务；
应答前取它的结果拼进回执。显示查询、整库模型接口、启动续跑、增量与初始化内部的生成都不经过这两个函数的这一段（FR-042），用源码钉守住
「只有这两处调用 `node_generate_ingest::run`」。

**顺序**（任何一步有结论就停，后面的不做）：

1. 开关、形态 → `disabled` / `not_applicable`。
2. 判定（上一节）→ `Present` / `Unknown` 到此为止。
3. 队列快照里这个库已有行：在跑 → `already_running`；排着且带标记 → `already_queued`；排着、无标记、队列没暂停且没挂起 → `already_queued`；
   排着、无标记、队列暂停或行挂起 → 继续往下走（并入并打标记）。
4. 失败账只读窥视：这个库连续失败已停（按巡检同一条规则：失败之后文件又有新会话的不算停）→ `not_enqueued: parked_after_failures`，带最近一次失败。
5. `check_room_init_gate(false)` → `room_init_loading` / `room_init_degraded` / `room_init_blocked`。
6. 执行范围（`update_scope` + `admits`）→ `out_of_scope`。**2026-11-20 改（T603 发现）**：只问 `admits` 漏了扫描入队还要过的监听限定
   （`watch_dbnums`）、调试限定与项目归属，限定外的库预检说可以排、入队却报 `no_candidate_file`。改为经 `AiosDBManager::exclusion`
   （与扫描、`/dbnums` 同一个谓词），`message` 带挡它的那一道门的原话；扫描里被这些门划掉的库对节点来源也报 `out_of_scope`。
7. `options::data_incremental()` 关 → `data_incremental_off`（这个开关关着时什么批次都不消费，排了也不会跑）。
8. 扫描 + 入队：新入口 `enqueue_node_generation_ingest(project, mdb, dbnum, origin)`，与 `enqueue_manual_update_with` 共用一个内层函数。
   节点来源的不同点见「我自己定的事项」第 7、8 条。每个库的结果是一个明确的取值：`out_of_scope`、`no_candidate_file`、`duplicate_files`、
   `file_identity_blocked`、`file_rolled_back`、`file_unreadable`、`watermark_unreadable`、`up_to_date_rows_missing`、
   `parked_after_failures`、`prerequisite_blocked`（带是哪个系统库、为什么）、`enqueued`、`merged`、`already_covered`。
   入队成功后，在激活门内（没有 `.await`）给目标行打标记、记下来源（节点号、请求时刻）与这次带出的系统库任务号。
9. 处理层不触发人工入口附带的三件事（元件库版本对账、生成器对账、模型追平重排）。

情形 (a) 排出来的是首次导入；情形 (b) 是到文件最新版本的增量；(b) 里文件没有更新的会话 → `up_to_date_rows_missing`，不清库（FR-016）。

### 4. 暂停时的放行（FR-020 – FR-023）

- `batch_queue.rs`：新函数 `freeze_next_with_pause_exemptions(queue, paused, in_flight_empty, is_exclusive, is_eligible, is_pause_exempt)`；
  原 `freeze_next_concurrent` 变成传 `|_| false` 的包装，现有调用与测试不动。暂停且谓词为假的行像挂起行一样跳过；没暂停时谓词不参与。
- `batch_scheduler.rs`：`RowMeta` 加 `node_origin: Option<NodeOrigin>`（有它 = 带标记；并入时保留；详情重写时一并写出
  `"origin": {"kind": "node_generate", "refno": …, "requested_at": …}`）。`next_dispatch` 传入的谓词：这一行带标记，或它的阶段早于
  队列里某条排着的带标记行的阶段。另加三个小方法：给某库排着的行打标记、把运行行的标记带给补排的余量行、读行注记（给队列快照用）。
  打标记之后要唤醒一次工作循环：它空闲时每 30 秒才自己醒一次（`IDLE_WAKE`），不唤醒就保证不了 SC-012 的 10 秒。
- `batch_worker.rs`：空闲轮第一步（阶段重扫）抽成共用函数，主循环在「暂停且有带标记的行在等」时也调它；`requeue_window_remainder`
  补排后调用「继承标记」。持久化的暂停标志、`set_paused_persistent`、暂停 / 恢复接口一行不改。
- 系统库那一步失败：失败的批次在阶段协调器里留下一条阻断（`mark_failed`），当前阶段就一直停在系统库阶段
  （`reconcile_pending` 取「还有行的阶段」与「阻断所在阶段」里最早的），设计库行过不了 `allows_dbnum`，不会开始。这是现有行为，
  不用新写。队列快照的 `blocked_by_phase` 与 `blockers` 照现状给出是谁挡的，健康信息的本功能块里也写。

### 5. 回执与健康信息（FR-030 – FR-034）

回执新增一格（其余字段、状态码不变）：

```json
"data_ingest": {
  "enabled": true,
  "libraries": [{
    "dbnum": 7997,
    "verdict": "missing",
    "missing_reason": "never_ingested",
    "checked": 0, "missing": 0, "truncated": false,
    "action": "enqueued",
    "intent": "first_import",
    "task_id": "db-20261119-101500-000123",
    "prerequisites": [{ "dbnum": 1112, "task_id": "db-20261119-101500-000122" }],
    "released_under_pause": true,
    "reason": null,
    "message": "这个库没有入库数据，已排入库（首次导入）",
    "applied_sesno": 0, "file_latest_sesno": 92,
    "last_failure": null
  }]
}
```

`verdict`：`present` / `missing` / `unknown` / `not_applicable` / `disabled`。`missing_reason`：`never_ingested` / `node_rows_missing`。
`action`：`enqueued` / `already_queued` / `already_running` / `not_enqueued` / `none`，生成预检里另有 `would_enqueue`（见文末「确认框带来的改动」）。
`intent`：`first_import` / `incremental` / `reinitialize`。落到的那条批次是整库重建（重启恢复、回退检出或人工重新解析排的，
在跑、排着或要并进去都算）时报 `reinitialize`，措辞说「整库重建」：队列合并从不把重建降回普通窗口。没落到批次时报扫描判出的那两种（T308）。
`reason` 是第 3 节列的那些取值，`message` 是给人看的一句话。

`/health` 新增 `node_generate_ingest`：开关、是否适用、此刻被放行在跑 / 在等的库（带 `blocked_by_phase` 与挡它的库）、最近 8 次判定
（哪个库、哪个节点、什么时候、结论、任务号与任务当前状态）。队列暂停而有放行的批次在跑时，这一块写明（US2 场景 5）。
任务行的 `detail.origin` 说明来源与节点（FR-032）。上次入库失败由第 3 节第 4 步带进回执（FR-034）。

### 6. 入库进度的数字（FR-060 – FR-065）

新文件 `src/data_interface/ingest_progress.rs`：一组原子计数（解析保存的总数与已存数、模型的总数 / 已完成 / 失败），挂在数据任务的
任务上下文里；一个随任务生灭的采样器每秒把它们抄进任务行，任务收尾前再抄最后一次。任务上下文之外（命令行、预览、单元测试）全部是空操作，
与现有的 `set_active_task_stage` 同一个做法。

- **解析保存的总数**：`e3d_collector.rs` 加 `stream_baseline_with_progress`（多一个「索引读完」回调，拿到 `index.entries.len()`），
  `stream_baseline` 变成它的包装；函数仍放在原位置，现有两条源码钉（共用四个调用、收集器不碰库）继续成立。
  这份文件带着别人 6 处未提交的改动，都不在这个函数里。
- **已存数**：`persist_writer.rs` 的 `WriteJob` 加 `units`（`with_units(n)`，缺省 0）；写者写成功一笔，把 `units` 加进通道的计数。
  `baseline_ingest.rs` 的 `dispatch_chunk` 给每笔元素事务分配元素数（块内均摊，块末对齐；被跳过的记录记在块的第一笔上）。
  目录依赖闭包与父层补缺的事务 `units = 0`：它们不改变总数，这一段只显示步骤名（FR-064）。
- **模型**：`dbnum_initialize.rs` 的模型半边开工时写总数（枚举并放行的根数）；每笔模型事务带上它的根数（`with_units`），
  模型 lane 写成才累加已完成（与数据段同一口径），失败的另记。最初写的是「交出一片就算」，T407 做失败注入时核出：
  库断了以后生成照跑、lane 照收（`StopWriting` 只是不写），交出即算会在库断之后接着涨到总数，违反「失败不补满」。
  `batch_worker.rs:4507–4516` 收尾那段从「逐个加一」改为「按清单长度对齐」，避免重复计数。增量那一路的模型数量已是逐个累加，不动。
- **任务行**：`TaskEntry` 新增 `data_progress: Option<{done, total, unit}>` 与 `units_failed: Option<u32>`（缺席不序列化），
  新增两个设置函数；字面量各处同步（`task_registry.rs` 里 7 处、`task_history_log.rs` 的测试助手 1 处）。
- **队列快照**：`queue_snapshot` 在应答里按任务号给每一行并上 `stage`、`started_at`、`data_progress`、`units_done`、`total_units`、
  `units_failed`，以及行注记 `origin`、`origin_refno`、`pause_release`（`node_generate` / `prerequisite`）；顶层加
  `node_generate_ingest.active[]`：每个被带出的库一条，含 `state`（等系统库 / 排队 / 在跑）与
  `prerequisites: {total, done, failed, running_dbnum}`（按带出的系统库任务号逐个查任务状态算出）。`/health` 的同名块用同一个构造函数。
- **队列表的另三格**（2026-11-19 面板设计 S12 / S13 定）：
  - 会话区间：行上已有 `start_sesno` / `end_sesno`（`model_only` 看 `model_start_sesno`），后端不加。
  - 来源 `source`：`node_generate`（行注记有节点来源）、`manual` / `rollback`（行的 `reinit_trigger`，面板写「人工」「重启恢复」）、
    `rescan`（重扫发现的行，面板写「巡检」）、`trigger`（其余真实触发）。重扫与真实触发之分要在 `RowMeta` 里记入队时的 `hold`，
    真实触发并进重扫行后改记 `trigger`；队列行的结构仍不动（见「确认框带来的改动」）。
  - 在等谁 `waiting_on`：行的 `blocked_by_phase` 有值时，写出挡它的库号——队里阶段比它早、还排着或在跑的行（挂起的不算），
    加上初始化协调器快照 `blocked_by` 里阶段更早、有库号的那几条（实现时发现 `blocked_by` 只记失败 / 停放的库，正常情况下
    挡着的是队里还没跑完的系统库，所以两部分都算）。面板的「挂起」只指 `state = held`（重扫发现、等真实触发或空闲时消化）；
    「等系统库 …」跟着 `waiting_on` 走，排着的行也可能有。
  - 实现位置：`BatchScheduler::panel_rows`（行 + 任务行格子 + 注记，缺席的不写）与 `node_generate_ingest::queue_block`
    （`active[]`，与 `/health` 同名块共用 `active_libraries`）；`handlers.rs` 只调这两处，并把「接口文件只在 `/health` 读本功能块」
    那条源码钉放宽到队列快照可再读一次。余量行（worker 自己排回的续跑）记 `trigger`。
- **只增不减**（FR-062）：采样器只在数值变大时写；总数只在首次出现时写。

示例（队列快照里在跑的一行，新增的格子）：

```json
{ "task_id": "db-…", "dbnum": 7997, "state": "running",
  "origin": "node_generate", "origin_refno": "24381/1204", "pause_release": "node_generate",
  "stage": "ingest_and_generate", "started_at": "2026-11-19T10:15:04+08:00",
  "data_progress": { "done": 123456, "total": 250000, "unit": "elements" },
  "units_done": 37, "total_units": 412, "units_failed": 1 }
```

### 7. 面板上的进度条（FR-066、FR-067）

- **取数**（路径都在 `tools/deploy-dash/` 下）：`deploy-dash/src/data/stack.rs` 的 `push_backend_jobs`（每 2 秒读一次 `/api/v1/queue`）
  认新增的格子 → `deploy-dash/src/model.rs` 的 `QueueRow` 加一个可缺省的 `progress` → `deploy-dash/src/agent_adapter.rs` 的
  `backend_jobs` → `deploy-agent/src/backend.rs` 的 `QueueRowState` → `deploy-agent/src/state.rs` 的 `jobs_summary_wire` → 数据格式。
  另有三处同步：`deploy-dash/src/data/remote.rs`（远程取数时把数据格式转回来）、`deploy-dash/src/watch.rs`、两份模拟数据
  （放一条带进度的在跑行）。
- **数据格式**：`deploy-dash-proto/src/status.rs` 的 `QueueRow` 加可缺省的格子（`serde(default, skip_serializing_if)`），协议版本号不变；
  除进度那几格外另有队列表的 `start_sesno`、`end_sesno`、`source`、`waiting_on`（第 6 节）；
  `PROTOCOL.md` 同步，样例另加一份带进度的。现有样例的往返测试不改、照旧通过。
- **网页**：`web/build/b-body.html`（「后端任务」卡片里加一块进度区）、`a2-extra.css`（沿用上传进度条的样式）、`c2-status.js`
  （在跑的那一行：两条进度条各带「已完成 / 总数」与百分比，下面一行写步骤名、已用时间；节点带出的写「节点 24381/1204 带出」与
  「系统库 3 / 5」；没有总数只写步骤名与已用时间；没有进度格子时与现在一样）。步骤名的中文对照放在网页这边
  （`ingest_and_generate` → 解析保存与模型生成、`drain_lanes` → 等待写入完成、`verify` → 核对、`task_end` → 收尾提交 等）。
  `node web/build/build.js` 重新生成 `dashboard.html`。失败的任务在现有的「失败」入口里已有原因，进度区在任务结束后消失。
- **网页版式**（2026-11-19 设计稿 S12 – S14，Pencil 导出图在 `_scratch\monitor-queue-ui\pencil\exports\`）：
  - 新开「增量任务」页（S12）：顶上四个数（在跑、排队、挂起、近 24 小时完成 / 失败）；「正在跑」卡片两条进度条加步骤条（按后端
    `stage` 的实际取值排）；队列表（位次、库、类型、要做的、会话区间、来源、状态、已等）；右栏最近完成。
  - 暂停时（S13）：黄色横幅带「恢复增量同步」；节点带出的行写「放行」排在最前，其余写「暂停中」。
  - 没有总数时只写已存数与已用时间，不画百分比。
  - 数据条已存数还是 0、步骤还在 `ingest_and_generate` 时，条下写「解析中，解析完才开始写库」。部署配置的块大小是
    100 万个元素（`sync_chunk_size`），样例库整库一块，整块解析完才交给写者（T407 实测：7997 调试版前约 130 秒停在 0，
    之后约 65 秒写满）；模型条在这段时间里照常走。后端不为进度改块大小（会动入库本身的速度与事务切法）。
  - 概览的「后端任务」卡片（S14）只放迷你进度条、在跑 / 排队 / 挂起数与「看队列 →」，完整的队列在新页里。
- **桌面版**：把同一组数字接进现有任务行的文字（`deploy-dash/src/ui/kpi.rs`、`ui/sheets.rs`；D2）。
- **测试**：`tests/web-unit.js` 加用例（有两组数、只有一组、没有总数、没有格子、节点带出、系统库进度、数值不超过 100%）；
  `stack.rs` 的解析测试；模拟模式下打开网页截图。

### 8. 部署配置与文档（FR-043、边界 Always）

- `scripts/stack/stack.ps1`：`[init]` 认 `on_node_generate`（已知键、读取、渲染成后端的 `node_generate_data_ingest`、自检里核对
  `/health` 的开关与配置一致）；`scripts/stack/package/stack.default.toml` 写 `on_node_generate = true` 与注释（大库的代价、怎么关）；
  `scripts/stack/tests/generate.tests.ps1` 加断言；`INSTALL.zh.md` 加一段。
- 文档：`docs/adr/ADR-103-…md`（节点生成带出入库、暂停时的放行、进度口径）；`ADR-011` 追加「2026-11-19 修订：暂停的一个例外」；
  `ADR-064` 加一行指针；`docs/specs/web-service-api.md` 的 §4.1（健康信息新块）、§4.4（任务行新格子）、§4.5（回执新格子）、
  §4.8（队列快照新格子、暂停的例外）、§4.12（:2133「不进数据批次队列」改写）；`CONTEXT.md` 加词条；`DbOption.toml` 示例加一行注释。

## 实施阶段与阶段门

### P0 基线、隔离环境、实测、决策记录草稿（不改产品代码）

- 复核 HEAD 与工作区，记下要动的文件当时的在飞块；数清 `TaskEntry`、面板 `QueueRow` 的字面量。
- 逐条读会碰到的源码钉：`batch_worker.rs` 里钉 `idle_round` 的两条（:7536、:9538）、`handlers.rs` 里钉 `model_generate` 的四条
  （:7665、:7722、:7849、:8653）、`on_demand_model.rs:1305`、`manual_update.rs` 里钉入队入口的两条（:7989、:8041）、`e3d_collector.rs:1089` 与 `:1188`、
  `baseline_ingest.rs:742`、`cata_dependency.rs:1437`。得出「哪些形状不能动、哪些断言要有意改」，补进本计划「有意改动的现有断言」。
- 隔离环境（独立端口的库 18209、后端 18222、面板 18650；不碰线上安装与另一套开发环境）：用样例工程起一套全新的，增量同步关着。
- 基线：数据面相关单元测试、面板 `node tools/deploy-dash/tests/web-unit.js` 与 `node tools/deploy-dash/web/build/build.js --check`、
  面板各 crate 的测试各跑一遍留底；记下基线里已知失败的那 1 条。
- 实测（SC-010）：在隔离环境按现有做法（按库执行）初始化一个从没入过库的样例库，量总用时、解析保存与模型生成各自用时、后端峰值内存；
  量一次工程目录扫描的耗时；量节点生成接口当前的耗时（SC-009 的对照）。
- 起草 ADR-103 与 ADR-011 的修订（只写文档）。

**阶段门**：证据文档里有基线结果与实测数；整库入库超过 10 分钟或峰值内存超过机器内存的一半，先回报再往下做；源码钉的结论写回本计划。

### P1 开关、判定、回执（开关关：行为不变）

- `options.rs` 的开关；`node_generate_ingest.rs` 的判定谓词、取值类型、回执组装；失败账的只读窥视函数。
- （已改，见文末）`model_generate` / `generate_group_scope` 接线：开关关 → `disabled`；开关开 → 判定并写回执，`action` 暂为
  `not_enqueued: enqueue_not_wired`（部署包的开关到 P6 才写开，这个中间态不会出厂）。
- 测试：判定谓词与回执组装的纯函数测试（每一种取值）；开关关时回执除新增一格外逐字段不变；源码钉「只有两处调用」。

**阶段门**：`cargo test --lib node_generate_ingest`、`cargo test --lib options`、现有按需生成的回归测试；`cargo check`。

### P2 入队入口（节点来源），不含暂停放行

- `manual_update.rs`：函数体挪进带来源参数的内层函数；新入口 `enqueue_node_generation_ingest`；节点来源的五处不同与「全排或不排」；
  每库结构化结果。`handlers.rs` 把判定结果接到入队。队列暂停时行只是排着，回执如实写「已排队，队列暂停中」（放行在 P3）。
- 测试：人工入口的现有测试全部照旧通过（行为未变的证据）；节点来源的每一种结果各一条；「已停的库不清账」「回退不清库」
  「系统库过不去则一行不排、不开新一轮」；`manual_update.rs:8038` 那条钉继续通过。
- 隔离环境：增量同步**开着**，对一个没入过库的库的节点生成 → 入库做完，与按库初始化的结果比对（SC-002 的第一遍）。

**阶段门**：`cargo test --lib manual_update`、`cargo test --lib increment_manager`、`cargo test --lib batch_scheduler`；隔离环境比对结果进证据。

### P3 暂停时的放行、健康信息、重启语义

- `batch_queue.rs` 的新函数与包装；`batch_scheduler.rs` 的行元数据、谓词、三个小方法、详情里的来源；`batch_worker.rs` 的阶段重扫共用函数与
  余量继承；`/health` 的新块。
- 测试（队列层纯函数）：暂停时无标记的行一条不出队；带标记的出队；前置阶段的行出队、同阶段无标记的不出队；没暂停时谓词不参与；
  并入保留标记；余量继承。调度器层：标记、收编、详情写出来源。现有暂停测试不改。
- 隔离环境：增量同步**关着**，SC-001、SC-003、SC-004（含入库进行中重启）、SC-006、SC-011、SC-012；情形 (b)（SC-005，用带后续保存的
  样例文件或增量回放数据）；D1 那种状态走一遍。

**阶段门**：`cargo test --lib batch_queue`、`batch_scheduler`、`batch_worker`（相关过滤）；隔离环境各条结果进证据。

### P4 入库进度的数字（后端）

- `ingest_progress.rs`、`persist_writer.rs`、`e3d_collector.rs`、`baseline_ingest.rs`、`dbnum_initialize.rs`、`batch_worker.rs`
  （任务上下文、采样器、收尾对齐）、`task_registry.rs`（两格与设置函数）、`handlers.rs` 的 `queue_snapshot` 与 `/health` 块。
- 测试：块内均摊之和等于块的元素数；写者只在成功后累加、失败不加；采样只增不减；收尾对齐不重复计数；任务行缺席格子不序列化；
  队列快照合并（有 / 无任务行）；现有源码钉继续通过。
- 隔离环境：SC-013（每 2 秒读一次任务信息，记录整条曲线）、SC-014（采集前后各 3 次首次导入的用时）。

**阶段门**：`cargo test --lib ingest_progress`、`persist_writer`、`baseline_ingest`、`dbnum_initialize`、`task_registry`、`e3d_collector`；
SC-013、SC-014 的数进证据；SC-014 超过 5% 先回报。

### P5 面板上的进度条

- 第 7 节所列文件。Spec 036 / 038 的面板改动已于 2026-11-19 提交并推送，开工时面板文件是干净的（见「提交方式」）。
- 测试与截图见第 7 节；隔离环境里做 SC-015（节点带出一次、按库「生成模型」一次、失败一次）与 SC-016。

**阶段门**：`node tools/deploy-dash/tests/web-unit.js`；`node tools/deploy-dash/web/build/build.js --check`；面板各 crate 的
`cargo check` 与测试；截图进证据。

### P6 部署配置、文档、端到端证据

- 第 8 节所列文件；`scripts\stack\tests\Run-StackTests.ps1`。
- 用部署包的缺省配置（开关开、增量同步关）在隔离环境从头走一遍 US1 – US5，逐条填「验收对照」的出处；SC-007 的每一种「没排」逐一注入；
  SC-008 的不变项逐一核对；全量测试跑一遍，与 P0 的基线对比。

**阶段门**：证据文档齐；全量测试除基线已知的那 1 条外全部通过；接口文档、ADR、`CONTEXT.md` 与实现一致。然后回报，请示提交。

### 确认框带来的改动（2026-11-19 确认，选 (A)；与上面各阶段冲突处以本节为准）

按规格「2026-11-19 修订：显示模型前先问」一节的推荐做法 (A)：

- **P1**：判定谓词、取值类型、「数据」一块的组装不变；接线点从 `model_generate` / `generate_group_scope` 改为生成预检
  （`src/fast_model/node_model_status.rs` 的判定与 `src/web_service/node_model_status.rs` 的 HTTP 层）。节点生成接口不接线、回执不加格子，
  `handlers.rs` 里钉 `model_generate` 的那几条不再相关。预检本来就是只读、按需现算（ADR-099），它自己的源码钉
  （`node_model_status_is_a_single_read_only_get` 等）P1 开工前逐条读。
  为了让预检就能说「排得上 / 排不上、为什么」（FR-030、FR-075），「数据」一块顺带把入队之前那几道便宜的检查做一遍只读预演
  （队列、失败账已停、增量而文件不比水位新、房间初始化门、执行范围、数据增量开关），都过报 `action = would_enqueue`；前端只在
  `verdict = missing` 且 `action = would_enqueue` 时问。P2 的新接口走同一条检查链，过了再扫描入队；文件级的门（文件身份、
  重号、回退、前置系统库）只在新接口的回执里。
- **P2**：入队入口不变（`enqueue_node_generation_ingest`）；HTTP 侧新增一条 `POST`（暂名 `/api/v1/node/data-ingest`，请求只有 `refno`），
  由它调入队入口、写回执；路由表（`src/web_service/mod.rs`）加一行。
- **P2 实施时定下的几处**（2026-11-19）：
  - 队列行上的节点来源标记（`node_origin`）随 P3 一起做：P2 排出的行与人工执行的行一样，队列暂停时只是排着（回执如实写，
    `released_under_pause = false`）。
  - 首次导入还是增量，取预检那份判定；新接口不另判。
  - 「全排或不排」：目标库或任何一个前置库（元数据、元件库）记了一条「没排」，就在活动闸之前整次早退；只对目标库算数的跳过
    （已是最新、配置为仅记录并跳过）不挡前置库。
  - `already_covered` 按入队之后这个库的队列事实报（被哪条在跑 / 排着的批次覆盖）。
  - 入队走共用的 `BatchScheduler::enqueue`，真实触发照旧给进程上弦（`arm_auto_work`）；人工执行之后那三件事（目录版本对账、
    生成器对账、模型追平重排）不做。
  - `file_unreadable` 在 P2 的扫描入队里没有产生处，取值留着；`watermark_unreadable` 放宽为「这个库的入库状态读写失败
    （水位、扫描观察或有没有数据）」。
  - HTTP 处理函数放在 `src/web_service/node_model_status.rs`（与预检同一套记录号解析与错误映射），`handlers.rs` 不碰。
  - 隔离环境的行数参照改用 T206 里同一份程序、全新库走手动初始化的那遍（`t206m`）：P0 的数是早一版程序量的，7997 房间边
    差 13 条，与 041 无关（证据 §8）。
- **P3 实施时定下的几处**（2026-11-19）：
  - 放行谓词照第 4 节：这一行带标记，或它的阶段早于队列里某条**排着的**带标记行。带标记的行开跑以后不再替更早的阶段开门。
    与这次无关、阶段更早的排着的行（暂停期间有人对系统库人工执行）也会一并放行：首次导入时这些库本来就是前置、会被并入；
    按「哪次请求带出的」逐行区分要多记一份账，不做。
  - 标记只在调度器的行元数据里（`RowMeta.node_origin`），不进持久化的队列；重启后没了，再点一次由入队路径收编（第 13 项、D1）。
    同一库已有标记时不覆盖（再点不改来源）。
  - 打标记在激活门里、入队循环之后、收养之前，中间没有 `.await`；打完唤醒工作循环（SC-012）。
  - 任务详情每次整份重写，所以来源经共用的详情组装写出：并入时与打标记时都带上 `origin`。
  - `NodeOrigin` 另记这次带出或并入的前置库任务号，健康信息据此写「在等谁」。
  - 预检第 3 步：已排着的行带标记时，队列暂停也报 `already_queued`，`released_under_pause = true`；不带标记、且暂停或挂起的行
    照旧走入队路径收编。`released_under_pause` 的取值：队列暂停、动作不是 `already_running` 时，入队之后目标库排着的行带标记，
    或者没有排着的行、在跑的正是这次的任务号。
  - 工作循环：空闲轮第一步（阶段与范围重扫）抽成共用函数，放在 `idle_round` 之前；暂停且有带标记的行排着时，主循环也调它
    （同样隔离 panic）。空闲轮其余的活（房间收敛、积压）暂停时照旧不做。
  - 补排的余量行在补排之后继承在跑行的标记。
  - `/health.node_generate_ingest` 的键：`enabled`、`applicable`、`queue_paused`、`released`（每行：库、任务号、状态、阶段、节点、
    请求时刻、`blocked_by_phase`、`waiting_on` 即前置库的任务号与状态）、`blockers`（有放行时照抄阶段协调器的阻断）、
    `running_under_pause`、`note`、`recent`（最近 8 次判定，新的在前，带任务当前状态）。只读进程内状态，两套应答各写一次。
  - 入队入口 `enqueue_node_generation_ingest` 多一个参数 `origin`（节点号与请求时刻由 HTTP 层给）。
  - 队列快照的行（`QueueRow`）不加字段：另两个模块的测试直接构造它，加字段要改那两处；行的来源看任务详情的 `origin` 与健康信息。
- **P3 – P6**：不变。接口文档的改动从 §4.5（节点生成）挪到 §4.5.3（生成预检）与新接口一节；§4.12 那一句改为
  「节点生成自己不进队列；入库只在人确认之后经新接口排」。
- **新增 P7 模型树前端（plant3d-web，另一个仓库）**：
  - 改的文件（预计）：`src/api/genModelV1Api.ts`（预检应答的新一块、新接口；此刻带着别人的未提交改动）、
    `src/composables/nodeModelStatus.ts` 与 `nodeModelFacts.ts`（事实里多一块）、`src/composables/generationFill.ts`（纯函数：要不要问、
    问什么、按钮的后果）、`src/composables/useModelGeneration.ts`（显示流程与右键重新生成：与 `confirmFill` 合成一个框；
    「直接生成」按库记在本页）。这个仓在 `main` 上带着 153 项别人的未提交改动：照 gen-model 这边一样先留底、只导自己的块。
  - 测试：vitest 纯函数测试（每一种不弹框的情形、合成一个框、本页不再问）、接口客户端测试、`node scripts/type-check.mjs`；
    隔离环境里用浏览器走 SC-017 – SC-019，截图进证据。隔离环境的 `www` 换成这个仓本地构建的产物（只换隔离环境那份，
    不碰 `releases\`）。
  - 前端的改动单独导补丁，做完同样请示提交，不推送。
- **顺序**：P0 → P1 → P2 → P3 → P4 → P5 → P7 → P6。确认框要有预检的「数据」一块（P1）、新接口（P2）和暂停时的放行（P3，
  不然选了「先解析保存」也不会跑）；进度数字与面板进度条不影响它。原定 P7 在 P4 之前；2026-11-19 用户要先在监控面板看到
  增量任务的进度与队列，P7（另一个仓）与 P4 / P5 互不依赖，故挪到 P5 之后。
- **(B)**：没选，不做。
- **P0 实测带出的一点（与确认框无关）**：首次导入的总时长由整库模型生成决定（7997：6772 根约 121 秒；7333：32038 根
  约 490 秒；都是每秒 55 – 65 根），解析保存那条 36 / 66 秒就写完。数据半边做完目录依赖（解析加生成语句：7997 约
  3.7 秒、7333 约 1 秒，写入时长没有单独记）之后，任务的阶段名一直停在「依赖闭包」，其实是在等模型生成（`initialize`
  里数据、模型两半 `try_join`，两半都完才换到 `drain_lanes`）。P4 的模型进度条在这段时间里照常往前走，所以**不用**
  给依赖闭包加数。阶段名会让人以为卡在依赖闭包（7333 停了 7 分钟），改不改另议，不在 041 范围。

## 验收对照

「出处」一列收尾时填证据文档的节号。

| 条目 | 怎么验 | 阶段 | 出处 |
|---|---|---|---|
| SC-001 没入过库的库上点节点 → 自己入库 | 隔离环境、增量同步关：回执、任务结束后的水位、选中子树逐元素查 `pe` | P3 | 证据 §9.1、§13.3 |
| SC-002 与按库初始化的结果相同 | 两套全新环境，各表行数逐项比对 | P2（开着）、P3（关着） | 证据 §8.1、§9.1、§13.3 |
| SC-003 入库期间节点模型一直查得到 | 每 3 秒查一次模型记录直到任务结束 | P3 | 证据 §9.1、§13.3；重启路径上不成立，见 §9.2 第 1 条 |
| SC-004 暂停时只放行这一个库 | 预先排着另一个库的批次；结束后它没执行、队列仍暂停；入库中重启后仍暂停 | P3 | 证据 §9.1、§13.3 |
| SC-005 新建节点带出增量 | 带后续保存的样例文件；回执、水位、未变元素的行没被改写 | P3 | 证据 §9.1（t306d）、§13.3（t603b） |
| SC-006 不重复 | 入库在排 / 在跑时再点 3 个节点，队列行数不变、任务号相同 | P3 | 证据 §9.1、§13.3 |
| SC-007 没排上的都点名 | 逐一注入六种情形，核对回执的原因取值 | P2、P6 | 证据 §13.3（六种逐一注入；范围那一种当场改过）；纯函数测试见 §8 |
| SC-008 不该变的没变 | 开关关时回执比对；人工入口的现有测试；显示查询 / 整库接口 / 启动续跑不触发；全量测试 | P1、P2、P6 | 证据 §7、§8、§13.3；全量测试 §13.4 |
| SC-009 接口不变慢 | 与 P0 的对照比较；触发那一次多等的时间 | P0、P2 | 证据 §3、§8.1、§9.2 第 4 条、§13.3 |
| SC-010 代价看得见 | P0 实测用时与峰值内存 | P0 | 证据 §3 |
| SC-011 中断可恢复 | 入库中杀后端再起；再点一次带出并做完 | P3 | 证据 §9.1、§9.2 |
| SC-012 后台自己跑起来 | 回执时刻到任务进入运行的间隔 | P3 | 证据 §9.1、§13.3 |
| SC-013 进度是真的 | 每 2 秒读任务信息的整条曲线；总数不变、已完成单调、结束对齐、与 `pe` 行数对账；失败不补满 | P4 | 证据 §10.1 |
| SC-014 采集不拖慢 | 采集前后各 3 次首次导入的总用时中位数 | P4 | 证据 §10.1 |
| SC-015 面板上看得到 | 三次（节点带出、按库生成、失败）的页面截图 | P5 | 证据 §11.1 |
| SC-016 新旧兼容 | 新面板 + 模拟数据（无进度格子）；面板现有的数据格式测试。实际改用 P4 之前的后端（规格写的是「模拟数据或旧版」）：模拟数据的在跑行都带进度，表示不了不报进度的后端 | P5 | 证据 §11.1；tasks.md T501 |
| SC-017 弹框矩阵 | 隔离环境里六种情形逐一点，只有「缺数据可排」弹框；超过 20 个单元只弹一个框；截图 | P7 | 证据 §12.1 |
| SC-018 选「直接生成」 | 队列不加批次、生成回执不变；同一页同库不再问、刷新后再问 | P7 | 证据 §12.1 |
| SC-019 新旧前后端互配 | 新前端 + 旧后端、旧前端 + 新后端各走一遍 | P7 | 证据 §12.1 |

## 有意改动的现有断言

P0 逐条读完源码钉（2026-11-19，按测试名记在证据文档 §1）的结论：**没有一条现有断言要改**，前提是照下面「放法」写代码。
写计划时列的三条：

1. **首次导入收尾的模型数量**（`batch_worker.rs` 首次导入收尾那段，`set_unit_totals` 加逐个 `bump_units_done`）：没有测试或源码钉断言
   「加了几次」，只改代码，结束时的值不变。
2. **钉 `idle_round` 的两条**（`model_stage_gate_covers_batch_and_idle_consumers`、`a_failed_idle_round_backs_off_instead_of_waking_itself`）：
   钉的是模型门的两处文字与「区间里只有一处 `.wake()`、由 `wakes_immediately` 把门」，不钉第一步的字面形状。共用的重扫函数
   放在 `idle_round` **之前**（区间外），两条都不改。
3. **接口文档 §4.12 :2133**「按需生成……不进数据批次队列」：要改写（文档，不是测试），措辞随「2026-11-19 确认框」那次规格修订定。

P4 实现时又加一条（同样没有现有测试要改）：

4. **`TaskRegistry::set_unit_totals` 不低于已完成数**。初始化任务的收尾段还会按「本窗工作单」写一次总数（`run_unit_worklist`
   开头、模型段让位与不重算两个分支），初始化时这张单子是空的：采样器写好的 6772 会被打回 0，到第 1 条的对齐
   （`align_initialization_units`）才回来。普通任务写总数时已完成是 0，不受影响。

放法（不照做就会碰钉）：

- 「落盘 + 外部持久层」的形态判断放在新模块，不写进 `model_generate` 到 `append_publication_state` 之间；`model_ensure` 与 `model_generate`、
  `health` 与 `update_preview` 之间不插函数。
- 分组回执里的新格子在 `group_generate_receipt` 返回之后加，分组契约的基准文件不动。
- `/health` 的新块只读进程内状态，「库连得上 / 断开」两套应答各写一次，不进 `degraded` / `blocking_conditions`。
- `enqueue_manual_update_with` 拆出的内层函数放在它与 `execute_one_dbnum` 之间；激活门那一串顺序不变，闸到收养之间不加 `.await`；
  `release_model_retry` 在 `reset_batch_failure` 之前；三份限定声明仍在第一处 `return receipt` 之前。
- `stream_baseline_with_progress` 放在 `stream_baseline` 之后、`collect_net_window` 之前，只由 `baseline_ingest.rs` 调；进度回调不碰库。
- 目录依赖那几笔写入照旧 `WriteJob::new(…)`，只在元素事务上链 `.with_units(n)`；`stream_frozen_into` 到 `dispatch_chunk` 那一段不用 `drain(`。
- `data_half` 里 `stream_frozen_into(` 仍是两处，叶子那处的实参保留 `frozen,` 与 `&sender`。

可选加强（不改原意）：`the_baseline_collector_has_exactly_one_production_caller` 把 `stream_baseline_with_progress(` 也列进去。

写计划时列的「预计不改」的（激活门顺序、`batch_queue.rs` 的暂停测试、`pausing_blocks_freeze_but_not_enqueue`、收集器两条、
基线摘入三条、目录依赖一条、面板数据格式的往返样例）都核实了，照上面的放法不用改。

## 提交方式

- 没有用户的明确确认不提交；推送要用户明确说（「先合并到主分支提交推送」那件事已按「面板一侧先提交推送」于 2026-11-19 做完，远端 `refactor` 到 `a22c9fb57`）。
- 规格、本计划、之后的任务清单是我新建的文件，可以单独提交（只提交这三个路径），等用户说了再做。
- 代码默认做完全部阶段、证据齐了再请示提交；此前每个阶段门把我的改动导成补丁备份。
- 面板文件上原来叠着 Spec 036 / 038 的未提交改动，已按之前给出的三个选项里的第一个于 2026-11-19 提交并推送；P5 的改动可以单独成笔。
- 提交时别人的在飞块仍未提交且与我的改动同文件：用临时索引只提交我的块，提交后核对 `git diff HEAD -- <文件>` 只剩别人的块。
  不用 `git add .`，不切分支，不改 `.specify/feature.json`。

## 本期不做

- 模型树前端（plant3d-web）里的提示与进度条：读回执的 `data_ingest` 与本计划第 6 节的进度数字即可，另开一项。
- 经 WebSocket 推送进度；预计剩余时间；节点自己那一次生成的进度条；增量那一路数据部分的数量进度。
- 只存选中的那一片；只解析保存不生成整库模型；库里数据只是版本旧时自动更新。
- 整库即时生成接口也带出入库；生成预检接口提前告知。
- 中途取消；多个库同时入库；把放行标记持久化。
- 面板里进度条之外的新界面；服务器升级与部署；版本号与出包。
- 库进程没了以后任务不报错地挂在「进行中」、`/health` 顶层仍是 `ok`（T407 发现，不是本功能引入的）：记在 tasks.md 文末 F001，另开一项。
