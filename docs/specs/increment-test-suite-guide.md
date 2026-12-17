# 模型增量更新 · 自动化测试套件导览

> 2026-12-17 核对了 96 条登记项。其中 93 条已有测试，2 条依赖 Paragon 语料（INC-C07、E04），1 条已决定关闭（INC-B07）。按最高验证层级互斥统计，CI 覆盖 76 条，本机影子工程覆盖 15 条，本机真实数据和手工证据各覆盖 1 条。用 `python scripts/increment_cases_report.py --summary` 复核。
> 权威数据源：`tests/fixtures/increment_cases.json`（登记表本体）、`tests/increment_replay/cases/*.json`（L2 用例）、`tests/fixtures/increment_budget_baseline.json`（预算基线）。
> 分层与裁判的原始定义：`docs/plans/2026-10-25-incremental-update-automated-test-suite-plan.md`；收口规格：`docs/plans/2026-11-16-increment-test-completion-spec.md`。

## 1. 怎么跑

### 1.1 一条命令（本机全套）

```powershell
scripts\nightly-local.ps1          # lib + registry + pml 契约 + 全量 L2 回放（需影子根）
```

### 1.2 分层跑法

| 层 | 命令 | 前置 | 门禁 |
|---|---|---|---|
| L0 数据库单测 | `cargo test --locked -p aios-database --lib -- --test-threads=1` | 默认特性 | Windows CI 另按 `project_hd` 和 `project_hh` 分别运行 |
| L0 增量队列 | `cargo test --locked -p aios-increment --lib --test formal_control_plane_bmc --test stress_control_plane` | 无 | Windows CI 验证单测、有界状态检查与并发压力 |
| L0 登记表 | `cargo test --locked -p aios-database --test increment_cases_registry` | 无 | 核对登记项、承载函数和用例清单 |
| L0 PML 契约 | `cargo test --locked --manifest-path pml_increment_contract/Cargo.toml` | 无 | 核对跨清单约束 |
| L1 离线夹具 | `cargo test --locked -p aios-database --test pipe26229_increment --test equi_increment --test hvac_bran_increment --test ctray_increment --test model_impact --test increment_edge_cases --test increment_c3_and_room_e2e` | 仓内夹具 | Windows CI 还会运行会话对、原生句柄、合并窗和读视图测试 |
| L2 回放（CI 保编译/自测） | `cargo test --locked -p aios-database --test increment_replay -- --test-threads=1` | 无 | 检查夹具清单与声明一一对应、未知键、基线引用、早退步骤、文件恢复和删除前子树查询。真实回放单列为 `ignored`。 |
| L2 回放（推荐整档入口） | `pwsh -NoProfile -File scripts/replay/Run-L2Replay.ps1` | 本机 `D:\AVEVA\Projects\E3D3.1` + 仓根 `DbOption.toml` | 自动独立 `CARGO_TARGET_DIR`、自动预构建 `aios-server` 与 `aios-probes`、造影子根并逐项反假绿判据 |
| L2 单案直跑 | `pwsh -NoProfile -File scripts/replay/Run-L2Replay.ps1 -Case <name>` | 同上 | 开发用（亦兼容 `cargo test -p aios-database --test increment_replay replay_<case> -- --include-ignored --exact`；缺前置显式 `panic!`） |
| 预算门 | `python scripts/increment_budget.py collect <run_dir> --check` | 跑过 L2 的运行目录 | 用例 JSON 里 `budget_gate:true` 的链自动挂 |
| L3 真 E3D | `cargo run -p aios-probes --bin l3_suite -- <scene-id>`；`scripts/e3d/increment_suite/Run-PortableIncrement.ps1 -Target <name>`（含 Stage B `verify_portable_backend.py`） | E3D 3.1 TTY + 隔离工程副本（旧 AMS 写脚本强制 `Assert-IsolatedProjectDir` 拦截正式原件） | 报告轨（本机/发版前），不挡门 |
| L4 语料 | —（Paragon 目录语料） | 外部语料 | 「有能力再跑，缺席如实未验」 |

### 1.3 影子工程根（L2 唯一外部前置）

```powershell
# 一次性：把真工程做成「别的项目 junction、ams000 硬链接、被回放库留空」的影子根（自动从 cases/*.json 推导全部 -Replayed）
scripts\replay\New-ShadowProjectRoot.ps1 -Source <真工程根> -Target <影子根>
$env:AIOS_REPLAY_PROJECT_ROOT = '<影子根>'   # 之后回放测试自动用它
```

回放会在 init 前通过 `ShadowFileRestoreGuard` 原子重命名备份各受测与 companion 硬链接文件，再由 `clear_for_replay_init` 拆掉硬链接就地写入，并于步末 `Drop`/panic 时自动恢复原硬链接（真工程文件只读、零风险；配合 `New-ShadowProjectRoot.ps1 -KeepReplayedLinked` 隔离多库回放，harness 单测钉在 `clearing_for_replay_init_detaches_the_link_without_touching_the_original` 与 `shadow_file_restore_guard_restores_hardlink_and_cleans_new_file_on_drop_and_panic`）。

## 2. 怎么架构的

### 2.1 分层与裁判

```
L0  lib 单测 + 登记表钉 + PML 契约 ──► 语义钉（纯函数/状态机/一致性）
L1  离线文件夹具（CI）           ──► 规划分桶/会话对/基线流/读透写透行级同源
L2  回放 harness（本机）         ──► 运行期：监听器→队列→worker→水位→任务表→HTTP 面
L3  真 E3D（隔离副本）           ──► 报告轨：真实编辑宏回执
L4  语料/能力门                  ──► 有则跑、无如实未验
```

五条裁判（oracle）：

| 裁判 | 判什么 | 用在 |
|---|---|---|
| O1 两端全量 | 增量 S→T 产物与 full@T 逐项吻合（noun/体积/AABB/三角数/矩阵） | L1′/L2 几何唯一裁判 |
| O2 库上行对拍 | 增量后库上行 == 同数据 `model/rebuild` 后的行（inst_relate/aabb/trans/room_relate 逐边） | L2/L3 |
| O3 回执与水位 | kind/transform_fallback_reason/geometry_diff/rooms_before/after；三水位 in_sync；supersede 账；/health 格 | L2/L3 |
| O4 RVM 真值 | 几何算法改动时才跑 | 专项 |
| O5 预算 | 逐段耗时对基线 ±50% 或绝对上限 | I 组性能 |

### 2.2 L2 回放 harness（`tests/increment_replay/`）

`main.rs` 中的 `replay_cases!` 将每份 `cases/*.json` 展开为独立的 `#[test] #[ignore]` 函数。每次回放启动独立进程，使用生产监听器、调度器、worker、水位和任务表。无需启动 E3D。
- 默认 `cargo test --locked -p aios-database --test increment_replay` 只运行离线自测。真实回放需配置影子工程并显式选择 `--ignored`。不同回放会改写相同的影子库文件，在同一影子工程下须用 `--test-threads=1` 串行执行。
- 回放拉起的 SurrealDB 与项目启动脚本一致，默认将 `SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE` 设为 `0`，保留调用者显式设置的非空值。性能预算读取原增量服务日志，在几何和空库对拍完成后判定。
- 本机带 `--include-ignored` 实跑时，若缺少 `AIOS_REPLAY_PROJECT_ROOT` 或仓根 `DbOption.toml`，立即显式 `panic!` 暴露前置缺失。

```
cases/<name>.json（声明式：dbnum、fixture_dir、init.to、steps[]）
        │
        ▼
main.rs::run_case
  ① 随机回环端口起一次性 bin/surreal.exe（rocksdb 落在运行目录）
  ② 从仓根 DbOption.toml 派生用例配置：project_path→影子根、
    watch_dbnums=用例库、v_ip/v_port→那台 surreal、随机 HTTP 端口
  ③ AIOS_STORE_MODE=rocksdb + AIOS_DATA_FACE=ingest 起 aios-database.exe
  ④ init → 等水位到 init.to（模型库要三水位齐等；meta 库 /dbnums 缺席时
     直查 dbnum_watermark 兜底）
  ⑤ 每步：db_session_fixture replay-step 把下一段会话字节就地写进影子根文件
     → 监听器自己发现 → 等水位追平 → 按 Step 字段断言（O2/O3）
  ⑥ 收尾原语：rebuild 对拍（O1/O2）、probe_execute、fresh-init 房表对拍、
     budget_gate（杀服务后采 stdout 日志对基线）
```

夹具链（`tests/fixtures/sessions/<chain>/`）：`manifest.json`（台账 sesno 列表 + 每会话 SHA256 + 探针 refno）+ `db<num>-sesno<a>-<b>.zip`（整文件快照/补丁）+ `rvm-truth`（几何真值，可选）。由 `cargo run --bin db_session_fixture -- pack` 从真库文件录制；`replay-init`/`replay-step` 负责回放侧写入与回读校验。

### 2.3 步原语（Step 断言面，按用途分组）

| 组 | 字段 | 语义 |
|---|---|---|
| 步进 | `to` / `timeout_secs` / `no_wait` / `half` / `rollback` | 推到哪个会话、等不等水位、文件半边/回退写入 |
| 并发和重启 | `race` / `restart` / `restart_model_stage` / `push_while_down` / `kill_on_log` | 并发保存、切换模型开关、停机期间写文件，或在指定日志出现时中断写入并验证重初始化 |
| 重建合并 | `merge_rebuild` | 暂停派发，按 `model_first` 或 `data_first` 的顺序合并请求，核对任务号与模型起点后再恢复派发 |
| 前置状态 | `seed` / `seed_model_sesno_while_down` | 在隔离库中预置落款或水位。后者先停服务并确认写入标记为 `finished`，再修改已追平的水位行 |
| 失败注入 | `fail_roots` / `clear_fail_injection` / `expect_failed_roots` / `expect_batch_parked` / `expect_batch_failure_cleared` | 对比失败根及次数，核对停跑和恢复。DESI 首次数据失败就停跑，META 连败三次才停跑 |
| 水位和任务 | `task_state` / `expect_intent` / `expect_reinit_trigger` / `expect_model_sesno_stay` / `expect_in_sync` | 查看终态、重建原因、模型是否停在指定水位，以及主库或 DESI 伙伴库是否追平 |
| 启动恢复 | `expect_model_generator` / `expect_startup_model_base` | `initial` 指初始化后的库级指纹。清除故障或恢复模型开关后，配合 `hold_primary` 与 `expect_in_sync` 等待启动收尾，核对新模型任务的起点和成功终态。起点 0 表示整库。三水位可能在生成器复核前就已相等 |
| 模型断言 | `unit_count` / `unit_kinds` / `generate_prime` / `generate_already_available` / `generate_budget_ms` | 核对单元数、动作类型、常驻状态和点查耗时 |
| 几何和房间 | `geometry_moved` / `aabb_shift` / `rooms_unchanged` / `rooms_changed` / `room_edges` / `rooms_equal_fresh_init` | 核对包围盒平移、房号和房间边，按需与同一会话的全新初始化逐表比较 |
| 持久记录 | `records_present` / `records_absent` / `stash_records` / `records_equal_to_step` / `records_translation` / `restart.cold_read_only` | 删除前保存子件，删除后直查残留。按根对比历史几何及预期平移。重启冷读时要求记录来自持久库 |
| 目录域 | `expect_catalogue_stamp_only` / `expect_catalogue_out_of_scope_behind` | stamp_only 空任务、域外落后点名 |
| 账本 | `history_root` / `plan_totals` / `warnings_contain` / `log_must_contain` / `log_must_not_contain` | 任务历史字段、计划 totals、任务 warnings、stdout 词钉 |
| 多库 | `companions` / `companion_to` / `hold_primary` | 伙伴库同进程、伙伴水位、主库按住不动 |
| 用例级 | `probe_execute` / `expect_unselected_non_empty` / `rebuild_edges_equal` / `rebuild_records_equal` / `budget_gate` / `seed` | 人工执行面、未选库集、链尾整库重建对拍、预算门 |

### 2.4 预算门（`scripts/increment_budget.py` + `tests/fixtures/increment_budget_baseline.json`）

回放跑完（服务退出后）从 `stdout*.log` + `logs/task-history-*.jsonl` + `steps.jsonl` 采样本，对基线判定：required 指标无样本判 FAIL、中位数 > 基线×1.5 判 FAIL、最大 > limit 判 FAIL、中位数 < 基线×0.5 打 WARN（「可能没干活」）、`gate:false` 只记不判；`case_overrides` 只许 `required`/`note` 两键（降闸须改基线留评审痕）。

| 指标 | 采自 | 门禁 | 钉的登记项 |
|---|---|---|---|
| `plan_ms` | `IncrementPipeline 阶段耗时 plan=` | required，limit 1500，max_elements≤2 | INC-I02 |
| `window_batch_ms` | `[增量] 执行完毕 … 总耗时=`（succeeded 且起点>1） | required，limit 5000 | INC-I04 批次半边 |
| `sys_batch_ms` | 同上 × 任务史 `db_type ∈ Meta 名单` 分流 | 基线 620 / limit 2000；amssys-sys-batch required | INC-I03 |
| `room_snapshot_ms_per_root` | `[单元快照] 开工前/刷盘后` 房间ms÷根 | required，limit 200 | INC-I01 |
| `generate_cached_ms` | `http.model.generate` 未触根往返 | required=false，limit 250（debug） | INC-I05 |
| `generate_rebuild_ms` | 同上但有后台任务 | gate=false 只记 | — |
| `room_topology_ms` | `[ams-phase] phase=room_topology elapsed_ms` 非 cached | gate=false 只记 | INC-I02 分解 |
| `task_queue_ms` | 任务 `started_at − created_at` | gate=false 只记 | INC-I04 排队段 |
| `listener_ms` | 任务创建减夹具退出后的 `applied_at` | 只记，供历史比较 | INC-I04 旧口径 |
| `write_to_task_ms` | `created_at − written_at` | 只记 | INC-I04 写完到创建任务 |
| `write_to_finish_ms` | `finished_at − written_at` | 只记，含排队 | INC-I04 任务结束 |
| `write_to_sync_ms` | `result.model_caught_up_at − written_at` | 只记，含排队 | INC-I04 追平 |
| `write_to_sync_no_queue_ms` | 上一项减同一任务的 `started_at − created_at` | `--local-i04` 逐窗 ≤ 5000 ms | INC-I04 追平扣排队 |

**本地 5 秒验收**。在本地磁盘的影子工程设置 `$env:AIOS_REPLAY_CHECK_LOCAL_I04 = '1'` 后运行 L2。只有登记了 INC-I04 的移动、跨房间、两次删除用例加验。也可以用 `python scripts/increment_budget.py check <budget.json> --local-i04` 单查。普通预算检查继续适用于共享盘、显式关闭通知和旧夹具。监听配置见[自动发现库文件变化](web-service-api.md#自动发现库文件变化)。

夹具在同步写入返回、回读文件之前记录 `written_at`。按同库任务创建前最近一次写入配对，要求回读的头会话与成功增量窗的末会话一致。半写、回退、重复记录和上次任务的旧追平时间不能补足样本。合并窗从最后一次写完计时。旧夹具缺少此时间时只保留旧指标。对至多两个元素的窗口，严格检查要求每个任务都有唯一的追平样本。正常排队、故障注入的等待仍计入含排队指标。采集终点是服务记录的模型追平时刻，不含前端刷新。

定位慢窗时再看 `[窗口规划]` 中的 `root_cache_T`。它是 `roots_T` 的子项，含索引摘要、内存缓存、v2 副本序列化和入队。增量窗口不等待磁盘副本，单个写线程按顺序处理，最多另排一份。队列满或不可用时跳过这份副本，计入 `/health` 的 `root_set_cache.disk_queue_skipped`。初始化等待写入尝试完成。缓存未命中或校验不符时从源文件枚举，模型水位与生成器指纹不依赖缓存落盘。

## 3. 已覆盖的情况

### 3.1 L2 回放链（22 条独立用例）

先核对业务断言和要求的全新初始化对拍，再从增量进程的原始日志检查耗时。性能预算沿用 `tests/fixtures/increment_budget_baseline.json`。

| 用例 | 库 | 台账 | 登记项 | 演的是什么 |
|---|---|---|---|---|
| ams8000-equi-move-chain | 8000 | init→725，9 步 | B06 C03/04 D01/04 F02/03/04 G02 H01/04 I01/02/04/05 | 主力链：位移 transform、登录窗、回退→reinitialize、冷重启投影守恒、跨房位移、保存中途 race、任务历史/翻页/changes、预算门 |
| ams8000-equi-room-cross | 8000 | init→731，4 步 | G01/02 I01/02/04/05 | 跨房位移 R224→{R124,R144,R411,R413}→R224、732 与全新初始化逐表对拍，链尾整库 rebuild 后房间边逐边相等（RI-12） |
| ams8000-equi-rotate-chain | 8000 | init→735，2 步 | A06 C08 D01 G01 | 整根只转方位→kind=transform、转后与整库重建 records/边逐条相等、DBMDAT 尾窗零单元 |
| ams8000-room-structure-chain | 8000 | init→1923，6 步 | G03 | 1925 和 1933 核对几何变化，1941 和 1945 核对结构板退出和恢复房间面板身份，四次都将三张房间表与空库初始化逐行比较 |
| ams8000-equi-fail-inject | 8000 | init→725，3 步 | F05 H05 | 727 确认失败根与双水位分离，728 恢复后核对两根记录、世界坐标、包围盒、冷读及整库重建 |
| ams8000-model-stage-restart | 8000 | init→725，4 步 | — | 正常空窗推进，停模型时只提交数据，重启后无新保存补齐 726→727，再推 728 并冷读 |
| ams8000-interrupted-write | 8000 | init→725，1 步 | — | 冻结复核前终止服务，核对 writing、重初始化任务、finished 和几何 |
| ams8000-merged-rebuild | 8000 | init→725，2 步 | — | 按两种顺序合并重建和数据窗，核对同一任务号、起点 0 和未变更根 |
| ams8000-merged-rebuild-failure | 8000 | init→725，2 步 | — | 未移动根生成失败时保留旧指纹，清除故障后不再保存。等启动收尾，核对起点 0 的整库任务、恢复的指纹及两根几何 |
| ams8000-same-dbnum-queue-merge | 8000 | init→725，6 步 | — | 连续两轮快速保存，同库并窗后与起始几何对拍 |
| ams8000-stress-freeze-race-rollback-storm | 8000 | init→725，11 步 | — | 冻结时继续保存、回滚后突发保存，冷重启和重建对拍 |
| ams8000-stress-multi-db-concurrent-burst | 8000+7997+7741 | init→725，6 步 | — | 三库同时保存并限制数据事务大小 |
| ams8000-stress-room-structure-burst-merge | 8000 | init→1923，9 步 | — | 房间结构连续并窗，核对多次全新初始化和整库重建 |
| ams8000-equi-data-fail-park | 8000 | init→725，2 步 | H02 | 数据批失败一次即记败并停止自动重跑（park），新会话清账追平 |
| ams8000-two-db-park-isolation | 8000+7997 | init→725，3 步 | H03 | 主库 726 注败 park 期间伙伴库 443→444 照常追平（失败不连坐）；链尾 execute 勾 8000 → unselected=[7997] |
| ams8000-catalogue-stamp-only | 8000 | init→725，0 步 | E02 | 启动复核后注入旧目录版本。检查周期复核仅排空任务、版本前移，下一轮不再排队 |
| ams8000-catalogue-out-of-scope | 8000 | init→725，0 步 | E03 | 启动复核后预置监听范围外的旧版本。周期复核在健康接口标明该库，日志和队列保持不变 |
| ams7741-merge-window | 7741 | init→2，3 步 | T04 | 真 MERGE 链 {1,2,76..91}+seed 水位 75：数据/模型基锚滑到留存 2 折叠重报被并区间（18+2）、push_while_down 后启动窗降级落账 |
| ams7997-plan-chain | 7997 | init→443，4 步 | I02 | 6,772 个根的元数据窗口，核对零单元、规划统计和耗时预算 |
| db8000-two-delete | 8000 | init→24，2 步 | B01 I01/02/04/05 J01/02 | 删除前保存子树成员，删除后按旧成员核对模型行与房间边，再检查人工执行和目录状态 |
| amssys-sys-batch | 8191 SYST | init→1455，1 步 | I03 | 真 SYST 库 1455→1456 一窗一改 DBMDAT（R4 补齐 `unit_count=0` 与 `warnings_contain` 断言）：620/736ms ≤2000 入 sys_batch_ms 门；顺带钉住 meta 覆盖门早退 |
| t4-whole-library-retry-limit | 8000 | init→725，2 步 | GH-170 | seed 整库重试上限场景（hold_primary + 注入） |

### 3.2 登记表 96 条（按组，status 全量与守门拆账）

**守门位置拆账（2026-12-06，`python scripts/increment_cases_report.py --summary`）**：
- 总账：96 条 = `has` 93 / `partial` 0 / `todo` 0 / `corpus` 2 / `wontfix` 1（有承载占 97%；待落地段 `P2:11 P3:4 P5:2`）；
- `has` 按最高自动守门位置互斥拆账（93 条）：**CI 自动守门 76** / **本机影子根 15（无 CI 承载）** / **本机真数据 1（无 CI/影子根承载）** / **仅手工证据 1** / **未解析 0**；
- 可叠加命中：CI 76、影子根 30、真数据 1、手工/证据 10。
- **L1 离线边界契约集（`tests/increment_edge_cases.rs`）**：覆盖 CT-S4 删后同名重建、CT-A1/A2 元数据门与 DCHC=0 读属性/混合属性升级、CT-S3 同窗折抵与祖先删除下传、CT-A3 操作级刚体/BFORI/点容器与根级排除/幂等闸、CT-W3 仅戳扫库 30% 比例护栏净扣、CT-C4 非 DESI 路由/无几何入口门/队列隔离、CT-S6 成员增删与重排 `primaryList` 门控、C2/R2 XGEOMETRY 五态边界与带环反向引用级联、CT-S5 跨单元改挂双端归根与删除覆盖缺口审计。
- **L1 C3 落库回收与 CT-D8 房间增量离线端到端集（`tests/increment_c3_and_room_e2e.rs`，15 条全绿，零外部依赖）**：基于内嵌 `mem://` SurrealDB 覆盖 C3-1/2/3/5 落库投影回收与 CT-D8 房间增量。

**A 组·模型影响与窗口分桶（9）**

| ID | 层 | 覆盖点 |
|---|---|---|
| A01 | L1 | 管道 FTUB 位移/增减成员/删 BRAN/删 PIPE → 根与去向 |
| A02 | L1 | 设备子件增删改尺寸位移、整台复制/删除、跨设备改挂 |
| A03 | L1 | HVAC 风管件增删改移，容器不进根集 |
| A04 | L1 | 桥架 CWBRAN/CTRAY 初始导入窗口与阈值回退 |
| A05 | L0 | 模型影响三态：属性字典 totality、未知属性保守 regen |
| A06 | L0 | 只记账会话（DBMDAT/DBMETA/CACHID/SPAMAP）→ no_model 零单元 |
| A07 | L0 | 元数据门：NAME/DESC/PURP 改动不重算 |
| A08 | L1′ | 真窗口分桶与 advance 数守恒（含跨库一存） |
| A09 | L3 | 同值写回再 SAVEWORK → 0 重建（identical→无 delta） |

**B 组·窗口/基线/回退（7）**

| ID | 层 | 覆盖点 |
|---|---|---|
| B01 | L1 | 跨会话父子删除（issue-019）：净窗口 = 终态 |
| B02 | L1 | 历史可从终稿现切（SHA 相等）；会话对七类性质 |
| B03 | L1 | 基线流无幽灵无遗漏、分块不吞不重 |
| B04 | L1 | 读透/写透行级同源（含 pe.sesno） |
| B05 | L1′ | 增量 = 两端全量（8 个钉死窗口） |
| B06 | L0/L2 | 会话回退 → reinitialize 整库重建、不推水位 |
| B07 | wontfix | 同路径换文件须被 identity_check 看见——2026-10-27 撤回（身份=dbnum+约定名，按长度/时刻判会误报 E3D 正常重写） |

**C 组·transform / 刚体 / 目录（8）**

| ID | 层 | 覆盖点 |
|---|---|---|
| C01 | L0 | republish_gate：receipt==T 跳过、≤S 放行、回退 |
| C02 | L0 | model_target 核对不被 Windows 长路径绊倒 |
| C03 | L3 | regen→整根位移 → kind=transform，库上平移 |
| C04 | L2 | regen→登录→位移仍 transform（回执<基线语义） |
| C05 | L3 | 整条 PIPE 位移→刚体拒（HPOS/TPOS 变）→regen |
| C06 | L3 | 带 NOZZ 的 EQUI 位移 transform；字典项按最新锚比 |
| C07 | corpus | 读目录∧刚体路：目录项摘要跨登录不漂（待 Paragon 语料） |
| C08 | L2 | 整根只动方位→transform，转后与重建逐条相等 |

**D 组·新旧判据与点查（6）**：D01 只登录→未触根 AlreadyAvailable；D02 文件身份锚（追加/mtime/原子替换）；D03 回执落后+库级承诺；D04 未触根跨多窗保鲜；D05 房间点查对回滚判过期；D06 run-owned ZONE 移动→整棵子树重建。全 `has`。

**E 组·目录库域（5）**：E01 落款按 watch 分域、域外只点名；E02 stamp_only 空任务盖落款（三入口）；E03 域外落后 /health 点名；E04 `corpus` 目录件真改→反查引用者→只排引用根；E05 目录文件按真读源分组。

**F 组·持久面与任务账（5）**：F01 整片删换掉同根老生成链行；F02 冷重启 /model/records==重启前投影；F03 /tasks 跨重启+翻页+changes 逐元素对拍（脚本入 nightly）；F04 单元回执 rooms/geometry 与真位移一致；F05 生成失败不推 model_sesno。

**G 组·房间（5）**：G01 增量边==全量边（RI-12，链尾 rebuild 对拍）；G02 房内小位移不变/跨房位移房号迁移；G03 房定义元素变→房表与全量相等；G04 快照/点查走边目标不扫表；G05 回退/清库按构件侧双端清理房间边（防跨库悬空边，#361）。

**H 组·失败与回退韧性（5）**：H01 保存中途被看见→failed→后继 supersedes；H02 数据批失败一次记败+停重跑；H03 一库失败不连坐另一库；H04 回退→reinitialize 后新世代续跑；H05 生成失败留待重试、水位不动。

**I 组·性能预算（6 项）**

I01 房间快照目标为每根 200 ms，I02 单元素窗规划目标为 1 秒，I03 SYS 批次目标为 2 秒。I04 默认检查批次耗时，单独记录排队和监听时间。在本地启用 `AIOS_REPLAY_CHECK_LOCAL_I04=1` 后，移动、跨房间和两次删除用例还会逐个检查至多两个元素的窗口，要求写完至模型追平扣除排队后不超过 5 秒。I05 未触根 generate 和 I06 room.lookup 点查的目标均为 100 ms。各项的实际验收阈值见上方预算表和基线文件。

**J 组·HTTP 面契约（3）**：J01 /update/execute 202 形状/unselected/warnings；J02 /health 目录核对格；J03 /dbnums 三水位相等即 in_sync、/tasks 字段集不缩。

**M 组·core3d 粒度矩阵（26，全 L0）**：C0 快照自洽（M01–03）、C1 significant/primitive 语义 10 条（M04–14，含祖先删除标记、IsPending 三态、去重键）、C2 窗口归并 5 条（M15–19，XGEOMETRY 门外、祖先抢占 N→1、删除不吸收、全量清待办、窗内目标消失不空跑）、C3 回收 5 条（M20–24，缺失图元回收、块行/图元行独立擦除、idlist.active 取证、DCHC 不入范围）、C4 三向对账报告 2 条（M25–26，#[ignore] 报告轨）。

**T 组·变更类型边角（4）**：T01 ref-list 引用属性三票分类；T02 VDESPT/MLSADD 回写属性落盘分类；T03 非 DESI 库窗口规划早退；T04 MERGE CHANGES S 端锚滑（真合并链回放钉两层语义）。

**U 组·E3D 宏事件 P79–P85（7，L3）**：created 祖先去重/下删/下改、主列表增删成员、限定词清空/同窗两次写——lib 钉 overlay/差分/限定词语义 + 2026-10-29 隔离副本实跑 passed。

### 3.3 还没盖的（如实未验，非红）

| 项 | 状态 | 缺口 | 解锁条件 |
|---|---|---|---|
| INC-C07 | corpus | 目录项摘要在真目录改动下跨登录不漂 | Paragon 目录语料（真机录制） |
| INC-E04 | corpus | 目录件真改→反查引用者→只排引用根→几何变 | 同上 |
| INC-B07 | wontfix | — | 已决关单：身份=dbnum+约定名，按长度/时刻判换文件误报正常重写 |
| core3d C3 live e2e | — | 真实 E3D 生成器→落库录制（C3-1/2/3/5 离线 mem 库 e2e 契约已落 `tests/increment_c3_and_room_e2e.rs`） | live E3D 录制，登记在 Blocked |
| TH-6/7/8/9 | — | harness 大块承接（F03 leg、I04 步时刻扩展、Phase B） | `tests/increment_replay/*.rs` TH-3 冻结面，待拍板 |

## 4. 想加一条用例？最小路径

1. **录链**：`db_session_fixture pack` 对真库文件按 recording.json（baseline/台账/探针 refno）切夹具 → `tests/fixtures/sessions/<chain>/`；
2. **写用例**：`tests/increment_replay/cases/<name>.json`（dbnum、fixture_dir、init.to、steps[]；步级断言按需取 §2.3 原语），并同步在 `tests/increment_replay/main.rs` 的 `replay_cases!` 宏中登记 `replay_<case>`（由 `declared_replay_cases_match_cases_directory` 钉住）；
3. **校准跑**：`cargo test --test increment_replay replay_<case> -- --include-ignored --exact`（亦兼容 `AIOS_REPLAY_CASE=<name>`）跑绿后收紧断言；
4. **登记**：`increment_cases.json` 加/翻条目（status/tests 引用 `replay:<name>`），`cargo test --test increment_cases_registry` 自洽校验；
5. **挂门**：性能判据进 `increment_budget_baseline.json` + 用例 `budget_gate:true`；
6. nightly 带 `-- --include-ignored --test-threads=1` 自动带上（CI 默认不带 `--include-ignored`，显式记为 `ignored`、不假绿；带 `--include-ignored` 但缺 `AIOS_REPLAY_PROJECT_ROOT` 时显式 `panic!`）。
