# 实施计划：站点启动即把 SYST 等必备数据落库

- 日期：2026-11-26
- 工作树 / 分支：验证与交付在 `D:\work\plant-code\old\_meta-build\gen-model`，`fix/meta-data-at-startup-0.1.55`（起点 `pbs/acceptance-0.1.55`
  的 `a33e41ac1`，即 0.1.55 出包那一版）；同一提交另挑到 `fix/meta-data-at-startup`（起点本地 `refactor` 的 `434d09f38`）。
  改基线的原因见 §7。
- 来由：用户要求「每次部署监控面板的站点启动后，就把 SYST 等必备数据初始化进数据库」。
- 状态：2026-11-26 经 Plannotator 审过，Q1 定「只放行首载」，Q2 定「Meta 整组」，其余无批注。

## 1. 现状与根因

### 1.1 设计本意

`src/data_interface/mod.rs`（`sys_metadata_has_no_bootstrap_of_its_own` 的说明）和 `manual_update.rs` 里 `initialize_project_sys_metadata` 的注释写的是：SYST / COMM / MISC / GLB / GLOB 与 DICT 是初始化的一部分，**服务启动的首轮重扫把它们当普通库入队首载**，之后 watcher 按会话增量追。监听限定（`watch_dbnums`）、调试限定、MDB 范围三道门都明确不挡这一组，各有用例钉住（`the_watch_scope_never_gates_sys_meta`、`the_debug_scope_never_gates_sys_meta`、`sys_meta_bypasses_the_mdb_gate`）。

### 1.2 实际：两道闸把它挡住

| 情形 | 挡住它的 | 现场证据 |
| --- | --- | --- |
| 新部署，库里还没有 SYST 水位 | **初始化准入门**。`increment_manager.rs` 的 `automatic_discovery_admits` 只问「初始化过没有 / 开关开没开 / 是否已在队列」，不看库类型。部署包 `stack.toml` 的 `[init] auto_new = false` 经 `stack.ps1` 写成后端的 `auto_initialize_new_dbnums = false` | `_scratch\pbs-rehearsal-r2\logs\backend\backend-20261126-100042.log`：「[init] 18 个库从未初始化，本轮自动发现不入队（auto_initialize_new_dbnums=false，等 plant-ui 手动更新初始化…）」 |
| 初始化过，文件有新会话 | **队列持久化暂停**。面板的「增量同步」开关就是 `/v1/queue/pause`、`/v1/queue/resume`，暂停记在 `queue_control:main`，重启后还在 | 8482 站点（`gen-model-045-t224\sandbox`）：SYST 水位 1456、文件最新 1512；队列只有一行 `db-20261122-163658-000000`（SYST 1457..1512），11-22 16:36 启动重扫排进去以后一直 `queued`，`blocked_by_phase = meta` |

`CONTEXT.md`「初始化准入门」词条现在明写「SYS meta 不豁免——全新部署由一次手动全范围执行引导（SYS meta 永远随批）」。也就是说，现行口径是新站点要有人点一次全范围执行，SYST 才随批落库。服务照常能跑、不报错，是因为 MDB 声明在启动时直接读 SYS 文件、只存在进程内（`init_mdb`），不依赖库里的 SYST 数据。

## 2. 目标与不做的

目标：

- **G1**：后端以落盘形态（`store_mode = rocksdb`，数据面 ingest）每次启动，Meta 阶段的库都在启动重扫里入队并落库：从没初始化过的走首载，初始化过、落后的走增量窗口。不再取决于 `auto_initialize_new_dbnums`。
- **G2**：设计库（DESI / ISOD）照旧受准入门约束，`[init] auto_new = false` 的本意（大设计库不随启动全量解析）不变。
- **G3**：重扫汇总、`/health` 与 `/dbnums` 的「等待手动初始化」不再列 Meta 库。

不做：

- CATA 整库入库：CATA 在启动重扫里是「目录观察」，按依赖入库（ADR-078 D6、ADR-095 D7）。要整库入库另开设计（见 Q2）。
- 内存库形态（read-through）：按设计不摄入数据，启动重扫整段跳过，不在本计划内。
- 别的项目的运行态系统库：照旧跳过。
- 不新开第二条 SYS 引导：首载仍走 `needs_initial_load` → `initialize_dbnum_baseline`（`sys_metadata_has_no_bootstrap_of_its_own` 钉着）。
- 不出包、不动现场站点和它们的库；现场生效要另外出包升级。

## 3. 设计决定

- **D1 范围是 Meta 阶段整组**（`DataPhase::of_db_type(..) == Meta`：SYST、DICT、COMM、MISC、GLB、GLOB）。DICT 是设计库解析的硬前置（`UdaKeyMap`），手动执行时这一组本来就「永远随批」，三道范围门豁免的也是这一组。样例工程是 17 个库（SYST、COMM、MISC 与 14 个 DICT）。（Q2 已定）
- **D2 改单点**：`automatic_discovery_admits` 加库类型参数，Meta 一律准入。启动重扫、周期对账、文件事件、scope-refresh、共享盘重挂全部经 `discover_batch` / `discover_batch_on` 这一处判定，改一处全覆盖。
- **D3 名单同口径**：`/dbnums` 逐行的 `awaiting_manual_initialization`（`handlers.rs`）对 Meta 行恒为 false；`/health` 的快照随 D2 自然不再收 Meta。
- **D4 暂停与 `startup_autorun = false`：只放行首载**（Q1 已定）。从未初始化（水位 0）的 Meta 行在暂停中照样出队；初始化过的库的增量窗口照旧听暂停。暂停标志本身不动。`startup_autorun = false` 的挂起不改（实施时收窄，原因见 §7）。
- **D5 文档**：`CONTEXT.md` 词条改为「Meta 豁免」并写清原因；新增 ADR-107（105、106 已被 origin/refactor 与 048 分支占用）记这次反转与暂停口径；`DbOption.toml`、`scripts/stack/package/stack.default.toml`、`scripts/stack/stack.example.toml`、`scripts/stack/package/INSTALL.zh.md`、`stack.ps1` 里 `auto_new` 的说明补一句「系统库、字典库不受它影响，启动总会入库」；`changelog.md` 记一条。

## 4. 任务

cargo 一律经构建锁：`D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1 -Jobs 2`，`--offline --locked`，不用 `cargo clean`。下文只写 cargo 参数。

### 阶段 1：准入门

#### T1 准入门按库类型放行 Meta

**说明**：`automatic_discovery_admits(db_type, initialized, auto_init, already_queued)`，Meta 类型直接准入；两个调用点传入 `db_type`。改写现有真值表用例。

**验收**：

- [ ] 开关关、从未初始化：SYST、DICT、COMM、MISC、GLB、GLOB（含小写）准入；DESI、ISOD、CATA 不准入。
- [ ] 已初始化或已在队列：任何类型照旧准入。

**验证**：`cargo test --lib --offline --locked -- data_interface::increment_manager::tests`

**依赖**：无。**文件**：`src/data_interface/increment_manager.rs`。**规模**：XS。

#### T2 重扫用例：开关关时 Meta 入队，设计库照旧等

**说明**：在 `mem://` 库上用现成的 `write_synthetic_sweep_db` 造主项目 SYST（8191）与一个 DESI，开关摁成 false（`AutoInitializeNewDbnumsOverride::set(false)`），跑 `sweep_changed_files_on`。

**验收**：

- [ ] SYST 入队，窗口 1..=文件最新会话；DESI 进「等待手动初始化」桶、不入队。
- [ ] `/health` 快照（`awaiting_manual_initialization_snapshot`）只含 DESI。
- [ ] 改前跑这条用例失败（SYST 不入队），改后通过。

**验证**：同 T1。**依赖**：T1。**文件**：`src/data_interface/increment_manager.rs`（tests）。**规模**：S。

#### T3 `/dbnums` 名单同口径

**说明**：`handlers.rs` 里 `awaiting_manual_initialization` 的计算加 Meta 判定，补用例。

**验收**：

- [ ] 开关关、从未初始化的 DICT 行为 false，DESI 行仍为 true。

**验证**：`cargo test --lib --offline --locked -- web_service::handlers`。**依赖**：T1。**文件**：`src/web_service/handlers.rs`。**规模**：XS。

#### 检查点 1

- [ ] 相关模块用例全过；`cargo build --release --offline --locked` 通过。

### 阶段 2：暂停口径

#### T4 暂停 / 挂起时放行 Meta 首载

**说明**：照 ADR-103 那套暂停放行（`batch_scheduler.rs` 的 `PauseExemptions`）加一类放行：Meta 且从未初始化（水位 0）的行暂停时照样出队；初始化过的库的增量窗口照旧听暂停。

面板队列表的 `pause_release` 注记加一个新值（例如 `essential`），说得出它为什么在暂停中跑。

**验收**：

- [ ] 暂停中：Meta 首载行出队；Meta 增量行与设计库行不出队；暂停标志不变。
- `startup_autorun = false` 的挂起不改（§7）。
- [ ] `/queue` 行上注记正确。

**验证**：`cargo test --lib --offline --locked -- data_interface::batch_scheduler data_interface::increment_manager::tests`。**依赖**：T1。**文件**：`src/data_interface/batch_scheduler.rs`、`src/data_interface/increment_manager.rs`。**规模**：S。

### 阶段 3：文档

#### T5 文档与部署包说明

**说明**：按 D5 改。只改文字，不改部署包的取值（`auto_new` 仍为 false）。

**验收**：

- [ ] `CONTEXT.md` 词条与代码一致；ADR-107 写清原因、范围、暂停口径和没做的。
- [ ] 部署包注释不再暗示「系统库也要等手动初始化」。

**依赖**：T1 到 T4。**规模**：S（只文档）。

### 阶段 4：真机对照

#### T6 空库起后端，改前改后各一次

**说明**：在 `D:\work\plant-code\old\_scratch\meta-startup-e2e\` 下起一台全新的 SurrealDB（空的 rocksdb 目录、空闲端口），后端配置从 `pbs-rehearsal-r2\work\backend\DbOption.toml` 抄一份，只改端口、库地址和产物目录，`auto_initialize_new_dbnums = false` 保持。

**验收**：

- [ ] 改前（`pbs-rehearsal-r2\bin\aios-database.exe`，0.1.55）：Meta 一个都不入队，汇总里列着 8191 等（复现）。
- [ ] 改后（本分支 release）：日志里 8191 等 Meta 库入队并完成；`/health` 的 Meta 阶段全部完成，`awaiting_manual_initialization` 只剩设计库；`spatial_tree.db_watermarks["8191"]` 为 `[1512, 0]`；库里 `pe` 有 `dbnum = 8191` 的行；设计库水位仍为 0。
- [ ] 再重启一次：Meta 判「已是最新」，不重做。
- [ ] 记下 Meta 首载耗时。
- [ ] 现有站点（8482、8322 等）和它们的库全程不碰；测试进程用完停掉。

**依赖**：检查点 1、T4。**规模**：M（只是运行与记录）。

#### 检查点 2：交付

- [ ] 全部用例过，release 构建过，真机对照记录写进 `docs/evidence/`。
- [ ] 本地提交，不推送；并到哪条线由你定。

## 5. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 新站点首启多跑 Meta 首载，启动变慢 | 低 | 样例工程 17 个库；T6 实测耗时写进记录 |
| 某个 Meta 库读不动（DICT 文件坏、被 E3D 占着）→ Meta 阶段 blocked，之后手动初始化的设计库也过不了阶段闸 | 中 | 与现在手动执行「永远随批」时一样；启动等待「受阻且无批次在跑 180 秒降级」照旧；失败在日志与 `/health` 上点名 |
| 主工作区同文件有大量未提交改动（`increment_manager.rs` +915 行、`handlers.rs` +1151 行等，共 126 个文件） | 中 | 本计划改动集中在几个小函数，合并时手工核对；主工作区一律不碰 |
| 本地 `refactor` 与 `origin/refactor` 已分叉（本地多 13 个提交，远端多 99 个） | 中 | 只基于本地 `refactor`；并线由你定 |
| 现场站点要出包升级才生效 | — | 不在本计划；已暂停的站点可以先在面板打开「增量同步」 |

## 6. 需要你定的

:::question
「增量同步」关着（队列暂停）时，SYST 等必备库要不要照样落库？

暂停存在库里、重启后还在；现在暂停时什么都不出队，只放行节点生成入库那一库和它的前置库（ADR-103）。8482 站点就是这样：SYST 1457..1512 一直排着。`startup_autorun = false` 时同理（重扫出来的行挂起）。

- [ ] 照旧听暂停 — 必备库只入队，打开增量同步后先跑；最简单，暂停的意思不变
- [x] 只放行首载 — 从没初始化过的必备库照样落库；初始化过的库的增量仍听暂停
- [ ] 全部放行 — 必备库的首载和增量都不受暂停约束；8482 这种重启就会补上，但关了增量同步以后 SYST 的变化还会写库

Recommended: 只放行首载
:::

:::question
「必备数据」包括哪些库？

DICT 是设计库解析的硬前置，手动执行时这一组本来就永远随批；CATA 在启动重扫里只做目录观察、按依赖入库，整库入库会明显拖慢启动，要另开设计。

- [x] Meta 整组 — 主项目的 SYST、COMM、MISC、GLB、GLOB 和 MDB 范围内的 DICT（样例工程 17 个库）
- [ ] 只 SYST
- [ ] Meta 整组加全部 CATA 整库

Recommended: Meta 整组
:::

## 7. 实施记录（2026-11-26）

- **改基线**：本地 `refactor` 的 HEAD（`434d09f38`）单独编不过——`web_service/mod.rs` 引用的 `data_interface::db_tree` 与
  `rooms_rule_*` 处理函数只在主工作区的未提交改动里（它们来自 `pbs/acceptance-0.1.55` 上 0.1.54 的发版提交，没随 PBS
  那几个提交一起摘到 `refactor`）。能编、且正是现场在跑的是 `pbs/acceptance-0.1.55`（`a33e41ac1`，0.1.55 包）。所以在它上面
  另开工作树 `_meta-build\gen-model` 做验证，布局照 `_pbs-build`：`vendor\e3d-model` 钉 `62dee52`（0.1.55 用的版本），
  其余 vendor 与 `plant-ui` 用 junction 指回共享目录；仓内 `vendor\shared\e3d-model`（单测要读）指向同一份。改动在两个
  基线上都三方合并干净。
- **收窄 D4**：`startup_autorun = false` 时不放行。那种形态下清单停在 `AwaitingTrigger`，阶段闸 `allows_dbnum` 要求
  `Running`；`BatchScheduler::enqueue` 里「不挂起」还会顺带给整个进程上弦。要放行就得改清单状态语义，而 python / CI
  夹具靠 `startup_autorun = false` 保证启动不跑任何批次。部署包一律 `startup_autorun = true`，站点不受影响。
- **面板**：部署面板旧页面对 `pause_release` 只认 `prerequisite`，其余都说成「节点带出」；`essential` 加了自己的提示
  （改 `web/build/e2-queue.js`，`build.js --write` 重拼 `dashboard.html`，`--check` 逐字节一致）。
- **暂停中的换阶段重扫（计划外补的一项）**：真机对照里，暂停着的新站点做完 Meta 首载后启动卡在「等 Meta → Design
  数据清单」：换阶段重扫只在空闲轮里，暂停时空闲轮不跑。worker 主循环改为「暂停且协调器要重扫」时照做这一轮
  （`082592f51`，ADR-107 决策 5）。
- **完成情况**：T1–T6 与两个检查点都已完成。相关模块单测 379 过 0 失败；release 构建过；空库真机对照：改前一个 Meta 库
  都不入队，改后在预设暂停的空库上 17 个 Meta 库约 11 秒全部入库（SYST 1512/1512），设计库不动，重启不重做。
- 验证结果见 `docs/evidence/2026-11-26-meta-data-at-startup.md`。
