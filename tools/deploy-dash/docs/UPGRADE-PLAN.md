---
name: 部署面板自动升级
overview: 在部署面板和代理里加一条升级通道：本机摆好最新一套程序后，面板逐台对比清单、只传变了的文件，逐台停、换、起、检查，起不来自动换回；可以点一次，也可以对指定服务器自动。
todos:
  - id: u0-design
    content: U0 设计定稿：写 tools/deploy-dash/docs/UPGRADE-DESIGN.md（协议新增、落盘布局、换文件日志格式、失败处理表），proto 加 upgrade.rs 的类型和夹具
    status: completed
  - id: u1-agent-transfer
    content: U1 代理传输：现状清单、升级会话、分块上传（可续传、按 sha256 核对）、升级密钥验签、缺省关闭
    status: completed
  - id: u2-agent-apply
    content: U2 代理应用与换回：upgrade / rollback 任务（等空闲、暂停增量、停、备份换文件、起、冒烟、失败自动换回）、崩溃后照日志恢复、历史与审计
    status: completed
  - id: u3-panel-core
    content: U3 面板数据层和命令行：读来源包、算差、上传、逐台应用、先升一台、失败即停；deploy-dash.exe upgrade
    status: completed
  - id: u4-panel-ui
    content: U4 面板界面：升级抽屉（预览、勾选、进度、结果、回到上一版、重新摆包）、服务器行上的版本徽标
    status: pending
  - id: u5-agent-self
    content: U5 代理自更新：试跑新 exe、改名替换、交接端口、起不来自动换回
    status: pending
  - id: u6-auto
    content: U6 自动：盯来源包，变了就给标了「自动」的服务器升级，在忙的跳过重试
    status: pending
  - id: u7-accept
    content: U7 验收与文档：本机两套沙盒（含故障注入）、云服务器真网络实测、INSTALL-remote.zh.md 与 UPGRADE-API.md 落地、主仓打包与 CI 门禁
    status: in_progress
isProject: false
---

# 部署面板自动升级：把本机最新程序补丁到所有服务器

> **主仓落地进展**：本线 U0–U3 与 Web 单服务推送升级已迁入主仓 `tools/deploy-dash/`；`scripts/stack/New-StackRelease.ps1` 已支持一并打包 `deploy-dash.exe` / `deploy-dash-agent.exe` 并记录 `agent` 元数据；测试脚本假成功治理、CI 门禁（`.github/workflows/windows-tests.yml`）与 `INSTALL-remote.zh.md` / `UPGRADE-API.md` 已同步更新。

## 目标

在本机面板上点一次（或让它自动），把本机摆好的最新一套程序推到服务器列表里的每一台：只传变了的文件，逐台停、换、起、检查，起不来就自动换回原来那一版。代理自己的 exe 也走这条路。

- **升级什么**：发布包里的程序和静态文件（后端、rs-server、数据库程序、两个网页、schema、stack 脚本），外加代理 exe。
- **不动什么**：`stack.toml`、库数据、E3D 项目文件、日志、令牌。清单以外的文件一律不碰。
- **管哪些部署**：由发布包装出来、代理以正常身份管着的。「只看」的那种和手工装的老部署（云服务器上原有那套 AMS）要先换成发布包形态，另算。

## 现成能用的，和还缺的

- **清单已经有了**。包里的 `release.json` 记着约 450 个文件（共 586 MB），每个带字节数和 sha256；8 个部件各带版本和「是不是没提交的代码编的」。一项长这样：

```json
{"path":"安装和测试说明.md","bytes":44465,"sha256":"624c364b…6492b7d"}
```

- **摆包脚本已经有了**。[scripts/stack/New-StackRelease.ps1](../../../scripts/stack/New-StackRelease.ps1) 加 `-NoZip`：照说明文件把本机各部件的最新产物摆成包目录、写清单，不编译；它会把后端配置模板里的口令清空，清不干净就不出包。现已扩展支持通过 `deploy_dash_exe` / `deploy_agent_exe` 一并将 `deploy-dash.exe` 与 `deploy-dash-agent.exe` 打入包目录并记录 `agent` 元数据。
- **代理已经有**：任务机制（同一时刻只跑一个，带进度、输出、结果落盘）、审计、能力清单 `caps`、增量开关。
- **规划初期的三处缺口（现已按 Phase 1–4 逐步补齐）**：
  - 请求体默认上限 1 MB（[http.rs](../deploy-agent/src/http.rs)），现已为 `/v1/upgrade/sessions/*/blobs/*` 放宽至 8 MB、`/v1/services/upload` 放宽至 4 MB；
  - `stack.ps1` 仍保持核心启停/初始化职责，`deploy-agent` 通过 `stack_cli.rs` 与 `__lib` 契约编排升级；
  - 发布包现已支持携带代理 exe。

## 流程

```mermaid
flowchart LR
  subgraph localSide [本机]
    builds["各工程的构建产物"] --> stage["摆包：New-StackRelease -NoZip"]
    stage --> sourcePkg["来源包（带 release.json）"]
    sourcePkg --> panel["面板：逐台对比清单"]
  end
  subgraph serverSide [每台服务器上的代理]
    inventory["现在装的是什么"]
    session["升级会话：暂存并校验"]
    applyStep["停 → 备份并换文件 → 起 → 检查"]
    rollbackStep["没过：自动换回"]
  end
  panel -->|"问现状"| inventory
  panel -->|"只传不同的文件"| session
  panel -->|"下任务 upgrade"| applyStep
  applyStep -->|"没过"| rollbackStep
```

1. **摆包**（本机）：面板调摆包脚本得到来源包目录；前面可以挂一条你自己的编译命令。来源也可以直接指一个解开的发布包。
2. **预览**：面板问每台代理现在装的是什么（代理按磁盘上的实际文件算，带缓存），列出每台要换哪些部件、传多少 MB、要不要停服务，并标出：在忙、代理太老、没开升级、这台不收这个渠道、文件被人改过。
3. **传**：只传服务器上没有的内容，每块不超过 8 MB，断了接着传，传完按 sha256 核对。不影响在跑的服务，可以两台同时传。
4. **换**（一台一台来）：等后端空下来 → 记下并暂停增量 → `stack down` → 旧文件挪进备份、新文件就位 → `stack up` → `stack smoke` 0 级 → 恢复增量开关。哪一步没过就自动换回并重新起来。只有网页文件变的时候不停服务。
5. **代理自更新**（放最后）：先试跑新 exe，再改名替换、交接端口；新的 20 秒内没应答，旧的自己换回来接着干。

预期（按今晚量到的数）：后端 exe 224 MB，云服务器上行 4–7 MB/s，传一次约 1 分钟；整套停再起约 1 分钟不可用。

## 协议新增（只加不改，`schema` 仍是 1）

类型放 [upgrade.rs](../deploy-dash-proto/src/upgrade.rs)（参见 [lib.rs](../deploy-dash-proto/src/lib.rs)），路由接在 [server.rs](../deploy-agent/src/server.rs) 路由表后：

- `GET /v1/upgrade/inventory`：现在装的包、各部件版本、文件清单、代理 exe 的版本和种类、升级开没开。
- `POST /v1/upgrade/sessions`：开会话，回会话号和一次性随机数。`PUT …/<id>/manifest`：交清单和签名，回「还缺哪些内容」。
- `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>`：传一块。只对这一条路由把请求体上限放到 8 MB。
- `POST /v1/jobs`：`kind` 加 `upgrade`、`rollback`、`upgrade_agent`，结果里带升级报告。
- `GET /v1/upgrade/history`：最近几次升级。
- `caps` 加 `upgrade.v1`。老代理没有这一项，面板显示「这台的代理不支持升级」。

```rust
/// 清单里的一个文件（同 release.json 的 files 一项）。
pub struct UpgradeFile { pub path: String, pub bytes: u64, pub sha256: String }

/// `PUT /v1/upgrade/sessions/<id>/manifest` 的清单。
pub struct UpgradeManifest {
    pub release: ReleaseId,            // name / version / channel / created_at
    pub components: Vec<ComponentId>,  // id / version / sha256 / dirty
    pub files: Vec<UpgradeFile>,
    pub agent: Option<AgentExe>,       // 代理 exe：version / kind / bytes / sha256
}
```

## 代理一侧（[deploy-agent](../deploy-agent/src/lib.rs) 模块）

- **落盘**：`<根>\run\gui\upgrade\<会话>\` 下 `blobs\`（按 sha256 存）、`backup\`（换下来的旧文件）、`journal.jsonl`（每挪一个文件先记一行）、`report.json`。留最近 2 次的备份。
- **路径把关**：清单里只许相对路径；带 `..`、盘符、冒号、设备名的整份拒绝；`stack.toml`、`run\`、`logs\` 和库数据目录不许出现；只删「旧清单里有、新清单里没有」的文件。
- **崩溃恢复**：代理起来时发现上次的日志没走完，就照日志换回，并发一条通知。
- **库版本**：新后端起来后，健康里的库版本对不上（`old` / `newer`）时，缺省当作没过、自动换回。预览里勾了「这一版要重建库，我知道」才留下，之后照现有的「升级数据库」走。
- **渠道**：`agent.toml` 的 `[upgrade] accept_channels`。正式服务器可以只收 `release`，挡住测试包和没提交的代码编出来的包。
- **磁盘**：开会话时就算好要多少空间（要收的加备份），不够直接拒绝。
- **自更新**：接在 [headless_agent.rs](../deploy-dash/src/headless_agent.rs) 和面板 exe 的 `--agent` 两种身份上，换的都是「正在跑的这个 exe 文件」。

## 面板一侧（[deploy-dash](../deploy-dash/src/main.rs)）

- **数据层** [upgrade.rs](../deploy-dash/src/data/upgrade.rs)：读来源包、算差、上传（重试、续传）、逐台应用、汇总报告。连接沿用 [remote.rs](../deploy-dash/src/data/remote.rs)。
- **存档** [client_store.rs](../deploy-dash/src/client_store.rs)：每台多存升级密钥（和令牌一样加密存）、是否自动升级。老存档照样读得了。
- **界面** `src/ui/upgrade.rs`（新）：
  - 汇总条上「升级…」；服务器行上的版本徽标（最新 / 落后几个部件 / 不支持）。
  - 升级抽屉：来源包、每台一行的预览和勾选、「先升第一台，好了再继续」、进度、结果、「回到上一版」、「重新摆包」。
- **命令行**：`deploy-dash.exe upgrade --source <目录> --all|--servers a,b [--canary] [--yes] [--json]`。给脚本用，也是自动模式的底子。
- **自动**：盯来源包的 `release.json`，变了并稳定 30 秒后，只给标了「自动」的服务器升级；在忙的跳过，过一会儿再试。面板开着（或 `upgrade --watch` 在跑）才生效。
- **配套代理**：面板旁边放同一版的 `deploy-dash-agent.exe`，发现服务器上的代理旧了就在预览里提示一起升。

## 安全

- 能往服务器推 exe，等于能在服务器上跑任意程序。所以缺省关着：服务器上生成了升级密钥才算开。
- 升级密钥只用来给清单签名（HMAC-SHA256，连同代理给的一次性随机数），从不在网上传。现在的协议是明文的，令牌可能被同网段抓到；光有令牌推不了程序。
- 每个文件按签过名的清单核 sha256。每次升级、换回都进审计：谁、从哪来、从哪一版到哪一版。
- 公网上的服务器照今晚的做法走 ssh 隧道。TLS 仍是第二版的事。
- 依赖只用 `tools/deploy-dash/Cargo.lock` 里已有的（`sha2`、`hmac` 等），保持离线可锁构建。

## 分期与验收

- **U0 设计定稿**：[UPGRADE-DESIGN.md](./UPGRADE-DESIGN.md)（协议、落盘布局、换文件日志格式、失败处理表）与 [UPGRADE-API.md](./UPGRADE-API.md)；proto 类型和夹具已落地。
- **U1 传输（代理）**：现状清单、会话、分块上传、验签（已落地）。
- **U2 应用与换回（代理）**：`upgrade` / `rollback` 任务、日志、崩溃恢复、历史、审计（已落地；补充二次回滚 `409 nothing_to_rollback` 校验）。
- **U3 面板数据层和命令行**：`deploy-dash.exe upgrade` 与两台沙盒端到端 [upgrade-e2e.ps1](../tests/upgrade-e2e.ps1)（已落地；补充 `nothing-to-do` / `rollback` / `upgrade-key` 场景）。
- **U4 界面**：升级抽屉与服务器版本徽标。
- **U5 代理自更新**：`upgrade_agent` 与 `--takeover` 平滑交接。
- **U6 自动**：盯来源包自动推进升级。
- **U7 验收、主仓打包、CI 与文档**：[INSTALL-remote.zh.md](./INSTALL-remote.zh.md) 与 [UPGRADE-API.md](./UPGRADE-API.md) 完成同步，`New-StackRelease.ps1` 支持工具 exe 与 `agent` 元数据，Windows CI 接入 `deploy-dash-checks`。

## 不在这一版

- TLS、按人分权（仍是第二版）。
- 二进制差分：先按文件传，量过不够再说。
- 在面板里编译：只留「摆包前先跑这条命令」的钩子。
- 接管手工装的老部署。
- ~~服务器上的正式安装（开机自启代理并自动拉起服务、无界面代理的安装命令）：今晚云测试查出现在没有现成路子。服务器重启后要有人手工把代理起起来，之后才能升它。~~ 已补（2026-11-22，规范 045）：`install-boot-start` 开机不用登录就起代理、之后每 5 分钟看一次，代理里的服务守护把上次在跑的服务起回来；无界面代理也有这几个安装命令。见 [INSTALL-remote.zh.md](./INSTALL-remote.zh.md) 2.6、2.7。重启后不登录就起的真机验收待做。
- 数据库重建本身：沿用现有的「升级数据库」。
- 升级别的电脑上的面板。

## 开工前提

- 云服务器这一轮测试已在 11-13 01:52 收工，这批文件现在没人在改，可以开工。真网络验收（U7）仍要等增量套件跑完。
- 源码里留着写了一半的「只看」驱动（`deploy-dash/src/watch.rs` 和无界面代理的 `--watch` 参数），没有单测。U1 开工时先把它关到特性开关后面，免得带进新编的代理。
- 每台服务器要手工放一次带升级能力的代理并生成升级密钥，之后才全走面板。
