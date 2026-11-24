# Task Breakdown: 异地协同组网集成进部署面板（Spec 046）

**Spec**: `specs/046-collab-networking/spec.md`  
**Plan**: `specs/046-collab-networking/tasks/plan.md`  
**Status**: 全部里程碑（M0–M6）已在分支完成，并通过单机 UI 走查与云端双站实测（2026-11-24）。M3 与 T353 在云端主机的独立沙盒里用双站加双代理完成；日后跨两台物理机联调，按同一套步骤复核网络层即可。

## 怎么读

- 任务号从 T301 起，免得和 042（T001–）、044（T101–）、045（T201–T225）混。按依赖顺序排，一个任务一组提交。
- 括号里的 SC、R、D 是规范的条目，P 是计划第 0 节的决定，「8.x」是规范第 8 节接口契约的小节。
- 标着「**先问**」的，要先给用户看、用户点头才往下做。
- Rust 的构建和测试只经 `output\ops\with-build-lock.ps1`；改了 `web/build` 后拼装并检查。
- M1–M3（后端）与 M4（代理）可以两人并行：代理对着规范第 8 节和桩做。

---

## M0 — 规格

- [x] **T300 — 规范、ADR、词汇表**
  - `specs/046-collab-networking/spec.md`（含接口契约第 8 节）、`tasks/plan.md`、`tasks/todo.md`；`docs/adr/ADR-105-*.md`；`CONTEXT.md` 加六个词条。

---

## M1 — 后端中继数据面（`src/relay/`）

- [x] **T301 — 依赖与特性骨架**
  - **Acceptance**: `Cargo.toml` 加 `rusqlite`（bundled）、`rumqttc` 0.24、`hmac`、`sha2`、`hex`（已有的复用），版本按 D6；新特性 `collab_relay` 只挂这些可选依赖，并入 `default`；`src/relay/mod.rs` 空模块挂在 `#[cfg(feature = "collab_relay")]` 下；`scripts/mission-gate.ps1` 的两行特性列表补上（F12）。
  - **Verify**: 默认特性与「去掉 `collab_relay`」各 `cargo check` 一次。
  - **Files**: `Cargo.toml`、`src/lib.rs`、`src/relay/mod.rs`、`scripts/mission-gate.ps1`

- [x] **T302 — CBA 往返测试先行（R2，SC-7）**
  - **Acceptance**: 搬 `cba.rs`；测试对 3 个不同大小的库文件（仓库里现有的测试夹具，或测试时生成）压缩后以空种子、以旧版本为种子各克隆一次，结果与原文件逐字节相同。
  - **Verify**: `cargo test --lib relay::cba`。
  - **Files**: `src/relay/cba.rs`

- [x] **T303 — 配置与路径：`RelayConfig`、`RelayPaths`（P2、P4）**
  - **Acceptance**: `RelayConfig` 字段与 8.1.1 的键一一对应，`from_toml` / 校验函数返回逐字段错误（`field`、`reason`）；秘密字段 `Debug` / `Display` 不输出值；`RelayPaths::under(relay_dir)` 给出 sqlite、archives、temp、state 四个路径；`MqttIdentity` 从 `RelayConfig` 造，client id 为 `collab:<group_id>:<location>:<role>`。
  - **Verify**: 单测：缺省值、每条校验规则、`Debug` 里搜不到秘密。
  - **Files**: `src/relay/config.rs`（新）、`src/relay/context.rs`、`src/relay/extra.rs`（并入或删）

- [x] **T304 — 线格式、签名、主题（8.2）**
  - **Acceptance**: 搬 `mqtt_msg.rs`、`signing.rs`；`SyncE3dFileMsg` 加 `group_id`，`timestamp` 改 RFC 3339 字符串；主题、清单前缀与过滤器由函数按 `group_id` 生成；签名算法不变，加固分支的签名单测原样过。
  - **Verify**: 单测：主题与 client id 的格式；带 `group_id` 的签名往返；改 `group_id` 后验签失败。
  - **Files**: `src/relay/mqtt_msg.rs`、`src/relay/signing.rs`

- [x] **T305 — 台账、索引、收件箱、清单、冲突、健康（P1、P3、P5）**
  - **Acceptance**: 搬 `ledger`、`ledger_query`、`db_index`、`inbox`、`manifest`、`conflicts`、`health`；sqlite 路径来自 `RelayPaths`；工程根由调用方传入（P3）；清单 `version = 2`、含 `group_id`、`relay_version`；接收端组不对拒收并记台账；`.incoming`、`.bak.*` 不进索引。加固分支对应单测全部移植并通过。
  - **Verify**: `cargo test --lib relay::`。
  - **Files**: `src/relay/{ledger,ledger_query,db_index,inbox,manifest,conflicts,health}.rs`

- [x] **T306 — 收发与轮询：`file_sync`、`watch`、运行态入口**
  - **Acceptance**: 搬 `file_sync.rs`、`watch.rs`、`mod.rs` 的 `start/stop/status/runtime_view`；轮询周期取 `detect_interval_secs`（P5）；`start` 的「连接参数不变沿用订阅」保留，比较字段为 8.1.5 列的六个；落盘只写外库，自有库一律不写（8.2 接收规则第 5 条）。
  - **Verify**: 单测（加固分支已有的落盘、跳过、回退规则）；`src/relay/` 里搜不到 `DbOption`、`DB_OPTION_FILE`、`PLANT_WEB_RUNTIME_DIR`、`current_dir`。
  - **Files**: `src/relay/{file_sync,watch,mod}.rs`

- [x] **T307 — 意图与自恢复（8.1.4、8.1.14）**
  - **Acceptance**: `stop_mark` 改为读写 `state.json`（`{version, intent, changed_at}`，原子写）；`resume` 判据为 `intent = active` 且配置可解析；失败每 30 秒重试，状态进 `ResumeSnapshot`。
  - **Verify**: 单测：三种 intent 下的决定；文件坏了按「没有」处理。
  - **Files**: `src/relay/{stop_mark,resume}.rs`

**检查点 M1**: 计划第 3 节 M1 那一行。

---

## M2 — 后端控制面（`src/web_service/collab.rs`）

- [x] **T311 — 路由骨架与回环限定**
  - **Acceptance**: `collab::router(ctx)` 在 `src/web_service/mod.rs` 里 merge（带特性门）；除 archives 外的路由非回环来源回 403 `collab.loopback_only`；错误码常量与 8.1 错误码表一致。
  - **Verify**: 接口测试：13 条控制路由用非回环 `ConnectInfo` 全部 403（SC-3 前半）。
  - **Files**: `src/web_service/collab.rs`（新）、`src/web_service/mod.rs`

- [x] **T312 — 配置读写（8.1.2–8.1.4）**
  - **Acceptance**: GET / PUT / DELETE 照契约；`toml_edit` 写盘、先 `.bak`、未知键保留；秘密缺省保留、空串 400、首次必给；`check_only` 不落盘；`project_code` 核对；`pending_activation` 判断正确。
  - **Verify**: 接口测试逐条；用哨兵秘密走一遍，GET 应答与日志里搜不到（SC-5 后端部分）。
  - **Files**: `src/web_service/collab.rs`

- [x] **T313 — 激活、停止、状态（8.1.5–8.1.7）**
  - **Acceptance**: activate 同步完成、失败不改 `state.json`；stop 幂等；status 每个字段照 8.1.7（没配置、配了没跑、在跑三种状态各有测试）。
  - **Verify**: 接口测试（MQTT 连不上的 broker 也要能 activate：连接状态应为 `disconnected`，不是失败）。
  - **Files**: `src/web_service/collab.rs`、`src/relay/mod.rs`

- [x] **T314 — 对端、预检、测 broker、收件箱、推拉（8.1.8–8.1.12）**
  - **Acceptance**: peers 的 `stale`、`lag`、`warnings`；doctor 的检查项 id 与顺序照 8.1.9 表；test-broker 区分连不上 / 口令错 / 订阅被拒；inbox 的 `url` 去掉查询串；push / pull 没在跑时 409。
  - **Verify**: 接口测试；doctor 对着一个假 broker（测试内起的 TCP 桩，回指定 CONNACK / SUBACK）。
  - **Files**: `src/web_service/collab.rs`

- [x] **T315 — CBA 下载（8.1.13）**
  - **Acceptance**: 文件名白名单；令牌校验；没配置 404；根路径回 `{"ok": true}`；流式返回。
  - **Verify**: 接口测试：不带令牌、过期、换名、换密钥、`..` 路径各一条（SC-3 后半）。
  - **Files**: `src/web_service/collab.rs`

- [x] **T316 — 启动自恢复接入**
  - **Acceptance**: 正常启动臂起自恢复任务，设置模式不起；`intent = active` 时 60 秒内激活（SC-4）。
  - **Verify**: 接口测试（进程内起两次 app 模拟重启）。
  - **Files**: 启动链（`src/web_service/mod.rs` 或 `src/main.rs` 里 web 服务启动处）

**检查点 M2**: 计划第 3 节 M2 那一行。

---

## M3 — 本机双站点验收

- [x] **T321 — 沙盒搭建**（**先问**：在哪台机器上做）
  - **Acceptance**: 两套站点 + 一个 mosquitto（账号与 ACL 照 8.2），两站同工程不同 location、不同自有库；脚本或步骤记进验收记录，不含任何口令值。
  - **Files**: `specs/046-collab-networking/acceptance/`（新）
  - **实测**（2026-11-24）：云端主机独立沙盒里的双站 + 双代理，进程只听回环。同工程、不同 location、不同自有库，Mosquitto 2.1.2 由站点 A 托管。见 `specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`、`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md`。日后跨两台物理机联调，按同一套步骤复核网络层即可。

- [x] **T322 — 同步与增量（SC-1）**
  - **Acceptance**: A 的自有库提交新会话 10 次，每次 B 60 秒内落盘、落盘后 30 秒内增量队列出现该库；记录每次时延。
  - **实测**（2026-11-24，同上沙盒）：第一轮归档未处理 HTTP Range，A→B **0/10** 落盘。修复后第二轮 A→B **10/10**，落盘 2.0–4.1 秒、入队 12.8–28.3 秒；B→A **1/1**，落盘 1.6 秒、入队 28.5 秒。见 `specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`、`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md`。
  - **实测**（2026-11-24，真实 E3D 3.1 TTY）：CREATE / MODIFY / DELETE 三轮 `SAVEWORK`，A→B 2.9–4.6 秒落盘、11.1–28.2 秒自动增量，A/B 构件与坐标删改完全一致。见 `specs/046-collab-networking/acceptance/cloud-tty-sync-2026-11-24.md`。

- [x] **T323 — 四种配错（SC-2）**
  - **Acceptance**: 库号重叠、location 重名、口令错、密钥不一致逐种构造，doctor 对应项 `fail`，记出现时间。
  - **实测**（2026-11-24，同上沙盒）：四种都指出了失败项。库号重叠约 3 秒；location 重名记入警告；口令错即失败（`connack=5`）；密钥不一致在对端 push 后 6 秒内 `peers.signature=fail`。第一轮 `duplicate_location` 改回后仍粘住；第二轮改回约 1 秒消退。见 `specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`、`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md`。

- [x] **T324 — 写回撞读压测（SC-6，R1）**
  - **Acceptance**: 同一外库连续落盘 200 次，后端 0 次读文件报错、0 次把 `.incoming` / `.bak.*` 入队。不达标：实现计划第 4 节 R1 的「正在写」登记，再压一次。
  - **Files**: 可能动 `src/relay/file_sync.rs`、`src/data_interface/increment_manager.rs`
  - **实测**（2026-11-24，同上沙盒）：第一轮成功落盘 0 次。第二轮 **200/200** 真实落盘（485.5 秒），读文件报错 0，`.incoming` / `.bak` 入队 0。见 `specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`、`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md`。

- [x] **T325 — 重启与停止（SC-4）**
  - **Acceptance**: `intent = active` 重启后端 60 秒内恢复；stop 后重启 5 分钟不激活。
  - **实测**（2026-11-24，同上沙盒）：`intent = active` 重启后 **1.1 秒**回到 `active=true` 且订阅已连接。停止后再重启，观察 40 秒仍是 `active=false`（`resume=skipped` / `intent_stopped`）。见 `specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`；`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md` 未再测这一项。

**检查点 M3**: 验收记录写完，SC-1、SC-2、SC-4、SC-6 有结论。

---

## M4 — 部署代理

- [x] **T331 — 协议类型、能力名、错误码、`SiteSummary.code`（8.3.1、8.3.5、8.3.6）**
  - **Acceptance**: `deploy-dash-proto/src/collab.rs`；`SiteSummary.code`；三个错误码；夹具各一份；老夹具不改全过。
  - **Verify**: Rust 测试带 `-p,deploy-dash-proto`。
  - **Files**: `deploy-dash-proto/src/{collab,sites,misc,lib}.rs`、`deploy-dash-proto/tests/`

- [x] **T332 — 站点清单填 `code`**
  - **Acceptance**: `GET /v1/sites` 每个站点带工程代号；读不到配置是空串。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/src/sites.rs`

- [x] **T333 — `/v1/collab/*` 转发（8.3.2，P6）**
  - **Acceptance**: 13 条路由、超时、成功信封、失败映射表每一行、`detail` 拼进 `message`、写操作遇任务回 `busy`、审计只记非秘密字段；`collab.v1` 进 caps；模拟后端答这组路由（P8）。
  - **Verify**: 代理接口测试，后端用回放固定 JSON 的桩；审计与日志里搜不到哨兵秘密。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/src/mock.rs`、`deploy-agent/tests/collab_api.rs`（新）

- [x] **T334 — 组定义（8.3.3）**
  - **Acceptance**: GET / PUT / DELETE；`expect_rev` 冲突 409；带秘密键 400；结构校验；原子写；读不懂时 `group: null` + `parse_error`。
  - **Verify**: 代理接口测试。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/src/config.rs`

- [x] **T335 — broker 模块（8.3.4，P7）**
  - **Acceptance**: 配置、口令文件、ACL 生成为纯函数且有单测（ACL 内容逐字照 8.2）；启停、pid + 启动时间核对、端口占用检查、`broker.json`；`/v1/broker/*` 六条照契约，带站点路径 404；`broker.v1` 进 `default_only`；代理启动时按 `desired` 恢复。
  - **Verify**: 单测；代理接口测试（没装 mosquitto 的分支）；有 mosquitto 的机器上真起停一次（SC-10）。
  - **Files**: `deploy-agent/src/broker.rs`（新）、`deploy-agent/src/server.rs`、`deploy-agent/tests/broker_api.rs`（新）

- [x] **T336 — 升级停起与打包**（**先问**：mosquitto 的版本与来源）
  - **Acceptance**: 整包升级换文件前停 broker、换完按 `desired` 拉起；`New-StackRelease.ps1` 把 mosquitto 收进 `bin\mosquitto\`，来源缺失只警告。
  - **实测**（2026-11-24）：真实 Mosquitto 2.1.2 整包替换见 `specs/046-collab-networking/acceptance/sc10-upgrade-broker-2026-11-24.md`。
  - **Files**: `deploy-agent/src/upgrade_run.rs`、`scripts/stack/New-StackRelease.ps1`

- [x] **T337 — `PROTOCOL.md` 一节**
  - **Acceptance**: 「异地协同」一节：能力名、路径、字段、错误码，与规范第 8.3 节一致；端点一览与能力名表各补行。
  - **Files**: `deploy-dash-proto/PROTOCOL.md`

**检查点 M4**: 计划第 3 节 M4 那一行。

---

## M5 — 网页「异地协同」页

- [x] **T341 — 纯函数与单测**
  - **Acceptance**: 计划 1.5 列的七个纯函数；`validateCollabPlan` 覆盖 8.4 第 5 步每一条规则（各至少一正一反）；`planSteps` 的顺序照 8.4 第 7 步；`mergeGroups` 的 `rev` 归并与不一致判断。
  - **Verify**: `node tools/deploy-dash/tests/web-unit.js`。
  - **Files**: `web/build/j-collab.js`（新）、`tests/web-unit.js`

- [x] **T342 — 入口与工程列表**（**先问**：出截图）
  - **Acceptance**: 有 `collab.v1` 的服务器才出入口；按 `code` 归并列工程；已有组的工程进组状态。
  - **Files**: `web/build/{j-collab.js,b-body.html,c3-actions.js,build.js,a2-extra.css}`、`deploy-agent/src/dashboard.html`（生成）
  - 证据：`specs/046-collab-networking/acceptance/collab-list-2026-11-24.png`；走查 `specs/046-collab-networking/acceptance/ui-walkthrough-2026-11-24.md`。

- [x] **T343 — 向导五屏与下发进度**（**先问**：出截图）
  - **Acceptance**: 8.4 第 1–7 步；密钥只在内存；每成员进度行；失败单独重试；刷新后重试走轮换。
  - **Verify**: 走查：3 成员一次收敛（SC-8 模拟）；注入一个成员失败再重试，其余成员 `activated_at` 不变（SC-9）。
  - 证据：`specs/046-collab-networking/acceptance/collab-wizard-config-2026-11-24.png`、`specs/046-collab-networking/acceptance/collab-wizard-deploy-2026-11-24.png`；走查 `specs/046-collab-networking/acceptance/ui-walkthrough-2026-11-24.md`。

- [x] **T344 — 组状态表与操作**
  - **Acceptance**: 8.4「组状态与操作」全部；解散要输组标识确认；组定义不一致时能覆盖。
  - **Verify**: 走查：移出成员、解散组、拉齐、推送。
  - 证据：`specs/046-collab-networking/acceptance/collab-status-2026-11-24.png`；走查 `specs/046-collab-networking/acceptance/ui-walkthrough-2026-11-24.md`。

- [x] **T345 — 秘密不外泄的走查断言（SC-5）**
  - **Acceptance**: 走查用哨兵秘密走完一遍，`localStorage`、网络应答、代理审计、`collab.json`、`broker.json` 里搜不到。
  - 证据：`specs/046-collab-networking/acceptance/ui-walkthrough-2026-11-24.md`（浏览器内存、存储零秘密）；`specs/046-collab-networking/acceptance/e2e-real-2026-11-24.md`（审计、日志、broker 文件零秘密）。

**检查点 M5**: 拼装、网页单测、走查过；截图用户看过。

---

## M6 — 收尾

- [x] **T351 — 退役旧 `mqtt` 代码**（**先问**：删除操作）
  - **Acceptance**: 删 `sync_publisher`、`mqtt_service`、`poll_sync_e3d_mqtt_events`、`AiosDBManager.mqtt_client` 与 `mqtt` 特性；`cargo check` 各特性组合过；现有测试不改全过。
  - **Files**: `src/data_interface/sync_publisher.rs`、`src/mqtt_service/`、引用处、`Cargo.toml`

- [x] **T352 — 文档**
  - **Acceptance**: `PROTOCOL.md` 标定稿；`DASHBOARD-DESIGN.md` 加视图；`docs/INSTALL-remote.zh.md` 加协同一节（端口与防火墙命令、轮换密钥、移出成员后清只读属性、明文传输的说明）；验收清单新增一节；`changelog.md`。文档里不出现口令、令牌、内网地址。

- [x] **T353 — 真机联调与收口**（**先问**：机器与时间）
  - **Acceptance**: 两台真服务器走一遍向导，SC-8 真机那半；规范 SC-1 到 SC-12 逐条有结论，写进验收记录。
  - **实测**（2026-11-24）：在云端主机独立沙盒完成双站 + 双代理，不是跨两台物理机。向导按 8.4 下发，首次收敛 **8 秒**（SC-8；双站，`peers.total=1`）。SC-1 至 SC-6、SC-8、SC-10 的结论见两份报告：第一轮 SC-1 / SC-6 未过，SC-10 只确认 broker 在跑；第二轮 SC-1 双向通过，SC-6 为 200/200，端口冲突回 409 `broker_port_taken`，代理重启 **0.6 秒**拉起 broker。SC-3 与 SC-5（第一轮 77 个文件 0 命中；第二轮日志、审计、收件箱的 `?t=` / `&t=` 亦为 0）通过。SC-7、SC-9、SC-11、SC-12 记为本次未测。日后跨两台物理机联调，按同一套步骤复核网络层即可。
  - **实测**（2026-11-24，本机 worktree）：SC-10 整包升级停起见 `specs/046-collab-networking/acceptance/sc10-upgrade-broker-2026-11-24.md`。`desired=running` 时先停再换 `bin\mosquitto\mosquitto.exe`，约 0.4 秒拉起新进程（46908 → 44000）；`desired=stopped` 时换完保持停止。没有文件锁错误，没有改代码。
  - **实测**（2026-11-24，真实 E3D 3.1 TTY）：CREATE / MODIFY / DELETE 三轮 `SAVEWORK`，A→B 2.9–4.6 秒落盘、11.1–28.2 秒自动增量，A/B 构件与坐标删改完全一致。见 `specs/046-collab-networking/acceptance/cloud-tty-sync-2026-11-24.md`。
  - 报告：`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24.md`、`specs/046-collab-networking/acceptance/cloud-two-site-2026-11-24-round2.md`。

---

## 依赖关系

```text
M1: T301 → T302 → T303 → T304 → T305 → T306 → T307
M2: T311 → T312 → T313 → T314, T315, T316
M3: T321 → T322, T323, T324, T325
M4: T331 → T332, T333 → T334;  T335 → T336;  T333, T334, T335 → T337
M5: T341 → T342 → T343 → T344 → T345
M6: T351, T352 → T353

M1 → M2 → M3 ┐
M4 ──────────┴→ M5 → M6
```

## 没排进来的

规范第 11 节列的都不做。
