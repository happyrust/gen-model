# 部署面板 · 远程监控与自动升级安装说明

- 适用源码：`tools/deploy-dash/`（`deploy-dash-proto` 协议 `schema = 1`、`deploy-agent` 代理核心、`deploy-dash` 桌面面板、`deploy-dash-agent` 无界面代理与内嵌 Web 控制台）。
- 配套发布包：由 `scripts/stack/New-StackRelease.ps1` 打包，可将 `deploy-dash.exe` 与 `deploy-dash-agent.exe` 一并打入包根目录并生成 `release.json` 中的 `agent` 与部件指纹。
- 文中地址、令牌与路径均为占位符：服务器 `192.0.2.10`、本网段 `192.0.2.0/24`、令牌 `<令牌>`、升级密钥 `<升级密钥>`、离线包解压目录 `<根>`（`stack.ps1`、`stack.toml` 所在目录）、工具目录 `<工具目录>`（通常就是 `<根>` 或面板所在目录）。

---

## 0. 组件与运行形态总览

部署工具包含两个可直接运行的可执行文件（共享同一套 `deploy-agent` HTTP 服务与 `schema = 1` 协议）：

| 程序 | 形态与定位 | 适用系统 | 含哪些能力 |
|---|---|---|---|
| `deploy-dash.exe` | GPUI 桌面面板 + `--agent` 代理身份 + `upgrade` CLI | Windows 10 / 11、Windows Server 2019+ | 桌面多机监控面板、本机代理自动拉起、`--agent` 子命令（含防火墙/自启安装、令牌、升级密钥）、`upgrade` 命令行自动升级、`--direct` 直连逃生口 |
| `deploy-dash-agent.exe` | **无界面（headless）独立代理**，不链接 GPUI 窗口与图形绘制库 | **Windows Server 2012 R2** 等老版本 Windows、或只需纯后台代理的服务器 | 后台代理服务、内嵌 Web 控制台、`show-token` / `rotate-token`、`upgrade-key`、支持 `--no-auth`、`agent_kind = "headless"`（支持协议级自更新与打包携带） |

> 协议版本：**面板与代理应保持同一发布版本**。本地预览或开发调试也可配合模拟模式 `--mock` 运行；`--direct` 仅作为不经代理直接管理本机 `stack.ps1` 的应急入口。

---

## 1. 它是什么、不是什么

### 1.1 它是什么

- 服务器上运行一个无窗口的 **stack 代理**（`deploy-dash-agent.exe --root <根>` 或 `deploy-dash.exe --agent --root <根>`）。它在服务器本机采四个服务（`database`、`backend`、`rs_server`、`frontend`）的状态、进程、磁盘和内存、读日志，通过 `stack.ps1` 执行启动/停止/初始化/自检/改配置，并在端口（缺省 `8600`）提供 HTTP/JSON 接口。
- 既可通过**桌面面板**（`deploy-dash.exe`）在「服务器列表」中添加多台服务器集中监控与自动升级，也可以直接用浏览器访问代理内置的 **Web 控制台**（`http://<服务器IP>:8600/`）。
- 服务器本机直接打开 `deploy-dash.exe`（目录旁有 `deploy-dash.real.toml` 或 `--real --stack-root <根>`）时，本机模式同样经 `127.0.0.1` 的代理工作；若代理未运行，面板会自动在后台拉起它；关闭面板时代理与四个业务服务都**继续留存运行**。
- 代理只开放白名单端点（见 `UPGRADE-API.md` 与 `PROTOCOL.md`）：不存在任意命令执行或任意文件读写接口；数据库口令、`stack.toml` 原文从不通过 HTTP 接口发出；日志中含 `password`、`token`、`v_password`、`口令`、`密码` 等敏感词的行会在代理侧整行隐去。

### 1.2 安全边界与使用前提

- **无 TLS（第一版为明文 HTTP）**：局域网或经 SSH 隧道使用，勿直接暴露在不可信公网。
- **访问令牌（`agent.token`）**：除 `GET /v1/ping`、Web 控制台静态 HTML 外，所有接口默认要求 `Authorization: Bearer <令牌>`。
- **免令牌模式（`--no-auth` / `agent.toml` 中 `no_auth = true`）的安全边界**：
  - **仅限受控内网或安全组已严格隔离来源 IP 的环境使用**。
  - **只放行只读 `GET` 接口**（看状态、看日志、查任务、看版本等）；任何写操作（`POST /v1/jobs`、`PUT /v1/config/*`、`PUT /v1/services/*`、`/v1/upgrade/sessions` 等）**一律仍强制要求 Bearer 令牌**（不带或带错仍返回 `401`）。
  - 免令牌模式下**一律不输出任何 CORS 跨源响应头**（包括 `OPTIONS` 预检），防止第三方网页借用操作者浏览器静默读取内网只读状态。
- **`cors_origins`（仅在令牌模式下生效）**：
  - 配置位于 `<根>\run\gui\agent.toml` 的 `cors_origins = []`。
  - 仅在非 `no_auth` 模式下对带 `Origin` 的请求输出 `Access-Control-Allow-Origin`；空数组 `[]` 表示允许任何来源（所有受保护请求仍须携带有效令牌与签名头）；配置具体来源（如 `["http://192.0.2.20:8600"]`）时仅对命中来源回显并附带 `Vary: Origin`。
  - `Access-Control-Allow-Headers` 放行：`Authorization, Content-Type, X-Client, X-Upgrade-Key-Id, X-Upgrade-Nonce, X-Upgrade-Signature`。
- **升级密钥（`upgrade.key`）与 `[upgrade] require_key`**：
  - 缺省 `require_key = false`：服务器上**没有** `upgrade.key` 时，只凭 `agent.token` 就能推送程序、提交清单、触发升级与回滚。
  - 服务器上**有** `<根>\run\gui\upgrade.key` 时，所有写/应用/推送操作均需用升级密钥做 **HMAC-SHA256** 签名验证，升级密钥本身永不经过网络明文传输。
  - **正式服务器建议**在 `agent.toml` 的 `[upgrade]` 中写 `require_key = true`，再用 `upgrade-key` 生成密钥（见 2.4）：此时没有密钥一律拒绝升级（`403 upgrade_disabled`），仅持有 `agent.token` **无法**推送程序、修改清单或触发升级/回滚。

---

## 2. 服务器端部署代理

### 2.1 前提条件

- 离线包已解压在 `<根>`（含 `stack.ps1`、且已完成基本配置使业务服务可用）。
- **必须使用平时启停服务的同一个 Windows 账户、同一权限级别**运行代理（不要时而普通双击、时而「以管理员身份运行」），否则 `stack.ps1` 核对或操作进程权限会受限。
- 仅防火墙设置那一步需要管理员权限（在独立「以管理员身份运行」窗口中执行）。
- 确认缺省端口 `8600` 未被占用，且网卡类别为「域（Domain）」或「专用（Private）」：

```powershell
Get-NetTCPConnection -LocalPort 8600 -State Listen -ErrorAction SilentlyContinue
Get-NetConnectionProfile | Select-Object InterfaceAlias, NetworkCategory
```

### 2.2 配置 `agent.toml`

配置文件位于 `<根>\run\gui\agent.toml`。首次启动代理或运行任一子命令时会自动生成带完整注释的缺省配置：

```toml
listen = "127.0.0.1:8600"
public_url = ""
browse_roots = []
cors_origins = []

[upgrade]
accept_channels = []
accept_dirty = true
keep_backups = 2
check_secs = 90
require_key = false
```

- **`[upgrade] require_key`**：缺省 `false`，没有 `upgrade.key` 时只凭令牌就能升级（见 1.2）。正式服务器改成 `true` 并生成升级密钥（见 2.4），改完重启代理。较早生成的 `agent.toml` 里没有这一行，按缺省 `false` 处理。
- **允许局域网访问**：把 `listen` 改为 `"0.0.0.0:8600"`（或指定网卡 IP），保存后重启代理。请改在 `agent.toml` 里而不要只依赖 `--listen`，以便同机运行的面板读到正确端口。
- **保护端口名单**：代理禁止监听系统与业务服务占用的保护端口（如 `8009`、`8022`、`9098`、`3100` 及 `stack.toml` 中的 `[guard] protect_ports`），撞上会拒绝启动（退出码 1）。
- **`public_url`**：经端口映射或内网域名访问时填写（如 `"http://192.0.2.10"`），用于重写状态快照中各业务页面 URL 的主机名。
- **`[upgrade]` 渠道把关**：正式生产环境可将 `accept_channels = ["release"]` 与 `accept_dirty = false`，拒绝未提交代码编出的测试包。

### 2.3 访问令牌管理（`show-token` / `rotate-token`）

令牌文件 `<根>\run\gui\agent.token` 为 43 位随机字符，创建时通过 `icacls` 移除继承并只授权**当前账户完全控制 `(F)`**。**请务必使用运行代理的同一个账户查看或轮换令牌。**

- 查看当前令牌（首次会自动生成）：
  ```powershell
  # Windows 10/11 / Server 2019+（带完整面板程序）
  deploy-dash.exe --agent show-token --root "<根>"

  # Windows Server 2012 R2 或无界面服务器（独立代理）
  deploy-dash-agent.exe show-token --root "<根>"
  ```
- 轮换令牌（旧令牌立即失效，运行中的代理自动重读，无需重启）：
  ```powershell
  deploy-dash.exe --agent rotate-token --root "<根>"
  # 或
  deploy-dash-agent.exe rotate-token --root "<根>"
  ```

### 2.4 启用升级与密钥管理（`upgrade-key`）

`deploy-dash.exe --agent` 与 `deploy-dash-agent.exe` **均支持 `upgrade-key` 子命令**。密钥文件 `<根>\run\gui\upgrade.key`（64 位小写十六进制，32 字节随机数）访问权限与令牌文件一致，仅当前账户可读。

| 命令 | 说明 |
|---|---|
| `deploy-dash.exe --agent upgrade-key --root "<根>"` | 首次生成升级密钥并打印一次到标准输出（已有密钥时会拒绝防误覆盖） |
| `deploy-dash-agent.exe upgrade-key --root "<根>"` | 同上，适用于无界面代理 / Server 2012 R2 |
| `... upgrade-key --root "<根>" --id` | 只打印 8 位十六进制密钥指纹 `key_id`（不输出密钥本身，供核对用） |
| `... upgrade-key --root "<根>" --rotate` | 轮换新升级密钥（旧密钥立即失效，运行中代理每次验签自动重读，无需重启） |
| `... upgrade-key --root "<根>" --disable` | 删除 `upgrade.key`。`require_key = true` 时立即关闭自动升级与单服务推送（接口返回 `403 upgrade_disabled`）；缺省 `require_key = false` 时删除后反而只凭令牌放行，**不会**关闭升级 |

> 安全提示：生成的 64 位升级密钥只显示这一次，请直接填到桌面面板的「服务器设置 → 升级密钥」或操作时贴入 Web 控制台密码框中，不要写入聊天工具或提交到仓库。

### 2.5 防火墙规则（`open-firewall`：缺省只打印预览，`--apply` 才执行）

所有安装类子命令（`open-firewall`、`install-autostart`、`uninstall-autostart`）**缺省只打印预览命令，不修改系统**（`--dry-run` 为同义开关，不可与 `--apply` 同时传入）；加上 `--apply` 才会真正执行。

- 预览将要执行的 `netsh` 规则：
  ```powershell
  deploy-dash.exe --agent open-firewall --root "<根>"
  ```
- 指定非本网段的访问源（拒绝 `any`、`*`、`/0` 或宽于 `/8` 的网段）：
  ```powershell
  deploy-dash.exe --agent open-firewall --root "<根>" --remote-ip 192.0.2.0/24
  ```
- 确认无误后直接应用（会弹出 UAC 提权确认；也可把预览输出的 `netsh` 命令复制到管理员命令行手动执行）：
  ```powershell
  deploy-dash.exe --agent open-firewall --root "<根>" --apply
  ```

规则只放行入站 TCP、绑定代理实际监听端口、限制对应 exe 完整路径、仅生效于 `domain,private`（不放 Public）且源地址限制在 `localsubnet` 或显式网段。验证规则：

```powershell
netsh advfirewall firewall show rule name="AIOS 部署代理" verbose
```

> 若在 Windows Server 2012 R2 上使用 `deploy-dash-agent.exe`，可先参考输出并在管理员窗口执行 `netsh advfirewall firewall add rule name="AIOS 部署代理" dir=in action=allow protocol=TCP localport=8600 program="<工具目录>\deploy-dash-agent.exe" profile=domain,private remoteip=localsubnet enable=yes`。

### 2.6 登录自启与运行维护（`install-autostart`）

- 同样**缺省只打印 PowerShell 预览脚本，加 `--apply` 才注册计划任务**（需在**普通不提权**的 Windows PowerShell 窗口、使用平时启停服务的同一账户执行）：
  ```powershell
  # 预览
  deploy-dash.exe --agent install-autostart --root "<根>"

  # 真建计划任务（-RunLevel Limited，不提权）
  deploy-dash.exe --agent install-autostart --root "<根>" --apply
  ```
- 手动立即启动与检查任务计划：
  ```powershell
  Start-ScheduledTask -TaskName 'AIOS 部署代理'
  Get-ScheduledTask -TaskName 'AIOS 部署代理' | Get-ScheduledTaskInfo
  ```
  - `LastTaskResult` 为 `267009`（`0x41301`）：代理正在运行；
  - 退出码 `2`：该 `<根>` 目录已有另一个代理实例在运行（单实例互斥量 `Local\AiosDeployDashAgent-<根哈希>`）。
- 无界面独立代理（`deploy-dash-agent.exe`）直接前台/后台运行方式：
  ```powershell
  # 带完整鉴权（推荐）
  deploy-dash-agent.exe --root "<根>" --listen 0.0.0.0:8600

  # 仅在完全隔离的内网只读巡检时加 --no-auth
  deploy-dash-agent.exe --root "<根>" --listen 0.0.0.0:8600 --no-auth
  ```

### 2.7 核对代理服务可用

在客户端或服务器执行：

```powershell
Invoke-RestMethod http://192.0.2.10:8600/v1/ping
# 预期：{ "agent": "deploy-dash-agent", "agent_version": "0.1.5", "schema": 1 }

Invoke-RestMethod http://192.0.2.10:8600/v1/info -Headers @{ Authorization = 'Bearer <令牌>' }
```

---

## 3. 内嵌 Web 控制台（`http://<ip>:8600/`）

代理内嵌完整的单页 Web 控制台（源码位于 `tools/deploy-dash/web/build/`，构建后内嵌进 `deploy-agent/src/dashboard.html`）。

1. 用现代浏览器（Chrome / Edge）直接打开：`http://192.0.2.10:8600/`。
2. 网页外壳加载后会自动探测服务器：
   - 令牌模式下会弹出「访问令牌」输入框，填入 `show-token` 获取的令牌即可进入（多站点切换可在左侧站点栏点击「添加站点…」）。
   - `--no-auth` 免令牌模式下打开页面即可只读查看概览、状态、指标与日志；执行启停、配置或升级时仍需输入令牌。
3. 主要功能：
   - **概览与日志**：整套结论、4 个核心指标磁贴、四行服务表、实时日志（来源/级别/关键词过滤）。
   - **单服务启停与版本推送**：在服务表行操作菜单进入「版本与升级…」，支持对比本地/服务器路径程序、分块推送（4 MiB 块）、立即升级（停 → 备份 → 替换 → 起并校验，失败自动回滚）与回滚上一版。
     > **安全要求**：服务器上有 `upgrade.key` 时，执行分块推送、清空暂存、应用升级、回滚等单服务变更操作须在 Web 端提供对应升级密钥以计算 `svc_push` HMAC-SHA256 签名；没有密钥且 `require_key = false`（缺省）时只凭令牌即可操作；`require_key = true` 而没有密钥时这些操作一律被拒（见 1.2）。
   - **设计库 / 设置 / 任务记录**：支持批量选库生成模型、停服修改 `[project]` 与端口、查看最近任务实时输出。
   - **网页入口**（控制条右侧，桌面面板同一口径）：
     - `plant3d-web`：三维查看的网页。
     - `plant-ui`：启用了 rs-server 的站点指向 rs-server 的根路径（rs-server 同源提供 plant-ui 网页版，提资这些接口同源可用）。rs-server 没起好时置灰，停上去能看到原因（没在跑、在等库版本一致、异常）。没启用 rs-server 的站点指向后端根路径。
     - `后端界面`：后端根路径（后端自带的 plant-ui 和配置向导），只在启用了 rs-server 时另列。
     - 一键启动、单独启动或重启 rs-server 做成后，提示里带「打开 plant-ui」；面板不替人自动打开新页面。
     - rs-server 提供的 plant-ui 能看三维（三维网格由浏览器直接向后端的 `/assets` 取），从别的机器打开也调得到后端的模型接口（它拿到的模型服务地址会换成浏览器访问服务器用的主机名，端口还是后端的）。这要 rs-server `b30b473`（2026-11-16）及以后的程序，加上 plant-ui `d2233caa6`（2026-11-16）及以后编的网页包；更早的版本这两样都不行，要看三维用「后端界面」里那份。
     - 仍然只能在服务器本机用的：plant-ui 里直连数据库的功能（房间归属、房间详情、管段），因为数据库只监听本机。

---

## 4. 桌面面板、CLI 自动升级与回滚指南

### 4.1 桌面面板添加服务器与 GUI 升级

1. 打开 `deploy-dash.exe`，点顶栏或左侧边栏「服务器… → 添加服务器」。
2. 填写名称、地址（如 `192.0.2.10`）、端口（缺省 `8600`）、访问令牌；该机生成过升级密钥（或设了 `require_key = true`）时，要对它执行自动升级就一并填入升级密钥（面板使用 Windows DPAPI 按当前用户加密保存到 `%LOCALAPPDATA%\AiosDeployDash\servers.toml`，保存后不回显明文，仅显示 `key_id`）。
3. 先点「测试连接」验证网络、协议版本与令牌，通过后保存。
4. 点击汇总条「升级…」打开升级抽屉：
   - 选择来源包目录（包含 `release.json` 的解压/摆包目录）或点击「重新摆包」调用 `scripts/stack/New-StackRelease.ps1`；
   - 查看每台的差量预览（新增/替换/删除部件、传输大小、是否需要停服、本机修改冲突提示、阻塞状态）；
   - 默认勾选「先升第一台（Canary）」，确认后执行：`预览 → 分块上传（8 MiB 上限，支持断点续传）→ 逐台停服/替换/拉起/双快照健康检查`；
   - 若升级过程中任意步骤失败（文件被占用、`up` 非 0、健康检查超时或库版本不匹配且未允许重建），代理会自动回滚恢复旧版并拉起原有服务；后面排队的服务器自动跳过。
   - 对已升级的服务器，若 `can_rollback = true`，可在抽屉点击「回到上一版」执行二次确认回滚。

### 4.2 CLI 自动升级（`deploy-dash.exe upgrade`）

适合脚本化或批量 CI/CD 发布：

```powershell
# 交互预览并确认后全量升级（第一台先停先升，再依次推进）
deploy-dash.exe upgrade --source "D:\releases\pkg-v2" --all

# 全自动无交互确认、JSON 输出、先升第一台验证、跳过代理自更新
deploy-dash.exe upgrade --source "D:\releases\pkg-v2" --all --yes --json --canary --no-agent

# 仅升级指定服务器、并允许自定义存档目录（不改默认 %LOCALAPPDATA%\AiosDeployDash）
deploy-dash.exe upgrade --source "D:\releases\pkg-v2" --servers "甲,乙" --yes --store "D:\test\store" --wait-idle 60
```

CLI 参数与退出码：

| 参数 | 说明 |
|---|---|
| `--source <目录>` | 来源包目录（必须包含合法 `release.json` 及全部校验文件） |
| `--all` / `--servers a,b` | 选择服务器列表的全部或指定别名 |
| `--canary` | 第一台成功后停下来等待确认（或配合提示确认） |
| `--yes` / `-y` | 跳过交互 `y/N` 确认直接开始 |
| `--json` | 仅向标准输出打印结构化 JSON 结果（`servers[]` 与每台 `report`） |
| `--no-agent` | 仅升级服务包，不附带升级 `deploy-dash-agent.exe` |
| `--allow-storage-rebuild` | 新版导致库版本不匹配时仍然保留新版（默认会自动回滚） |
| `--store <目录>` | 使用指定目录的 `servers.toml`（测试与隔离场景用） |
| `--wait-idle <秒>` | 等待后端队列空闲的超时时间（缺省 300 秒） |

退出码规则：
- **`0`**：全部成功，或服务器已是最新（`NothingToDo`，此时返回 0 且**不会**中断后续服务器升级）；
- **`1`**：存在未成功的服务器（含失败并已自动回滚 `rolled_back` 或失败 `failed`）；
- **`2`**：命令行参数有误、来源包不完整或读取失败、本地存档缺少必要密钥；
- **`3`**：未发生失败，但目标服务器全部被跳过（如未启用升级、在忙、非发布包托管部署等）。

### 4.3 触发回滚与二次回滚保护

- 通过桌面面板「回到上一版」按钮、Web 控制台「回滚上一版…」、或直接以签名请求调用 `POST /v1/jobs`（`kind: "rollback"`，`confirm: true`，见 `UPGRADE-API.md`）均可回滚最近一次成功升级。
- 回滚会按当时 `applied/<seq>-<session>/journal.jsonl` 倒序恢复旧版本文件与 `release.json`（期间如新文件已被人工单独改过，会按保护规则留存或仅还原备份）并在服务原在跑时重新启动并做健康校验。
- **备份消费与二次回滚拒绝**：每次升级对应的备份在回滚成功后即被消费；若已无更早的可用升级备份，再次发起回滚将被直接拒绝，返回 HTTP **`409 Conflict`**（`error: "nothing_to_rollback"`），不会破坏当前文件。

---

## 5. 服务器本地产物与日志布局

| 路径 | 用途 |
|---|---|
| `<根>\run\gui\agent.toml` | 代理配置文件（监听地址、CORS 白名单、`[upgrade]` 渠道策略等） |
| `<根>\run\gui\agent.token` | 共享 Bearer 访问令牌（仅当前账户可读） |
| `<根>\run\gui\upgrade.key` | 升级签名密钥（存在时升级与推送都要签名；`require_key = true` 时没有它就不能升级；仅当前账户可读） |
| `<根>\run\gui\jobs\<id>.log` / `<id>.result.json` | 代理执行任务的逐行日志与结果对象 |
| `<根>\run\gui\jobs\stack\` | 代理代跑 `stack.ps1` 命令的原始输出 |
| `<根>\run\gui\upgrade\blobs\` | 分块上传且经过 SHA-256 校验的内容库（跨会话去重复用，7 天清理） |
| `<根>\run\gui\upgrade\sessions\<session>\` | 升级会话清单与传输进度状态 |
| `<根>\run\gui\upgrade\applied\<seq>-<session>\` | 每次应用的 `journal.jsonl` 事务日志、`backup\` 备份与 `conflicts\` 冲突新版保留 |
| `<根>\run\gui\upgrade\history.jsonl` | 历史每次升级与回滚的报告记录 |
| `<根>\logs\gui\agent.log` / `agent-worker.log` | 代理服务层与后端驱动日志（满 10 MB 自动轮转 `.1`） |
| `<根>\logs\gui\agent-audit.jsonl` | 安全审计日志（含 401、签名校验、任务与升级操作记录，绝不落盘明文令牌/密钥） |

---

## 6. 故障排查与卸载

### 6.1 常见问题速查

1. **`401 unauthorized`**：令牌拷贝错误（应为 43 位）、服务器刚刚轮换过令牌，或在 `--no-auth` 模式下发起了写请求（写请求仍强制要求 Bearer 令牌）。
2. **`403 upgrade_disabled` / `upgrade_signature` / `upgrade_key_mismatch` / `upgrade_nonce`**：
   - `upgrade_disabled`：`agent.toml` 里 `require_key = true` 而服务器未生成 `upgrade.key` → 执行 `upgrade-key --root "<根>"`；
   - 密钥指纹 `key_id` 不一致 → 用 `--id` 核对；
   - Nonce 过期（120 秒）或重放（验签失败一次即作废）→ 重新从 `POST /v1/upgrade/nonce` 领取；
   - 签名正文有误 → 严格核对 4 行格式及原始体字节 SHA-256（无末尾换行）。
3. **跨源请求被浏览器拦截**：确认未开 `--no-auth`（免令牌下禁用 CORS），并核对 `agent.toml` 中 `cors_origins` 是否包含浏览器地址栏来源（如 `http://192.0.2.20:3000`）。
4. **退出码 `2`（互斥量占用）**：该 `<根>` 已有代理实例运行；改完 `agent.toml` 需先停止该根的代理进程后再启动使其生效。
5. **PowerShell 7 中唤起 5.1 报错模块加载失败**：面板与代理进程内部已经清除继承的 `PSModulePath` 后再起 `powershell.exe`，手工执行命令行时若遇到可先置空 `$env:PSModulePath` 再调用。

### 6.2 卸载或仅关闭远程/升级

- **仅关闭升级通道**（不关监控）：`deploy-dash-agent.exe upgrade-key --root "<根>" --disable`（或用 `deploy-dash.exe --agent upgrade-key ... --disable`）。
- **仅关闭外部远程连接**：
  1. 管理员窗口执行 `netsh advfirewall firewall delete rule name="AIOS 部署代理"`；
  2. 将 `agent.toml` 中 `listen` 改回 `"127.0.0.1:8600"` 并重启代理；
  3. 执行 `rotate-token` 作废旧令牌。
- **彻底卸载代理**：
  1. 预览并删除登录自启任务：
     ```powershell
     deploy-dash.exe --agent uninstall-autostart --apply
     ```
  2. 停止代理进程（不影响四个业务服务），删除防火墙规则，并按需清理 `<根>\run\gui\` 与 `<根>\logs\gui\`。
  3. 在客户端清理 `%LOCALAPPDATA%\AiosDeployDash\`。

---

## 附录 A：子命令完整清单

| 入口与命令 | 作用 | 是否需要提权 |
|---|---|---|
| `deploy-dash.exe` | 打开桌面面板（旁有 `deploy-dash.real.toml` 时自动进入本机真实模式） | 不需要 |
| `deploy-dash.exe --agent --root <根> [--listen 地址:端口] [--mock]` | 以代理身份启动（阻塞运行；退出码 0 正常 / 1 异常 / 2 已有实例） | 不需要 |
| `deploy-dash-agent.exe --root <根> [--listen 地址:端口] [--mock] [--no-auth]` | 启动无界面独立代理（适配 Server 2012 R2；`--no-auth` 仅限内网只读） | 不需要 |
| `... show-token --root <根>` | 查看（或首次生成）共享访问令牌 | 同服务账户 |
| `... rotate-token --root <根>` | 轮换访问令牌（旧令牌立即失效，运行中代理自动重读） | 同服务账户 |
| `... upgrade-key --root <根> [--rotate \| --disable \| --id]` | 生成 / 轮换 / 禁用 / 查看升级密钥指纹（`--agent` 与独立代理均支持） | 同服务账户 |
| `deploy-dash.exe --agent open-firewall --root <根> [--remote-ip <网段>] [--apply]` | 预览或创建限定源网段/端口/程序的入站防火墙规则 | 仅 `--apply` 需 UAC |
| `deploy-dash.exe --agent install-autostart --root <根> [--apply]` | 预览或注册当前账户登录时自启计划任务（`-RunLevel Limited`） | 不需要且**不要**提权 |
| `deploy-dash.exe --agent uninstall-autostart [--apply]` | 预览或注销登录自启计划任务 | 同原账户 |
| `deploy-dash.exe upgrade --source <目录> (--all \| --servers <列表>) [选项]` | 命令行多机自动升级（`--canary` / `--yes` / `--json` / `--no-agent` 等） | 不需要 |

> 协议详情参阅：`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md` 与 `tools/deploy-dash/docs/UPGRADE-API.md`。
