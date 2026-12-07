# 036 重新初始化房间模型任务

**状态**：2026-11-18 用户批准（「批准，文档本地提交，开始 P0」）。

依据：[spec.md](./spec.md)（修订 2）与 [plan.md](./plan.md)（2026-11-18 批准）。路径都相对本仓根
（`d:\work\plant-code\old\gen-model`）。`[P]` = 可与同组其它 `[P]` 任务并行。

**定位纪律**：这棵树别人也在改（2026-11-18 10:20 复查：除计划里列的几份外，`src/fast_model` 下还有五份、`scripts/stack`
下还有一份带着未提交改动），行号活不过一小时——下面一律用函数名 / 字面量定位。动每份共享文件之前先看 `git diff -- <文件>`，不回退、不改写别人的块。

**cargo**：一律经编译锁（`output\ops\with-build-lock.ps1`，`-Jobs 2`），不用 `cargo clean`。下文只写 cargo 参数。

**完成判据**：每条任务回到 spec.md 的成功标准与 plan.md 的阶段门。每个阶段门把我的改动导成补丁存到
`output\spec036\patches\`（不进库）。没有用户明确确认不提交代码，任何情况下不推送。

**新代码放哪**：装载策略与计数放新文件 `src/fast_model/room_load.rs`，回执、清理、启动判定放新文件
`src/fast_model/room_reinit.rs`；共享文件里只留接线。两份新文件的代码行不出现 `watch_scope`（与现有房间文件同一条规矩）。

## 写任务清单时对计划的更正（已同步进 plan.md）

1. **不清「开工前对齐的失败退避账」**。计划 §2 的进程内失效清单原先列了它。现有源码钉规定这本账只有
   `refresh_before_task` 一处写；退避按文件版本键生效，重新初始化成功后装上的模型与该键一致，这本账不会再被查到，
   留着无害。所以不清，钉也不改。
2. **`room_resident.rs` 里钉 `refresh_before_task` 的几条源码钉：已逐条读过，一条都不用改**（计划里写的是「还没逐条读过」）。
   实现时要守住的字面量与计数见下一节。
3. **启动入口不接策略参数**。计划 §3 写的是参数经 `initialize_at_startup` 传下去；改为该入口签名不变、内部固定 `Reuse`，
   只有 `rebuild_resident_model` 接参数——「启动只读缓存」由签名保证，`src/lib.rs` 在 P1 不用动。
4. **两处活从 P3 / P4 提前到 P2**（只为让 P2 的阶段门验得了，不改范围）：库内清理返回行数（T204）、锚点回填改用带结果的入口
   （T205）、启动时把回执读回进程（T207，只读回、不改启动行为）。

## 实现时必须守住的现有源码钉（不改）

这些断言按字面量与出现次数数，**注释也算**——新代码与新注释都避开被计数的字样。

- `the_task_start_refresh_reuses_the_install_diff_instead_of_computing_it_twice`：`refresh_before_task` 体内有
  `let diff = outcome.diff;`；`room_resident.rs` 生产段 `TopologyDiff::between(` 恰好 2 处；两个装载器都解构
  `InstallOutcome { model, diff, panels }`。
- `the_task_start_refresh_is_never_called_under_the_spatial_serial_lock`：开工前对齐的生产调用点是表里那 6 处（本功能不新增）；
  `refresh_before_task` 体内有 `initialize_file_backed_at_startup(`、没有 `lock_spatial_serial(`。
- `the_task_start_refresh_backs_off_before_rebuilding_and_settles_the_ledger_on_both_outcomes`：探针 < 退避回执 < 重建的次序；
  生产段 `set_rebuild_backoff(` 恰好 3 处、`RebuildBackoff::after_failure(` 恰好 1 处。
- `the_task_start_refresh_precedes_every_calculator_freeze_and_stays_cheap`：探针 `latest_frozen_sources` 不起 E3D 服务。
- `the_read_through_change_key_has_exactly_one_definition`：函数头字面量 `pub(crate) async fn load_room_groups_from_files(`
  不变、体内有 `latest_frozen_sources().await?`；`room_topology.rs` 里 `digest::digest(` 只 1 处。
- `room_topology_has_no_published_view_and_never_queries_the_database`：`room_topology.rs` 生产段不出现 `.query(`。
- `room_files_never_consult_the_watch_scope`：`room_resident.rs` / `room_topology.rs` 代码行不出现 `watch_scope`。
- `web_service/room_rebuild_regression_tests.rs` 里必须原样通过的那几条，见 plan.md「有意改动的现有断言」末段；
  `reset_progress_in` 体内 `edge_recompute_in_flight: in_flight` 与 `let in_flight = slot.edge_recompute_in_flight;` 不动、
  不出现 `dbnums_done`。

## P0：基线、隔离环境、实测用时（不改产品代码）

- [x] T001 基线快照。记 HEAD 与 `git status --short`；把本功能要动的共享文件当时的内容各存一份到
      `output\spec036\baseline\`（之后导「只含我的改动」的补丁要对着它比）；新建证据文档
      `docs/evidence/2026-11-18-spec036-room-reinit.md`，§0 记基线与各文件的在飞块（只记文件名与函数名）。
- [x] T002 环境 (a) 的隔离配置（实文件、不连库）。`output\spec036\env-a\` 下放一份由样例工程配置复制改出的配置，只把网格目录改到
      该目录下的私有目录；`DB_OPTION_FILE` 指向它。配置内容不打印、不进库。依赖：无。
- [x] T003 首次测试构建。这棵树没有测试产物，先确认最省的 profile（优先复用 `target\release` 的依赖产物），再
      `test --lib --no-run`；用时、产物体积、磁盘余量记进证据 §0。共享树当时编不过（别人的半截改动）时不替人修：记下来，
      改在导出的副本里编，并把代价写进证据。
- [x] T004 [P] 基线测试留底：`test --lib room_`（通过 / 失败 / 忽略数）、`node tools/deploy-dash/tests/web-unit.js`、
      `node tools/deploy-dash/web/build/build.js --check`。基线里已经失败的逐条记名，之后不算本功能的回归。依赖：T003。
- [x] T005 实测用时（SC-010 的基线，D4 的判据）。环境 (a)，空的私有网格目录，单跑现有实文件测试
      `ams_all_room_preload_without_database`（`--ignored`）：第一遍 = 全量重新生成的主体用时（冷），不清目录再跑一遍 =
      全部命中缓存（热）。记房间数、面板数、两个用时、缓存目录的文件数与体积，进证据 §1。依赖：T002、T003。
- [x] T006 环境 (b)：隔离的端到端后端——独立端口、独立库目录、私有网格目录，启停脚本放 `output\spec036\env-b\`。先用现有的
      release 程序验证能起来、`/api/v1/health` 可读，再给两三个库生成模型；占盘与用时记进证据 §0。不碰 8600、不碰现有本机服务
      及其数据目录。起不来，或要占的盘 / 时间明显过大：先回报再定。
- [x] T007 [P] SC-011 的数据核查：样例工程里有没有「只声明部分设计库」的 MDB（只读）。有 → 记下 MDB 名，T604 用它；
      没有 → 证据 §2 写明缺口与替代验法（清单口径的纯函数测试 + 源码钉）。

**阶段门 G0**：证据 §0 – §2 齐；把冷 / 热两个用时和两套环境的代价报给用户。**冷用时超过 5 分钟，或环境 (b) 搭不起来：停下等决定。**
否则进 P1。

## P1：装载策略参数、计数、认定漏斗（默认 `Reuse`，行为不变）

- [x] T101 `src/fast_model/room_load.rs`（新）+ `src/fast_model/mod.rs` 注册：`RoomLoadPolicy { Reuse, Regenerate }`；
      分组计数（读缓存 / 重扫各多少个库）、面板计数（读缓存 / 重新生成 / 无几何 / 失败 + 失败点名）、认定漏斗（候选 / 关键字命中 /
      合规）、现行规则（节点类型、面板层数、关键字、命名规则及其文字）四个类型及合在一起的装载报告；JSON 渲染，拿不到的格为 `null`。
      测试：面板计数汇总（无几何 = 在册里没有几何的 − 失败的）、漏斗计数、JSON 形状。
- [x] T102 [P] `src/fast_model/room_model.rs`：命名规则做成常量（hd 的正则文本与说明文字、hh 的说明文字），`match_room_name_hd` 的判定
      由同一常量构造；现行规则按层级与关键字取数。认定规则本身不改（FR-015）。测试：说的和判的是同一个常量；现有命名测试原样通过。
- [x] T103 `src/fast_model/room_topology.rs`：`load_topology_groups_with_cache` 与 `load_room_groups_from_files` 接策略参数；
      `Regenerate` 跳过进程内缓存查找与盘上工件读取，写回照旧；回执带上分组计数；`load_room_panel_map_from_files` 固定 `Reuse`；
      测试里现有 3 处调用补参数。新测试（临时目录 + 假的生成闭包，不需要真实文件）：预先放好进程内条目与盘上工件，`Regenerate`
      仍然全部重扫；做完之后进程内条目与盘上工件都是新结果；`Reuse` 与现有测试一致。这份文件有别人的在飞块（分组收集的并行与限流），
      只在旁边接线。依赖：T101。
- [x] T104 `src/fast_model/room_resident.rs`：策略沿 `rebuild_resident_model` → `initialize_file_backed_at_startup` →
      `load_file_backed` → `preload_panel_projection` → `plan_panel_preload_entries` 传下去；`initialize_at_startup`（启动入口）
      签名不变、内部固定 `Reuse`；`load_published` / `load_latest` / `initialize_latest_at_startup` / `refresh_before_task` 固定
      `Reuse`；`handlers.rs` 那一处调用在本阶段传 `Reuse`。`Regenerate` 下面板的版本键查找与内容签名查找都跳过（全部面板待生成），
      生成后两种键照旧写回。测试：在现有 `panel_preload_plan_skips_service_on_full_cache_hit_and_falls_back_on_miss` 的夹具上加一条
      ——两种键的工件都在盘上，`Regenerate` 仍然全部待生成；`Reuse` 下现有的三种情形原样通过。依赖：T103。
- [x] T105 `src/fast_model/room_resident.rs`：装载计数与漏斗。`load_file_backed` 里取三个数（候选 = 各文件分组数之和；关键字命中 =
      `room_panel_groups` 的条数；合规 = 在册房间数）；`preload_panel_projection` 的回执带逐文件的读缓存 / 重新生成 / 失败数与失败点名
      （含「整个文件的 E3D 服务起不来」那一支）；模型带上装载报告。`registered_map` 保留为包装，另出一个连命中数一起返回的版本，
      两者共用一份实现（宪法 II）。启动、开工前对齐、重新初始化因此报同一套数（FR-042）。依赖：T101、T104。
- [x] T106 `src/fast_model/room_resident.rs`：进度帧加 `panels_done` / `panels_total`；确有待生成面板时阶段标为 `panel-generate`
      并逐块计数，全部命中缓存时阶段序列与今天一样（FR-040）。测试：进度帧带新两格；复位后两格归零而在飞标志保留。依赖：T104。
- [x] T107 `/api/v1/health`：`room_build.resident` 加 `funnel` / `rule` / `load` 三格与进度两格（只增不改；拿不到为 `null`）。
      测试：有模型 / 没模型两种的 JSON 形状。接口文档留到 T602 一起改。依赖：T105、T106。
- [x] T108 源码钉（新）：生产代码里 `RoomLoadPolicy::Regenerate` 出现在哪几处是一张表——本阶段结束时为空，T307 接线后恰好
      一处（重新初始化入口）；启动与开工前对齐传的是 `Reuse`。依赖：T104。

**阶段门 G1**：`check`；`test --lib room_`（含新测试，基线外无新增失败）；环境 (a) 把实文件测试跑两遍——第二遍分组全部读缓存、
面板读缓存数 = 在册 − 无几何，房间数 / 面板数 / 摘要与 T005 一致。导补丁。

## P2：回执与逐库结构化结果（先让结果看得见，顺序暂不变）

- [x] T201 `src/fast_model/room_reinit.rs`（新）+ `mod.rs` 注册：回执类型（状态、阶段、清理 / 生成 / 重算三段、错误、是否落库）、
      JSON 渲染（形状按 plan §4）、进程内一份给 `/health`。测试：组装；「有模型的库 N 个 / 已重算 N 个」的算法；失败面板最多列
      50 条另给总数；「未计入」与「0」分开写。把这份文件加进 `room_files_never_consult_the_watch_scope` 的文件表。依赖：T101。
- [x] T202 `src/fast_model/room_reinit.rs`：回执落库与读回——`room_build:main.reinit_receipt`，只动这一格；拼进语句的外部字符串过
      `escape_surql_str`；落库失败时进程内那份标「未落库」。`mem://` 测试：往返逐字相等、不动同一行别的字段、读不到 = 没有。依赖：T201。
- [x] T203 [P] `src/data_interface/room_recompute.rs`：逐库结果结构化——有无模型行、目标根数、已覆盖根数、写入关系数、用时；
      新入口返回结构，`recompute_dbnum_room_edges_now` 的 bool 入口保留为包装；任务表 `room_rebuild` 那行的 `result` 带上这几个数
      （FR-022 / FR-023）。测试：`result` 字段；空根清单那一支的结果（未盖章、带原因）。现有钉
      `…an_empty_root_plan_on_a_library_with_model_rows_is_not_current` 原样通过。
- [x] T204 `src/web_service/handlers.rs` `clear_room_rebuild_edges_on`：同一笔事务里先数三张表的行数与带对齐代号的库数再删，返回计数；
      调用处与 4 条清理原子性测试同步。测试补断言：计数正确；故障时数据原样。这份文件有别人的在飞块。
- [x] T205 [P] `src/fast_model/room_anchor_sync.rs`：出一个带结果的回填入口（启动与开工前对齐照旧用「尽力而为」那一个）；
      `run_rooms_rebuild` 改用它。同步改源码钉「有意改动 3」（钉的入口名换掉，「清理 < 回填 < settle」的次序不变）。
- [x] T206 `src/web_service/handlers.rs` `run_rooms_rebuild`：现有顺序不变，把回执填起来——清理计数、库内三路来源各自读没读到
      （读失败先如实记进回执，中止留给 T307）、生成段取自装载报告、逐库结果、锚点回填、记录写没写；收尾落库。`/api/v1/health` 的
      `room_build` 加 `reinit` 一格（从没跑过为 `null`）。测试：这一格的 JSON 形状。依赖：T201 – T205。
- [x] T207 启动时把库里的回执读回进程（只读回，不改启动行为），让「重启后最近一次回执仍可查」成立（FR-041）。落点在房间启动段
      （`src/lib.rs` 的 `prepare_room_resident_at_startup` 或 `check_and_init_rooms_at_startup` 入口，取改动最小的一处）。依赖：T202。

**阶段门 G2**：`check`；相关单元测试；环境 (b) 用工作区新编的后端跑一次（现顺序的）重新初始化：`room_build.reinit` 各格有数、
与库里实际行数对得上、重启后仍在。导补丁。

## P3：清理三处、新顺序、互斥、门禁（核心行为变更）

- [x] T301 `src/web_service/handlers.rs` `clear_room_rebuild_edges_on`：事务里加 `resident_reference = NONE` 与回执标记
      （把 `reinit_receipt` 写成「进行中、清理已提交」）（FR-001）。`mem://` 原子性测试补断言：两项与三表同一笔事务生效；
      注入故障时一并回滚。依赖：T204、T202。
- [x] T302 [P] `src/fast_model/room_reinit.rs`：盘上缓存清空（FR-002 / FR-005）——只删 `<meshes_dir>/room-input-cache` 里的条目
      （文件与子目录），目录本身保留，逐项计数；任何一项删不掉即失败并点名路径；目录不存在 = 0 项、成功。测试（临时目录，删除动作可注入）：
      全部删净并计数；一项删不掉 → 失败、点名；同级的 `.mesh` 文件一个不少（FR-004）。
- [x] T303 进程内失效（FR-003）：`room_topology` 出一个清空分组缓存的入口；`ResidentRooms` 出一个「两代两形态全清、面板网格缓存换新」的入口；
      连同现有的镜像作废（停放的反查链、面板锚点同步代号、已盖章代号、水位镜像、上一笔更新记录）收进 `room_reinit` 的一个函数。
      不清失败退避账（文首更正 1）。测试：失效后冻不出计算器；分组缓存为空；网格缓存是新的一份。
- [x] T304 `src/fast_model/room_resident.rs` 闸门：`try_begin_rebuild` / `try_begin_rebuild_in` 返回被换下的状态（没占到 = 没有），
      起步阶段 `clear`；新增「清理前中止 → 恢复被换下的状态并复位进度帧」的入口。同步：`src/fast_model/room_rebuild_regression_tests.rs`
      四条改取值写法（原意不变）；`web_service` 那边「有意改动 4」的字面量由 `"source-snapshot"` 改为 `"clear"`。
      测试：占门后恢复，状态与进度帧同占门前；重算在飞时占不到。
- [x] T305 与「任务开工前对齐」互斥（plan Complexity 5）：`room_resident` 暴露持 `refresh_lock` 的入口；`refresh_before_task`
      拿到锁之后、探针之前复查一次生命周期（装载中 → 不探针、不重建）。测试：持锁期间发起的对齐，放锁时状态已是装载中 → 直接返回；
      源码钉「复查在拿锁之后、探针之前」。文首列的几条 `the_task_start_refresh_*` 原样通过。
- [x] T306 [P] `src/fast_model/room_reinit.rs`：库内三路来源的判定（D1）——三路各是「读到 / 读不出来（原因）」，任何一路读不出来 →
      中止并点名是哪一路；全读到 → 原样交给 `room_rebuild_targets`。纯函数测试：八种组合。
- [x] T307 `src/web_service/handlers.rs` 入口重排（S0 – S10，FR-030 – FR-034）：`rooms_rebuild` 占门用新返回值，202 的 `phase` 为 `clear`；
      `run_rooms_rebuild` 按 plan §1 接线——持 `refresh_lock` → 三路来源（T306）→ 盘上缓存（T302）→ 库内事务（T301）→ 进程内失效
      （T303）→ `Regenerate` 装载 → 锚点回填 → 五路并集 → 立在飞守卫 → 翻就绪 / 有缺口 → 放 `refresh_lock` → 逐库循环 →
      全部成功写记录 → 回执收尾落库。清理提交前的三种失败：恢复原状态、回执点名、结果失败；提交后的失败：「未通过」或结果失败。
      逐库循环、在飞守卫、收尾写记录三段留在函数体里（现有钉认这个位置）。持 `refresh_lock` 期间不拿任何库任务锁。
      依赖：T301 – T306、T104、T205。
- [x] T308 `src/web_service/room_rebuild_regression_tests.rs`：按 plan「有意改动的现有断言」1、2 改两条钉（「库内三路读取在清理之前、
      并集在新模型装好之后」；「清理失败直接返回，不进入生成与重算」）。新增钉：清理三步都在装载之前；持 `refresh_lock` 的区间里
      没有逐库循环；每个失败分支都写回执（FR-044）；装载传的是 `Regenerate`（T108 的表由空变一处）。这份文件有别人的在飞块。
      依赖：T307。
- [x] T309 [P] `src/web_service/handlers.rs` `require_room_resident_ready`：重算在飞时同样回 409 `updating`，文案带当前阶段与进度
      （FR-031）。判定抽成纯函数并测试：就绪 / 装载中 / 就绪但重算在飞 / 未通过 / 不支持。
- [x] T310 真实数据测试（`#[ignore]`，环境 (a)，放在现有实文件测试旁）：SC-001「脏缓存 = 空缓存」——造一份内容错但校验和对的
      分组工件（少一间房）与面板工件，`Regenerate` 的结果与空缓存目录的结果相同（拓扑摘要、几何摘要、房间数、面板数）；
      SC-002——做完后缓存目录里没有早于本次开始的文件、读缓存计数为 0、重新生成数 = 在册 − 无几何 − 失败。结果进证据。
      依赖：T104、T105。
- [x] T311 环境 (b) 端到端：SC-001 的三张表对比、SC-002、SC-003（用环境手段让装载整体失败，不往产品代码里加故障开关；
      恢复后再触发成功）、SC-007 的「某库失败」（造一个有模型行却折不出根的库；「来源读失败」那一半以 T306 的测试与 T308 的钉为证）、
      SC-008（进行中再触发、触发生成各一次 409）。运行中健康接口的采样加密并记每次应答用时（G2 有一次 5 秒没答上，原因未查，
      见证据 §4.4 第 7 条）。命令、结果、出处进证据。依赖：T307 – T309。
- [x] T312 （G2 带出，见证据 §4.4）回执加「做完后库里实际行数」：收尾时数一次 `room_relate` / `room_panel_relate` / `room_panel_anchor`
      的行数写进回执（数不出来留空，不否掉结果）。现有的 `relations` 是逐根累加的写入数：生成根有嵌套时同一条边会算多次、写多次，
      数字大于实际行数（7997 号库 67,942 对 59,305）。两个数分开写、各自写明口径；不动 `model_db_adapter.rs` 里的累加（那份文件有
      别人的在飞块）。测试：`mem://` 上数出来的行数；数不出来时这一格为 `null`。环境 (b) 复核并进 T311。依赖：T307。

**阶段门 G3**：`check`；全部房间单元测试；T310、T311 有结果并进证据。导补丁。

## P4：启动补齐分支（FR-033）

- [x] T401 `src/fast_model/room_reinit.rs`：启动侧的纯函数——读回时「进行中」改记「被中断」；「需要补齐」= 过了清理且没有成功收尾；
      启动清单选择（有标记 → 五路并集；没有 → 现在的 `startup_full_init_targets`；来源读不出来 → 退回现清单、标记保留、原因进回执）；
      「记录已写、回执没收尾」只补收尾。测试：判定表。
      （第一项「读回时进行中改记被中断」已在 P3 随 T301 的清理标记一起做掉——标记写的就是「进行中」，不改写的话重启后
      会把一次已经没人在跑的运行报成「进行中」：`room_reinit::as_read_back`，测试 `only_a_running_receipt_is_rewritten_when_read_back`、
      `the_clear_marker_reads_back_as_interrupted_with_the_clear_committed`。这里剩其余几项。见证据 §5.5。）
      （做成了什么样，与上面字面的出入：清单选择与「只补收尾」收成一个纯函数 `plan_startup_completion`，三种做法
      `recompute` / `recompute-fallback` / `finish-only`。「只补收尾」要证据，不是「记录在」就算：记录的代号等于这次启动装上的模型、
      五路并集上的每个库都盖着这一代的对齐代号。「需要补齐」多认一种——回执新增 `cleared_before`：后一趟在自己清理之前就失败（来源读不出来、
      缓存删不掉、清理事务回滚）时，它的回执会盖掉前一趟「清理过、没收尾」的那一份，这笔欠账由新回执带着。计划里没有这一格。
      回执另增 `startup`（补齐从什么时候、按哪种做法做、用时、没补成的原因）。测试 11 条，名单见证据 §6.2。）
- [x] T402 `src/data_interface/room_recompute.rs` `check_and_init_rooms_at_startup` 的整库初始化那一臂接线：需要补齐时换清单；
      全部库成功并写了更新记录 → 回执记 `completed_at_startup` 并落库。源码钉：没有标记时仍调用 `startup_full_init_targets(`；
      这一臂不出现 `watch_scope`；现有 `room_startup_audit_regression_*` 原样通过。依赖：T401、T207。
      （接线的位置与上面字面不同：补齐是启动房间检查的**第一句**（`room_reinit::complete_at_startup`），不在整库初始化那一臂里——
      记录已经写上、只差回执收尾的那种局面，启动判定会走「已是最新」，那一臂进不去。没有需要补齐的回执时它只看一眼进程内的
      回执就返回，不读库、不打日志；整库初始化那一臂一字未改，清单仍来自 `startup_full_init_targets(`。补齐期间持着与手动触发
      同一份独占（`room_resident::try_resume_rebuild`）并立「在飞」：再触发 409、生成 409；取不到独占（此刻有一趟手动的在做）就让位。
      源码钉 `startup_completion_is_wired_as_the_first_statement_of_the_startup_room_check`，独占共用的钉
      `room_reinit_startup_completion_shares_the_exclusive_with_the_manual_trigger`；「不出现 `watch_scope`」由现有的
      `room_files_never_consult_the_watch_scope`（逐行管 `room_reinit.rs`）与 `room_initialization_and_the_full_rebuild_never_consult_the_watch_scope`
      （管整库初始化那一臂）认着，没有重复再钉。见证据 §6.1、§6.4。）
- [x] T403 环境 (b)：SC-004（清理提交后杀进程 → 重启自己补齐；补齐前回执为 `interrupted`、健康信息不是「已就绪且已对齐」；补齐后
      有模型的库全部盖章）；SC-006（成功后重启：面板全部读缓存、分组重扫 0，用时同 T005「热」的量级）；没有标记时启动日志与用时同基线。
      进证据。依赖：T402。
      （比上面多做三项：逐库重算写到一半时杀进程再重启；「记录已写、回执没收尾」只补收尾；一趟失败（不是被杀）的重新初始化，重启后同样补齐。
      「来源读不出来退回原清单」那一支只有单元测试，
      没有在环境里造。见证据 §6.3。）

**阶段门 G4**：上述测试通过并留证据。导补丁。

## P5：面板（FR-043、FR-050 – FR-052）

- [x] T501 `tools/deploy-dash/deploy-dash/src/json.rs`：`RoomSnap` 认新阶段名、面板块数进度、回执（状态、阶段、三段摘要、错误）、漏斗与规则；
      `summary_line` 带回执摘要；读不到新字段（旧后端）时与现在一致。解析测试：新后端 / 旧后端 / 回执为空三份样例。
      `tools/deploy-dash/deploy-dash/src/model.rs`：阶段词两条。
      （`RoomSnap` 另认「会写回执的后端」（`room_build` 里有 `reinit` 这一格，哪怕是空）；回执的清理 / 重新生成 / 重算三节在这里各写成一句话，
      网页与桌面原样显示。`model.rs` 不止两条阶段词：房间卡片的整套文字 `room_view`（与网页 `roomView` 同一套话）也在这里。解析测试 4 条、
      `model.rs` 测试 5 条。见证据 §7.1、§7.2。）
- [x] T502 `tools/deploy-dash/deploy-agent/src/state.rs`：新字段转给网页。依赖：T501。
      （落的地方与上面写的不同：代理里放的就是协议结构 `BackendHealth`，新字段加在 `deploy-dash-proto/src/status.rs`，由
      `deploy-dash/src/agent_adapter.rs` 填、`data/remote.rs` 读，`state.rs` 没有动。见证据 §7.4 第 2 条。）
- [x] T503 `tools/deploy-dash/deploy-dash/src/data/stack.rs` `spawn_room_watch`：有回执时按回执判完成与成败（整体失败或有库没算成 →
      任务失败并带原因；成功带摘要「N 间房、M 块面板、重算 K 个库、用时」），读不到回执按现在的判据；等待上限按 T005 的实测定。
      判定抽成纯函数并测试。依赖：T501。
      （判定在 `json::RoomWatcher`，测试 7 条。比上面多：后端会写回执（见 T501）且接受了请求时只认这一趟自己的回执——回执被顶掉、读不到、
      一直没出现都不当成做完，模型稳定后连看三眼才下结论；失败 / 被中断先等后端的启动补齐。等待上限：实测一趟约 3 分钟，45 分钟没有改；
      另加「后端连续 5 分钟不应答就结束任务」。回执丢失的路径只有单元测试。见证据 §7.1、§7.4 第 3、12 条。）
- [x] T504 `tools/deploy-dash/web/build/c2-status.js`：`roomPhaseWord` 加「清理旧数据」「重新生成面板」；`renderRoom` 里重算在飞 /
      回执进行中优先于「已就绪」；0 间房显示「没有符合规则的房间」+ 三个数 + 现行规则；最近一次回执摘要；被中断 / 没做完的提示。
      `tools/deploy-dash/web/build/c3-actions.js`：确认框文案（会删掉全部房间数据和房间缓存、从设计文件全部重新生成、比以前慢、
      期间不能生成模型）。`node tools/deploy-dash/web/build/build.js` 重新生成 `deploy-agent/src/dashboard.html`。
      后两份文件有别人的在飞块，只加自己的块。依赖：T502。
      （确认框比上面多一句后果（清理之后失败或被中断要再执行一次）。回执进行中时两个「重新初始化」入口收住。另改了一处既有行为：
      「设计库」页的门禁原来不跟着状态刷新，停在那一页时提示不出现、做完后不消失，现在跟着状态走（`d-dbnums.js` `syncRoomGate`）；
      还有两处纯样式。这几处留不留在 G5 问过用户，答复都留。见证据 §7.4 第 4、5、9、10 条。）
- [x] T505 [P] `tools/deploy-dash/deploy-dash/src/app.rs`（桌面版确认文案）；`deploy-agent/src/mock.rs`、`deploy-dash/src/data/mock.rs`
      （mock 数据带新字段：进行中各阶段、0 间房、回执成功 / 失败 / 被中断各一份）。
      （两份 mock 数据做完并有测试（四种结局按任务次数轮：成功、失败、0 间房、被中断；节奏由 `DEPLOY_DASH_MOCK_ROOM_STEP_MS` 定）。
      桌面界面 `app.rs`、`ui/dialogs.rs`、`ui/sheets.rs` 在 `gui` 特性后面，先是改了没有编译（用户交代先保证网页端）；G5 汇报后补做：
      `cargo check -p deploy-dash --features gui` 0 个错误，`cargo test -p deploy-dash --features gui` 147 过 / 0 败 / 1 忽略（另一个测试目标 118 / 0 / 1）。
      桌面界面没有实际点过，留到出包验证时点。见证据 §7.4 第 1 条。）
- [x] T506 [P] `scripts/stack/stack.ps1`：`Format-RoomStage` 加两个阶段词；`Invoke-RoomsRebuild` 有回执且结果为失败时报失败并带原因，
      读不到回执按现状（D6）。
      （阶段沿用健康接口的原词，新认的两步是 `clear` 与 `panel-generate`（带面板进度）。有这一趟的回执就按回执判：失败、被中断、做完但有库没算成
      → 退出码 4，带原因和下一步；回执丢失的处理同 T503；做完多一行「这一趟：N 间房、M 块面板、重算 K 个库、用时」；0 间房打黄字提醒。
      脚本测试 106 → 117 条。版本号 `0.4.0` 没有动；用户答复：等 P6 做完和面板、后端一起升。见证据 §7.1、§7.4 第 11、13 条。）
- [x] T507 `tools/deploy-dash/tests/web-unit.js`：房间用例——阶段词、在飞优先于就绪、0 间房说明、回执摘要、被中断提示、读不到回执时退回现显示。
      依赖：T504。
      （房间相关的检查 0 → 88 条，全部 286 条通过。见证据 §7.2。）
- [x] T508 mock 模式下把面板点一遍并截图（各阶段、0 间房、成功 / 失败 / 被中断）；不连真实服务、不占 8600。截图进证据。
      依赖：T504、T505。
      （无界面浏览器由脚本操作，四种结局 37 张加索引，在 `output\spec036\shots\p5\`（不入库，证据按路径引用）；模拟面板在 18651，没有碰 8600。
      另有门禁刷新改动前后的对照两组，以及隔离环境真实后端上的一组。桌面版没有点（见 T505）。见证据 §7.3。）

**阶段门 G5**：`node tools/deploy-dash/tests/web-unit.js`；`node tools/deploy-dash/web/build/build.js --check`；面板两个 crate 的
`check` 与测试；截图。面板版本号要不要升、要不要出包，到这一步问用户。导补丁。
（G5：**网页端与命令行通过；桌面端编译与测试通过、界面没有点**。网页单元测试 286 条、拼装检查一致；面板三个包默认特性下编译通过、测试 505 通过 / 0 失败 / 2 忽略；
运维脚本测试 117 通过 / 3 跳过；隔离环境真实后端六趟（网页四趟、命令行两趟）都成功。`--features gui` 的 `check` 与测试在汇报后补做，通过（见 T505）。
补丁 `output\spec036\patches\p5-g5.patch`（累计）。用户答复（11-18）：版本号与出包等 P6 做完和后端一起做；「设计库」页门禁刷新与两处样式都留；
桌面界面点一遍留到出包验证时。见证据 §7。）

## P6：文档、ADR、端到端证据

- [x] T601 [P] `docs/adr/` 新增 ADR-100（动笔前复查编号有没有被占）：顺序改为先清后建及其失败语义、清理的不可回头点、回执与启动补齐、
      「不读缓存」是装载策略而不是第二条路。
      （编号改成了 ADR-101：ADR-100 已被 `docs/plans/2026-11-13-room-crossdb-edge-invalidation.md` 预留（那一篇还没有写）。文件
      `docs/adr/ADR-101-room-reinitialize-clears-first-then-regenerates-the-clear-commit-is-the-point-of-no-return-and-startup-completes-an-unfinished-run.md`：
      八条决定（D1–D8），另有选项与取舍、后果、已知的限度、回退、实施记录。plan.md 里两处编号同步改了。）
- [x] T602 [P] `docs/specs/web-service-api.md`：§4.7.3（顺序、清理范围、阶段、202 的 `phase`、失败语义）、§4.1（`room_build.reinit`
      与 `resident` 新增的几格）、§4.4（任务表 `room_rebuild` 的 `result` 新字段）。这份文件有别人的在飞块，只加自己的段。
      （做法：§4.7.3 改写了已入库的出处行、顺序与阶段、202 表的 `phase`、409 表的 `updating` 行与例子，在别人三条在飞的要点之后加了七条
      （清理范围 / 清单的读取时机 / 失败语义 / 启动补齐 / 期间的互斥 / 结果以回执为准 / 用时），末尾加了一份真实回执的例子；§4.1 原来没有
      `room_build` 的说明，补了一条（六格总览，`resident.status` / `progress` / `funnel` / `rule` / `load` 与 `reinit` 回执逐段）；§4.4 加了
      `result` 的六个新格。字段与文案逐项对过源码与真实返回。别人的 12 行在飞内容逐行核对过，原样还在；账本 `mine-vs-base +143/-8`。
      核对时查到一处边界：期间被拒的是按需生成 `POST /api/v1/model/generate`；整库的两条异步入口
      `POST /api/v1/dbnums/{dbnum}/model/rebuild` 与 `…/model/ensure` 不过这道门，与 FR-031 的字面差一截——已写进接口文档、
      ADR-101「已知的限度」第一条与证据 §8，没有改代码，G6 汇报时请用户定要不要补。另：§4.4 的 `trigger` 取值没有列现有代码里的
      `debt_sweep`，不是这次的改动，没有动。）
- [x] T603 [P] `CONTEXT.md`：新增「房间重新初始化」「房间输入缓存」「重新初始化回执」三条；现有两处把 `rooms/rebuild` 列为
      「不要这样叫整库房间重算」的提醒保留。
      （三条加在「房间归属」一节「整库房间重算」之后、「模型发布策略」之前，各带 `_Avoid_`；只加不改，那两处提醒原样还在；
      账本 `mine-vs-base +12/-0`。条目里的事实逐项对过 ADR-101 与源码（缓存目录名、「清网格」保留该目录的测试 `mesh_purge.rs`）。）
- [x] T604 终测与证据：环境 (b) 完整跑一遍——SC-005（关键字配成不匹配，面板显示的三个数与直接扫描一致）、SC-010（终测用时、
      各阶段进度截图）、SC-011（按 T007 的结论：有合适的 MDB 就暂停队列后跑，没有就写明缺口）、SC-009（全部现有测试、「清网格」保留
      缓存目录的测试、启动基线对比）。`docs/evidence/2026-11-18-spec036-room-reinit.md` 里 SC-001 – SC-011 逐条有命令、结果、出处。
      依赖：G5。
      （终测 2026-11-18 20:44 – 21:10，环境 (b) 上四趟重新初始化、四次重启，全部成功。Z：关键字配成 `-ZZNOROOM036` 后在面板上触发——
      面板显示「没有符合规则的房间」与 7,339 → 0 → 0，环境 (a) 用同一个词直接扫设计文件也是 7,339 → 0 → 0（SC-005）。A：换成只声明 7997 的
      `/ALL1`、暂停增量队列后触发——有模型的库 2 = 已重算 2，8000 被重算并盖章，范围内、范围外欠账都为空（SC-011）。F：改回原配置后在面板上
      触发、逐阶段截图——143.0 s，三张表与基线（g3-e2）逐行相同（SC-010）。R：只重启——面板全部读缓存，启动日志房间段 47 行、与基线不同 0 行
      （SC-006 / SC-009）。P：Python 客户端触发——返回 202，期间第二次调用 409，三张表仍与基线逐行相同（SC-009）。全部现有测试与「清网格」的
      测试用的是 G5 之后那一轮的结果（证据 7.5 (2)）：其后产品代码没有再改（`p6-g6.patch` 里代码的 34 段与 `p5-g5.patch` 逐字节相同）。
      证据 §8：8.2 终测，8.3 SC-001 – SC-011 逐条的做法 / 结果 / 出处，8.4 出入与口径十条——其中 FR-031 的边界（第 1 条）、F 的截图里
      没有「预热网格」这一阶段（第 6 条）、A 那一趟不能单独证明「有模型行」这一路（第 10 条）。）
- [x] T605 收尾：plan.md 验收对照表填出处；spec.md 的 Status 更新；删临时脚本；向用户汇报并请示提交方式（plan「提交方式」一节）。
      依赖：T601 – T604。
      （plan.md「验收对照」加了「出处」一列（11 条，同证据 8.3）；spec.md 的 Status 改为「Implemented，未提交、未出包」；累计补丁
      `output\spec036\patches\p6-g6.patch`（37 个文件，+11,930 / −412；代码的 34 段与 `p5-g5.patch` 逐字节相同，多的是三份文档）。
      **临时脚本没有删**：会入库的路径下没有本功能的临时脚本；28 个辅助脚本全在被忽略的 `output\spec036\` 下，证据按文件名引用其中 18 个，
      台账与导补丁的三个提交时还要用，环境 (b) 留给出包验证——改为出包验证后随环境 (b) 一起清（证据 8.5）。汇报与提交方式的请示随本条
      一起发给用户；用户答复之前不提交，阶段门 G6 的后一半（用户确认提交方式）未过。）
- [x] T606 （G6 之后加的）FR-031 补全：整库生成的两条异步入口 `POST /api/v1/dbnums/{dbnum}/model/rebuild`、`…/model/ensure` 在重新初始化
      期间回 409 `updating`、不建任务。测试；接口文档 §4.5.1A / §4.5.1B / §4.7.3、ADR-101、`CONTEXT.md` 同步；环境 (b) 实测。依赖：G6 的用户答复。
      （出包前补。`handlers.rs` 新增窄门 `require_no_room_reinit_in_progress`——判定仍是 `room_generation_door`，只拦重新初始化
      （含启动补齐）那一趟，不管常驻模型装载中 / 未通过；接了三处（整库重算的两臂、整库即时生成），都在范围 / 路由拒绝之后、
      建任务之前。新用例 `whole_library_model_entries_refuse_while_a_room_reinit_is_running`。测试：房间 355 条 342 / 0 / 13，全部 3,605 条
      3,433 / 1 / 171——比上一遍只多新加的这一条，败的仍是回填那一条。环境 (b) 三趟：补之前的后端上，进程内那条路在建模型的四个阶段
      回 500 `internal`、逐库重算阶段受理 202 并建出任务（T602 注记与此前文档里「期间照常受理」的说法不准确，已更正）；新后端上两趟，
      五个阶段三处接线全部 409 `updating`，期间任务表里只有这一趟自己的 29 行 `room_rebuild`，做完后恢复受理，三张表与基线（g3-e2）
      逐行相同。没有现场验证的：`Database` 路由整库重算在平时的受理（调了就真的重建整库）、范围外 400 先于门（环境里没有范围外的库）
      ——由用例管着。累计补丁 `output\spec036\patches\p7-fr031.patch`（37 个文件，+12,052 / −412；与 `p6-g6.patch` 相比只有这次动的
      5 个文件的段落变了）。证据 §9。）
- [x] T607 （G6 之后加的）升版本号、出离线包、用出的包验证：后端 0.1.47、部署面板与代理 0.1.2、`stack.ps1` 0.5.0，`changelog.md` 0.1.47 条目；
      发布构建与全部测试；出包、验包；用包里的桌面面板点一遍（模拟数据与真后端）；环境 (b) 解压覆盖升级后跑重新初始化。依赖：T606。
      （版本号动了 9 个文件（含 Python 客户端的 `EXPECTED_SERVER_VERSION`）。测试：后端 3,605 条 3,433 / 1 / 171（三个数同上一遍，败的仍是
      回填那一条），面板三个 crate 509 / 0 / 2，网页单测 286 条，脚本测试 117 条 × 两种 PowerShell，Python 离线 19 条。包：
      `output\release-20261118-r4\plant3d-web-offline-v0.2.11-backend-v0.1.47-20261118-r4.zip`，252,151,976 字节，sha256
      `b9d2f793beaa740a53ace0d7937acfa74398198212a8738012708cdd9e64b835`，验包 19 项全过；与 r2 相比变了 7 个文件。先出的 r3 作废：用它的桌面面板
      点模拟数据时发现两处显示问题——做成之后弹的是红色「没完成」提示、「生成模型」抽屉里的门禁提示过长被截——改了 `model.rs`、`app.rs`、
      `ui/sheets.rs`（新增 `rebuild_rooms_notice` 与两条用例），重编面板后出 r4。环境 (b) 解压覆盖升级：升级后第一次启动，两个有模型的库
      各整库重新生成一遍（生成器指纹里有版本号，既有行为；样例上 203 秒），期间房间模型已就绪。发布构建四趟重新初始化（桌面面板两趟、
      `stack.ps1 rooms-rebuild` 一趟、直接调接口一趟）全部做成：215 间房、230 块面板全部重新生成、29 个库逐库重算成功，30.0 – 35.1 秒
      （开发构建是 143 – 185 秒）；进行中再触发回 409 `updating`；桌面面板进行中的显示、做成后的成功提示、「生成模型」抽屉的门禁、
      关闭时留着服务都对。没有验的：失败 / 被中断在真后端上的桌面提示（只在模拟数据上看了）、面板远程升级、网页面板连 r4、
      双击「开始.cmd」、全新目录首次安装。累计补丁 `output\spec036\patches\p9-release.patch`（46 个文件，+12,132 / −424）；这一段动的
      13 个文件里没有别人未提交的改动。证据 §10。）

**阶段门 G6**：验收对照表全部有出处；用户确认提交方式。

（用户 2026-11-18 21:34 答复：「按你推荐的方案做。没有明确推荐的，你结合当前情况选最合适的继续，并简要说明理由。」提交方式取推荐的
那一种：等带着别人未提交改动的那几个文件由别人先提交，再分三笔、只提本功能的块，只在本地、不推送；在那之前不提交，以补丁留底。
FR-031 的边界取推荐的那一种：出包前补，即 T606。G6 过。T606 做完时（22:15）还不能提交：那几个文件里别人的改动仍未提交。
T607 做完时（11-19 凌晨）仍是这样，没有提交；T607 动的 13 个文件里没有别人的改动（证据 10.8）。）

## 不在这份清单里

- Spec 038（面板房间清单）与 Spec 037（房间树过滤与定位）：各自另出计划与任务，排在本清单之后。
- 服务器升级与部署；在任何线上安装上执行重新初始化；推送。
- plan.md「本期不做」所列各项。
