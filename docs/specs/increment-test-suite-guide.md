# 模型增量更新 · 自动化测试套件导览

> 状态快照：2026-11-24。登记表 97 条 = `has` 93 / `partial` 1（INC-H06，断库恢复链，待本机影子根实跑）/ `corpus` 2（INC-C07/E04，Paragon 语料）/ `wontfix` 1（INC-B07，已决关单）——`todo` 清零；`has` 守门拆账（按最高门互斥，`python scripts/increment_cases_report.py --summary`，不含这条 partial）：**CI 自动守门 74（79.6%）/ 本机影子根 14（15.1%）/ 本机真数据 5（5.4%）/ 仅手工证据 0**（可叠加命中：CI 74、影子根 30、真数据 6、手工/证据 10）。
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
| L0 lib 单测 | `cargo test --lib` | 无 | PR/CI 必挡（2026-11-17 全绿：3345 过 / 170 ignored live/报告轨） |
| L0 登记表钉 | `cargo test --test increment_cases_registry` | 无 | PR/CI 必挡（8 钉：状态域/属性级 `has_fn` 校验/双表互查/棘轮 + 2 条 `has_fn` 正反例；配合 `python scripts/increment_cases_report.py --summary` 输出守门拆账） |
| L0 PML 契约 | `cd pml_increment_contract; cargo test; cd ..` | 无 | PR/CI 必挡（独立 crate，秒级，17 断言） |
| L1 离线夹具 | `cargo test --test pipe26229_increment --test equi_increment --test hvac_bran_increment --test ctray_increment --test model_impact --test increment_edge_cases --test increment_c3_and_room_e2e --test db8000_two_delete_fixture --test db_session_fixture_selfcheck --test db8000_session_pairs` | 无 | PR/CI 必挡（含新增 `increment_edge_cases` 11 条离线边界契约与 `increment_c3_and_room_e2e` 10 条 C3-1/2/3/5 落库回收及 CT-D8 房间增量离线端到端用例；CI job `offline-increment-regression`） |
| L2 回放（CI 保编译/自测） | `cargo test --test increment_replay` | 无 | PR/CI 必挡：默认显示 `15 passed; 14 ignored`（含 `DECLARED` 与 `cases/*.json` 一致性钉；保编译不假绿） |
| L2 回放（本机全量） | `cargo test --test increment_replay -- --include-ignored --test-threads=1` | `AIOS_REPLAY_PROJECT_ROOT=<影子工程根>` + 仓根 `DbOption.toml` | 本机 nightly 必绿；15 条独立 `#[ignore]` 用例实跑，缺 `AIOS_REPLAY_PROJECT_ROOT` 显式 `panic!` |
| L2 单案直跑 | `cargo test --test increment_replay replay_<case> -- --include-ignored --exact` | 同上 | 开发用（亦兼容 `AIOS_REPLAY_CASE=<name>`；缺 `AIOS_REPLAY_PROJECT_ROOT` 显式 `panic!`） |
| 预算门 | `python scripts/increment_budget.py collect <run_dir> --check` | 跑过 L2 的运行目录 | 用例 JSON 里 `budget_gate:true` 的链自动挂 |
| core3d 对账报告 | `cargo test --lib -- --ignored report_noun --nocapture` | 语料 | 报告轨，不挡门 |
| L3 真 E3D | `cargo run --bin l3_suite -- <scene-id>`；`scripts/e3d/*.ps1` | E3D 3.1 TTY + 隔离工程副本 | 报告轨（本机/发版前），不挡门 |
| L4 语料 | —（Paragon 目录语料） | 外部语料 | 「有能力再跑，缺席如实未验」 |

### 1.3 影子工程根（L2 唯一外部前置）

```powershell
# 一次性：把真工程做成「别的项目 junction、ams000 硬链接、被回放库留空」的影子根
scripts\replay\New-ShadowProjectRoot.ps1 -Source <真工程根> -Dest <影子根> -Replayed ams8000_0001,...
$env:AIOS_REPLAY_PROJECT_ROOT = '<影子根>'   # 之后回放测试自动用它
```

回放会在 init 前 `clear_for_replay_init` 拆掉影子根里目标文件的硬链接再就地写——真工程文件只读、零风险（harness 有单测钉这条：`clearing_for_replay_init_detaches_the_link_without_touching_the_original`）。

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

每条 `cases/*.json` 用例在 `main.rs` 中通过 `replay_cases!` 宏展开为独立的 `#[test] #[ignore]` 函数（`replay_<case>`，共 14 条），每条一套独立进程，跑的是**真监听器/调度器/worker/水位/任务表**，不需要 E3D：
- 默认 `cargo test --test increment_replay` 只跑 15 条离线自测（含 `declared_replay_cases_match_cases_directory`，钉死宏内 `DECLARED` 名单与 `cases/*.json` 一一对应），14 条回放用例显式记为 `ignored`（不再假绿）；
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
| 并发/重启 | `race` / `restart` / `push_while_down` | 保存中途撞库、冷重启、停机时推文件（启动 reconcile 路径） |
| 前置状态 | `seed`（SurrealQL 行注入） | 造回放链造不出的水位/落款（如被并会话水位、目录落后） |
| 失败注入 | `fail_roots` / `clear_fail_injection` / `expect_batch_parked` / `expect_batch_failure_cleared` | 数据/生成必败、park 账、清账重跑 |
| 水位/任务 | `task_state` / `expect_intent` / `expect_reinit_trigger` / `expect_model_sesno_stay` / `expect_in_sync` | 终态、回退重建 intent、水位不动、跨库水位 |
| 模型断言 | `unit_count` / `unit_kinds` / `generate_prime` / `generate_already_available` / `generate_budget_ms` | 单元数与 kind、触根/未触根、点查预算 |
| 几何/房间 | `geometry_moved` / `aabb_shift` / `rooms_unchanged` / `rooms_changed` / `room_edges` / `records_present` / `records_absent` / `records_equal_to_step` | AABB 平移、房号迁移、房间边对拍、库上行出现/消失/与历史相等 |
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
| `listener_ms` | 任务 `created_at` − `steps.jsonl` 的 `applied_at` | gate=false 只记 | INC-I04 落盘→检测段 |

## 3. 已覆盖的情况

### 3.1 L2 回放链（15 条独立 `#[ignore]` 用例；断库恢复链待本机影子根实跑）

| 用例 | 库 | 台账 | 登记项 | 演的是什么 |
|---|---|---|---|---|
| ams8000-equi-move-chain | 8000 | init→725，9 步 | B06 C03/04 D01/04 F02/03/04 G02 H01/04 I01/02/04/05 | 主力链：位移 transform、登录窗、回退→reinitialize、冷重启投影守恒、跨房位移、保存中途 race、任务历史/翻页/changes、预算门 |
| ams8000-equi-room-cross | 8000 | init→731，4 步 | G01/02 I01/02/04/05 | 跨房位移 R224→{R124,R144,R413}→R224、链尾整库 rebuild 后房间边逐边相等（RI-12） |
| ams8000-equi-rotate-chain | 8000 | init→735，2 步 | A06 C08 D01 G01 | 整根只转方位→kind=transform、转后与整库重建 records/边逐条相等、DBMDAT 尾窗零单元 |
| ams8000-room-structure-chain | 8000 | init→1923，6 步 | G03 | 真 suite 会话：PANE 挪属/PAVE 局部位移/FRMW 改名（零模型单元）后三张房表与全新初始化逐行相等 |
| ams8000-equi-fail-inject | 8000 | init→725，3 步 | F05 H05 | 727 注入生成必败→任务 partial、model_sesno 不推、728 清钩后模型侧重跑补上 |
| ams8000-equi-data-fail-park | 8000 | init→725，2 步 | H02 | 数据批失败一次即记败并停止自动重跑（park），新会话清账追平 |
| ams8000-two-db-park-isolation | 8000+7997 | init→725，3 步 | H03 | 主库 726 注败 park 期间伙伴库 443→444 照常追平（失败不连坐）；链尾 execute 勾 8000 → unselected=[7997] |
| ams8000-catalogue-stamp-only | 8000 | init→725，0 步 | E02 | seed 目录库落款落后且无引用者 → 启动/周期/execute 三入口排 stamp_only 空任务并盖落款 |
| ams8000-catalogue-out-of-scope | 8000 | init→725，0 步 | E03 | seed 域外库落款落后 → 周期拍安静、/health 点名 behind_out_of_scope_libraries |
| ams7741-merge-window | 7741 | init→2，2 步 | T04 | 真 MERGE 链 {1,2,76..91}+seed 水位 75：数据/模型基锚滑到留存 2 折叠重报被并区间（18+2）、push_while_down 后启动窗降级落账 |
| ams7997-plan-chain | 7997 | init→443，4 步 | I02 | 7997 小库四窗全过（R4 补齐每步 `unit_count=0` 与 `plan_totals` 语义断言），plan_ms 中位 1107 ≤1500（I02 修复后预算门全绿） |
| db8000-two-delete | 8000 | init→24，2 步 | B01 I01/02/04/05 J01/02 | issue-019 父子跨会话删除净窗口=终态；链尾 /update/execute 回执形状 + /health 目录格 |
| amssys-sys-batch | 8191 SYST | init→1455，1 步 | I03 | 真 SYST 库 1455→1456 一窗一改 DBMDAT（R4 补齐 `unit_count=0` 与 `warnings_contain` 断言）：620/736ms ≤2000 入 sys_batch_ms 门；顺带钉住 meta 覆盖门早退 |
| t4-whole-library-retry-limit | 8000 | init→725，2 步 | GH-170 | seed 整库重试上限场景（hold_primary + 注入） |
| ams8000-db-link-loss-recover | 8000 | init→725，2 步 | H06 | 727 日志命中后只停本次 surreal，隔 20s 再起同一数据目录与端口；任务 failed、表与水位未被抹空，起库后 execute 追平（T609，登记 partial，待本机实跑） |

### 3.2 登记表 97 条（按组，status 全量与守门拆账）

**守门位置拆账（2026-11-24，`python scripts/increment_cases_report.py --summary`；INC-H06 为新增 partial，未计入下面 93 条 has 拆账）**：
- 总账：97 条 = `has` 93 / `partial` 1 / `todo` 0 / `corpus` 2 / `wontfix` 1（有承载 94/97；待落地段在原 `P2:11 P3:4 P5:2` 上另加 INC-H06 的 P3）；
- `has` 按最高自动守门位置互斥拆账（93 条）：**CI 自动守门 74（79.6%，151 条引用）** / **本机影子根 14（15.1%，无 CI 承载）** / **本机真数据 5（5.4%，无 CI/影子根承载）** / **仅手工证据 0（0.0%）**；
- 可叠加命中：CI 74、影子根 30、真数据 6、手工/证据 10。
- **L1 离线边界契约集（`tests/increment_edge_cases.rs`，11 条全绿，零外部依赖）**：覆盖 CT-S4 删后同名重建、CT-A1/A2 元数据门与 DCHC=0 读属性/混合属性升级、CT-S3 同窗折抵与祖先删除下传（2 条）、CT-A3 操作级刚体/BFORI/点容器与根级排除/幂等闸（2 条）、CT-W3 仅戳扫库 30% 比例护栏净扣、CT-C4 非 DESI 路由/无几何入口门/队列隔离、CT-S6 成员增删与重排 `primaryList` 门控、C2/R2 XGEOMETRY 五态边界与带环反向引用级联、CT-S5 跨单元改挂双端归根与删除覆盖缺口审计；已通过 `test:increment_edge_cases` 挂接到 18 条对应 `INC-*` 条目（其中 `INC-C03` / `INC-C04` 同步获得 CI 自动守门，CI 互斥覆盖由 70 升至 72）。
- **L1 C3 落库回收与 CT-D8 房间增量离线端到端集（`tests/increment_c3_and_room_e2e.rs`，10 条全绿，零外部依赖）**：基于内嵌 `mem://` SurrealDB 覆盖 C3-1/2/3/5 落库投影回收（带回执重画/无回执保护/错配拒写/空投影清空、祖先与后代重叠重画单行守恒、块行与图元行独立擦除保共享 `inst_geo`、DCHC 1/2/4 规划与落库范围零收窄、合块重画管身更新与兄弟根隔离）与 CT-D8 房间增量（RI-12 跨房/双房逐边对拍、删父件清理与兄弟零波及、面板拓扑变更退册/扩容与幂等、局部变更隔离、跨库 `room_panel_anchor` 回退与软删过滤）；已通过 `test:increment_c3_and_room_e2e` 挂接到 9 条对应 `INC-*` 条目（`INC-F01`、`INC-G01..G04`、`INC-M20..M22`、`INC-M24`，其中 `INC-G01` / `INC-G02` 同步获得 CI 自动守门，CI 互斥覆盖由 72 升至 74）。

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

**I 组·性能预算（6，全部预算门在挂）**：I01 房间快照 ≤200ms/根；I02 plan 1 元素窗 ≤1s（双库挂门）；I03 SYS 批次 ≤2s（620/736ms 实测）；I04 SAVEWORK→in_sync ≤5s 三段分解（window_batch 挂门、queue/listener 只记）；I05 未触根 generate ≤100ms；I06 room.lookup 点查 ≤100ms（实测 p50 29ms）。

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
