# 043 库连接断了、入库任务两分钟内失败：任务

**Spec**: `spec.md`（Approved） · **Plan**: `plan.md`（Approved） · **Status**: P0 完成、G0 已定（2026-11-20；T004 与 A6 小实验后来在 P6 之后做了，常驻探活每次 2 → 4 秒），P1 已提交（f0116d08c；T103、T105 随后提交 791430999，T106 隔离实测过，043x），P2 已提交（5f5ab7b78；T301、T306 随 P2 提前做了；
落盘形态下探活从此真的会起来，发布前先做 T004——已做），P3 已提交（T303 9d9d91487；T302、T304、T305 1807cc8df，外壳先等内层 5 秒 774478037、模型半边放缓存 6affd6aa7、丢下时写停在哪一步 1ed2f1097；T307 隔离停库重测过，证据 §6.10），
P4 除 `python/src/exec_api.rs` 的排空（等协调）外已提交（1c1104619；`manual_update.rs` 的回执那句 1807cc8df），P5 已提交（0dea6fc57），
P6 隔离实测做完不用协调的几轮（证据 §6.5：SC-007、SC-009、SC-010 过；三处停库与 SC-006 不过，要 T308、T302、T103；SC-006 在 T103 后过，证据 §6.9；
T302 后停库重测五轮，SC-003 过，证据 §6.10；外壳丢下内层时写停在哪一步之后 SC-004 过、T602 做完，证据 §6.11；SC-011 补齐退回旧写法就红，证据 §6.12；T608 收尾做完；ADR-104 原先还开着的第 1 项改了（数据半边不等解析线程收尾，0658902a8，证据 §6.13）；还开着 T605（等协调单第八处）与 T609）  
`[P]` = 可与同阶段其它 `[P]` 并行。每个阶段的提交都先问用户。

## 实现时必须守住的现有约定（不改）

- 写入标记（ADR-072 D1）、开工前清残留（ADR-071 S5）、先排空再清库（库连接已断时的例外只在 T303）。
- `DATA_BATCH_PARK_AFTER = 1` 与失败账的口径（待定事项 2 选 (b) 才动）。
- 暂停先于派发门；041 的放行规则不变。
- 语句错误、冲突、超时在 lane 里的处理不变。
- 数据进度条的口径（写成的元素条数）不变。

## P0：核实与基线（不改产品代码）

- [x] T001 留底：把计划里要改的文件拷到 `output/spec043/baseline/`（只放这些文件），记下 HEAD 与各文件是否有别人未提交的改动
      （已知 `src/data_interface/cata_dependency.rs` 有 +1 / −2）。
      2026-11-20：15 个文件带 `MANIFEST.tsv`；带别人改动的另有 `lib.rs`、`batch_queue.rs`、`web_service/mod.rs`，共 8 个（证据 §1.3）。
- [x] T002 走查入库路径上每一处读写库的 await，列表进证据 §1（文件:行、调了什么、有没有期限、打算包在哪一层）：
      `src/data_interface/batch_worker.rs`（冻结点到批次收尾、失败回执）、`src/data_interface/manual_update.rs`
      （`initialize_dbnum_baseline_in` 及其调用方）、`src/data_interface/dbnum_initialize.rs`（含 `model_half`）、
      `src/versioned_db/baseline_ingest.rs`、`src/data_interface/cata_dependency.rs`、`src/data_interface/cata_closure.rs`、
      `src/data_interface/parse_error.rs`、`src/data_interface/fast_delete.rs`、`src/data_interface/task_end.rs`、
      `src/data_interface/write_state.rs`。
      2026-11-20：只有写入 lane 有期限，失败出口清库与收尾会挂；worker 回执不碰库（证据 §1.1）。
- [x] T003 [P] 核实客户端在断开与重连时怎么处理在途与排队的请求（规格 A6）：读 `Cargo.lock` 对应版本 surrealdb 的 WS 引擎源码；
      隔离环境小实验（停库 → 发一笔写、调用方放弃 → 起库 → 看那笔写有没有落）。结论进证据 §2。
      2026-11-20：源码部分完成，A6 属实（证据 §2）；小实验未做，与 T004 一起做。
      2026-11-20 晚：小实验做了（`output/spec043/a6-late-write.ps1`，证据 §3.2）：停库时发出、调用方 2 秒后放弃的那笔写，
      库重新在听后 0.22 秒落库，与一直等着的那笔同一毫秒。A6 坐实，落定 180 秒不变。
- [x] T004 [P] 探活实测：隔离环境 7997 完整入库三轮，每秒探一次（新脚本 `output/spec043/probe-under-load.ps1`），记耗时分布与同机负载
      （沿用 `t407-load.tsv` 那套）；定判定次数、间隔、落定时间。证据 §3。
      2026-11-20 晚（证据 §3.1、§3.3）：新脚本没另写，`probe-p6.ps1` 加了 `-EveryMs`；后端探活耗时进 `/health` 的
      `sul_db.link.probe_ms`（`62defd95d`）。三轮（043zd / 043ze / 043zf，同机别的编译 36 / 3 / 1 个）都没有误判；同机满负载
      那轮库自己卡 2 – 4 秒，每次 2 秒为限后端与外部各单次没回 2 次、回了的最长 1.4 / 1.9 秒 → 常驻探活每次
      4 秒为限、`/health` 现场仍 2 秒，间隔、连败次数、落定时间不变（`dbffcc62a`，ADR-104 决定 1）。改后停库三轮：
      判断开晚 2 秒，停库后 19.9 – 24.0 秒 `failed`；数据三成一轮内层 5 秒内没回来、被外壳丢下（回执没有 lane 的账），
      同处另一轮与 2 秒为限的对照轮没有。
- [x] T005 [P] 只读查 plant3d-web、plant-ui 两个仓库里读 `/health` 顶层 `status` 的地方。证据 §4。
      2026-11-20：两个都不读；另发现 `/health` 库断时顶层跟读面走（`f888e9dc2`），与待定事项 1 冲突，G0 重议。
- [x] T006 [P] 定位：派发器取下一行的地方（`src/data_interface/batch_worker.rs`）、队列快照的构造（`GET /api/v1/queue`）、常驻探活该在哪里起
      （后端连上库之后的那一处）、面板「增量任务」页渲染队列行与进度的地方（`tools/deploy-dash/deploy-dash/src/`）。证据 §1。
      2026-11-20：见证据 §1.2。
- [x] T007 ADR-104 草稿（`docs/adr/ADR-104-*.md`：库连接状态、派发门、库连接已断时不清库就失败）。
- [x] G0 把 T002 – T007 的结果报给用户；与假设不符先改规格与计划。
      2026-11-20：顶层口径维持 (a)；落定 180 秒；整段包；探活懒启动。规格、计划已改。T004 与 A6 小实验在 G1 之前做（实际在 P6 之后做的，见 T003、T004）。

## P1：库连接状态与健康信息（US3）

- [x] T101 新模块 `src/sul_db_link.rs`：`probe_once`、状态与判定纯函数、常驻任务、`LinkHandle`（含 `manual()`）、`until_down`、
      `until_settled`、状态变化日志与断连账本；在声明 `surreal_retry` 的同一处声明模块。
      2026-11-20：已写。`/health` 要的 `sul_db.link` 一格由 `LinkHandle::health_view()` 给出，T103 接线时直接调；
      断开时入账的文字是「常驻探活 transport failed: …」，与 `/health` 现场探活那句同一个标记。
- [x] T102 起常驻任务：第一次取进程那一份状态时懒启动（`OnceLock`），落盘形态才起；不动 `src/lib.rs`（有别人未提交的改动）。
      2026-11-20：`LinkHandle::process()` 里懒启动。`src/lib.rs` 只多了 T101 声明模块那一行，补丁取 HEAD 版本加这一行、
      别人的改动不进提交。还没有调用方，P2–P4 接上之前探活不会真的起来。
- [x] T103 `src/web_service/handlers.rs`：现场探活改调 `probe_once`；`sul_db.link`；库断时顶层 `degraded`（待定事项 1）。
      2026-11-20：已提交 791430999（只在本地）。现场探活与常驻探活同一个函数；`link` 一格来自 `health_view()`，
      常驻探活判断开时记 `sul_db_link` 降级分项；库断分支顶层一律 `degraded`，不再跟读面走。
      `handlers.rs` 用临时索引只提这几块，别人的未提交改动留在工作区。
- [x] T104 [P] 测试（`src/sul_db_link.rs`）：连续 N 次才判断开、一次回来就恢复、落定时间从最后一次恢复算、`unknown` 不算连着、mem 形态不探。
      2026-11-20：14 个，另加「落定不短于写入 lane 单笔事务期限上限」、`mem://` 上真探一次、`health_view` 的形状；
      构建锁下 `cargo test --lib -- sul_db_link` 14 过（09:53，日志 `.agent-tmp/spec043-p1/test-lib.log`）。
- [x] T105 [P] 测试（`src/web_service/handlers.rs`）：顶层口径（抽成纯函数或源码钉）；`link` 一格的形状。
      2026-11-20：随 T103 提交。源码钉改一条、新加一条（库断分支顶层 `degraded`、判断开的降级分项在两条路分开之前记）；
      `link` 一格的形状与三种状态算不算降级在 `sul_db_link` 的 `health_view` 测试里。构建锁下
      `cargo test --lib -- sul_db_link web_service::handlers::tests::health census_still_sampling` 39 过（日志 `output/spec043/logs/t103-test.log`）。
      2026-11-21：退回旧写法跑红（SC-011，证据 §6.12）：库断分支顶层改回 791430999 之前的「读面就绪就报 ok」，
      `health_reports_a_lost_link_as_degraded` 红、断在「库断分支顶层一律降级」，同批其余照绿。在临时工作树里改、跑，主工作区不动。
- [x] T106 `cargo check`、相关 `cargo test`；隔离环境停库 / 起库各一次看 `/health`；补丁 `output/spec043/patches/p1.patch`；问用户后提交。
      2026-11-20：相关测试同 T105；T103 的补丁是 `output/spec043/patches/t103.patch`。隔离实测 043x 过（证据 §6.9，
      脚本 `output/spec043/t106-health.ps1`，后端 s043h = HEAD 4fe7949f6 加工作区）：停库后第一次读数顶层就是 `degraded`，
      16 秒 `link.state=down`，库重新接得上后 1 秒内 `up`、顶层回到 `ok`。

## P2：写入 lane 遇断开提前收尾（US1）

- [x] T201 `src/data_interface/persist_writer.rs`：「发一笔」可注入；`attempt_once` 与 `until_down` 竞速；`Attempt::LinkLost`；
      写者停收、计 `abandoned`、丢接收端；`WriterOutcome` 加 `link_lost`、`abandoned`，`summary` / `failure` 带上；模块注释改写。
      2026-11-20：已写。写者空等下一笔时也与 `until_down` 竞速（不等生产者再交）；「发一笔」是 `send_to`，测试经
      `spawn_writer_with` 注入；`Lane::spawn_on` / `spawn_writer_on` 多一个 `LinkHandle` 参数。
- [x] T202 调用方传 `LinkHandle`：`src/data_interface/dbnum_initialize.rs`（两条 lane）、`src/versioned_db/baseline_ingest.rs`（`ingest_file`）。
      2026-11-20：两处都在起 lane 的地方取 `LinkHandle::process()`（生产写的都是 SUL_DB，正是探活看的那条连接）；
      从 `manual_update.rs` 一路传下来等 P3 协调时再说。基线入库的失败汇总改用 `failure("baseline")`，文字不变，
      库断时多「库连接已断，至少 N 笔排着没发」。
- [x] T203 测试（`persist_writer.rs`，注入永不返回的发库）：断开信号一到，在飞那笔不等期限就失败；排着的计入 `abandoned`；
      之后 `send` 失败；`Continue` 与 `StopWriting` 两档一样；语句错误仍照原规矩（现有测试不改）。临时退回旧写法跑一次，确认会红。
      2026-11-20：4 个（在飞那笔、已经断着、空等时断开、账面文字）；现有测试只多传 `LinkHandle::steady()`。
      去掉两处竞速后三个行为测试都红（`.agent-tmp/spec043-p2/test-red.log`）；恢复后构建锁下
      `cargo test --lib -- persist_writer sul_db_link dbnum_initialize baseline_ingest` 55 过（10:21，`test-green2.log`）。
      用备份恢复文件会带回旧的修改时间，cargo 认为没变、照跑红版；恢复后要把时间改成现在。
- [x] T204 `cargo check`、测试；补丁 p2；问用户后提交。
      2026-11-20：`cargo check --lib`（非测试构建，探活起线程那段只在这里编）过；补丁 `output/spec043/patches/p2.patch`。

## P3：入库路径有界、失败出口（US1、US5）

- [x] T301 `src/sul_db_link.rs`：`LinkLost` 错误、`is_link_lost`、`on_link`。
      2026-11-20：随 P2 提前做了——lane 的账要用 `LinkLost`。
- [x] T302 整段包 `on_link`（G0 定，取代逐处包）：`src/data_interface/manual_update.rs` `initialize_dbnum_baseline_in` 改成外壳 + 内层，
      外壳只做 `on_link(link, "整库初始化", 内层(…))`。该文件有别人未提交的改动，动之前先协调。
      2026-11-20 晚：做了（`1807cc8df`）。外壳只剩一句 `dbnum_initialize::bounded_by_link(LinkHandle::process(), dbnum, 内层(…))`，
      原函数体原样搬进 `initialize_dbnum_baseline_unbounded_in`；`bounded_by_link` 里是 `on_link`，断开先到就丢下内层直接失败。
      内层没走到不清库的出口就被截断时补记一次断库停下（`baseline_ingest::note_link_lost_stop`），T308 的批次收尾按这个数
      认出断库、不发收尾那一笔；错误上补「写入标记仍是 writing；库恢复后人工执行这个库或重启后端，整库重来」。
      `manual_update.rs` 用临时索引只提这几块。隔离停库实测随 T307。
      同晚补一处（`774478037`）：断开后先给内层 5 秒（`INNER_EXIT_GRACE`）走到自己的出口——数据阶段 lane 同一刻停下，
      内层带着 lane 的账回来，外壳一断就丢下会把这份账丢掉（SC-004）；5 秒内没回来的（卡在不认库连接的一步，如模型生成）
      再丢下。模型半边的生成输入缓存改挂在守卫的 drop 上放（`6affd6aa7`，`ReleaseGenerationInput`），被丢下时也放
      （原来数据半边出错、`try_join` 掐掉模型半边时就漏放）。隔离重测见 T307、T602。
      2026-11-21（`1ed2f1097`）：丢下时错误上写内层停在哪一步与进度（`stop_point`）——读本任务任务行上的步骤与数据、
      目录依赖、模型的计数，步骤名用面板的说法；任务之外（命令行、单测）没有任务行，话不变。隔离实测见 T602。
      2026-11-21（`0658902a8`）：数据半边在写入 lane 停收后不等解析线程收尾（`baseline_ingest.rs` 的 `parsed_or_lane_gone`，
      每 200 毫秒看一眼 lane）——解析线程要到下一次 `send` 才知道，再放掉整份解析结果，同机满负载时能拖过 5 秒宽限，
      外壳只好丢下内层、回执丢了 lane 的账（证据 §3.3 的 043zg，ADR-104 原先还开着的第 1 项）。隔离停库重测两轮，证据 §6.13。
- [x] T303 `src/data_interface/dbnum_initialize.rs`：裁决认 `LinkLost` → 不清库、error 日志、`bail!`（写明写入标记仍是 writing、停在哪一步）；
      `wipe_and_bail` 遇到 `LinkLost` 不清库。`src/versioned_db/baseline_ingest.rs` `ingest_file` 的失败出口同样处理。
      2026-11-20：初始化的两条裁决路都走 `wipe_and_bail`，它先问 `baseline_ingest::link_lost_at_failure`：lane 的账里记着断开，
      或探活此刻判断开（还没探到过的不算），就走 `stop_without_wipe`——不清库，error 日志一行，错误链里带着 `LinkLost`，
      文字写明写入标记仍是 writing、库恢复后整库重来。「停在哪一步」由 `LinkLost` 的文字说（哪条 lane 的哪一笔没写完，
      或「失败出口」），任务行上本来就有当前步骤，不另取。半边失败那条路把两条 lane 的账一并带进报错。
      `ingest_file` 同样处理，两处共用这两个函数。清库途中才断开的这里接不住，靠 T302 的外壳。
- [x] T304 `src/data_interface/batch_worker.rs`：失败回执与失败账 `reason` 带上那句「库连接已断」（多半已是原样透传，T002 确认后只补缺的）；
      批次失败后的收尾若读写库，一并包上。
      2026-11-20 走查：任务行与失败落盘已有「库连接已断」；`/health` 失败账的原因取告警最后一条、没告警是「数据批次未完整收口」。
      最小改法是初始化因断库失败时把同一句也推进告警，改在 `manual_update.rs`（`batch_worker.rs` 不用动），随 T302 协调。
      用户定（11-20）：这**不算**规格里要先问的「动失败账口径」——停跑规则、计数、解除办法都不变，只是这一种失败把原因说对。
      2026-11-20 晚：不用再改。T308 已在断库停下的批次收尾推一条「收尾那一笔不发，写入标记留 writing：<初始化回执原话>」，
      初始化回执是「首次按需初始化失败: {error:#}」，整条错误链都在，带「库连接已断」；失败账原因取最后一条就是它。
      T302 的外壳截断也补记了断库停下，走同一条路。再推同一句只会重复。
- [x] T305 [P] 测试：失败出口在 `LinkLost` 时不调清库、直接 `Err`（`dbnum_initialize.rs`）；源码钉：`initialize_dbnum_baseline_in`
      外壳的函数体是 `on_link(`。
      2026-11-20：失败出口这一半做了：`dbnum_initialize` 里 mem 库实测一个（断开时一行不清、错误认得出断库；连着时照旧清），
      `baseline_ingest` 里失败出口的判断、报错文字各一个，外加 `ingest_file` 先问库连接再清库的源码钉；
      拿掉检查跑一次都红（`.agent-tmp/spec043-p3/test-red.log`）。外壳是 `on_link(` 的源码钉随 T302。
      2026-11-20 晚：外壳这一半做了（`1807cc8df`）。源码钉 `the_whole_initialization_races_the_link`：外壳函数体只有
      `bounded_by_link(` 包着内层这一句（`on_link` 在 `bounded_by_link` 里），内层只此一处调用。外壳单测在 `dbnum_initialize`：
      连着时原样透传；内层自己从不清库出口停下只记一次；断开时丢下挂住的内层，补记并补话。这两个拿掉改动跑红见下面 2026-11-21 一条。
      外壳单测随 `774478037` 改用暂停的时钟：断开后内层 5 秒内自己从出口回来的，回执是内层原话、只记一次；
      挂住的等满 5 秒才丢下。放缓存的源码钉随 `6affd6aa7` 改成：模型半边先挂守卫再跑内层，`forget_generation_input`
      只在守卫的 drop 里。
      2026-11-21：拿掉改动跑红（SC-011，证据 §6.12），在临时工作树里改两轮，主工作区不动。外壳不再用 `bounded_by_link` 包内层 →
      源码钉红；丢下时不写停在哪一步 → 停在哪一步的单测红；丢下时不补记 → 外壳单测红（「外壳截断的补记一次」）；断开即丢下
      （去掉 5 秒宽限）→ 外壳单测红（内层原话回不来）；丢下时不补话 → 停在哪一步的单测红（少「整库初始化停下」）。每处只红
      它该红的那一个，同批其余照绿。「丢下」本身（去掉竞速）没单拿：那样挂住的内层永不返回，暂停时钟下外壳单测会一直挂着而不是红。
- [x] T306 [P] 测试（`src/sul_db_link.rs`）：`on_link` 在断开信号下立刻返回 `LinkLost`、连着时原样返回；`is_link_lost` 认得包了几层上下文的错误。
      2026-11-20：随 P2 做了，5 个；另钉住单测里进程那一份恒为连着、不起探活。
- [x] T307 `cargo check`、测试；隔离环境数据三成处停库一轮先看一眼；补丁 p3；问用户后提交。
      2026-11-20：不用协调的部分先出补丁 p3a（`output/spec043/patches/p3a.patch`）：相关五个模块 100 个测试过
      （`.agent-tmp/spec043-p3/test-green.log`），`cargo check --lib` 过。隔离环境停库一轮等 T302 做完再一起看。
      2026-11-20 晚：T302 那组 `cargo check --lib --tests` 过；相关六个模块 317 个测试，310 过、7 个忽略
      （`output/spec043/logs/t302-test.log`）；补丁 `output/spec043/patches/t302.patch`，已提交 `1807cc8df`。隔离环境停库一轮要编后端，等用户。
      同晚补的两处（见 T302）：`cargo check --lib --tests` 过；相关六个模块 317 个测试，310 过、7 个忽略
      （`output/spec043/logs/guard-test.log`）。隔离停库重测五轮（s7，后端 s043i 含 5 秒宽限、不含放缓存守卫，证据 §6.10）：
      模型三成 043y / 043zb / 043zc 停库后 20.0 / 22.0 / 21.9 秒 failed（之前 94.8 秒）；数据三成 043z 18.0 秒、
      数据 95% 043za 15.8 秒，回执仍是内层原话（停在哪一笔、几笔排着没发）。五轮标记都留 `writing`；043zc 起库后
      人工执行，等落定后整库重来，对账全等、`in_sync`，287 张表与 043a 逐表相同。已提交 `774478037`、`6affd6aa7`。
- [x] T308 批次收尾那几笔认库连接（P6 实测新发现，要协调）：`src/data_interface/batch_worker.rs` 初始化没收口时自己盖的
      收尾一笔、写入标记兜底、双水位读（2337 – 2420 行）各包 `on_link`；收尾一笔的 `Err` 臂遇到 `is_link_lost` 时
      不把状态改成 `Partial`、跳过写入标记兜底；源码钉。不做的话停库的任务一律卡在 `task_end`（043c / 043d）。
      另加一条：批次是因断库失败的（初始化返回的错误 `is_link_lost`），收尾一笔与写入标记兜底都不发，不管库此刻
      回没回来，写入标记留 writing。043g：起库后卡着的那一笔写成，把 `dbnum_write_state:7997` 从 `writing{0, 449}`
      收成了 `finished`，与失败原因里的「写入标记仍是 writing」相反，重启后端时启动回退看不到这个库。
      测试各一条：断着时不发、收尾时已恢复也不发。这是 ADR-072 W1「不论成败都收标记」的例外，ADR-104 定稿时写进决定 3。
      改法见 `output/spec043/coordination.md` 第五处。
      2026-11-20 下午：做了。「断库停下」不从初始化的错误认（那个错误在 `manual_update.rs` 里已变成回执文字，原样带出要动
      那个文件，随 T302），改按库计数：`baseline_ingest::link_lost_stops`，不清库的出口每走一次加一，执行体前后各读一次。
      断库停下的批次收尾一笔、写入标记兜底都不发，双水位判决读也不读，warnings 记「收尾那一笔不发，写入标记留 writing：
      <初始化回执原话>」（失败账原因取它，带「库连接已断」）；收尾一笔自己撞上断库同样留 writing，`Failed` 不变、
      别的改 `Partial`。测试 3 个（断着不发、恢复后照写；计数只认本库；源码钉），相关六个模块 165 个过
      （`output/spec043/logs/t308-test.log`）；`cargo check --lib --tests` 过。补丁 `output/spec043/patches/t308.patch`
      （`batch_worker.rs` 有别人未提交的改动，只取本任务的 10 块）。隔离重测见 T602 / T605。

## P4：派发门（US2）

- [x] T401 派发处（`src/data_interface/batch_scheduler.rs` `BatchScheduler::freeze_next`，由 `batch_worker.rs` `drain_queue_until_empty` 调；证据 §1.2）：先判暂停，再判库连接；不是「连着并已落定」不取下一行；等 `until_settled` 或原有唤醒源。
      2026-11-20：门落在 `next_dispatch`（取行之前，`freeze_next*` 只在它里面被调）：先读暂停，再 `dispatch_gate(暂停, 有放行的行, 库连接在等什么)`。
      暂停且没有放行的行照旧按暂停走；否则库连接不是「连着并已落定」就回 `Idle`，行留在队里、不进失败账；门关上、打开各记一行日志。
      叫醒：`wait_for_work` 在库连接没落定时同时等 `until_settled`，落定当刻叫醒 worker（不加常驻任务，`batch_worker.rs` 不动）。
      一次性排空（命令行探针、`python/src/exec_api.rs`）在进程刚起时会碰上「没探到」，排空前先 `wait_for_link`：探针已改（等 30 秒），
      `exec_api.rs` 记进协调单第四节。
- [x] T402 队列快照行加 `waiting_on_link`（构造处按 T006）；入队回执在库不是 `up` 时加一句（`src/data_interface/manual_update.rs` 执行入口、
      `src/data_interface/node_generate_ingest.rs`）。
      2026-11-20：队列行 `waiting_on_link`（`{ reason: unknown / down / settling, since?, until? }`；在跑、挂起、被暂停挡着的行不写）
      与节点确认回执那句（「库连接已断（自 HH:MM:SS），恢复后开工」等，文字出自 `LinkWait`）做了；`manual_update.rs` 执行入口那句等协调。
      2026-11-20 晚：执行入口那句做了（`1807cc8df`）：`enqueue_from_scan` 末尾，人工来源这次有排上、合并或已被覆盖的行，
      且派发门因库连接关着时，回执 `warnings` 多一句 `LinkWait` 的话；节点来源那句在它自己的回执里，不重复；一行都没排上时不说。
      源码钉一个（`the_manual_receipt_says_what_the_dispatch_gate_waits_for`）。接口文档 §4.3 补了这句。
- [x] T403 面板「增量任务」页显示「等库连接恢复（自 HH:MM:SS）」（`tools/deploy-dash/deploy-dash/src/` 对应文件，按 T006）。
      2026-11-20：协议 `QueueRowExtra.waiting_on_link`（`LinkWaitRow`）；桌面版解析、代理与远程两处映射，任务行写「等库连接恢复（自 HH:MM:SS）」/
      「库连接刚恢复，HH:MM:SS 落定后开工」/「等库连接（还没探到）」；网页队列表状态写「等库连接」加同一句，排队卡片底下也是这句；
      被暂停挡着的行照旧「暂停中」。`PROTOCOL.md`、`DASHBOARD-DESIGN.md` 各补一句；共用样例 `jobs-summary-progress.json` 没动。
- [x] T404 [P] 测试：门的判定纯函数（暂停 / 放行 / 断开 / 未落定 / 落定）；源码钉：派发处先判暂停、再判库连接。
      2026-11-20：`batch_scheduler` 5 个——门的判定（暂停 / 放行 / 没探到 / 断开 / 未落定 / 落定）、源码钉（`next_dispatch` 先读暂停、再过门、再取行，
      门函数里先判暂停）、没探到到落定全程不出队且不进失败、暂停中放行的行照样等库连接、落定当刻叫醒等活的 worker；
      `sul_db_link` 3 个；节点确认回执 1 个。相关五个模块 105 个过（`.agent-tmp/spec043-p4/test-green.log`）；门不看库连接、
      回执不加那句时跑一次，正好这 3 个红（`test-red.log`，56 过 / 3 红）。
- [x] T405 部署面板的测试与检查（按 041 P5 的做法）；补丁 p4；问用户后提交。
      2026-11-20：网页单测 939 条全过（新加 5 条，`.agent-tmp/spec043-p4/web-unit.log`），`build.js --check` 一致；
      面板三个包 `test` 714 过 / 0 败 / 3 忽略（`dash-test.log`）；`check -p deploy-dash --features gui` 过，只有原有的
      `LOCAL_EXCLUDED` 未使用告警（`gui-check.log`）；后端 `cargo check --lib --bin manual_exec_probe` 过、没有新告警
      （`check.log`）；补丁 `output/spec043/patches/p4.patch`，用户回「按推荐的做」后提交。
- [x] T406 面板在库断着时照样取队列、写「后端连不上数据库」（P6 实测新发现，`output/spec043/coordination.md` 第六处：043f 停库时
      整页「后端没在跑」，T403 的「等库连接恢复」在真断着时显示不出来）。
      2026-11-20 下午：协议 `services[].reason_code` 加 `db_disconnected`（只加，`schema` 仍是 1），后端进程在、`/health`
      有应答但没过时用它；取队列与 `jobs_summary` 改看「有应答」（`ok` 或 `db_disconnected`），`backend` 那一格与升级、启停、
      房间照旧只认 `ok`。网页增量任务页写「后端连不上数据库」与出队规则，状态页队列开关、失败数提示同样改口；
      `PROTOCOL.md`、`DASHBOARD-DESIGN.md` 同步。顺带：网页步骤名表补上批次里的 8 个阶段名（`units`、`side_actions`、
      `equip_derived` 等），脚注不再露出「步骤：units」。测试：`stack.rs`、`state.rs` 各 1 个；网页单测 951 条全过（新加 5 条，
      `output/spec043/logs/web-unit-s5.log`），`build.js --check` 一致；面板三个包 `test` 722 过 / 0 败 / 3 忽略（`dash-test.log`）；
      `check -p deploy-dash --features gui` 过，只有原有的 `LOCAL_EXCLUDED` 未使用告警（`gui-check.log`）。
      补丁 `output/spec043/patches/panel.patch`。桌面版任务页仍按 `backend_up` 写「后端没在跑」，没动。

## P5：进度（US4）

- [x] T501 `src/data_interface/cata_closure.rs`：`dependency_index` 那一声提到读库之前。
      2026-11-20：`build_for_project_on` 里清单快照与 `dependency_index` 那一声挪到 `load_dbnum_files_from_watermark_on` 之前。
- [x] T502 `src/data_interface/persist_writer.rs` 的 `WriteJob` 加段标记、lane 分段计写成笔数；`src/versioned_db/baseline_ingest.rs`
      `persist_dependency_closure` 设总笔数；`src/data_interface/ingest_progress.rs` 加 `dependency_total` / `dependency_done` 并抄进任务行。
      2026-11-20：`WriteJob.segment`（`WriteSegment`，默认元素段），写成一笔目录依赖另记 `Lane::written_dependency`，`units` 那个数不动；
      总笔数 = 各目录库的依赖事务 + 它那一行状态，只有认领到数据段的那条流标段、定总数（父层补缺那条不计，一笔都不用写时不定）；
      任务行新格 `dependency_write_progress`（`{ done, total, unit: "transactions" }`，总数定下前不写、只增不减、封顶在总数），
      队列快照在跑的行带上这一格。名字避开了已有的 `set_dependency_progress`（闭包解析那组 `dependency_refnos_*` 格子）。
- [x] T503 面板显示「目录依赖 a / b 笔」（同 T403 的文件；待定事项 4 选 (a) 时）。
      2026-11-20：协议 `RowProgress.dependency_done` / `dependency_total`（可缺省）；桌面版解析、代理与远程两处映射，任务行写
      「解析保存 100% · 目录依赖 3 / 1,068 笔 · 模型 44%」；网页「正在跑」卡片在解析保存与生成模型之间多一条，有总数才画，
      概览卡片两根小条不变；两份模拟数据加一段目录依赖；`PROTOCOL.md`、`DASHBOARD-DESIGN.md` 各补一句。
- [x] T504 [P] 测试：分段计数只算写成的（`persist_writer.rs`、`ingest_progress.rs`）；步骤名先于读库（源码顺序钉）。
      2026-11-20：后端新加 5 个、改 1 个——源码顺序钉（`cata_closure`）、lane 只计写成的依赖笔数（`persist_writer`）、抄进任务行
      （总数前不写、不倒退、封顶、数据格不动；`ingest_progress`）、只有认领到的流标段与总数口径（`baseline_ingest`）、任务行这一格的 JSON
      （`task_registry`）、队列快照的格子（`batch_scheduler` 原有测试加一格）。相关七个模块 146 个过（`.agent-tmp/spec043-p5/test-green-2.log`）；
      五处退回旧写法跑一次，正好这 5 个红（`test-red.log`，141 过 / 5 红），改回后文件与绿的那次逐字节相同。
- [x] T505 `cargo check`、测试；补丁 p5；问用户后提交。
      2026-11-20：网页单测 946 条全过（新加 7 条，`.agent-tmp/spec043-p5/web-unit.log`），`build.js --check` 一致；
      面板三个包 `test` 719 过 / 0 败 / 3 忽略（`dash-test.log`）；`check -p deploy-dash --features gui` 过，只有原有的
      `LOCAL_EXCLUDED` 未使用告警（`gui-check.log`）；后端 `cargo check --lib` 过、没有新告警（`check.log`）；
      补丁 `output/spec043/patches/p5.patch`，用户同意后提交。
- [x] T506 任务行模型分母：初始化的模型半边断库停下后，收尾段「本窗工作单 0 根」不再把分母改成完成数（P6 实测新发现：
      043e 在模型 2,096 / 6,772 时停库，任务行变成 2,112 / 2,112，面板显示模型 100%；证据 §6.3）。
      2026-11-20 下午：`task_registry.rs` `set_unit_totals` 传 0 且行上已有分母时不动它（总数出现后不变，FR-062），传非 0 照旧
      （初始化成功后按逐根回执对齐那句不受影响）。测试新加 1 个；`task_registry`、`ingest_progress`、`batch_worker`、
      `batch_scheduler` 四个模块 151 个过（`output/spec043/logs/pit3-test.log`）。补丁 `output/spec043/patches/t506.patch`。
      隔离重测见 T605（043t、043p 用含它的 s043c）。

## P6：端到端、文档、提交

- [x] T601 编译（`output\ops\with-build-lock.ps1 -Jobs 2`），起隔离栈（端口 18209 / 18222 / 18650 – 18653）。
      后端与面板都从 0dea6fc57 编出（工作区另有别人未提交的改动）：后端
      `output\spec041\env\stack\bin\aios-database.s043.exe`，面板 `output\spec043\bin\deploy-dash-agent.s043.exe`；
      改动前对照用同目录里 041 的 `aios-database.p6b.exe`（早于 043 P1 `f0116d08c`）。每轮干净起栈、跑完停栈归档并删数据（`output\spec043\run-p6.ps1`），没碰 8600 / 8023。
- [x] T602 SC-001 – SC-004：三处停库各三轮（`output\spec041\measure-p4.ps1` 的停库参数；脚本复制到 `output\spec043\` 再改）。
      第 1 轮（043c 数据三成 / 043d 数据 95% / 043e 模型三成）：三处都判了断开（停库后 4 – 7 秒探活第一次没回），
      **没有一轮在 2 分钟内失败**。数据两处：写入 lane 停下、初始化走不清库的出口（停库后 16 – 18 秒），
      然后卡在批次收尾的 `commit_task_end_on`（`batch_worker.rs` 2337 – 2420 行，不认库连接，T302 包不到；
      `output/spec043/coordination.md` 第五处）。模型三成：模型生成不认库连接、停不下来，停库后 91 秒
      靠数据半边解析出第一块撞上关掉的管子才进出口（解析若已结束就会一直等），再卡收尾；要 T302 的外壳再加第五处。SC-004 的文字后端日志与错误链里有（含停在哪一笔），任务行与失败账因为
      没收尾都没有。第 2、3 轮等第五处与 T302 落地后再跑。证据 §6.3。
      后面 043f / 043g / 043h / 043m 也都是数据三成停库、停库 120 秒后起库：同样卡在收尾，起库那一刻才失败
      （停库后 139 / 138 / 137 / 136 秒）。
      T308 后（s5，`output/spec043/s5.rounds.txt`，证据 §6.7）：数据三成 043n / 043q / 043u / 043t / 043v（s6）停库后
      18.0 / 15.9 / 16.0 / 20.0 / 13.9 秒 failed，数据 95% 043o / 043r 18.0 / 15.7 秒，起库后仍 failed、标记留 `writing`；SC-001、SC-002 过。SC-004 数据两处过：
      库还断着时回执、失败账、后端日志都带「库连接已断」与哪条 lane、哪一笔。模型三成 043p（s043c）停库后 94.8 秒
      failed、收尾不再卡，但靠数据半边撞上断开，生成仍不认库连接——SC-003 与 SC-004 的模型那一处等 T302。
      T302 后（s7，证据 §6.10）：模型三成 043y / 043zb / 043zc 停库后 20.0 / 22.0 / 21.9 秒 failed，SC-003 过；
      数据三成 043z 18.0 秒、数据 95% 043za 15.8 秒，回执仍带 lane 的账。三处各三轮跑齐，SC-001 – SC-003 过。
      SC-004 模型那一处只算一半：三处都看得见「库连接已断」，但模型阶段回执的步骤只到「整库初始化」（内层被丢下，
      lane 的账跟着丢了）。要细到哪一步，外壳得能读到内层的阶段与进度，待定。
      外壳丢下内层时读任务行写停在哪一步与进度之后（s10，`output/spec043/s10.rounds.txt`，证据 §6.11）：模型三成 043zk
      停库后 22.0 秒 failed，回执、失败账、后端日志都是「……dbnum=7997 整库初始化，停在「解析保存与模型生成」
      （数据 0 / 170085 条，模型 2240 / 6772 根）」，与任务行最后一次读数一致；数据三成 043zl 17.9 秒，回执仍是
      内层原话、带 lane 的账。SC-004 过（新回执只实测了一轮；模型三成此前三轮都走同一条丢下的路）。
- [x] T603 SC-005、SC-006：两库排队、停库、起库；`/health` 按时读数。
      043f（开面板）：排着的 7334 断开期间留在队里、不进失败账，队列行 `waiting_on_link` 先 `down` 后 `settling`，
      落定后 0.9 秒出队做完；043g / 043h 的人工重执行也都等到落定才出队。没过的：断着时 worker 被卡在收尾的
      7997 占着，「断着不派」这道门没单独试到（T308 后重测）；面板在库断着时整页「后端没在跑」，看不到
      「等库连接」（`output/spec043/coordination.md` 第六处）。SC-006 不过：`/health` 还没有 `sul_db.link`、断着时
      顶层仍是 `ok`（T103）；后端探活本身在库开始监听后 0.14 秒就报恢复。证据 §6.4。
      T308、第六处后（043t，s043c，开面板，证据 §6.7）：7997 失败后 worker 空着，7334 断开与落定期间留在队里约 4 分钟、
      不进失败账（「派发门关着 … 不记失败」），落定后 0.6 秒出队做完；面板断着时照常有队列与「等库连接」
      「后端连不上数据库」，起库后「落定后开工」（`output/spec043/shots/043t/`）。SC-005 过。SC-006 仍等 T103（断着时
      `/health` 2.0 – 4.2 秒、顶层 `ok`）。面板页头「近 24 小时失败」把一次失败数成两次，是 043 以前就有的（证据 §6.6 第 4 条），
      已修（`cdbeb5fda`）。T103（791430999）后 043x 重测 SC-006 过：停库后顶层即 `degraded`、16 秒 `link.state=down`，
      库回来后 1 秒内 `up`（证据 §6.9）。
- [x] T604 SC-007、SC-010：不停库三轮、与改动前交替重计。
      新版 043a / 043i / 043k 与改动前 p6b 043b / 043j / 043l 交替（043a、043b 开面板），每轮全做完、对账全等。
      SC-007：新版三轮后端日志没有一条「库连接已断」（043i、043k 开跑时同机 4 个 rustc / cargo）；停库七轮在停库前
      也没有，每轮恰一条、探活都在停库后 1 – 7 秒开始没回。新版三轮外部探活旁证全回，中位 28.4 – 39.6 ms、最大
      137.1 ms；后端探活自己的耗时分布见 T004（证据 §3.1）。SC-010：中位数整轮 282.0 / 272.5 s（+3.5%）、
      7997 一批 213.5 / 213.9 s（−0.2%），在 5% 内，比同版三轮之间的差（23 / 37 s）小得多。同版三轮逐表相同，
      两版之间只差 `room_relate` 2 行（043 没碰房间计算）。证据 §6.2。
- [ ] T605 SC-008：停库失败 → 起库 → 人工执行；另一轮重启后端；各表行数对照干净跑。
      人工执行这条路过：043g / 043h 起库后人工执行，等落定后整库重来（先清未提交残留，043g 是 PE=54000），
      270 / 239 秒成功，对账全等、`in_sync`，287 张表与干净跑 043a 逐表相同。重启后端这条路不过（043m）：
      起库那一刻卡着的收尾一笔写成，写入标记被收成 `finished`，重启后启动回退 `rollbacks=0`、队里没有 7997；
      改法是 `output/spec043/coordination.md` 第五处的写入标记例外（T308），落地后重测。043m 重启后人工执行照样追平
      （385 秒，数据表逐表相同），但带出两处 043 范围外的问题：架构版本记录没写上（`/health` 要求升级）、
      启动 `cal-equip` 拿残留算了设备派生量（`cal_equi` 21 / `geom_error` 14 / `trans` +22），见 `coordination.md`
      第七、八处。证据 §6.4、§6.6。
      T308 后重启后端两轮（043u 用 s043b、043v 用 s043c，证据 §6.7）：失败后标记留 `writing`，新进程启动回退自己
      排了整库重建（`rollbacks=3`），不用人工执行；043v 重建 266.6 秒做完（清库 53.6 秒 + 初始化 212.8 秒），对账全等、
      `in_sync`，286 张表与 043a 逐表相同，差的 4 张就是第八处那几张（`cal_equi` 21 / `geom_error` 14 / 空的
      `nearest_relate` / `trans` +22），整库清空没清。043 这边两条路都过，逐表一致等第八处修好再数一次。第七处
      043u 复现、043v 没出现（那轮版本启动时就写上了）。另带出第九处：清库期间人工执行要等清完才回
      （043u 93.8 秒、043v 42.0 秒）。
      T302 后人工执行这条路再过一轮（043zc，证据 §6.10）：外壳丢下内层后标记仍是 `writing`，起库后人工执行
      等到落定才开工，整库重来做完，对账全等、`in_sync`，287 张表与 043a 逐表相同。
- [x] T606 SC-009：任务行与面板截图。
      043a：解析一完步骤就换成 `dependency_closure`（数据才写了 72,124 条），任务行与队列快照上
      `dependency_write_progress` 先 0 / 69 再到 69 / 69；面板「目录依赖 a / b 笔」从 0 / 69 走到 69 / 69
      （`output/spec043/shots/043a/`）。改动前 p6b（043b）任务行没有这一栏。证据 §6.2。
- [x] T607 文档：`docs/specs/web-service-api.md` §4.1 与队列一节；ADR-104 定稿；`specs/041-node-generate-data-ingest/tasks.md` F001 勾掉并指向 043。
      2026-11-20：接口文档 §4.1（`4fe7949f6`）与队列一节（`0cb3cd2a2`）已提交。同晚 ADR-104 定稿：状态改「已接受」，
      T308 的例外写进决定 3，「沿用」加 ADR-072，文末加「实施记录」（各决定落在哪、提交、实测、还开着的四项）；
      041 F001 勾上，写明 043 怎么接的五条建议。
- [x] T608 证据 `docs/evidence/2026-11-2x-spec043-db-link-loss.md` 收齐；补丁 p6；逐条报结果，问用户提不提交、要不要出包。
      P6 实测并进 `docs/evidence/2026-11-20-spec043-db-link-loss.md`（§0 第 7 条、§6，逐条结果 §6.5），本文件与 ADR-104
      状态行已提交（`206a19c15`）。T308、第六处、T506 后的重测（s5、s6 共 8 轮）并进同一份证据（§0 第 8 条、§6.7，
      §6.5 已按它改）。补丁在 `output\spec043\patches\`：`t308.patch`（批次收尾认断库）、`t506.patch`（模型进度分母）、
      `panel.patch`（面板断库时照常取队列、步骤名）、`s5-docs.patch`（本文件与 ADR-104 状态行），用户答复后依次提交为
      `e40f3035b`、`bd8d43a01`、`f154e1268`、`f4f61ca80`。随后修了面板两处 043 以前就有的毛病：页头「近 24 小时失败」
      一次算两次（`cdbeb5fda`），网页「最近一次失败」取成最早那条（`d86f871b0`）。都没推送；出包按 P6 时的答复
      不出、不升版本号。
      2026-11-21：收齐。证据 §0 开头加现状一行，§6.11（丢下时写停在哪一步）、§6.12（SC-011 退回旧写法就红）记上；
      逐条（§6.5）：SC-001 – SC-011 都过，只有 SC-008 重启后端那条整库重建后逐表比干净跑差 4 张，等 §6.6 第 2 条
      （协调单第八处，043 范围外，T605 因此还开着）。ADR-104 验证段补上回归测试的红测。P6 之后的改动都按块在本地
      提交了，不另出 p6 补丁；043 碰过的文件里剩下的未提交改动都是别人的。都没推送，不出包、不升版本号。
- [ ] T609 把 T602 / T605 的停库那一轮固化成可复跑的回放用例（`docs/plans/2026-11-20-increment-test-review.md` 建议 5）。`tests/increment_replay` 现有的故障开关只有 `fail_roots`、`AIOS_TEST_FAIL_DATA_ENDS` 和 `kill_on_log`（杀的是服务，不是库），要加一个「日志出现某句时停掉本次运行的 surreal、隔 N 秒再起」的步骤开关，再加一条断库链：判任务在期限内失败、没清库、起库后人工执行能追平；在 `tests/fixtures/increment_cases.json` 登记（承载 `replay:<用例名>`）。`tests/increment_replay/` 与登记表现在有别人未提交的改动，等那边落地、问过用户再动。
