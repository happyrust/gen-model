# Implementation Plan: 异地协同组网集成进部署面板（Spec 046）

**Spec**: `specs/046-collab-networking/spec.md`  
**Status**: 已写（2026-11-23）。规范已批准、接口契约（规范第 8 节）已定稿；M0 完成，M1 起等开工  
**范围**: 规范的 M1–M6：后端中继数据面与控制面、本机双站点验收、代理协议与转发、代理托管 mosquitto、网页「异地协同」页、旧代码退役与文档  
**Baseline**: gen-model `refactor` 分支 `ec78155d5`（2026-11-23）；加固分支源码见规范文首。路径不带前缀的是 gen-model 仓库根；`deploy-agent/`、`deploy-dash-proto/`、`web/`、`tests/` 开头的省掉了 `tools/deploy-dash/`；`hardening:` 开头的指 `plant-web-server-hardening` 工作树

---

## 0. 已采用的决定

规范第 5 节 D1–D6 照做。下面是写计划时定的细节，每条带理由，可以改。

| # | 决定 | 理由 |
|---|---|---|
| P1 | 台账、收件箱、文件索引、对端清单、hash 缓存合进一个 `relay.sqlite` | 加固分支 `db_index.sqlite` 与台账分两份只是历史原因；一份文件好备份、好删。合并阻力大（表名冲突）就退回两份，同放 `relay/` 目录，不影响契约 |
| P2 | 中继的配置结构叫 `RelayConfig`，取代加固分支 `DbOption` + `RelayExtra` 两份 | 规范 8.1.1 的键就是它的字段；`MqttIdentity` 从它造 |
| P3 | 中继拿工程根走后端已有的工程目录解析（MDB 闭包 / 成员绑定那套），不再读 `included_projects` | 后端已经知道工程在哪；`included_projects` 在 gen-model 已退役 |
| P4 | 全局运行态仍是进程级 `static RUNTIME`，但所有路径（relay 目录、archives、temp、sqlite）从 `RelayPaths` 显式传入 | 测试要能在临时目录里起多份；去掉 cwd 假设 |
| P5 | 轮询周期从 `relay.toml` 的 `detect_interval_secs` 读，不再查 `remote_sync_env_config` 表 | 没有环境卡了 |
| P6 | 代理转发统一走一个 `forward_collab(site, method, path, body, timeout)`，不逐路由手写 | 13 条路由行为一样，只差超时和审计 |
| P7 | 代理托管 mosquitto 用「代理拉起的独立进程 + `broker.json` 记 pid 和启动时间」，不装成 Windows 服务 | 与 stack 管服务的做法一致；装服务要管理员权限，代理平时没有 |
| P8 | 模拟代理（mock）里协同接口用内存假实现，状态能被走查驱动（连上、断开、对端出现、冲突） | 网页走查不依赖真后端和真 broker |

---

## 1. 实现路线

### 1.1 M1 后端中继数据面（`src/relay/`）

从 `hardening:src/relay/` 搬这 17 个文件：`mod` `context` `extra` `mqtt_msg` `signing` `cba` `file_sync` `watch` `db_index` `ledger` `ledger_query` `inbox` `manifest` `conflicts` `resume` `stop_mark` `health`。`monitor/`、`runtime_config.rs` 不搬（后者是往 `DbOption.toml` 写 env 的那段，我们不需要）。

改造点，按「先编过、再改语义」两步：

1. **编过**：`aios_core::options::DbOption` 换成 `RelayConfig`（P2）；`aios_core::Datetime` 换成 `chrono::DateTime<Utc>`；`monitor::clock::Clock` 留一个最小 trait 在 `health.rs` 里；依赖按 D6 对齐。
2. **路径显式化**（P4）：`assets/archives`、`assets/temp`、`deployment_sites_sqlite_path`、`db_index` 路径、`relay_operator_stop.json` 全部从 `RelayPaths { root, sqlite, archives, temp, state }` 来。
3. **主题与身份**：`Sync/E3d` → `Sync/E3d/<group_id>`；清单前缀与过滤器带组；client id 改成 `collab:<group_id>:<location>:pub|sub`；消息和清单加 `group_id`，清单 `version = 2`、`pws_version` → `relay_version`；接收端加「组不对拒收」（规范 8.2 接收规则第 3 条）。
4. **意图**：`stop_mark` 改成读写 `state.json`（规范 8.1.4）；`resume` 判据从「账面有 active 环境」改成「`intent = active`」。
5. **扩展键**：`extra.rs` 的环境变量覆盖去掉（规范 8.1.1 末段）。
6. **工程根**（P3）：`derive_project_roots` 改成接后端给的工程根列表。

随文件带过来的单测一并移植；新增 CBA 往返测试（规范 SC-7）。

### 1.2 M2 后端控制面（`src/web_service/collab.rs`）

- 照 `src/web_service/setup.rs` 的 `router()` 写法，自带状态 `CollabCtx { paths, backend_project_code, backend_project_name, http_port }`，在 `src/web_service/mod.rs` 里 `merge`，外面包 `#[cfg(feature = "collab_relay")]`。
- 回环判定写成一个提取器或中间件，挂在除 archives 外的子路由上（规范 8.1 通用规则）。
- `relay.toml` 读写用 `toml_edit`，写前 `.bak`，照 setup 的写法。秘密字段的「缺省保留」在合并时处理。
- 错误走 `ApiError::coded`，码见规范 8.1 错误码表。
- archives 下载用流式读文件；令牌校验调 `relay::signing::verify_download`。
- 启动自恢复挂在正常启动臂里（设置模式不起），`tokio::spawn`。
- `Cargo.toml`：`collab_relay = ["dep:rusqlite", "dep:rumqttc", ...]` 并入 `default`；`scripts/mission-gate.ps1` 的两行特性列表补上。

### 1.3 M3 本机双站点验收

照 `scripts/stack/stack.sandbox.example.toml` 起两套站点（不同端口、不同工作目录，同一份工程拷两份），本机起一个 mosquitto（手工配，账号 + ACL 照规范 8.2）。两站都用回环地址做 `advertise_base` 和 `broker_host`。逐条验 SC-1、SC-2、SC-4、SC-6，写验收记录。

### 1.4 M4 部署代理

- **协议**（`deploy-dash-proto/src/collab.rs`，新）：规范 8.3.6 的类型与常量；`SiteSummary` 加 `code`；`misc.rs` 错误码加三个；`PROTOCOL.md` 加一节；夹具。
- **转发**（`deploy-agent/src/server.rs`）：路由表里加 `/v1/collab/*`；`forward_collab`（P6）复用 `send_backend_json`，加查询串透传、超时参数、4xx 映射、`detail` 拼进 `message`；`collab.v1` 进 caps；审计按规范 8.3.2 只记非秘密字段。
- **组定义**：`config.rs` 加 `collab_json(root)` 路径；`GET/PUT/DELETE /v1/collab/group`，`expect_rev` 比较、秘密键拒收、结构校验；写盘先临时文件再改名。
- **broker**（`deploy-agent/src/broker.rs`，新）：配置生成（纯函数，可单测）、`mosquitto_passwd` 调用、ACL 生成、启停、pid 与启动时间核对、端口占用检查（取占用者 pid 和程序名）、`broker.json` 读写、代理启动时恢复、防火墙命令文本；`/v1/broker/*` 路由只认不带站点的路径；`broker.v1` 进 caps 的 `default_only`。
- **升级**：`upgrade_run.rs` 换文件前停 broker、换完按 `desired` 拉起。
- **打包**：`scripts/stack/New-StackRelease.ps1` 把 mosquitto 收进 `bin\mosquitto\`（来源目录做参数，缺了只警告不失败）。

### 1.5 M5 网页

- 新片段 `web/build/j-collab.js`；`b-body.html` 加视图容器；`c3-actions.js` 的 `VIEWS` 加 `collab`；`build.js` 的 `JS_MODULES` 加新片段。
- 纯函数（进 `tests/web-unit.js`）：`collabCandidates(servers)`（按 `code` 归并）、`validateCollabPlan(plan)`（规范 8.4 第 5 步全部规则，返回逐条错误）、`defaultLocation(server, site)`、`brokerHostFor(member, broker)`、`planSteps(plan)`（下发编排，返回有序步骤表）、`convergence(statuses, peers, n)`、`mergeGroups(groups)`（按 `rev` 归并、找不一致）。
- 视图：工程列表 → 向导五屏 → 下发进度表 → 组状态表。
- 走查场景：模拟代理上编一个 3 成员组、注入一个成员失败再重试、移出成员、解散组。

### 1.6 M6 收尾

- 退役旧 `mqtt`：`src/data_interface/sync_publisher.rs`、`src/mqtt_service/`、`poll_sync_e3d_mqtt_events`、`AiosDBManager.mqtt_client`、`Cargo.toml` 的 `mqtt` 特性。**删除前单独问用户**。
- 文档：`deploy-dash-proto/PROTOCOL.md`（定稿标记）、`tools/deploy-dash/docs/DASHBOARD-DESIGN.md`（新视图）、`docs/INSTALL-remote.zh.md`（协同一节：端口、防火墙命令、轮换密钥、移出后清只读属性）、验收清单新增一节、`changelog.md`。

---

## 2. 并行与依赖

```text
M1 ──► M2 ──► M3
              │
规范第 8 节 ──► M4a（协议、转发、组定义）──┐
                M4b（broker）────────────┴──► M5 ──► M6
```

- M4a、M4b 对着规范第 8 节和桩做，不等 M2 的实现。M4a 的接口测试用一个回放固定 JSON 的假后端。
- M5 只依赖 M4 的模拟实现（P8）。
- M3 和 M5 的真机联调放在最后一起做一次（SC-8 真机那半）。

## 3. 检查点

| 阶段 | 检查点 |
|---|---|
| M1 | `cargo test --lib relay::` 全过（经构建锁）；CBA 往返测试过；`src/relay/` 里搜不到 `aios_core::options::DbOption`、`DB_OPTION_FILE`、`PLANT_WEB_RUNTIME_DIR`、`current_dir` |
| M2 | 后端接口测试覆盖规范 8.1 每条路由的成功与每个错误码；SC-3、SC-4 过；`--no-default-features --features <除 collab_relay 外的 default>` 编得过 |
| M3 | SC-1、SC-2、SC-4、SC-6 的验收记录写完 |
| M4 | 代理接口测试：13 条转发、组定义三条、broker 六条；SC-10 的代理测试部分；SC-11 的兼容部分 |
| M5 | 拼装、网页单测、走查过；SC-5、SC-8（模拟）、SC-9 |
| M6 | 删除经用户确认；文档与实现一致；SC-12 |

## 4. 风险落到计划上

| 规范风险 | 计划里的做法 |
|---|---|
| R1 写回撞读 | M3 先压；不够就在 `file_sync` 落盘前后登记「正在写」的路径集合，`increment_manager` 的监视回调查它跳过；`.incoming`、`.bak.*` 在监视的过滤里排除（M1 就加） |
| R2 CBA 兼容 | M1 第一件事写往返测试（T302） |
| R5 激活慢 | 代理超时 120 秒；页面超时后转轮询 `status` |
| R9 并行冲突 | 每个任务一组提交；`dashboard.html` 不手改 |

## 5. 还没定的事

1. 谁来做、什么时候开工：等用户说。
2. M3 的沙盒在哪台机器上：做之前问。
3. mosquitto 的来源（哪个版本、从哪拷进发布包）：M4b 动手时问。
4. 推送、建问题单：等用户说，之前只做本地提交。
