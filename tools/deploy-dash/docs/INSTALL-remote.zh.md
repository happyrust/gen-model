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
- 一个代理可以管同一台服务器上的多个站点：每个站点一个工程，各有自己的配置、数据、端口和一份程序。见第 7 节。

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
- **数据管理的写模式（`agent.toml` 中 `db_write`，ADR-109）**：
  - 缺省 `db_write = true`：持有令牌的人能在 Web 控制台「数据管理」页进写模式，用站点数据库的 root 账号执行 SurrealQL，每次执行都要确认并进审计（`db.write`）。表浏览和不在写模式下的查询走代理在库里建的只读账号，由库保证改不了数据。
  - **从没有数据管理的旧代理（0.1.7 以前）升级上来也会开**：较早生成的 `agent.toml` 里没有这一行，按缺省 `true` 处理。
  - **正式服务器建议**在 `agent.toml` 写 `db_write = false`，改完重启代理：写接口一律回 `403 db_write_disabled`，页面上的「写模式」按钮置灰；只读的浏览和查询不受影响。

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
db_write = true

[upgrade]
accept_channels = []
accept_dirty = true
keep_backups = 2
check_secs = 90
require_key = false
```

- **`[upgrade] require_key`**：缺省 `false`，没有 `upgrade.key` 时只凭令牌就能升级（见 1.2）。正式服务器改成 `true` 并生成升级密钥（见 2.4），改完重启代理。较早生成的 `agent.toml` 里没有这一行，按缺省 `false` 处理。
- **`db_write`**：缺省 `true`，「数据管理」页可以进写模式，用站点库的 root 改数据（每次确认、进审计，见 1.2）。不想让面板改这台服务器上的库就写 `db_write = false`，改完重启代理。较早生成的 `agent.toml` 里没有这一行，按缺省 `true` 处理。
- **允许局域网访问**：把 `listen` 改为 `"0.0.0.0:8600"`（或指定网卡 IP），保存后重启代理。请改在 `agent.toml` 里而不要只依赖 `--listen`，以便同机运行的面板读到正确端口。
- **保护端口名单**：代理禁止监听系统与业务服务占用的保护端口（如 `8009`、`8022`、`9098`、`3100` 及 `stack.toml` 中的 `[guard] protect_ports`），撞上会拒绝启动（退出码 1）。
- **`public_url`**：经端口映射或内网域名访问时填写（如 `"http://192.0.2.10"`），用于重写状态快照中各业务页面 URL 的主机名。
- **`[upgrade]` 渠道把关**：正式生产环境可将 `accept_channels = ["release"]` 与 `accept_dirty = false`，拒绝未提交代码编出的测试包。

### 2.3 访问令牌管理（`show-token` / `rotate-token`）

令牌文件 `<根>\run\gui\agent.token` 为 43 位随机字符，创建时把文件的权限表整个换掉：不继承，只授权**当前账户完全控制 `(F)`**，文件上原有的其他授权一并去掉。**请务必使用运行代理的同一个账户查看或轮换令牌。**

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

> `open-firewall` 只放行代理自己的端口。各站点给别的机器用的端口（后端、rs-server、前端）要另外放行，见 7.3。

### 2.6 登录自启（`install-autostart`）

服务器上平时有人登录着、或者登录以后再起代理也行的，用这一种；开机后没人登录也要起代理的，用 2.7 的开机自启。两种建的是同一个任务计划 `AIOS 部署代理`，只能有一种。

- 同样**缺省只打印 PowerShell 预览脚本，加 `--apply` 才注册任务计划**（需在**普通不提权**的 Windows PowerShell 窗口、使用平时启停服务的同一账户执行）：
  ```powershell
  # 预览
  deploy-dash.exe --agent install-autostart --root "<根>"

  # 真建任务计划（不提权）
  deploy-dash.exe --agent install-autostart --root "<根>" --apply
  ```
  无界面代理也一样：`deploy-dash-agent.exe install-autostart --root "<根>" --apply`，任务里起的就是 `deploy-dash-agent.exe`。平时起代理要在命令行上带 `--listen` 的，安装时带上同样的 `--listen`，任务里会照写；写在 `agent.toml` 里的不用带。
- 任务做的事：这个账户登录时起代理，之后**每 5 分钟看一次**，代理不在就再起；装好时就先起一次。只起一个、不限运行时长、用电池也照跑、错过了补跑；进程优先级「正常」（任务计划缺省给「低于正常」，stack 起的服务会跟着继承）。
- 任务里的命令行带 `--quiet-if-running`：这个根上已经有代理在跑时，那一次安静地退出（退出码 0，不打印、不写日志），所以每 5 分钟的检查不会起第二个代理，也不会把日志写满。
- 建不了任务计划（比如组策略不让普通账户建）时，自动退到「启动」文件夹里的快捷方式 `AIOS 部署代理.lnk`：只在登录时起一次，**没有每 5 分钟的检查**，执行结果里会写明。
- 已经装了开机自启（2.7，提权建的）时，这条命令不动它，也不退到快捷方式：提示先 `uninstall-autostart --apply` 卸掉（会弹 UAC）再装。
- 手动立即启动与检查任务计划：
  ```powershell
  Start-ScheduledTask -TaskName 'AIOS 部署代理'
  Get-ScheduledTask -TaskName 'AIOS 部署代理' | Get-ScheduledTaskInfo
  ```
  - `LastTaskResult` 为 `0`：代理已经在跑，这一次安静地退了；`267009`（`0x41301`）：任务起的代理正在运行；
  - 手工起代理（不带 `--quiet-if-running`）时退出码 `2`：这台机器上该 `<根>` 目录已有另一个代理实例在运行，哪个登录会话里起的都算（单实例互斥量 `Global\AiosDeployDashAgent-<根哈希>`，同时认老代理用的 `Local\…`）。
- **回滚到这一版以前的代理**（4.3）以后，老代理不认任务里的 `--quiet-if-running`，任务起不来它：回滚后先 `uninstall-autostart --apply`，再用老版本的 `install-autostart --apply` 重装。
- 无界面独立代理（`deploy-dash-agent.exe`）直接前台/后台运行方式：
  ```powershell
  # 带完整鉴权（推荐）
  deploy-dash-agent.exe --root "<根>" --listen 0.0.0.0:8600

  # 仅在完全隔离的内网只读巡检时加 --no-auth
  deploy-dash-agent.exe --root "<根>" --listen 0.0.0.0:8600 --no-auth
  ```

### 2.7 开机自启（`install-boot-start`）

开机后没人登录也要起代理时用这一种。还是平时起停服务的那个账户、代理照样不提权，只是开机就起、不用登录；之后同样每 5 分钟看一次，不在就再起（也带 `--quiet-if-running`）。装上以后换掉 2.6 的登录自启（同名任务），「启动」文件夹里登录自启的快捷方式也一起删掉。

- **要管理员确认一次**：开机时运行的任务只有管理员能建，`--apply` 时会弹 UAC，点「是」才装，点「否」什么都不改。用不了 UAC 的，把预览里的脚本复制到「以管理员身份运行」的 Windows PowerShell 窗口里跑。
  ```powershell
  # 预览：要做的事、账户、要在管理员窗口里跑的脚本、路径检查
  deploy-dash.exe --agent install-boot-start --root "<根>"

  # 真装，不存密码（缺省）
  deploy-dash.exe --agent install-boot-start --root "<根>" --apply

  # 真装，存密码（执行时弹系统凭据框）
  deploy-dash.exe --agent install-boot-start --root "<根>" --store-password --apply
  ```
  无界面代理也一样：`deploy-dash-agent.exe install-boot-start --root "<根>" [--store-password] --apply`。`--listen` 的规矩同 2.6。
- **先把代理升到这一版再装**：老代理只认它自己登录会话里的锁，开机起的新代理在会话 0 里看不见它，会去听同一个端口，听不上就退出，试跑结果就不是 0。
- **两种账户方式怎么选**：

  | | 不存密码（缺省） | 存密码（`--store-password`） |
  |---|---|---|
  | 密码 | 不存 | 执行时在提权窗口里弹系统凭据框输入，由系统保管，不经过这个程序，命令行、文件、日志里都没有 |
  | 网络共享 | **碰不到**：开机起的代理没有网络凭据 | 能碰 `\\服务器\共享\…` |
  | 账户改了密码以后 | 不用管 | 要再装一次，否则开机时起不来（试跑结果 `0x8007052E`） |

  工程文件夹、E3D 根目录、数据都在本机盘上的，用缺省；有在网络共享上的，用 `--store-password`。映射的网络盘（`Z:` 这种）开机时根本没有，存密码也一样：安装根要放在本机盘上，`stack.toml` 里的路径改写成 `\\服务器\共享\…`。预览和执行时都会做一遍路径检查，开机时可能碰不到的会列出来。
- **「作为批处理作业登录」怎么开**：不存密码的方式要这个账户有这个权限。管理员组的账户缺省就有，普通账户缺省可能没有。管理员打开「本地安全策略」（`secpol.msc`）→ 本地策略 → 用户权限分配 → 「作为批处理作业登录」→ 添加用户或组，加上这个账户；域里的机器这一项可能由组策略管着，要请域管理员改。这个工具不改安全策略；没有这个权限时，装的时候试跑就会报出来（`0x80070569`）。
- **装完当场试跑一次**（装好时任务就起一次代理），结果翻成人话打出来。下面几种算成了：
  - `0`：已经有代理在跑，试跑的那个安静地退了；
  - `267009`（`0x41301`）：任务起的代理正在跑；
  - `0x8004131F`：任务已经有一个实例在跑（它起的代理还在）。

  没成的照提示处理：`0x80070569` 缺批处理权限（见上）；`0x8007052E` 账户名或密码不对，用 `--store-password` 输现在的密码再装；`0x80070005` 拒绝访问，看安装根和 exe 的权限，在网络共享上就要存密码；`0x80070002` / `0x80070003` 找不到程序或目录，多半是在映射的网络盘上；`1` 代理一起来就退了，看 `<根>\logs\gui\agent-worker.log`。

  命令的退出码：`0` 装好且试跑成了；`1` 没装上（包括 UAC 里点了「否」），或者装上了但试跑不对，原因和下一步都打出来。

  装好以后在任务计划程序里看「AIOS 部署代理」，代理跑着时「上次运行结果」多半是 `0x800710E0`（请求被拒绝），这是正常的：任务设的是已经有实例在跑就不起新的，开机起的那个实例就是代理本身，代理一直跑着，每 5 分钟那一拍就一直被拒。代理没了，下一拍就起新的。
- **开机起的代理和服务在会话 0 里**，没有桌面，也不在你登录的那个会话里。登录以后不提权的窗口连它们的程序路径都读不到，也结束不了它们（拒绝访问），哪怕是同一个账户：
  - 要停服务、全部停止，用面板（面板经代理，和服务在同一个会话）。
  - 普通命令行窗口里跑 `stack.ps1 down` 停不了：它认不出这些进程，一个都不动（「读不到程序路径……没有停它，记录留着」），退出码 1。一定要在命令行上停，用「以管理员身份运行」的 Windows PowerShell：能停，但数据库收不到 Ctrl+C，是直接结束的（nginx 照样自己退出，后端和 rs-server 本来就是直接结束）。
  - 服务或它调起的程序要开窗口的，在会话 0 里起不来或看不见。碰上这种站点改用登录自启（2.6，也有每 5 分钟的检查）。
- **要停代理（比如改了 `agent.toml`），在任务计划程序里对「AIOS 部署代理」点「结束」**：只结束代理，stack 起的服务照常在跑（Windows 11 上实测；万一服务也一起没了，代理回来以后服务守护照依赖顺序把它们补起来）；普通账户就能点。下一个 5 分钟任务会再把代理起来，读的是新的 `agent.toml`；要一直停着先卸掉自启（6.2）。普通窗口里结束代理进程会被拒绝访问，要管理员权限。
- 卸载用同一条 `uninstall-autostart --apply`（6.2）：开机自启的任务是提权建的，普通账户删不了，这时会弹 UAC 提权再删。

### 2.8 核对代理服务可用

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
   - 令牌模式下会弹出「访问令牌」输入框，填入 `show-token` 获取的令牌即可进入（要再连别的服务器，点左侧栏的「连接 / 导入站点…」；同一台服务器上放多个站点见第 7 节）。
   - `--no-auth` 免令牌模式下打开页面即可只读查看概览、状态、指标与日志；执行启停、配置或升级时仍需输入令牌。
3. 主要功能：
   - **概览与日志**：整套结论、4 个核心指标磁贴、四行服务表、实时日志（来源/级别/关键词过滤）。
   - **单服务启停与版本推送**：在服务表行操作菜单进入「版本与升级…」，支持对比本地/服务器路径程序、分块推送（4 MiB 块）、立即升级（停 → 备份 → 替换 → 起并校验，失败自动回滚）与回滚上一版。
     > **安全要求**：服务器上有 `upgrade.key` 时，执行分块推送、清空暂存、应用升级、回滚等单服务变更操作须在 Web 端提供对应升级密钥以计算 `svc_push` HMAC-SHA256 签名；没有密钥且 `require_key = false`（缺省）时只凭令牌即可操作；`require_key = true` 而没有密钥时这些操作一律被拒（见 1.2）。
   - **设计库 / 设置 / 任务记录**：支持批量选库生成模型、停服修改 `[project]` 与端口、查看最近任务实时输出。
   - **创建站点 / 多站点**：顶栏的「创建站点」给还没配置的服务器做首次配置，或者在已经有站点的服务器上再建一个站点；一台服务器上有多个站点时，在侧栏的站点行或顶栏的站点下拉框里切换。见第 7 节。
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
| `<根>\run\gui\agent.toml` | 代理配置文件（监听地址、CORS 白名单、数据管理的写模式开关、`[upgrade]` 渠道策略等） |
| `<根>\run\gui\agent.token` | 共享 Bearer 访问令牌（仅当前账户可读） |
| `<根>\run\gui\upgrade.key` | 升级签名密钥（存在时升级与推送都要签名；`require_key = true` 时没有它就不能升级；仅当前账户可读） |
| `<根>\run\gui\jobs\<id>.log` / `<id>.result.json` | 代理执行任务的逐行日志与结果对象（服务守护交的自动重启任务也在这里，发起者 `by` 是「守护」） |
| `<根>\run\gui\jobs\stack\` | 代理代跑 `stack.ps1` 命令的原始输出 |
| `<根>\run\gui\watchdog.json` | 服务守护：这个站点的守护开关、暂停了自动重启的服务、最近 20 次自动重启（代理读写，不要手改；坏了或读不了时代理照 `agent.toml` 的缺省起来，在 `agent.log` 里写一行） |
| `<根>\run\gui\upgrade\blobs\` | 分块上传且经过 SHA-256 校验的内容库（跨会话去重复用，7 天清理） |
| `<根>\run\gui\upgrade\sessions\<session>\` | 升级会话清单与传输进度状态 |
| `<根>\run\gui\upgrade\applied\<seq>-<session>\` | 每次应用的 `journal.jsonl` 事务日志、`backup\` 备份与 `conflicts\` 冲突新版保留 |
| `<根>\run\gui\upgrade\history.jsonl` | 历史每次升级与回滚的报告记录 |
| `<根>\logs\gui\agent.log` / `agent-worker.log` | 代理服务层与后端驱动日志（满 10 MB 自动轮转 `.1`）；`watchdog.json` 读不了、`[watchdog]` 写得不对时的提示写在 `agent.log` |
| `<根>\logs\gui\agent-audit.jsonl` | 安全审计日志（含 401、签名校验、任务与升级操作记录，绝不落盘明文令牌/密钥）；服务守护记 `watchdog.restart`（交了重启任务、任务结果）和 `watchdog.pause`（暂停自动重启），面板上点开关、恢复记 `watchdog.set`、`watchdog.resume` |
| `<根>\sites\sites.toml` | 站点登记表：这台服务器上除默认站点以外的站点（代理维护，不要手改；见第 7 节） |
| `<根>\sites\<工程名>\` | 一个非默认站点的全部文件：一份程序、它自己的 `stack.toml`、`data\`、`work\`、`logs\`，任务记录在它自己的 `run\gui\jobs\`，守护的记录在它自己的 `run\gui\watchdog.json` |

上表里 `<根>\run\gui\`、`<根>\logs\gui\` 下的东西是代理自己和默认站点的；新建站点的任务也记在默认站点的 `<根>\run\gui\jobs\` 里。

服务守护怎么判、`agent.toml` 里 `[watchdog]` 一节五个键（开不开、确认几次、窗口多长、窗口里最多几次、每次等多久）的意思，见 `deploy-dash-proto/PROTOCOL.md` 6.13。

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
4. **退出码 `2`（互斥量占用）**：该 `<根>` 已有代理实例运行；改完 `agent.toml` 需先停止该根的代理进程后再启动使其生效。装了自启的，结束代理进程以后不用手工起，5 分钟内任务计划会再起它（读的就是新的 `agent.toml`）。开机自启起的代理普通窗口结束不了，在任务计划程序里对任务点「结束」（2.7）。
5. **PowerShell 7 中唤起 5.1 报错模块加载失败**：面板与代理进程内部已经清除继承的 `PSModulePath` 后再起 `powershell.exe`，手工执行命令行时若遇到可先置空 `$env:PSModulePath` 再调用。
6. **新建站点被拒绝、站点显示「目录丢失」、非默认站点的升级入口是灰的**：分别见 7.2 的拒绝表、7.6 和 7.5。
7. **装了开机自启，重启以后代理没起来**：在任务计划程序里看「AIOS 部署代理」的历史和上次运行结果，照 2.7 试跑结果的说明处理。常见的是缺「作为批处理作业登录」、账户改了密码没重装、路径在映射的网络盘上，或者装的时候机器上跑的还是老代理。
8. **服务被外部关掉以后没有自动起回来**：看面板上那一行状态下面的那一句（「自动重启关着」「自动重启已暂停」「数据库停着，不自动重启」等），悬停有原因和怎么办；暂停了的，在那一行的菜单里点「恢复自动重启」。从面板、命令行停掉的服务，守护不会去起。记录在哪见第 5 节。

### 6.2 卸载或仅关闭远程/升级

- **仅关闭升级通道**（不关监控）：`deploy-dash-agent.exe upgrade-key --root "<根>" --disable`（或用 `deploy-dash.exe --agent upgrade-key ... --disable`）。
- **仅关闭外部远程连接**：
  1. 管理员窗口执行 `netsh advfirewall firewall delete rule name="AIOS 部署代理"`；
  2. 将 `agent.toml` 中 `listen` 改回 `"127.0.0.1:8600"` 并重启代理；
  3. 执行 `rotate-token` 作废旧令牌。
- **彻底卸载代理**：
  1. 先删自启（登录自启、开机自启两种任务计划都删，连同「启动」文件夹的快捷方式；开机自启是提权建的，普通账户删不了，这时会弹 UAC 提权再删）：
     ```powershell
     # 预览
     deploy-dash.exe --agent uninstall-autostart

     # 真删
     deploy-dash.exe --agent uninstall-autostart --apply
     ```
  2. 再停止代理进程（不影响四个业务服务；先删自启，不然 5 分钟内又被任务计划起来），删除防火墙规则，并按需清理 `<根>\run\gui\` 与 `<根>\logs\gui\`。开机自启起的代理普通窗口结束不了：在管理员窗口里结束它；或者在第 1 步之前先在任务计划程序里对任务点「结束」，紧接着删自启（隔了 5 分钟任务会再把它起来）。
  3. 在客户端清理 `%LOCALAPPDATA%\AiosDeployDash\`。

---

## 7. 一台服务器上放多个站点

一个代理可以管同一台服务器上的多个**站点**：每个站点一个工程，各有自己的配置、数据、端口和一份程序，各自启停，互不影响。要代理带 `sites.v1` 这项能力（`GET /v1/info` 的 `caps` 里有）；更早的代理只有一个站点：新页面连上已经配置过的旧代理时，点「创建站点」只给说明，不出表单。

本节的数字和「验过 / 没验过」的说法出自 2026-11-20 的真机验收（安装包 `plant3d-web-offline-v0.2.11-backend-v0.1.48-20261119`，一台机器上三个站点，全部只听本机），记录在 `specs/042-deploy-dash-multi-site/acceptance/t022-report.md`。接口的细节在 `PROTOCOL.md` 6.12。

### 7.1 站点放在哪

| | 位置 | 说明 |
|---|---|---|
| 默认站点 | `<根>` | 解压安装包的那个文件夹，首次配置建的就是它。不带站点名的接口、桌面面板、`upgrade` 命令行和升级，说的都是它 |
| 其它站点 | `<根>\sites\<工程名>\` | 在 Web 控制台里新建（7.2）。里面是完整的一套：从 `<根>` 拷来的一份程序，它自己的 `stack.toml`、`data\`、`work\`、`logs\`、`run\` |
| 登记表 | `<根>\sites\sites.toml` | 记着除默认站点以外有哪些站点。代理维护，**不要手改** |

- **站点的名字就是工程名**，建好以后不能改；要用别的工程，新建一个站点。名字最多 64 个字符，不能带双引号、斜杠、反斜杠。
- 同一台服务器上，各站点的名字（不分大小写）、工程代号、四个端口互不相同。新建时查，建好以后改配置也查。
- 文件夹名照工程名取；名字里有文件夹名不能用的字符（`< > : " / \ | ? *` 和百分号）时，这些字符换成 `_`。
- 默认站点的工程名在首次配置时定，配置过之后同样不能改。工程名还是安装包里带的样例名时不算配置过，还能改。
- 各站点不用单独配写库的锁目录：锁按数据库地址和端口、工程代号、工程名区分，各站点这三样本来就不同。

### 7.2 新建一个站点

**前提**

- 默认站点已经配置过。还没配置过的服务器上，「创建站点」做的是首次配置，建的是默认站点。
- `<根>` 是发布包解压出来的：有 `release.json`，里面列的文件都在。新站点的程序照这份清单拷；没有清单的部署（比如开发环境）不能新建站点。
- 这时候没有升级在做，默认站点也没有任务在跑（新建任务记在默认站点的任务记录里，一次一个）。
- 磁盘够（7.4）；新站点文件夹的完整路径短于 180 个字符。
- 这个工程的 E3D 目录在这台服务器上读得到。工程代号（整数）自己定，不和别的站点重。

**步骤**（Web 控制台，要令牌）

1. 点顶栏的「创建站点」。服务器上已经有站点时，出来的是「新建站点」的表单：工程几栏是空的（不带已有站点的值），端口是面板建议的一组。
2. 填「E3D 根目录」，点「检测目录」，在下拉框里选「工程名称」和「MDB 名称」；填「工程代号」，选「E3D 版本」。
   MDB 要选这个工程里真有的。不是每个工程都有叫 `ALL` 的 MDB；填了工程里没有的名字会被拒绝，并列出那里有哪些。
3. 看一眼「服务端口」。建议的一组是从 8009 / 8022 / 9098 / 3100（数据库 / 后端 / rs-server / 前端）起，整组加 100、200……，取头一组和下面这些都不冲突的：各站点的端口、各站点 `stack.toml` 里 `[guard] protect_ports` 列的端口、代理的端口、当时正被别的程序占着的端口。可以改成自己要的。
   同一台服务器上还有不归这个代理管的安装时，把它们的端口写进默认站点的 `[guard] protect_ports`：这样它们停着的时候，面板也不会把这些端口给新站点。
4. 选「访问范围」：「只有本机（127.0.0.1）」或者「全部网卡（0.0.0.0，局域网和公网）」。选全部网卡的，建好以后还要放行端口（7.3）。
5. 点「新建站点并启动」。面板先请服务器只核对、不动手；核对过了弹确认框，写明文件夹、四个端口、访问范围和要的磁盘空间。确认以后服务器按顺序做：拷程序 → 生成这个站点自己的配置 → 登记 → 启动它的服务。
   - 只有拷程序的那一段能取消。取消了或者没建成，这次建的文件夹会删掉，磁盘回到新建之前的样子。
   - 关掉窗口不影响新建，任务在服务器上接着做；再点「创建站点」可以回来看进度。
6. 建好以后页面切到新站点。之后在侧栏里这台服务器下面点站点的行，或者用顶栏的站点下拉框切换；总览、日志、设计库、设置、任务记录都是当前站点自己的。只有一个站点的服务器上没有下拉框，页面和以前一样。

**宁可拒绝，不覆盖。** 下面这些情况服务器一律拒绝并说明原因，已有的站点一个文件都不动：

| 情况 | 应答 | 怎么办 |
|---|---|---|
| 名字和已有的站点一样（不分大小写、不管首尾空白） | 409 `site_exists` | 一个工程在一台服务器上只能有一个站点 |
| 工程代号已经被别的站点用了 | 409 `site_code_taken` | 换一个代号 |
| 端口和别的站点的端口、受保护端口、代理的端口冲突，或者正被别的程序占着 | 409 `site_port_conflict` | 提示里逐个写明哪个端口撞上了谁，换掉 |
| `<根>\sites\` 下已经有这个文件夹 | 409 `site_dir_exists` | 先弄清那个文件夹是什么；面板不会复用它，也不会删它 |
| 名字不合规矩（空的、超过 64 个字符、带双引号或斜杠） | 400 `site_name_invalid` | — |
| MDB 不在这个工程里，或者别的参数不合规矩（工程代号不是整数、四个端口有重复……） | 400 `bad_request` | 照提示改 |
| 新站点文件夹的完整路径有 180 个字符或更长 | 400 `site_path_too_long` | `<根>` 的路径要更短 |
| 磁盘空闲不够 | 507 `disk_full` | 见 7.4 |
| 正在升级或回滚 | 409 `upgrading` | 等它做完 |
| 默认站点有任务在跑 | 409 `busy` | 等它做完 |
| `<根>` 不是发布包解出来的，或者清单里列的文件不全 | 409 `not_managed` | 文件不全的重新升级一次补齐 |
| 登记表读不懂 | 500 `internal` | 见 7.6 |

已有的站点在「设置」页改端口、改工程代号时，按同样的规矩对照别的站点：撞了回 409，什么都不改。

### 7.3 要放行的端口

| 端口 | 谁来连 | 怎么放行 |
|---|---|---|
| 代理的端口（缺省 8600），一台服务器一个 | 用桌面面板或浏览器管这台服务器的机器 | 2.5 的 `open-firewall` |
| 每个站点的**后端、rs-server、前端**三个端口 | 要打开这个站点的 plant3d-web、plant-ui 的机器 | 每个站点一条 `netsh` 规则，见下 |
| 每个站点的数据库端口 | 只有本机上它自己的后端和 rs-server | 不放行 |

- `open-firewall` 只管代理自己的端口。站点的端口面板不代办（要管理员权限），只给出命令。
- 访问范围是「只有本机」的站点不用放行。
- 新建时选了「全部网卡」的站点，建好以后页面会列出这三个端口和一条现成的命令。在那台服务器上用管理员身份打开命令提示符运行：

  ```
  netsh advfirewall firewall add rule name="AIOS 站点 <站点名>" dir=in action=allow protocol=TCP localport=<后端>,<rs-server>,<前端>
  ```

  例：站点的四个端口是 8509 / 8522 / 9598 / 3600（数据库 / 后端 / rs-server / 前端）时，写 `localport=8522,9598,3600`。
- 默认站点是首次配置建的，页面不出这一页：照同样的写法自己写一条，端口换成它的（缺省是 8022、9098、3100），规则名自己取。
- 这条命令不限网络类别和来源地址。要和代理那条规则一样只放本网段，在后面加上 `profile=domain,private remoteip=localsubnet`（或者 `remoteip=192.0.2.0/24` 这样的网段）。
- 桌面版 Windows 在服务第一次启动时可能自己弹窗问要不要放行，点「允许」也行；服务器版一般不弹窗、直接拦。
- 不再对外时删掉规则：`netsh advfirewall firewall delete rule name="AIOS 站点 <站点名>"`。站点改了端口，规则要跟着改。
- 各站点现在用的端口，看面板「设置」页，或者 `GET /v1/sites` 的 `ports`。

### 7.4 磁盘和内存估算

真机上量到的（三个站点都起着、空闲、**没有生成过模型**）：

| 项 | 量到的 | 说明 |
|---|---|---|
| 新建前要求的空闲磁盘 | 931 MB | 要拷的那份程序（675 MB）加 256 MiB 余量。不够就拒绝（`disk_full`），不会建到一半。页面上「新站点要拷一份程序，连余量要空出…」后面的数就是它 |
| 一个站点建好、起过以后占的磁盘 | 772–780 MB | 程序 675 MB；`work\`、`tmp\`、`run\` 合计约 100 MB；`data\` 不到 1 MB |
| 一个站点空闲时的内存 | 工作集 302–333 MB（专用 239–271 MB） | 5 个进程：数据库约 140 MB，后端 125–152 MB，rs-server 约 20 MB，nginx 两个共约 20 MB |
| 代理 | 工作集 62 MB（专用 55 MB） | 一台服务器一个 |
| 三个站点合计 | 磁盘 2.3 GB；内存工作集 948 MB（专用 759 MB） | 内存不含代理 |

怎么估：

- **磁盘**：每多一个站点，先留 1 GB 放程序和运行时的文件，再加上这个工程的数据。数据库的数据（`data\`）和生成的模型（`work\`）各站点各放各的，初始化的库越多占得越多；这一部分这次没有量，按这个工程单独部署时占多少来估。程序的大小跟着安装包走，以新建前页面给的数为准（那个数已经含 256 MiB 余量）。
- **内存**：空闲时每个站点按 350 MB 算。初始化库、生成模型的时候后端要用到几个 GB（安装包的说明里的说法，那里建议 16 GB 以上），几个站点同时做就是几份。这一版不替各站点排队，也没有跨站点的内存提示：内存不宽裕的服务器上，几个站点的初始化错开做。

### 7.5 这一版的限制

- **升级只对默认站点。**「版本与升级」、推送、回滚和 `upgrade` 命令行换的都是 `<根>` 里的那份程序。别的站点用的是新建时拷过去的那一份，停在当时的版本；页面上它的升级入口是灰的，接口回 501 `not_supported`。
- **默认站点有任务在跑时不能新建站点。** 新建也记在默认站点的任务表里，一次只跑一个。默认站点正在生成模型、升级时，页面会说「没有新建：另一个任务……在跑」，等它做完再建。别的站点在跑任务不挡新建。
- **不能删除站点，站点不能改名。** 不用的站点在面板里把它的服务停掉，就不占内存和端口了（还占磁盘）。登记表不要手改。
- **整个卸掉**：先在面板里把每个站点的服务都停掉，再照 6.2 停掉代理，最后删掉 `<根>`（各站点都在它下面的 `sites\` 里）。只停代理的话，各站点的服务还留在后台（7.6）。
- **桌面面板和 `upgrade` 命令行只认默认站点**，分享、导入也定位不到某个站点。别的站点用 Web 控制台看和管。
- **代理的日志只有一份**，记在默认站点上（`<根>\logs\gui\agent.log`）；别的站点的日志页里「代理」这个来源是空的。
- 没有站点数量的上限，也没有跨站点的内存提示（7.4）。

### 7.6 代理重启、文件夹不在了

- 停掉代理不影响任何站点的服务，它们接着跑。代理再起来时照登记表把各站点认回来，令牌不变。
- 登记了但文件夹不在的站点（比如那块盘没挂上）在页面上标「目录丢失」，不能操作。登记不会被删，文件夹也不会被替它建回来；把文件夹放回原处、重启代理之后才认。
- 登记表读不懂（格式不对、被改坏了）时，代理这一次只管默认站点，登记表原样留着，原因记在代理日志里；修好后重启代理。
- 新建到一半代理被关了：没建完的文件夹带着「正在创建」的标记留在原地。代理下次起来时把带标记、没登记的文件夹整个删掉，已经登记的只去掉标记；没有标记的文件夹一概不动。之后重新建一次就行。

### 7.7 没有验证过的

真机验收验的是：三个站点同时跑、互不影响；各种重复都被拒绝、不覆盖；重启代理以后认得回来；老接口和旧代理照旧。下面这些没有验到：

- 两个站点同时生成模型、同时大量写库。
- 从别的机器访问站点，以及 7.3 的防火墙命令（命令是页面给的，没有在真机上执行过）。
- 有别的站点时升级默认站点。
- 生成模型以后的内存和磁盘（7.4 的数是空闲时的）。
- 磁盘不够、路径太长、正在升级这三种拒绝，只在自动测试里验过。

---

## 8. 异地协同（Spec 046）

多台服务器上工程代号相同的站点，经其中一台机器上的 mosquitto 互相收发库文件。面板页的行为见 `DASHBOARD-DESIGN.md` 第 20 节，接口见 `PROTOCOL.md` 6.14。

- **发布包怎么带上 mosquitto**：出包时在发布说明的 `sources.mosquitto_dir` 里写本机那份 Mosquitto 目录。`New-StackRelease.ps1` 把它抄进包内 `bin\mosquitto\`。没写、目录不在、或没有 `mosquitto.exe` 就只警告，包里不带，出包不失败。没有这一目录的机器不能当 broker，别的用途不受影响。
- **broker 那台的防火墙**：向导的中继屏给出一条 `netsh advfirewall firewall add rule`（规则名 `AiosCollabBroker-<端口>`）。代理只把命令显示出来，不执行。要别的机器连进来，管理员自己在那台机器上执行。
- **安装根路径不能含空格**。`mosquitto.conf` 里的路径是正斜杠、不加引号；路径里有空格，mosquitto 2.1 会切错。不当 broker 的机器不受这条限制。
- **在面板里组网**：浏览器打开这台的面板。连着的服务器里有一台 `/v1/info` 报 `collab.v1` 时，顶上才有「异地协同」。按工程点「组网」：勾至少两个成员 → 选一台报了 `broker.v1` 且包里有 `bin\mosquitto` 的服务器当中继 → 给每个成员定 location 和自有库 → 校验 → 生成密钥并预检 → 下发并激活。下发先写中继账号并启动，再逐个成员写配置、写组定义、探测、激活。口令和共享密钥只留在这次打开的页面内存里，不进浏览器存储；刷新页面之后要轮换才能再下发。

---

## 附录 A：子命令完整清单

| 入口与命令 | 作用 | 是否需要提权 |
|---|---|---|
| `deploy-dash.exe` | 打开桌面面板（旁有 `deploy-dash.real.toml` 时自动进入本机真实模式） | 不需要 |
| `deploy-dash.exe --agent --root <根> [--listen 地址:端口] [--mock] [--quiet-if-running]` | 以代理身份启动（阻塞运行；退出码 0 正常 / 1 异常 / 2 已有实例；带 `--quiet-if-running` 时已有实例就安静地退出、退出码 0，任务计划用） | 不需要 |
| `deploy-dash-agent.exe --root <根> [--listen 地址:端口] [--mock] [--no-auth] [--quiet-if-running]` | 启动无界面独立代理（适配 Server 2012 R2；`--no-auth` 仅限内网只读；`--quiet-if-running` 同上） | 不需要 |
| `... show-token --root <根>` | 查看（或首次生成）共享访问令牌 | 同服务账户 |
| `... rotate-token --root <根>` | 轮换访问令牌（旧令牌立即失效，运行中代理自动重读） | 同服务账户 |
| `... upgrade-key --root <根> [--rotate \| --disable \| --id]` | 生成 / 轮换 / 禁用 / 查看升级密钥指纹（`--agent` 与独立代理均支持） | 同服务账户 |
| `deploy-dash.exe --agent open-firewall --root <根> [--remote-ip <网段>] [--apply]` | 预览或创建限定源网段/端口/程序的入站防火墙规则 | 仅 `--apply` 需 UAC |
| `deploy-dash.exe --agent install-autostart --root <根> [--listen 地址:端口] [--apply]` | 预览或注册登录自启任务计划：当前账户登录时起代理，之后每 5 分钟检查；建不了时退到启动文件夹的快捷方式（见 2.6） | 不需要且**不要**提权 |
| `deploy-dash.exe --agent install-boot-start --root <根> [--listen 地址:端口] [--store-password] [--apply]` | 预览或注册开机自启任务计划：开机不用登录就起代理，之后每 5 分钟检查；装完当场试跑（见 2.7） | `--apply` 弹 UAC |
| `deploy-dash.exe --agent uninstall-autostart [--apply]` | 预览或删掉自启：两种任务计划和启动文件夹的快捷方式 | 同原账户；删开机自启时弹 UAC |
| `deploy-dash.exe upgrade --source <目录> (--all \| --servers <列表>) [选项]` | 命令行多机自动升级（`--canary` / `--yes` / `--json` / `--no-agent` 等） | 不需要 |

`open-firewall`、`install-autostart`、`install-boot-start`、`uninstall-autostart` 也能用无界面代理跑：`deploy-dash-agent.exe <子命令> …`，参数相同。

> 协议详情参阅：`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md` 与 `tools/deploy-dash/docs/UPGRADE-API.md`。
