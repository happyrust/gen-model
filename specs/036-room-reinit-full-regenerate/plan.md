# 036 重新初始化房间模型（先清干净、全部重新生成、再重算）实施计划

> **状态**：2026-11-18 用户批准（「批准，文档先本地提交」）。「与规格的出入」D1–D6 按本计划所写定案，并已并入规格修订 2。
>
> **决策依据**：[spec.md](./spec.md)（2026-11-18 批准；写本计划时更正了其中一处事实，见「前置事实修正」第 1 条）。
> 沿用 ADR-067（常驻房间模型是缓存，库是存储与参照；D6「面板没有几何不算失败」）、ADR-073（房间按根在生成里算；
> D8–D14：缺口点名、开工前对齐、整库重算、整库对齐代号）、ADR-087 D3（网格文件按内容命名，盘上不符即原子重写）。
> 本计划新增 ADR-101（P6）。原先预留的是 ADR-100；动笔前复查，那个号已被
> `docs/plans/2026-11-13-room-crossdb-edge-invalidation.md` 预留，所以改号。
>
> **基线**：分支 `refactor`，HEAD `55dbb4d07`（2026-11-18 09:39）。工作区带着他人未提交的房间改动，本功能叠在其上
> （规格「已定事项」第 5 条）：`src/fast_model/room_resident.rs`（+159/−13）、`src/fast_model/room_topology.rs`
> （+438/−8，分组收集的并行与限流）、`src/web_service/handlers.rs`（+63/−3，入口里五路并集的调用）、
> `src/web_service/room_rebuild_regression_tests.rs`（+103/−1）、`docs/specs/web-service-api.md`（+12）、
> `tools/deploy-dash/web/build/c3-actions.js` 与 `tools/deploy-dash/deploy-agent/src/dashboard.html`（各 +8/−3）。
> 三份规格与本计划经用户确认先行本地提交（不推送）；代码改动怎么提交见文末。
>
> **实施位置**：共享工作区 `d:\work\plant-code\old\gen-model`。别人会从这棵树编包，所以每一步都做成「改完即可编译、
> 行为自洽」，不把半成品留在树上；新逻辑尽量放进新文件，共享文件里只留接线。cargo 一律经编译锁
> （`output\ops\with-build-lock.ps1`，`-Jobs 2`），下文只写 cargo 参数。

## Constitution Check

- **I 水位是承诺**：不碰 `applied_sesno` / `model_sesno`。房间对齐代号（`model_room_generation`）与房间更新记录是
  「算齐了」的承诺：清理事务里一并清空，逐库算齐才盖、全部成功才写记录，失败不留旧的成功凭据
  （现有 `room_startup_audit_regression_*` 三条行为测试继续守）。
- **II 一份实现**：「不读缓存」是装载路径上的策略参数，启动 / 开工前对齐 / 重新初始化走同一条 `load_file_backed`；
  清单仍是 `room_rebuild_targets` 一个纯函数；逐库重算仍是 `recompute_dbnum_room_edges_now` 一条路，结构化结果由它返回，
  原来的 bool 入口是它的包装；启动补齐复用 `check_and_init_rooms_at_startup` 的 `NeedsFullInit` 臂，只换清单。
- **III 静默失效**：本功能的主要动机之一。清单来源读失败、清理失败、面板锚点回填失败、逐库失败、回执落库失败全部进回执与
  `/health`，`eprintln!` 只作副本；0 间房带认定漏斗。
- **IV 队列任务**：不新增队列行、不改队列语义；任务表照旧每库一行 `room_rebuild`。
- **V 真值**：漏斗与装载计数在拿不到时给 `null`，不填 0；回执里「未计入」与「0」分开写。
- **VI 可执行守护**：每条新不变量配测试（见各阶段门）；需要真实数据的标 `#[ignore]`，结果写进
  `docs/evidence/2026-11-18-spec036-room-reinit.md`。

运行环境：Windows / PowerShell；cargo 经编译锁；不用 `cargo clean`。

## Complexity Tracking

1. **与他人未提交的改动挨着甚至重叠**。`run_rooms_rebuild` 的重排必然盖住工作区里那段五路并集调用；
   `load_room_groups_from_files` 的策略参数紧挨着并行收集那一块；接口文档 §4.7.3 也是同一段。按块拆不干净。
   处置：动每份文件前先看 `git diff -- <文件>` 里在飞的块，不回退、不改写别人的块；新逻辑放新文件
   （`src/fast_model/room_load.rs`、`src/fast_model/room_reinit.rs`），共享文件只做签名接线；每个阶段门把我的改动导成补丁存到
   `output\spec036\patches\`（不进库）防丢；提交方式见文末，没有用户明确确认不提交、不推送、不代人提交。
2. **FR-031 与「逐库重算需要模型就绪」冲突**。逐库重算要冻一台计算器，计算器只在生命周期为就绪 / 有缺口时冻得出来。
   现在的入口就是先立起「重算在飞」守卫、再翻就绪、再逐库算；回归测试钉着「守卫先于逐库循环、活到收尾之后」。
   所以重算阶段内部状态仍是就绪。「初始化中」落在两处：
   对外显示（面板与 `/health` 的回执状态）一直是初始化中直到重算结束；HTTP 生成门在重算阶段也拒绝（今天不拒）。
   后台增量任务不变：建模型期间算不了房间（现行为），重算阶段可以跑，与逐库重算靠库任务锁串行。见「与规格的出入」D2。
3. **启动行为新增一个分支**（规格 Ask first 项）。只在「上一次重新初始化过了清理、却没成功收尾」时生效。见 D3。
4. **全量用时未知**。规格说在计划阶段实测，但测它要么编一份测试程序、要么起一套隔离后端，都属于动手的第一步。
   放在 P0（任何产品代码改动之前）量，结果先报给用户。见 D4。
5. **与「任务开工前对齐」并发**。现在的重新初始化不持 `refresh_lock`：一个已经进了对齐流程的后台任务会在重新初始化
   中途装上自己建的模型并把状态改回就绪。全量重新生成把这个窗口从毫秒拉长到分钟级，必须补互斥（S0）。
   锁序：`refresh_lock` → 空间串行锁，与开工前对齐一致；持 `refresh_lock` 期间不拿任何库任务锁，逐库重算开始前放开
   （否则与「持库任务锁等对齐」的任务互相等死）。
6. **已开工任务手里的旧模型**。它们在清理之后还可能按旧模型写入关系并盖旧代号。逐库重算拿库任务锁等它们结束、
   再把该库全部根重写并按新代号盖章；没进清单的库由「代号与常驻代号不等即欠账」的现行判据兜住。不新增机制。
7. **网格文件正被占用**。重新生成时 `ensure_mesh_file` 发现盘上同名文件与新结果不符会原子重写；Windows 上文件被别的进程
   独占打开时重写会失败，那块面板记为生成失败并点名（状态「有缺口」），不静默沿用旧文件。
8. **测试构建成本**。这棵树目前没有测试产物（没有 `target\debug`），第一次 `cargo test` 要从头编并长时间占编译锁。
   P0 先确认用哪个 profile 最省（优先复用 `target\release` 的依赖产物），并把首次构建用时写进证据。
9. **面板与后端分别升级**。`/health` 新字段只增不改；面板读不到回执（旧后端）时退回现在的显示与完成判据，
   旧面板遇到新阶段名只是显示原文。
10. **回执落库失败**。`/health` 仍给进程内那份并标注「未落库」；库里留着「进行中」标记，下次启动会多补算一遍——偏安全的方向。

## 前置事实修正

1. 规格写「单库入口 `POST /api/v1/dbnums/{dbnum}/rooms/rebuild` 不动」：代码里没有这个路由
   （`src/web_service/mod.rs` 只有 `/api/v1/rooms/rebuild`；单库的说法只在 2026-09-10 的一份计划文档里出现过）。
   面板库页上的同名按钮（`btn-dbnum-rebuild`）调的也是全量入口。规格三处已更正并记入修订记录。
2. 五路并集里有两路来自**新模型**（MDB 声明的设计库、模型里含房的库）。改成先清后建之后，清理时新模型还不存在，
   所以并集要拆成两段：库内三路（登记过水位的库、有模型行的库、上一笔更新记录里的库）在清理前读齐，
   另两路在新模型装好后取；并集函数本身不变。
3. 现在的入口在清边失败时继续往下算、只否决最后的记录；清单来源读失败只打日志并当成空集。
4. `room_panel_anchor` 清空后的回填走的是「尽力而为」入口（`sync_room_anchors_best_effort`），失败只打日志。
5. 面板在「状态就绪且重算在飞」时显示的是「已就绪 / 就绪 N 间房」（`renderRoom` 里就绪判断排在前面）。
6. 后端生成门（`require_room_resident_ready`）只看生命周期，重算阶段不拦 HTTP 生成；面板自己拦了，直接调接口的没拦。
7. 盘上工件带校验和，坏文件本来就当未命中。真正纠正不了的是「内容错、校验和却对」的条目，SC-001 的测试按这个造。
8. 设计文件读取缓存（`scan_index_cached`、冻结源的读取缓存）不是房间缓存：键里带文件身份与修改信息，
   文件一变就失效，存的是文件索引而不是房间结果。本功能不清它们；「不沿用旧缓存」指房间分组、面板几何、面板网格这三层。
9. 启动现在的补算清单（`startup_full_init_targets`）只有「模型里含房的库 ∪ MDB 声明的库」，不含「有模型行但不在声明里」的库。
10. `try_begin_rebuild` 的起步阶段与 202 响应里的 `phase` 都写死为 `source-snapshot`。

## 与规格的出入（2026-11-18 已确认，已并入规格修订 2）

- **D1 清单来源读失败：清理之前就中止**。规格 US2 场景 3 原先写的是「继续做完，回执点名这一路未计入」。实际上清理是整表删除，
  少读一路就会有库被清掉却不补算，所以改成更保守的做法：三路里任何一路读不出来，什么都不清，状态恢复原样，
  回执点名是哪一路、为什么，任务结果为失败。SC-007 的字面要求（出现在回执里、点名、任务失败、不写新记录）仍然满足。
  同理，盘上缓存删不掉、库内清理事务失败，也都是「什么都没毁、恢复原状、报失败」。
- **D2 FR-031 的落地方式**：见 Complexity Tracking 第 2 条。对外一直显示初始化中、HTTP 生成全程被挡、重复触发 409；
  内部在重算阶段是就绪；后台增量任务维持现状。若要求后台任务在重算阶段也完全停住，需要另加一道队列级的闸，本期不做。
- **D3 启动新增一个分支**：启动时若发现上一次重新初始化已经清过数据却没有成功收尾（进程被杀，或中途失败后重启），
  整库补算的清单从现在的「含房的库 ∪ MDB 声明的库」换成五路并集（把有模型行的库都算到）。没有这种标记时，启动行为与今天
  完全一样。模型装载仍读缓存（缓存目录在清理时已清空，里面只可能有那次运行写入的条目）。
- **D4 用时实测挪到 P0**：先量再动产品代码。本机样例全量一次超过 5 分钟（我提的线，可调）就停下来把数字报给用户，
  由用户决定继续「只做全量」还是另提「只重算、不重新生成」；不超过就记进证据继续做。
- **D5 202 响应的 `phase` 值**：由 `source-snapshot` 改为 `clear`（第一步变了）。路径、请求体、状态码、其余字段不变；
  `stack.ps1` 只是把它打印出来，Python 客户端不读它。
- **D6 `stack.ps1` 认回执（规格 A9 原先之外的小补充，已随计划批准）**：`Invoke-RoomsRebuild` 现在只要状态就绪且重算停了就报「✓」，
  有库没算成它也看不出来。回执进 `/health` 之后加一个判断：有回执且结果为失败就报失败并带原因；读不到回执按现状。

## 设计

### 1. 新顺序（`run_rooms_rebuild`）

| 步 | 做什么 | 失败时 |
|---|---|---|
| S0 | 占门（`try_begin_rebuild`，起步阶段 `clear`，记下被换下的状态）→ 持 `refresh_lock` → 重申「初始化中 · 清理」→ 回执开张 | 占不到门：409 |
| S1 | 读库内三路清单来源：登记过水位的库、有模型行的库、上一笔更新记录里的库 | 中止：什么都没清，状态恢复原样，回执点名哪一路 |
| S2 | 清盘上 `<meshes_dir>/room-input-cache`（逐项删、计数） | 中止：库没动，同上 |
| S3 | 库内清理，一笔事务：三张表 + 各库对齐代号 + 更新记录 + `resident_reference` + 回执标记「进行中」，并数出清理前各表行数 | 事务回滚，中止，同上 |
| | **以上任何失败：旧房间数据与旧模型原样。以下任何失败：未通过，或任务结果为失败。** | |
| S4 | 作废进程内的房间缓存与镜像（见 §2） | 纯内存，不会失败 |
| S5 | 重新生成（策略 `Regenerate`）：读取房间数据 → 重新生成面板 → 预热网格 → 装上新模型 | 状态「未通过」带原因；库里没有房间数据、没有对齐代号；回执记下失败阶段；结束 |
| S6 | 回填 `room_panel_anchor`（改用带结果的入口 `sync_room_anchors_on`） | 记入回执；本次结果为失败（表清了却没回填） |
| S7 | 五路并集（S1 的三路 + 新模型的两路）→ 立起「重算在飞」→ 状态翻就绪 / 有缺口 → 放开 `refresh_lock` | — |
| S8 | 逐库重算（库任务锁、算齐才盖章、每库一行 `room_rebuild`），逐库结果进回执 | 该库点名，其余继续；本次结果为失败 |
| S9 | 全部成功才写房间更新记录 | 写不进：结果为失败，留给下次启动补检（现行为） |
| S10 | 回执收尾并落库；放下「重算在飞」 | 见 Complexity Tracking 第 10 条 |

逐库循环、在飞守卫、收尾写记录三段留在 `run_rooms_rebuild` 函数体里（现有源码钉认这个位置）；清理与回执的细节放进
`src/fast_model/room_reinit.rs`。

### 2. 清理三处（FR-001 – FR-005）

- **库**：`clear_room_rebuild_edges_on` 在现有那笔事务里加 `resident_reference = NONE` 与回执标记，并返回清理前
  `room_relate` / `room_panel_relate` / `room_panel_anchor` 的行数和被清掉对齐代号的库数。`resident_blocked` 不在这里清，
  照旧由 `record_startup_init` 按本次结局重写。
- **盘**：只动 `<meshes_dir>/room-input-cache` 里的条目，逐项删除并计数；任何一项删不掉即失败并点名路径。
  目录本身留着；与构件模型共用的 `.mesh` 文件一个不删。
- **进程**：分组缓存两代（`room_topology` 的 `group_cache`）、已装上的房间模型两代（两种形态都清）、面板网格缓存、
  停放的反查链（`room_reverse::clear_all`）、面板锚点同步代号、已盖章代号镜像、水位镜像、上一笔更新记录的镜像。
  开工前对齐的失败退避账**不清**（2026-11-18 写任务清单时更正）：现有源码钉规定这本账只有 `refresh_before_task` 一处写；
  退避按文件版本键生效，重新初始化成功后装上的模型与该键一致，这本账不会再被查到，留着无害。
- **不碰**：构件模型行、空间树、`.mesh` 文件、队列与水位里与房间无关的字段、设计文件读取缓存（前置事实修正第 8 条）。

### 3. 装载策略、计数与漏斗（FR-010 – FR-015、FR-042）

- 新增 `RoomLoadPolicy { Reuse, Regenerate }`，沿 `rebuild_resident_model` →
  `initialize_file_backed_at_startup` → `load_file_backed` 传到两处：分组装载（`load_room_groups_from_files` /
  `load_topology_groups_with_cache`）与面板预生成（`preload_panel_projection` / `plan_panel_preload_entries`）。
  `Regenerate` 只跳过**读取**（进程内分组缓存、盘上分组工件、面板的版本键工件与内容签名键工件），**写回照旧**——
  做完之后缓存里全是本次的条目，之后的启动照常命中。启动入口 `initialize_at_startup` 签名不变、内部固定 `Reuse`
  （写任务清单时更正：「启动只读缓存」由签名保证），开工前对齐也固定传 `Reuse`，行为与今天一致。
- 清了缓存还要这个参数的原因：清的是「旧条目」，参数保证的是「本次的结果只来自设计文件」——即使清理之后有别的写入者
  往目录里放了条目，也不会被本次读到；回执里「读缓存得到 0」因此是保证出来的，不是碰巧。
- 面板网格：`Regenerate` 下每块在册面板都重新生成，写网格文件时与盘上同名文件逐位核对，不符即原子重写（ADR-087 D3）。
- 装载结果带一份计数，挂在模型上并进 `/health`：分组「读缓存 / 重扫」各多少个库；面板「读缓存 / 重新生成 / 无几何 / 失败」
  各多少块；认定漏斗「候选房间节点（hd 为 `FRMW`，hh 为 `SBFR`）→ 名字含关键字 → 房间号合规」三个数；现行规则
  （节点类型、面板层数、关键字、命名规则）。命名规则的文字与判定用同一个常量，说的和判的不会分家。认定规则本身不改。
- 三个数的取数点都在 `load_file_backed` 里：候选 = 各文件收集到的分组数；关键字命中 = `room_panel_groups` 的条数；
  合规 = 在册房间数。启动、开工前对齐、重新初始化因此报的是同一套数。

### 4. 回执（FR-041、FR-023、FR-044）

落在 `room_build:main.reinit_receipt`（清理事务不清它；清理事务里把它写成「进行中」），进程内留一份给 `/health`，
启动时从库里读回。`/api/v1/health` 新增 `room_build.reinit`（从没跑过为 `null`）：

```json
{
  "state": "running | succeeded | failed | interrupted | completed_at_startup",
  "stage": "clear | source-snapshot | panel-generate | mesh-warm | edge-recompute | done",
  "trigger": "rooms_rebuild",
  "started_at": "…", "finished_at": "…", "duration_ms": 0,
  "error": null,
  "persisted": true,
  "clear": { "room_relate": 0, "room_panel_relate": 0, "room_panel_anchor": 0, "alignment_rows": 0, "cache_files": 0 },
  "generate": {
    "libraries_declared": 0, "libraries_scanned": 0, "libraries_missing": [],
    "groups_from_cache": 0, "groups_rescanned": 0,
    "funnel": { "candidates": 0, "keyword_hits": 0, "compliant": 0 },
    "rule": { "room_noun": "FRMW", "panel_depth": 2, "key_words": ["-RM"], "name_rule": "^[A-Z]\\d{3}$", "name_rule_text": "…" },
    "rooms": 0, "panels": 0,
    "panels_from_cache": 0, "panels_regenerated": 0, "panels_without_geometry": 0, "panels_failed": 0,
    "failed_panels": [ { "dbnum": 0, "panel": "…", "reason": "…" } ],
    "anchors": { "rooms": 0, "panels": 0, "error": null },
    "generation": "…", "duration_ms": 0
  },
  "recompute": {
    "sources": { "registered": "ok", "model_rows": "ok", "previous_record": "ok" },
    "libraries_with_models": 0, "targets": 0, "succeeded": 0, "failed": 0, "relations": 0,
    "libraries": [ { "dbnum": 0, "has_model_rows": true, "stamped": true, "roots": 0, "covered": 0, "relations": 0, "elapsed_ms": 0, "detail": "…" } ],
    "record_written": true, "duration_ms": 0
  }
}
```

- 逐库那几个数来自整库重算本来就有的结果（目标根数、已覆盖根数、写入的成员关系数）：`recompute_dbnum_room_edges_now`
  的内层改为返回结构，任务表里那行 `room_rebuild` 的 `result` 也一并带上这几个数；bool 入口保留为包装。
- 「有模型的库 N 个 / 已重算 N 个」= `libraries_with_models` 对 `libraries[]` 里 `has_model_rows && stamped` 的个数。
- `failed_panels` 最多列 50 条，另给总数；`libraries` 全列。
- `/health` 的 `room_build.resident` 另加三格（启动时也有）：`funnel`、`rule`、`load`（上面 §3 的计数）。

### 5. 进度阶段（FR-040）

`clear`（清理旧数据）→ `source-snapshot`（读取房间数据，x / y 个库）→ `panel-generate`（重新生成面板，x / y 块；新增
`panels_done` / `panels_total`）→ `mesh-warm`（预热网格）→ `edge-recompute`（重算房间关系，x / y 个库）。
`panel-generate` 只在确有面板要生成时出现：启动全部命中缓存时阶段序列与今天一样。

### 6. 门禁（FR-031）

- `require_room_resident_ready` 在现有判断之外，重算在飞时同样回 409 `updating`（文案带当前阶段与进度）。
- 面板：重算在飞优先于「已就绪」，一直显示「初始化中 · 重算房间关系 x / y」；回执状态为 `running` 时同理。
- 重复触发：闸门不变（装载中或重算在飞都回 409）。
- （G6 之后补，T606）整库生成的两条异步入口 `POST /api/v1/dbnums/{dbnum}/model/rebuild`、`…/model/ensure` 也过门：
  `require_no_room_reinit_in_progress`，判定与文案同上，但只拦重新初始化（含启动补齐）那一趟，不管常驻模型装载中 / 未通过；
  接在各自的范围 / 路由拒绝之后、建任务之前。上面第一条只点了按需生成那一道门，终测后核对接口文档时才查到这两条没接（证据 8.4 第 1 条、§9）。

### 7. 启动补齐（FR-033）

- 启动时把库里的回执读进进程；状态是 `running` 的改记为 `interrupted`。
- 「需要补齐」= 回执过了清理（S3 已提交）且不是 `succeeded` / `completed_at_startup`。这时 `check_and_init_rooms_at_startup`
  的整库初始化那一臂把清单换成五路并集（两路来自刚装上的模型，三路现读；清理把更新记录清掉了，所以启动必然走这一臂）；
  清单来源读不出来时退回现在的清单、标记留着、原因进回执，下次启动再补。
- 全部库成功并写了更新记录 → 回执记 `completed_at_startup`。补齐之前 `/health` 上回执一直是 `interrupted`，面板据此提示
  「上次重新初始化被中断，正在补齐」，不会显示成「已就绪且已对齐」。
- 更新记录已经写上、只是回执没来得及收尾（S10 落库失败）→ 只补收尾，不重算。
- 重新生成失败（未通过）之后，后台任务的开工前对齐仍可能按现行机制把模型建起来并把状态改回就绪（ADR-073 D12）。
  这时回执仍是失败、各库欠账仍被点名，面板持续提示「上次重新初始化没做完」，直到下一次成功或重启补齐。

## 实施阶段与阶段门

### P0 基线、隔离环境、实测用时（不改产品代码）

- 复核 HEAD 与工作区，记下要动的文件当时的在飞块。
- 隔离环境两套，都不碰 8600 上的线上安装与另一套本机开发环境：
  (a) 实文件、不连库：`DB_OPTION_FILE` 指向一份隔离配置（由样例工程配置复制改出，私有网格目录），沿用现有
  `ams_all_room_preload_without_database` 的做法；(b) 端到端：独立端口、独立库目录、私有网格目录的后端实例，
  先给两三个库生成模型。占多少盘、要多久在这一步量出来。
- 基线：房间相关单元测试、`node tools/deploy-dash/tests/web-unit.js`、`node tools/deploy-dash/web/build/build.js --check`
  各跑一遍留底；首次测试构建用时记下。
- 实测：空的私有网格目录下跑一遍现有的实文件装载（等价于全量重新生成的主体），再跑一遍（全部命中缓存），得到两个数。
- 查清样例工程里有没有「只声明部分设计库」的 MDB（SC-011 的正面验证要用）。

**阶段门**：证据文档有基线结果与两个用时；全量超过 5 分钟先回报用户（D4）；SC-011 用什么数据验有结论。

### P1 装载策略参数、计数、漏斗（默认 `Reuse`，行为不变）

- `room_topology.rs`、`room_resident.rs`：策略参数接线（§3）；装载计数与漏斗；命名规则常量（`room_model.rs`）。
- `/health` 的 `room_build.resident` 加 `funnel` / `rule` / `load`；进度加 `panels_done` / `panels_total` 与 `panel-generate`。
- 测试：`Regenerate` 无视预先放好的进程内缓存与盘上工件（分组与面板各一条，临时目录，不需要真实文件）；`Regenerate` 仍写回
  两种键；漏斗计数纯函数测试；源码钉「`Regenerate` 只出现在重新初始化这一条调用链，启动与开工前对齐传 `Reuse`」。

**阶段门**：`cargo check`；`cargo test --lib room_`（含新测试）；隔离环境 (a) 下重启式验证「第二次装载面板全部读缓存」。

### P2 回执与逐库结构化结果（先让结果看得见，顺序暂不变）

- 新文件 `src/fast_model/room_reinit.rs`：回执类型、状态与阶段、JSON 渲染、落库与读回、「需要补齐」判定；
  `src/fast_model/mod.rs` 注册。
- `room_recompute.rs`：逐库结果结构化（根数、覆盖数、关系数、用时），任务表 `result` 带上。
- `handlers.rs`：现有顺序下先把回执填起来（清理行数、三路来源各自读没读到、逐库结果、锚点回填结果）；
  `/health` 加 `room_build.reinit`。
- 测试：回执组装与「需要补齐」判定的纯函数测试；回执读写用 `mem://` 库；任务表 `result` 字段测试。

**阶段门**：`cargo check`；相关单元测试；隔离环境 (b) 跑一次现顺序的重新初始化，`/health` 里回执各格有数、重启后仍在。

### P3 清理三处、新顺序、互斥、门禁（核心行为变更）

- 清理：库内事务加两项并返回行数；盘上缓存清空；进程内失效（§2）。
- 入口重排为 S0 – S10：`try_begin_rebuild` 返回被换下的状态、起步阶段 `clear`；持 `refresh_lock`；清理前中止的三种情况恢复原状；
  清理后失败记「未通过」；装载传 `Regenerate`；并集拆两段；锚点回填改用带结果的入口；202 的 `phase` 改 `clear`。
- `refresh_before_task`：拿到 `refresh_lock` 之后复查一次状态（装载中则不重建）。
- `require_room_resident_ready`：重算在飞时也回 409。
- 测试：`mem://` 上的清理原子性测试补断言（`resident_reference`、回执标记同一笔事务、故障一并回滚）；缓存清空的临时目录测试
  （含「有一项删不掉 → 失败并点名」）；进程内失效后冻不出计算器；三路来源任一失败 → 中止的纯函数判定；源码钉：
  清理三步都在装载之前、三路读取在清理之前、失败分支都流进回执；现有源码钉按文末清单改。
- 真实数据（`#[ignore]`，环境 (a)）：SC-001「脏缓存 = 空缓存」（造一份内容错但校验和对的分组工件与面板工件）；
  SC-002「没有早于本次的缓存文件、读缓存计数为 0」。

**阶段门**：`cargo check`；全部房间单元测试；环境 (b) 端到端：SC-002、SC-003（让模型建不出来 → 未通过、三表 0 行、无盖章、
生成 409；恢复后再按成功）、SC-007（库里放一个「有模型行但折不出根」的库 → 点名、任务失败、记录不写）、SC-008（期间两次 409）。

### P4 启动补齐分支

- `lib.rs` / `room_recompute.rs`：启动读回回执；需要补齐时整库初始化那一臂换清单；补齐后收尾（§7）。
- 测试：清单选择的纯函数测试（有无标记两种）；源码钉「没有标记时仍走 `startup_full_init_targets`」；
  环境 (b)：SC-004（清理后杀进程 → 重启自己补齐，补齐前回执为 `interrupted`）、SC-006（成功后重启不重新生成任何面板）。

**阶段门**：上述测试通过并留证据；无标记时启动日志与用时同基线。

### P5 面板

- 后端字段进面板数据：`tools/deploy-dash/deploy-dash/src/json.rs`（`RoomSnap` 认新阶段、面板块数进度、回执与漏斗；
  `summary_line` 带回执摘要）、`deploy-dash/src/model.rs`（阶段词）、`deploy-agent/src/state.rs`（转给网页的字段）。
- 任务收尾：`deploy-dash/src/data/stack.rs` 的 `spawn_room_watch` 有回执时按回执判完成与成败（失败带原因，有库没算成也算失败），
  读不到回执按现在的判据；等待上限（现 45 分钟）按 P0 实测决定要不要调。
- 网页：`web/build/c2-status.js`（阶段词加「清理旧数据」「重新生成面板」；在飞优先于就绪；0 间房显示
  「没有符合规则的房间」+ 三个数 + 现行规则；最近一次回执摘要；被中断 / 没做完的提示）、`web/build/c3-actions.js`
  （确认框文案：会删掉全部房间数据和房间缓存、从设计文件全部重新生成、比以前慢、期间不能生成模型）；
  `node web/build/build.js` 重新生成 `deploy-agent/src/dashboard.html`。
- 桌面版确认文案（`deploy-dash/src/app.rs`）与两处 mock（`deploy-agent/src/mock.rs`、`deploy-dash/src/data/mock.rs`）同步。
- `scripts/stack/stack.ps1` 的 `Invoke-RoomsRebuild` 认回执（D6）。
- 测试：`tests/web-unit.js` 加房间用例（阶段词、在飞优先、0 间房说明、回执摘要、读不到回执时的退回）；`json.rs` 的解析测试；
  mock 模式下点一遍并截图。

**阶段门**：`node tools/deploy-dash/tests/web-unit.js`；`node tools/deploy-dash/web/build/build.js --check`；面板两个 crate 的
`cargo check` 与测试；截图进证据。

### P6 文档、ADR、端到端证据

- ADR-101（原写 ADR-100，改号原因见文首）：顺序改为先清后建及其失败语义、清理的不可回头点、回执与启动补齐、「不读缓存」是装载策略而不是第二条路。
- `docs/specs/web-service-api.md`：§4.7.3（顺序、清理范围、阶段、202 的 `phase`、失败语义）、§4.1（`room_build.reinit` 与
  `resident` 新增三格）、§4.4 任务表 `room_rebuild` 的 `result` 新字段。
- `CONTEXT.md`：新增「房间重新初始化」「房间输入缓存」「重新初始化回执」三条；现有两处把 `rooms/rebuild` 列为「不要这样叫
  整库房间重算」的提醒保留。
- 证据：SC-001 – SC-011 逐条的命令、结果与出处；SC-010 的实测用时；SC-005（把关键字配成不匹配任何房间跑一次，
  三个数与直接扫描一致）；SC-011。

**阶段门**：验收对照表全部有出处；规格的 Status 更新；向用户汇报并请示提交。

## 验收对照

「出处」一列是 2026-11-18 收尾时（T605）填的，写的是 `docs/evidence/2026-11-18-spec036-room-reinit.md` 的节号；逐条实际怎么验的、结果与结论见该文档 8.3。

| 条目 | 怎么验 | 阶段 | 出处 |
|---|---|---|---|
| SC-001 脏缓存 = 空缓存 | 实文件 `#[ignore]` 测试，两次结果的拓扑摘要、几何摘要、房间数、面板数相同；三张表内容在环境 (b) 对比 | P3 | 5.3、5.4 |
| SC-002 无旧缓存、读缓存为 0 | 回执计数 + 缓存目录文件时间；重新生成数 = 在册 − 无几何 − 失败 | P3 | 5.4、5.3 第 5 步；8.2 |
| SC-003 建不出来 → 未通过 | 环境 (b) 让模型装载失败后触发；恢复后再触发成功 | P3 | 5.4；5.5 第 2 条 |
| SC-004 清理后被杀 → 自己补齐 | 环境 (b) 杀进程后重启 | P4 | 6.3 |
| SC-005 0 间房带漏斗 | 环境 (b) 关键字配成不匹配；面板显示与直接扫描的数一致 | P5 / P6 | 8.2 |
| SC-006 之后重启不重新生成 | `/health` 的 `resident.load`：面板全部读缓存，用时同基线量级 | P4 | 6.3、8.2 |
| SC-007 来源读失败 / 某库失败 | 来源读失败：纯函数判定 + 源码钉（中止、点名）；某库失败：环境 (b) 造一个折不出根的库 | P3 | 5.4、5.2 |
| SC-008 期间 409 | 环境 (b) 进行中再触发、触发生成（按需生成；G6 之后补上的整库生成两条异步入口） | P3；T606 | 5.4、8.2、9.3；补之前的样子见 8.4 第 1 条 |
| SC-009 不该变的没变 | 全部现有测试通过；有意改动的断言见下节；启动基线对比；「清网格」保留缓存目录的现有测试 | 各阶段 | 7.5 (2)、6.3（S0）、8.2（R、P）、4.2、7.3 |
| SC-010 用时与进度 | P0 基线 + P6 终测；进行中每个阶段的进度截图 | P0 / P6 | 1、5.4、7.3、8.2 |
| SC-011 声明外有模型的库 | 清单口径：现有纯函数测试 + 源码钉；现场：样例里有合适的 MDB 就在环境 (b) 暂停队列后跑，没有则在证据里写明缺口 | P0 / P6 | 2、8.2；口径见 8.4 第 10 条 |

## 有意改动的现有断言

`src/web_service/room_rebuild_regression_tests.rs`：

1. `room_initialization_and_the_full_rebuild_never_consult_the_watch_scope`：现在钉「`room_rebuild_targets(` 在
   `clear_room_rebuild_edges_on(` 之前」。改为「库内三路的读取在清理之前，并集在新模型装好之后」。五路都在、
   `watch_scope` 不出现、启动臂仍调用 `startup_full_init_targets(` 这三条不变；另加一条「有未收尾标记时启动走五路并集」。
2. `room_rebuild_regression_a_failed_global_clear_must_veto_success_stamp`：现在钉 `let clear_succeeded = …` 流进
   `let mut all_ok = clear_succeeded;`。改为「清理失败直接返回，不进入生成与重算」；原意（清理失败不得盖成功）更强。
3. `room_rebuild_regression_rebuild_wires_initialization_coordinator_and_anchor_sync`：钉的入口名
   `sync_room_anchors_best_effort(&outcome.model)` 换成带结果的入口；「清理 < 回填 < settle」的次序不变。
4. `room_rebuild_regression_the_edge_loop_flight_is_not_a_display_frame_fact`：闸门里的字面量
   `reset_progress_in(progress, "source-snapshot")` 随起步阶段改为 `clear`；其余断言不变。
5. 清理原子性那四条（`assert_room_clear_atomic_with_fault` 的三条与 `…clear_wipes_room_panel_anchor_atomically`）：
   不改原意，只补断言；`clear_room_rebuild_edges_on` 若加参数，同步调用处。

`src/fast_model/room_rebuild_regression_tests.rs`（四条，闸门与在飞守卫的行为）：原意不变；`try_begin_rebuild_in` 的返回值
从 bool 改成「被换下的状态」后只改取值写法。

`src/fast_model/room_resident.rs` 里钉着 `refresh_before_task` 函数体的几条源码钉：已逐条读过（2026-11-18），一条都不用改；
加「持锁后复查状态」时要守住的字面量与计数列在 tasks.md「实现时必须守住的现有源码钉」一节。

必须原样继续通过：`…the_flight_is_held_until_the_settle_lands`、`room_update_record_write_failures_are_never_reported_as_done`、
`…an_empty_root_plan_on_a_library_with_model_rows_is_not_current`、`…the_live_shape_excludes_meta_but_keeps_off_mdb_design_libraries`、
对齐欠账与盖章镜像那四条、`room_startup_audit_regression_*` 里规划器那几条、`mesh_purge` 保留 `room-input-cache` 的测试。

## 提交方式

- 没有用户的明确确认不提交；任何情况下不推送。
- 三份规格与本计划是我新建的文件，单独提交（只提交这四个路径）；用户 2026-11-18 确认先本地提交、不推送。
- 代码默认做完全部阶段、证据齐了再请示提交；此前每个阶段门把我的改动导成补丁备份。
- 提交时若他人的在飞块仍未提交且与我的改动重叠，由用户三选一：请改动的主人先提交（推荐）；我把那些块原样作为单独一笔
  先提交并写明不是我写的；继续不提交。
- 只含我的块、或能按块分开的文件，用临时索引只提交我的块（不动共享索引里别人暂存的内容），提交后核对
  `git diff HEAD -- <文件>` 只剩别人的块。不用 `git add .`，不切分支。

## 本期不做

- 「只重算、不重新生成」的快速选项（P0 实测后如有需要另提）。
- 中途取消；面板里配置认定规则；修改认定规则。
- 让后台增量任务在重算阶段也完全停住（D2）。
- 新增单库房间重建接口。
- 服务器升级与部署；在任何线上安装上执行重新初始化。
- plant-ui / plant3d-web 的改动（属于 Spec 037）；面板的房间清单页（属于 Spec 038，它读本规格的回执与漏斗）。
