# plant3d-web 离线安装包（Linux x86_64）

完整包包含数据库、模型后端、rs-server、plant3d-web、Plant UI 和监控代理。用 `stack.sh` 起停。

它和 Windows 的离线包是同一套东西。前端、plant-ui、后端配置模板和 E3D 库结构定义，和对应的 Windows 包逐个文件相同。
各部件的版本、对应的是哪个 Windows 包，见 `release.json`。

## 0.6.1 HH

新建本地库的密码在首次启动时生成，后端和数据服务使用同一份凭据。已有站点须保留数据库及原配置。外部推送需配置平台令牌，预览无需向平台提交。

打包时从 Windows 完整包读取数据服务的提交、版本和项目类型，并校验 Linux 程序的版本标记。类型校验使用支持 PCRE 的 GNU grep。启动和日常操作无需 Python。

## 按项目类型打包

在 Linux stack build 工作流里选择 `HH` 或 `HD`。HH 从 Gitee 的 `hh-develop` 构建，HD 从 `develop` 构建。请在 Actions 仓库密钥 `RS_SERVER_GITEE_URL` 中提供 Gitee rs-server 的 HTTPS 克隆地址，私有仓使用独立的只读凭据。未配该密钥时，HH 停止构建，HD 仍使用原有的 GitHub 来源。构建产物中的 `BUILD.txt` 记录项目类型、分支和提交。

运行 `pack-release.sh` 时，在原有参数后加 `--variant HH --rs-server /path/to/rs-server` 或 `--variant HD --rs-server /path/to/rs-server`。用 `--from` 指定同类型的 Windows 解包目录。脚本核对来源清单中的类型、分支、版本和完整提交，检查 Linux 后端的项目类型标记，以及 rs-server 的版本标记、提交标记和核化 Excel 路由，校验结果写进 `release.json` 的 `project_variant` 和 `rs-server` 组件。

提供 rs-server 且来源清单已标注类型时，省略 `--variant` 也会校验。兼容仅在组件中标注 `project_variant` 的旧监控包；若同时提供 `variant`，两者必须一致。旧监控包未显式指定分版时允许后端缺少类型标记，已有标记仍须匹配。无类型的旧清单仅在省略该参数时可用，缺乏证据的分支留空。原有不含 rs-server 的打包方式仍可使用。

## 要求

- x86_64 的 Linux。目标环境为 Ubuntu 24.04。`release.json` 里的 `requires.glibc` 是包里的程序要的最低 glibc 版本。
- 要有这些命令：bash（4 以上）、curl、awk、ss、setsid、flock、realpath。root 启动还需要 util-linux 的 setpriv。Ubuntu Server 缺省都有。
  缺了就装：`apt install curl iproute2 util-linux coreutils gawk`。
- E3D 工程文件在这台机器上，或者挂载上来。
- 物理内存 `<= 20 GB` 或未启用交换区（`SwapTotal = 0`）的机器上，`stack.sh` 启动后端时会自动将未在 `[backend.env]` 中显式指定的 `RAYON_NUM_THREADS`、`MALLOC_ARENA_MAX`、`AIOS_MODEL_READ_CONNECTIONS` 设为 `2`，防止首次入库并发峰值引发内存抖动。
- 包里的 nginx 取自 Ubuntu 24.04 的 nginx 1.24.0。它在别的发行版上起不来的话，装那个系统自己的 nginx，
  再把它的程序文件拷过来换掉包里的：`cp "$(readlink -f "$(command -v nginx)")" bin/nginx/nginx`。

## 安装和启动

1. 核对压缩包（可选）：`sha256sum -c <包名>.tar.gz.sha256`。
2. 解压。解出来的目录就是运行目录，配置、数据库数据、日志都在它下面，所以放到空间够的盘上。

   ```sh
   tar -xzf <包名>.tar.gz -C /opt
   cd /opt/<包名>
   ```

3. 第一次运行 `./stack.sh up`。它照 `stack.default.toml` 生成 `stack.toml`，然后停下，什么都不起。
4. 改 `stack.toml` 最上面的 `[project]`：E3D 工程根目录、项目名、项目编码、E3D 版本、MDB。
5. `./stack.sh doctor`：只检查，不起服务。有问题会逐条说怎么办。
6. `./stack.sh up`：按数据库、后端、前端的顺序起，起一个查一个。
7. `./stack.sh smoke`：冒烟检查。
8. 浏览器打开 `http://<这台机器的地址>:3100/`。

### 排查 nginx 权限

用实际启动账户运行 `./stack.sh doctor`。它会检查 nginx 工作账户能否逐级进入静态文件目录，读取首页和一份脚本或样式表。遇到禁止访问的路径时，`up` 会在启动服务前退出，返回 2。

- 普通账户启动时，nginx 使用同一身份。这个账户能读取的站点配置，nginx 也能读取。需要权限隔离时，使用独立的低权限工作账户。
- root 启动时，预检按自定义模板中的 `user` 指令或 nginx 编译默认账户检查。为工作账户补充必要的父目录遍历权和静态文件读取权。不要递归开放站点。
- 只有启动账户应能读取 `stack.toml`、两个服务的 `DbOption.toml`、`run/gui/agent.token` 和数据库目录。降权账户有访问权时，按提示限制对应路径，再运行 `doctor`。脚本不会自动放宽权限。

## 日常

| 做什么 | 命令 |
| --- | --- |
| 看状态 | `./stack.sh status` |
| 全部停掉 | `./stack.sh down` |
| 限时等待写入结束并停机 | `./stack.sh down --wait-seconds 60` |
| 只起、停、重启一个服务 | `./stack.sh start backend`、`./stack.sh stop backend`、`./stack.sh restart backend`（服务名：`database`、`backend`、`frontend`） |
| 初始化指定设计库并生成模型 | `./stack.sh init 7997 8000`（房间有缺口仍要继续时加 `-AllowDegradedRooms`） |
| 重新初始化房间参照模型 | `./stack.sh rooms-rebuild` |
| 全部命令和退出码 | `./stack.sh help` |

### 安全停机

`down` 只处理当前站点有启动记录、进程身份和端口匹配的服务。默认检查一次。后端忙或无法确认空闲时返回 6。`--wait-seconds N` 接受 1 至 86400 的整数，空闲检查、网络请求、轮询和退出等待共用一个截止时间。它不能与 `-Force` 或 `-WhatIf` 同用。

输出中的 `[+…ms]` 是命令开始后的累计时间。查看 `health`、`queue`、`tasks`、后台待写数量、可用内存和各进程退出记录。若等待空闲超时，先运行 `./stack.sh status` 核查任务。若服务退出超时或端口仍在监听，命令返回 4，后续服务保持原状。完成写入后再运行 `down`，确认端口释放后再升级。脚本不会自动使用 `-Force`。强停可能中断写入。

### 读懂检查结果

`./stack.sh status -Json` 保留原字段，在 `diagnostics` 中分别给出服务、工程和设计库同步结果。`missing_dbnums` 表示 MDB 引用了未找到的库。核对工程目录和搜索路径，补齐缺库后再运行 `./stack.sh smoke`。服务在线时，工程仍可能降级。严格冒烟遇到降级仍返回 5。

`design_libraries` 只统计当前列表中的设计库。只有已初始化且 `model_verdict` 为 `in_sync` 才计入已同步。`not_judged`、缺字段和未初始化都不能证明模型同步。房间数和面板数来自房间参照模型，可预览数要按所选设计库另查。

写入遇到 HTTP 401 或 `site_access.login` 时，先从受信代理重新登录普华。已有模型仍可查看。在监控面板只选未完成库，使用本人普华网页的账号菜单确认三分钟配对码，再回到监控面板确认生成。命令行不会接管网页凭据。没有配置受信代理时，请联系站点管理员。数据中心推送令牌不能替代普华登录。

服务起来之后不依赖这个终端，退出登录它们还在。这一版没有开机自启：机器重启之后要再运行一次 `./stack.sh up`。

## 端口

| 端口 | 是什么 |
| --- | --- |
| 3100 | plant3d-web，浏览器打开的就是它 |
| 9098 | rs-server（可选，包内带 `bin/rs-server` 时启用：元数据、提资与同源 plant-ui 入口） |
| 8022 | 后端。它的根路径是 plant-ui 网页版 |
| 8009 | 数据库。只听 127.0.0.1，别的机器连不到 |
| 8600 | 部署监控面板代理（可选：`./deploy-dash-agent --root . --listen 127.0.0.1:8600`；配置开机自启：`./deploy-dash-agent install-boot-start --root . --dry-run`） |

和别的程序冲突时，改 `stack.toml` 里对应的 `port`。
同一台机器上还有另一套时，把那一套的端口写进 `[guard] protect_ports`：这些端口本套不用，占着它们的进程本套也不会停。
只想让本机访问：`[listen] loopback_only = true`。

## 目录

- 安装包里带的：`stack.sh`、`stack.default.toml`、`release.json`、`bin/`、`config/`、`resource/`、`schema/`、`web/`、`www/`。
- 运行中产生的，属于你：`stack.toml`、`data/`（数据库数据）、`work/`（后端的配置和运行文件）、`logs/`、`run/`、`tmp/`。

后端的配置是 `work/backend/DbOption.toml`。它在第一次起的时候从模板生成，之后入口不再改它。

## 核对包里的文件

```sh
bin/jq -r '.files[] | "\(.sha256)  \(.path)"' release.json | sha256sum -c --quiet
```

没有输出就是全部一致。

## 原地升级新一版安装包

安装包内不含 `stack.toml`、`data/`、`work/`、`logs/`、`run/`，解压覆盖到现有运行目录不会改动工程配置和已有数据库数据：

```sh
cd /opt/<运行目录>
./stack.sh down || exit $?
tar -xzf /path/to/<新版包名>.tar.gz --strip-components=1 -C .
./stack.sh doctor
./stack.sh up
./stack.sh smoke
```

## 这一版没有的

- 开发档 Vite 前端与桌面版原生面板程序（离线生产包内置 nginx 前端与 Web 部署监控面板，已支持全套四服务编排、`init`、`rooms-rebuild`、`systemd` 自启、多站点与 `.tar.gz` 在线升级回滚）。
