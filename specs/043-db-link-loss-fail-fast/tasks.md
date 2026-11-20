# 043 库连接断了、入库任务两分钟内失败：任务

**Spec**: `spec.md`（Approved） · **Plan**: `plan.md`（Approved） · **Status**: P0 完成、G0 已定（2026-11-20；T004 与 A6 小实验留到 G1 之前），P1 已提交（f0116d08c；T103、T105、T106 等 `handlers.rs` 协调），P2 已提交（5f5ab7b78；T301、T306 随 P2 提前做了；
落盘形态下探活从此真的会起来，发布前先做 T004），P3 不用协调的 T303 已提交（9d9d91487；T302、T304 等协调），P4 不用协调的部分已提交
（1c1104619；`manual_update.rs` 的回执那句与 `python/src/exec_api.rs` 的排空等协调），P5 做完（补丁 p5）  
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
- [ ] T003 [P] 核实客户端在断开与重连时怎么处理在途与排队的请求（规格 A6）：读 `Cargo.lock` 对应版本 surrealdb 的 WS 引擎源码；
      隔离环境小实验（停库 → 发一笔写、调用方放弃 → 起库 → 看那笔写有没有落）。结论进证据 §2。
      2026-11-20：源码部分完成，A6 属实（证据 §2）；小实验未做，与 T004 一起做。
- [ ] T004 [P] 探活实测：隔离环境 7997 完整入库三轮，每秒探一次（新脚本 `output/spec043/probe-under-load.ps1`），记耗时分布与同机负载
      （沿用 `t407-load.tsv` 那套）；定判定次数、间隔、落定时间。证据 §3。
- [x] T005 [P] 只读查 plant3d-web、plant-ui 两个仓库里读 `/health` 顶层 `status` 的地方。证据 §4。
      2026-11-20：两个都不读；另发现 `/health` 库断时顶层跟读面走（`f888e9dc2`），与待定事项 1 冲突，G0 重议。
- [x] T006 [P] 定位：派发器取下一行的地方（`src/data_interface/batch_worker.rs`）、队列快照的构造（`GET /api/v1/queue`）、常驻探活该在哪里起
      （后端连上库之后的那一处）、面板「增量任务」页渲染队列行与进度的地方（`tools/deploy-dash/deploy-dash/src/`）。证据 §1。
      2026-11-20：见证据 §1.2。
- [x] T007 ADR-104 草稿（`docs/adr/ADR-104-*.md`：库连接状态、派发门、库连接已断时不清库就失败）。
- [x] G0 把 T002 – T007 的结果报给用户；与假设不符先改规格与计划。
      2026-11-20：顶层口径维持 (a)；落定 180 秒；整段包；探活懒启动。规格、计划已改。T004 与 A6 小实验在 G1 之前做。

## P1：库连接状态与健康信息（US3）

- [x] T101 新模块 `src/sul_db_link.rs`：`probe_once`、状态与判定纯函数、常驻任务、`LinkHandle`（含 `manual()`）、`until_down`、
      `until_settled`、状态变化日志与断连账本；在声明 `surreal_retry` 的同一处声明模块。
      2026-11-20：已写。`/health` 要的 `sul_db.link` 一格由 `LinkHandle::health_view()` 给出，T103 接线时直接调；
      断开时入账的文字是「常驻探活 transport failed: …」，与 `/health` 现场探活那句同一个标记。
- [x] T102 起常驻任务：第一次取进程那一份状态时懒启动（`OnceLock`），落盘形态才起；不动 `src/lib.rs`（有别人未提交的改动）。
      2026-11-20：`LinkHandle::process()` 里懒启动。`src/lib.rs` 只多了 T101 声明模块那一行，补丁取 HEAD 版本加这一行、
      别人的改动不进提交。还没有调用方，P2–P4 接上之前探活不会真的起来。
- [ ] T103 `src/web_service/handlers.rs`：现场探活改调 `probe_once`；`sul_db.link`；库断时顶层 `degraded`（待定事项 1）。
- [x] T104 [P] 测试（`src/sul_db_link.rs`）：连续 N 次才判断开、一次回来就恢复、落定时间从最后一次恢复算、`unknown` 不算连着、mem 形态不探。
      2026-11-20：14 个，另加「落定不短于写入 lane 单笔事务期限上限」、`mem://` 上真探一次、`health_view` 的形状；
      构建锁下 `cargo test --lib -- sul_db_link` 14 过（09:53，日志 `.agent-tmp/spec043-p1/test-lib.log`）。
- [ ] T105 [P] 测试（`src/web_service/handlers.rs`）：顶层口径（抽成纯函数或源码钉）；`link` 一格的形状。
- [ ] T106 `cargo check`、相关 `cargo test`；隔离环境停库 / 起库各一次看 `/health`；补丁 `output/spec043/patches/p1.patch`；问用户后提交。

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
- [ ] T302 整段包 `on_link`（G0 定，取代逐处包）：`src/data_interface/manual_update.rs` `initialize_dbnum_baseline_in` 改成外壳 + 内层，
      外壳只做 `on_link(link, "整库初始化", 内层(…))`。该文件有别人未提交的改动，动之前先协调。
- [x] T303 `src/data_interface/dbnum_initialize.rs`：裁决认 `LinkLost` → 不清库、error 日志、`bail!`（写明写入标记仍是 writing、停在哪一步）；
      `wipe_and_bail` 遇到 `LinkLost` 不清库。`src/versioned_db/baseline_ingest.rs` `ingest_file` 的失败出口同样处理。
      2026-11-20：初始化的两条裁决路都走 `wipe_and_bail`，它先问 `baseline_ingest::link_lost_at_failure`：lane 的账里记着断开，
      或探活此刻判断开（还没探到过的不算），就走 `stop_without_wipe`——不清库，error 日志一行，错误链里带着 `LinkLost`，
      文字写明写入标记仍是 writing、库恢复后整库重来。「停在哪一步」由 `LinkLost` 的文字说（哪条 lane 的哪一笔没写完，
      或「失败出口」），任务行上本来就有当前步骤，不另取。半边失败那条路把两条 lane 的账一并带进报错。
      `ingest_file` 同样处理，两处共用这两个函数。清库途中才断开的这里接不住，靠 T302 的外壳。
- [ ] T304 `src/data_interface/batch_worker.rs`：失败回执与失败账 `reason` 带上那句「库连接已断」（多半已是原样透传，T002 确认后只补缺的）；
      批次失败后的收尾若读写库，一并包上。
      2026-11-20 走查：任务行与失败落盘已有「库连接已断」；`/health` 失败账的原因取告警最后一条、没告警是「数据批次未完整收口」。
      最小改法是初始化因断库失败时把同一句也推进告警，改在 `manual_update.rs`（`batch_worker.rs` 不用动），随 T302 协调。
      用户定（11-20）：这**不算**规格里要先问的「动失败账口径」——停跑规则、计数、解除办法都不变，只是这一种失败把原因说对。
- [ ] T305 [P] 测试：失败出口在 `LinkLost` 时不调清库、直接 `Err`（`dbnum_initialize.rs`）；源码钉：`initialize_dbnum_baseline_in`
      外壳的函数体是 `on_link(`。
      2026-11-20：失败出口这一半做了：`dbnum_initialize` 里 mem 库实测一个（断开时一行不清、错误认得出断库；连着时照旧清），
      `baseline_ingest` 里失败出口的判断、报错文字各一个，外加 `ingest_file` 先问库连接再清库的源码钉；
      拿掉检查跑一次都红（`.agent-tmp/spec043-p3/test-red.log`）。外壳是 `on_link(` 的源码钉随 T302。
- [x] T306 [P] 测试（`src/sul_db_link.rs`）：`on_link` 在断开信号下立刻返回 `LinkLost`、连着时原样返回；`is_link_lost` 认得包了几层上下文的错误。
      2026-11-20：随 P2 做了，5 个；另钉住单测里进程那一份恒为连着、不起探活。
- [ ] T307 `cargo check`、测试；隔离环境数据三成处停库一轮先看一眼；补丁 p3；问用户后提交。
      2026-11-20：不用协调的部分先出补丁 p3a（`output/spec043/patches/p3a.patch`）：相关五个模块 100 个测试过
      （`.agent-tmp/spec043-p3/test-green.log`），`cargo check --lib` 过。隔离环境停库一轮等 T302 做完再一起看。

## P4：派发门（US2）

- [x] T401 派发处（`src/data_interface/batch_scheduler.rs` `BatchScheduler::freeze_next`，由 `batch_worker.rs` `drain_queue_until_empty` 调；证据 §1.2）：先判暂停，再判库连接；不是「连着并已落定」不取下一行；等 `until_settled` 或原有唤醒源。
      2026-11-20：门落在 `next_dispatch`（取行之前，`freeze_next*` 只在它里面被调）：先读暂停，再 `dispatch_gate(暂停, 有放行的行, 库连接在等什么)`。
      暂停且没有放行的行照旧按暂停走；否则库连接不是「连着并已落定」就回 `Idle`，行留在队里、不进失败账；门关上、打开各记一行日志。
      叫醒：`wait_for_work` 在库连接没落定时同时等 `until_settled`，落定当刻叫醒 worker（不加常驻任务，`batch_worker.rs` 不动）。
      一次性排空（命令行探针、`python/src/exec_api.rs`）在进程刚起时会碰上「没探到」，排空前先 `wait_for_link`：探针已改（等 30 秒），
      `exec_api.rs` 记进协调单第四节。
- [ ] T402 队列快照行加 `waiting_on_link`（构造处按 T006）；入队回执在库不是 `up` 时加一句（`src/data_interface/manual_update.rs` 执行入口、
      `src/data_interface/node_generate_ingest.rs`）。
      2026-11-20：队列行 `waiting_on_link`（`{ reason: unknown / down / settling, since?, until? }`；在跑、挂起、被暂停挡着的行不写）
      与节点确认回执那句（「库连接已断（自 HH:MM:SS），恢复后开工」等，文字出自 `LinkWait`）做了；`manual_update.rs` 执行入口那句等协调。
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

## P6：端到端、文档、提交

- [ ] T601 编译（`output\ops\with-build-lock.ps1 -Jobs 2`），起隔离栈（端口 18209 / 18222 / 18650 – 18653）。
- [ ] T602 SC-001 – SC-004：三处停库各三轮（`output\spec041\measure-p4.ps1` 的停库参数；脚本复制到 `output\spec043\` 再改）。
- [ ] T603 SC-005、SC-006：两库排队、停库、起库；`/health` 按时读数。
- [ ] T604 SC-007、SC-010：不停库三轮、与改动前交替重计。
- [ ] T605 SC-008：停库失败 → 起库 → 人工执行；另一轮重启后端；各表行数对照干净跑。
- [ ] T606 SC-009：任务行与面板截图。
- [ ] T607 文档：`docs/specs/web-service-api.md` §4.1 与队列一节；ADR-104 定稿；`specs/041-node-generate-data-ingest/tasks.md` F001 勾掉并指向 043。
- [ ] T608 证据 `docs/evidence/2026-11-2x-spec043-db-link-loss.md` 收齐；补丁 p6；逐条报结果，问用户提不提交、要不要出包。
- [ ] T609 把 T602 / T605 的停库那一轮固化成可复跑的回放用例（`docs/plans/2026-11-20-increment-test-review.md` 建议 5）。`tests/increment_replay` 现有的故障开关只有 `fail_roots`、`AIOS_TEST_FAIL_DATA_ENDS` 和 `kill_on_log`（杀的是服务，不是库），要加一个「日志出现某句时停掉本次运行的 surreal、隔 N 秒再起」的步骤开关，再加一条断库链：判任务在期限内失败、没清库、起库后人工执行能追平；在 `tests/fixtures/increment_cases.json` 登记（承载 `replay:<用例名>`）。`tests/increment_replay/` 与登记表现在有别人未提交的改动，等那边落地、问过用户再动。
