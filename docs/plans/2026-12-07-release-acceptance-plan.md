# 发版全量验收计划：部署面板与四个服务

- 日期：2026-12-08。状态：第一版，已按源码盘点，试跑只覆盖了便宜的入口。
- 基线：gen-model `e13a00fe1`，rs-server `8c7607c`，plant-ui `cc6363294`（9 个未提交文件），plant3d-web `cd349545`（180 个未提交文件）。
- 用法：每次发版先重跑盘点，再按第 5 节的顺序跑门禁，证据按第 6 节归档。

文中每个数字后面标了来源。「实测」是这一版亲手跑出来的。「未试跑」是入口存在但这一版没有跑。

## 1. 盘点怎么来、怎么重跑

盘点只读源码，不读交付文档。两个脚本各十几秒。

```powershell
python scripts/release_acceptance_inventory.py   # 接口、视图、测试、CI，写 output/release-acceptance/inventory.json
python scripts/release_acceptance_coverage.py    # 每条接口被哪些测试提到，写 docs/plans/release-acceptance/inventory.generated.md
python scripts/release_acceptance_coverage.py --check docs/plans/2026-12-07-release-acceptance-plan.md
```

第三条命令核对本文件：盘点里的每个路由组和每个面板视图区，本文件都要点到名，否则退出码为 1。

规模（实测，2026-12-08）：

| 仓 | 接口 | 界面 | 测试 |
|---|---|---|---|
| gen-model | 188 条路由，36 组 | 无 | Rust 测试标记 5377 个（不含面板），集成测试文件 57 个，Python 测试文件 13 个，核对脚本 62 个 |
| tools/deploy-dash | 代理 113 条路由，26 组 | 视图文件 67 个，11 个区 | Rust 796 个，前端 49 个文件 1336 条，`tests/` 下 31 个走查脚本与数据 |
| rs-server | 19 条路由（见下方局限） | `web/metadata` | Rust 488 个，前端 92 个文件 1033 条，没有 CI 工作流 |
| plant-ui | 调后端的路径 24 个 | Rust 界面 | Rust 1001 个，CI 只有 `release.yml` |
| plant3d-web | 客户端路径 153 个 | `src/` 下 20 个目录 | 582 个文件 6073 条，其中 e2e 50 个文件 |

「被测试提到」的口径：测试文件里出现了这条路径。它不等于断言充分。三类测试都没提到的接口是缺口候选。

局限：

- rs-server 的 `/api/metadata/*` 等接口不是用 `.route("...")` 字面量声明的，脚本只数到 19 条。真实数量未核实。
- plant3d-web 有 35 个客户端路径对不上 gen-model 的路由。它们可能属于 rs-server、PMS 或拼接路径，未逐条核实。清单在生成的盘点文件末尾。
- database（SurrealDB）没有自己的仓，它的验收项挂在 backend 和面板的库管理上。

## 2. 覆盖矩阵

现状一栏只用五个词。前四个是要求里的四种，第五个是如实补的。

- 单测：已自动化，单测或 mock。
- 实机：已自动化，隔离实机栈。
- 漂移：基线已漂移，有失败输出为证。
- 空白：没有自动化。
- 未试跑：入口存在，这一版没跑，不知道绿不绿。

每行括号里的四个数是「路由数 / Rust 测试提到 / 前端测试提到 / 脚本提到」，都是实测。

### 2.1 平台控制面（tools/deploy-dash）

| 功能域 | 一手来源 | 路由组与视图区 | 现有自动化 | 现状 |
|---|---|---|---|---|
| 生命周期与锁并发 | `deploy-agent/src/server.rs`、`jobs.rs`、`state.rs`、`takeover.rs` | `services`（7/5/6/6）、`jobs`（5/4/5/3）、`status`、`info`、`refresh`、`notices`、`logs`（2/2/2/0）；视图区 `overview`（8 个文件 7 个有测试）、`jobs`（4/4） | 代理 Rust 测试 510 个；`tests/walk-overview.json`、`walk-servers.json`、`walk-all.ps1` | 单测（前端实测通过）；走查未试跑 |
| 配置与漂移 | `stackcfg.rs`、`config.rs`、`deploy-dash-proto/src/common.rs` | `config`（5/3/5/1）、`fs`（1/1/0/0）；视图区 `config` | `tests/walk-settings.json`；gen-model `scripts/Test-DbOptionDrift.ps1` | 单测；漂移脚本未试跑 |
| 多站点与舰队 | `sites.rs`、`broker.rs` | `sites`（3/3/3/3）、`broker`（6/6/5/5） | `tests/walk-servers.json` | 单测；走查未试跑 |
| watchdog 守护 | `watchdog.rs` | `watchdog`（3/3/3/3） | `tests/walk-watchdog.json` | 单测；强杀自愈未试跑 |
| 升级回滚与代理自升级 | `svc_upgrade.rs`、`upgrade_*.rs`、`install.rs` | `upgrade`（7/7/7/2）；`services` 里的上传 | `tests/upgrade-e2e.ps1`、`upload-check.ps1`、`storage-compat.ps1`、`walk-compat-old.json`、`walk-compat-new.json` | 单测；端到端未试跑 |
| 日志脱敏与安全边界 | `token.rs`、`audit.rs`、`tail.rs`、`http.rs` | `auth`（4/4/1/1）、`debug`（2/2/0/2） | 代理 Rust 测试 | 单测；越权与脱敏的走查是空白 |
| 异地协同 | `collab.rs`、`broker.rs` | `collab`（18/18/13/9）；视图区 `collab`（28 个文件只有 4 个被测试点名） | `tests/walk-collab.json`；gen-model `crates/aios-relay/tests/two_site_e2e.rs` | 接口单测；视图大半空白 |
| 规则管理页面 | `meta_rules.rs`、`rule_check.rs`、`rs_forward.rs` | `meta-rules`（23/15/1/5，7 条无人提到）、`rule-check`（5/1/5/0）；视图区 `meta-rules`（8 个文件 0 个有测试）、`rule-check` | `tests/meta-rules-e2e.ps1`、`walk-meta-rules.json` | 接口部分单测；视图空白；端到端未试跑 |
| 库管理与数据查询 | `db_access.rs`、`db_admin.rs`、`db_mock.rs`、`surreal_cbor.rs` | `db`（8/8/8/0）、`db-hex`、`dbnums`、`e3d`（2/2/2/0）、`project`（2/2/2/0）、`queue`（2/2/2/2）、`rooms`、`name-diff`；视图区 `data`（8/2）、`dbnums`、`project`、`queue`、`rooms` | 前端与代理单测 | 单测；真库走查是空白 |

### 2.2 database（SurrealDB）

| 功能域 | 一手来源 | 现有自动化 | 现状 |
|---|---|---|---|
| rocksdb 持久档与 mem 档 | `src/options.rs` 的 `StoreMode`；`CONTEXT.md` 第 2 节的持久化闸 | `scripts/Verify-RocksDb8000.ps1`、`scripts/Run-KvMemRoomBootstrap.ps1` | 未试跑 |
| 存储版本与升级兼容 | 路由组 `storage-version`（1/1/0/1）；`src/data_interface/storage_upgrade.rs` | `tools/deploy-dash/tests/storage-compat.ps1` | 未试跑 |
| 库管理与数据查询 | 面板 `db` 组、后端 `query`（1/0/1/1）、`search`（1/0/1/1） | 面板前端单测 | 单测 |
| aios-db-hex 读取 | `crates/aios-db-hex`；路由组 `db-hex`（1/1/1/0） | crate 单测 | 单测 |
| 连接恢复 | `src/surreal_retry.rs`；启动脚本 `scripts/Start-Surreal8009.ps1` | 无专门入口 | 空白 |

### 2.3 backend（gen-model）

| 功能域 | 路由组 | 现有自动化 | 现状 |
|---|---|---|---|
| 全量与增量解析、队列状态机 | `dbnums`（10/3/3/8，2 条无人提到）、`update`（2/2/0/2）、`queue`（3/3/3/3）、`tasks`（3/2/2/3）、`batch-failures`、`trace`、`error-log` | `crates/aios-increment` 165 个测试加 `formal_control_plane_bmc`、`stress_control_plane`；`tests/increment_*.rs`、`tests/increment_replay/`；`Run-L2Replay.ps1`；CI `offline-increment-regression` | 单测（Python 便携套件实测通过）；回放与 E3D 套件未试跑 |
| 网格与几何交付 | `meshes`（2/2/2/2）、`mesh-lod1`（2/0/0/2）、`element`（9/2/6/8）、`model`（10/4/8/9）、`node`（5/2/3/4）、`rvm-check`（11/0/4/11） | `crates/aios-mesh-tessellate` 162 个、`crates/aios-rvm-check` 159 个；`Test-GenModelRvmExportRepresentation.ps1` | 单测；`rvm-check` 路由没有 Rust 测试提到，靠脚本 |
| 空间与房间 | `spatial`（12/12/12/10）、`rooms`（3/1/0/1，2 条无人提到） | `tests/increment_c3_and_room_e2e.rs`；plant3d-web `test-spatial-query-*.mjs` | 单测；房间重建一致性的实机未试跑 |
| 树、PBS、次级分组 | `tree`（3/3/3/3）、`pbs`（5/5/5/0）、`group`（1/1/0/1） | `crates/aios-scosel`；契约快照 `tests/fixtures/group-contract/` | 单测 |
| 必备数据与配置向导 | `project`（3/2/0/0，1 条无人提到）、`setup`（8/0/1/1，6 条无人提到）、`health`、`(root)` | `scripts/Verify-OutOfBox.ps1` | `setup` 基本空白；其余未试跑 |
| 三维校审及持久化闸 | `review`（30/25/8/30）、`users`（3/2/2/2）、`auth`（2/2/2/2） | `crates/aios-review` 185 个；plant3d-web `test:review:twins`、`test:pms:*` | 单测；rocksdb 与 mem 联调未试跑 |
| 多专业规范校验 | `rule-check`（24/4/12/8，12 条无人提到） | `crates/aios-rule-check` 193 个；`Invoke-AllRuleOracles.ps1`、`Invoke-LayoutRuleSuite.ps1` | 引擎单测；路由一半空白 |
| MBD 与草图 | `mbd/v2`（3/3/3/2）、`draft`（4/3/4/0） | `tests/mbd_*.rs`、`crates/aios-server/tests/mbd_*`；plant3d-web `test:mbd` | 单测 |
| 表面净距 | 挂在 `spatial` 与 `element` 下 | `crates/aios-surface-clearance`；plant3d-web `verify-clearance-persistence.mjs` | 未试跑 |
| 异地协同归档与同步 | `collab`（17/16/8/5，1 条无人提到） | `crates/aios-relay` 81 个加 `two_site_e2e` | 单测 |
| WebSocket 与健康闸门 | `ws`、`health` | `crates/aios-server` 262 个 | 单测 |
| 交付与命名差异 | `datacenter`（2/2/2/0）、`name-diff`、`db-hex`、`storage-version` | `tests/name_diff_db8000.rs`；`Test-NameKeyedCases.ps1` | 单测 |

### 2.4 rs_server 与 plant-ui

| 功能域 | 一手来源 | 现有自动化 | 现状 |
|---|---|---|---|
| 元规则热更新 | 路由组 `meta-rules`（17/12/1/4，4 条无人提到），`src/meta_rules` | Rust 测试；面板 `tests/meta-rules-e2e.ps1` | 单测；热生效联调未试跑 |
| 元数据发布（EQUI、BRAN 载荷，`/api/metadata/meta`、`/api/metadata/codebook`） | `src/metadata_web`、`src/metadata_surql` | `web/metadata` 前端 92 个文件（实测通过） | 前端单测；载荷对拍未试跑 |
| 普华与 MySQL 参数联动、转发 | `src/login.rs`、`src/mysql`；路由组 `forward`（1/1/0/0）、`get_radius_nodes`（1/0/0/0） | Rust 测试 | 单测；`get_radius_nodes` 空白 |
| plant-ui 核心 3D 与房间浏览 | `../plant-ui/crates/*` | Rust 1001 个；`Run-ReadFaceParity.ps1`、`web-http-check.mjs` | 未试跑 |

### 2.5 frontend（plant3d-web）

| 功能域 | 一手来源 | 现有自动化 | 现状 |
|---|---|---|---|
| 模型加载与 3D 视图 | `src/viewer`、`src/model-source` | 测试 188 条与 282 条；`test:smoke:p0:model`；`verify-display-never-generates.mjs` | 单测；冒烟未试跑 |
| 树、属性、PBS、分组、命名差异 | `src/components`、`src/composables`、`src/api` | 1173 条、1992 条、164 条（`src/api` 实测通过） | 单测 |
| 房间剖切与净距 | `src/room-clip`、`src/clearance` | `verify-room-tube-truncation.mjs`、`verify-clearance-persistence.mjs` | 未试跑 |
| 测量与尺寸标注 | `src/measurement`、`src/dimension` | 317 条、720 条；`test:smoke:p0:measurement` | 单测 |
| 三维校审前端 | `src/review` | 240 条；`test:smoke:p0:review`、`test:review:twins`、`test:pms:*` | 单测；PMS 链路未试跑 |
| MBD 与草图 | `src/dimension`、`src/api` | `test:mbd` | 未试跑 |
| 与 backend 的 API 契约 | 153 个客户端路径 | `verify-gen-model-v1.ps1`、`verify:acceptance`、CI `gates` | 类型检查实测通过；契约对拍未试跑 |

## 3. 分层门禁

三层的分法：

- P0 阻断发版。只放快、确定、不依赖外部数据的项。
- P1 每次发版自动回归。可以慢，但要无人值守。
- P2 只在大版本或核心引擎改动时跑。需要 E3D、真库或多机。

每项标明形态：单服务、mock 走查、隔离多服务。证据路径都相对第 6 节的版本目录。

### 3.1 P0

| 编号 | 形态 | 前置与样本 | 执行 | 通过标准 | 责任 | 证据 |
|---|---|---|---|---|---|---|
| P0-01 | 单服务 | 无 | `python scripts/check_repo_invariants.py` | 退出码 0 | backend | `P0/P0-01.log` |
| P0-02 | 单服务 | `tools/deploy-dash/web-vue/node_modules` | 在 `web-vue` 下依次 `bun run test`、`bun run typecheck`、`bun run dom:check`、`bun run gate` | 四条退出码都是 0；`gate` 输出「两次构建一致」 | 面板 | `P0/P0-02-*.log` |
| P0-03 | 单服务 | 独立 target 目录 | `cargo test --manifest-path tools/deploy-dash/Cargo.toml` | 0 failed | 面板 | `P0/P0-03.log` |
| P0-04 | 单服务 | 独立 target 目录 | `cargo test --lib`，再跑 CI `windows-tests.yml` 的四个作业同款命令 | 0 failed。判据是 0 failed，不是某个通过数 | backend | `P0/P0-04.log` |
| P0-05 | 单服务 | 无 | `python -m unittest tests/python/test_portable_increment.py` | 退出码 0 | backend | `P0/P0-05.log` |
| P0-06 | 单服务 | `../plant3d-web/node_modules` | `bun run type-check`、`bun run check:invariants`、`bun run test` | 退出码 0 | frontend | `P0/P0-06-*.log` |
| P0-07 | 单服务 | `../rs-server/web/metadata/node_modules` | `cargo test`（rs-server），`bun run test`（`web/metadata`） | 0 failed | rs_server | `P0/P0-07-*.log` |
| P0-08 | 单服务 | 无 | 对将要发布的提交扫凭据：端点地址、密码、私钥、`agent.token`、`relay.toml` | 零命中 | 全部 | `P0/P0-08.txt` |
| P0-09 | mock 走查 | mem 档，未设 `PLANT_REVIEW_ALLOW_EPHEMERAL_STORE` | 起 backend，请求 `/api/review`、`/api/users`、`/api/auth`、`/files/review_attachments` 各一次 | 四个都返回 503，`code=review.persistence.refused` | backend | `P0/P0-09.json` |
| P0-10 | 单服务 | 发布二进制 | `aios-database version` | 版本号与发布标签一致 | backend | `P0/P0-10.txt` |

P0-08 和 P0-09 今天没有现成的一键入口，是空白。它们对应 `AGENTS.md` 的两条红线，所以仍放在 P0。

### 3.2 P1

| 编号 | 形态 | 前置与样本 | 执行 | 通过标准 | 责任 | 证据 |
|---|---|---|---|---|---|---|
| P1-01 | mock 走查 | `tools/deploy-dash/tests/mock-root.ps1` 造的 mock 根 | `tools/deploy-dash/tests/walk-all.ps1`，覆盖 `walk-overview`、`walk-servers`、`walk-settings`、`walk-collab`、`walk-meta-rules`、`walk-watchdog`、`walk-shell`、`walk-plantui` | `walk-verdict.js` 判全部通过 | 面板 | `P1/P1-01/` |
| P1-02 | mock 走查 | 同上 | `tools/deploy-dash/tests/webcheck.ps1`、`walk-embedded.ps1` | 退出码 0 | 面板 | `P1/P1-02/` |
| P1-03 | 单服务 | 无 | `NOTES.md` 的六套离线基线命令 | 全部退出码 0 | backend | `P1/P1-03/` |
| P1-04 | 单服务 | 回放种子 | `Run-L2Replay.ps1` 的默认档 | 全部案例通过 | backend | `P1/P1-04/` |
| P1-05 | 单服务 | 无 | `cargo test -p aios-increment`，含 `formal_control_plane_bmc` 与 `stress_control_plane` | 0 failed，没有被 `ignore` 掉的开放缺陷 | backend | `P1/P1-05.log` |
| P1-06 | 单服务 | 浏览器 | plant3d-web `bun run test:smoke:p0` | 退出码 0 | frontend | `P1/P1-06/` |
| P1-07 | 单服务 | 无 | plant-ui `cargo test` | 0 failed | plant-ui | `P1/P1-07.log` |
| P1-08 | mock 走查 | mock 根 | `tools/deploy-dash/tests/upload-check.ps1`、`storage-compat.ps1` | 退出码 0 | 面板 | `P1/P1-08/` |
| P1-09 | 单服务 | 无 | `scripts/Test-DbOptionDrift.ps1` | 无漂移 | backend | `P1/P1-09.log` |

### 3.3 P2

| 编号 | 形态 | 前置与样本 | 执行 | 通过标准 | 责任 | 证据 |
|---|---|---|---|---|---|---|
| P2-01 | 隔离多服务 | E3D 3.1，本机配置 `output/increment-suite/local.json` | `scripts/e3d/increment_suite/` 的 `Invoke-SuiteAll.ps1` | 四重裁决全过，见 `NOTES.md` | backend | `P2/P2-01/` |
| P2-02 | 隔离多服务 | E3D 3.1，真库 | `aios-database rvm-check --all-desi` | 全部根为 pass 或 empty，退出码 0 | backend | `P2/P2-02/summary.json` |
| P2-03 | 隔离多服务 | 规则包与真库 | `Invoke-AllRuleOracles.ps1`、`Invoke-LayoutRuleSuite.ps1` | 全部 oracle 一致 | backend | `P2/P2-03/` |
| P2-04 | 隔离多服务 | rocksdb 真库 8000 | `scripts/Verify-RocksDb8000.ps1`、`Verify-7997Generation.ps1` | 退出码 0 | backend、database | `P2/P2-04/` |
| P2-05 | 隔离多服务 | 两个站点 | `crates/aios-relay/tests/two_site_e2e.rs` 的实机版，加面板 `walk-collab` | 对账清单一致，自有库零覆盖 | backend、面板 | `P2/P2-05/` |
| P2-06 | 隔离多服务 | PMS 模拟器 | plant3d-web `test:pms:cdp:full` | 退出码 0 | frontend | `P2/P2-06/` |
| P2-07 | 隔离多服务 | 离线包 | plant3d-web `scripts/test-offline-deploy.ps1`；gen-model `scripts/Verify-OutOfBox.ps1` | 开箱即起，健康检查全绿 | 全部 | `P2/P2-07/` |

## 4. 跨服务黄金链路

五条链路这一版都没有试跑。步骤引用的入口都在盘点里。

### G1 配置与元规则变更热生效

- 前置：隔离栈，database 为 rocksdb 档，rs_server 与 backend 都起着。
- 步骤：经面板 `meta-rules` 组改一条元规则并发布。不重启任何服务。再经后端 `rule-check` 组对同一构件发起一次校验。
- 通过标准：rs_server 的 `/api/v1/meta-rules/state` 版本号加一；校验结果按新规则变化；面板与 plant3d-web 显示一致；全程没有进程重启。
- 入口：`tools/deploy-dash/tests/meta-rules-e2e.ps1`。
- 责任：面板、rs_server、backend。证据：`golden/G1/`。

### G2 E3D 增量入库到房间重建，再到前端 3D 刷新

- 前置：隔离栈，一个可写的 E3D 测试工程或回放种子。
- 步骤：在 E3D 里改一个跨房间的构件并 SAVEWORK，或回放等价窗口。等后端增量任务结束。
- 通过标准：`dbnums` 的数据水位与模型水位都到新会话；`room_relate` 逐边与全量重建基线一致；`ws` 推出更新事件；plant3d-web 不刷新页面就显示新位置。
- 入口：`Invoke-SuiteWeb.ps1`、`Invoke-WebLeg.ps1`、`Run-L2Replay.ps1`。
- 责任：backend、frontend。证据：`golden/G2/`。

### G3 rocksdb 与 mem 档的校审持久闸联调

- 前置：同一份二进制，分别以 mem 档和 rocksdb 档各起一次。
- 步骤：两档下各走一遍校审的建单、批注、附件上传。
- 通过标准：mem 档四个前缀整域 503；rocksdb 档全部成功，重启后数据还在；默认配置里没有逃生门环境变量。
- 入口：没有现成的一键入口，是空白。
- 责任：backend、database、frontend。证据：`golden/G3/`。

### G4 带历史状态的原地升级与回滚

- 前置：上一个发布版本的隔离栈，库里有真实历史数据。
- 步骤：经面板 `upgrade` 组升级到候选版本。验证。再回滚到上一版。
- 通过标准：升级后 `storage-version` 与数据水位不倒退；回滚后旧版本能读同一份库；代理自升级后面板不断连。
- 入口：`tools/deploy-dash/tests/upgrade-e2e.ps1`、`storage-compat.ps1`、`walk-compat-old.json`、`walk-compat-new.json`。
- 责任：面板、backend、database。证据：`golden/G4/`。

### G5 进程强杀自愈与安全红线

- 前置：隔离栈，watchdog 开着。
- 步骤：依次强杀 database、backend、rs_server。每次等 watchdog 拉起。期间从非回环地址调一次规则包写接口。
- 通过标准：每个进程在 watchdog 的时限内恢复，`health` 回到就绪；实例锁没有残留；非回环写返回 403 `rule_check.loopback_only`；日志里没有口令。
- 入口：`tools/deploy-dash/tests/walk-watchdog.json`、`Test-SuiteProcessTree.ps1`。
- 责任：面板、backend。证据：`golden/G5/`。

## 5. 每次发版的执行顺序

1. 冻结候选提交，记下五个仓的提交号。
2. 重跑两个盘点脚本，再跑 `--check`。新增的路由组或视图区没有进本文件时，先补本文件。
3. 跑 P0。任何一项失败就停。
4. 构建发布二进制与离线包。
5. 跑 P1。
6. 大版本或核心引擎改动时，起隔离多服务栈，跑 G1 到 G5 和 P2。
7. 汇总 `summary.json`，按下面的规则放行。

放行规则（待你在第 9 节拍板的地方用了默认值）：

- P0 全绿才放行，不接受豁免。
- P1 失败默认阻断。豁免要写明失败项、原因、责任人、补救期限，记在 `waivers.md`。
- P2 与黄金链路只在触发时要求全绿。

## 6. 证据目录

```text
output/release-acceptance/<版本号>/
  commits.json          五个仓的提交号与未提交文件数
  inventory.json        当次盘点
  P0/  P1/  P2/         每项一个日志或子目录，文件名用验收项编号
  golden/G1 ... G5/     每条链路的请求、响应、截图
  summary.json          每项的命令、退出码、耗时、结论
  waivers.md            豁免记录，没有就不建
```

## 7. 这一版的试跑结果

全部实测，2026-12-08，本机。记录在 `output/release-acceptance/runs/20261208-trial1/`。

| 入口 | 命令 | 耗时 | 结果 |
|---|---|---|---|
| 面板前端单测 | `bun run test` | 7 秒 | 通过，49 个文件 |
| 面板类型检查 | `bun run typecheck` | 6 秒 | 通过 |
| 面板页面契约 | `bun run dom:check` | 不到 1 秒 | 通过，id 300/300 |
| 面板构建门 | `bun run gate` | 1 秒 | 通过，两次构建一致 |
| 便携增量 Python 测试 | `python -m unittest tests/python/test_portable_increment.py` | 3 秒 | 通过，30 条，跳过 1 条 |
| 仓库不变量 | `python scripts/check_repo_invariants.py` | 1 秒 | 通过，4340 个文件 |
| 前端类型检查 | `bun run type-check` | 25 秒 | 通过 |
| 前端 `src/api` 单测 | `bun x vitest run src/api` | 2 秒 | 通过，10 个文件 |
| rs-server 前端单测 | `bun run test` | 7 秒 | 通过，92 个文件 |
| 面板协议 crate | `cargo test -p deploy-dash-proto --offline` | 未记到 | 单测与 fixtures 在日志里通过，文档测试时被工具的时限打断 |
| 增量控制面 crate | `cargo test -p aios-increment --lib --offline` | 未跑 | 排在后面，没轮到 |

结论：

- 本机没有 `npm`，`bun` 能替它跑上面全部前端脚本（实测）。`web-vue` 的 `check` 脚本里写死了 `npm run`，在本机不能直接用。
- 九个已计时的入口合计约 52 秒。所以前端与脚本类的 P0 可以每次提交都跑。
- Rust 套件的耗时这一版没量出来。它决定 P0 的总时长，要单独量。
- 没有发现已漂移的基线。这只说明跑过的九项是绿的。
- 隔离多服务栈的最小启动组合与耗时没有试。

## 8. 自动化缺口，按投入产出排序

| 序 | 缺口 | 依据（实测） | 建议 |
|---|---|---|---|
| 1 | 没有统一总控 | 五个仓各跑各的 | 把 `scripts/Invoke-ReleaseAcceptanceTrials.ps1` 扩成按编号跑 P0 与 P1，并写 `summary.json` |
| 2 | 持久化闸没有一键验收 | P0-09 与 G3 无入口 | 写一个起 mem 档后端、打四个前缀的脚本 |
| 3 | 后端 `rule-check` 路由 | 24 条里 12 条无人提到 | 给路由层补 HTTP 级测试 |
| 4 | 后端 `setup` 配置向导 | 8 条里 6 条无人提到 | 同上 |
| 5 | 面板 `meta-rules` 视图 | 8 个文件 0 个有测试；路由 7 条无人提到 | 补组件测试与走查 |
| 6 | 面板 `collab` 视图 | 28 个文件 4 个被点名 | 补组件测试 |
| 7 | rs-server 没有 CI | 盘点里零个工作流 | 加一个跑 `cargo test` 与 `web/metadata` 测试的工作流 |
| 8 | plant-ui 只有发布工作流 | `release.yml` 一个作业 | 加测试作业 |
| 9 | `rvm-check` 路由没有 Rust 测试 | 11 条，Rust 提到 0 | 补路由层测试，引擎已有 159 个 |
| 10 | 凭据扫描 | P0-08 无入口 | 接进 `check_repo_invariants.py` |
| 11 | 连接恢复 | 无专门入口 | 在隔离栈里杀 database 再起，断言后端恢复 |
| 12 | rs-server 路由盘点不全 | 脚本只数到 19 条 | 让盘点脚本认它的声明写法 |

## 9. 留给你拍板的事

试跑定不了的，列在这里。括号里是本文件暂用的默认值。

1. 单次常规发版可接受的验收总时长上限。（未定。Rust 套件量完再给建议。）
2. E3D 增量套件、全专业规范规则、RVM 对拍是否只在大版本触发。（是，都在 P2。）
3. P1 失败是否允许签字豁免，P2 呢。（P1 可豁免并留档，P0 不可。）
4. 是否还保留旧版 `dashboard.html` 的对拍。（保留，`gate` 与 `dom:check` 还在核它。）
5. 目标环境矩阵，Windows 与 Linux 各验到哪一层。（未定。CI 里两边都有构建，Linux 上没有测试作业。）
6. 是否把统一总控脚本做出来。（建议做，见缺口第 1 项。）
7. 前端脚本统一用 `bun` 还是装回 `npm`。（未定。本机只有 `bun`。）
8. 有未提交改动的仓能不能作为验收基线。（不能。plant3d-web 现在有 180 个未提交文件。）

## 10. 这一版没做到的

- 五条黄金链路、全部 P1 走查脚本、全部 P2 都没有试跑。
- gen-model、rs-server、plant-ui 的 Rust 全量测试没有试跑，耗时未知。
- 矩阵里的「现有自动化」来自文件名和路径提及，没有逐个读测试内容。
- 个别入口只写了文件名，没有写全路径。全路径在 `output/release-acceptance/inventory.json` 的 `check_scripts` 里。
- P0-09 的通过标准来自 `CONTEXT.md`，没有实际起服务验证。
- G5 的 403 判据来自 `crates/aios-server/src/lib.rs` 的 `require_loopback_for_writes`，没有实际验证。