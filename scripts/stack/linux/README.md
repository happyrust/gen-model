# plant3d-web 离线安装包（Linux x86_64）

完整包包含数据库、模型后端、rs-server、plant3d-web、Plant UI 和监控代理。用 `stack.sh` 起停。

它和 Windows 的离线包是同一套东西。前端、plant-ui、后端配置模板和 E3D 库结构定义，和对应的 Windows 包逐个文件相同。
各部件的版本、对应的是哪个 Windows 包，见 `release.json`。

## 0.6.0 HH

新建本地库的密码在首次启动时生成，后端和数据服务使用同一份凭据。已有站点须保留数据库及原配置。外部推送需配置平台令牌，预览无需向平台提交。

打包时从 Windows 完整包读取数据服务的提交、版本和项目类型，并校验 Linux 程序的版本标记。带项目类型的包需要 Python 3 执行打包校验。启动和日常操作无需 Python。

## 要求

- x86_64 的 Linux。目标环境为 Ubuntu 24.04。`release.json` 里的 `requires.glibc` 是包里的程序要的最低 glibc 版本。
- 要有这些命令：bash（4 以上）、curl、awk、ss、setsid、flock、realpath。Ubuntu Server 缺省都有。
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

## 日常

| 做什么 | 命令 |
| --- | --- |
| 看状态 | `./stack.sh status` |
| 全部停掉 | `./stack.sh down` |
| 只起、停、重启一个服务 | `./stack.sh start backend`、`./stack.sh stop backend`、`./stack.sh restart backend`（服务名：`database`、`backend`、`frontend`） |
| 初始化指定设计库并生成模型 | `./stack.sh init 7997 8000`（房间有缺口仍要继续时加 `-AllowDegradedRooms`） |
| 重新初始化房间参照模型 | `./stack.sh rooms-rebuild` |
| 全部命令和退出码 | `./stack.sh help` |

后端正在初始化库或写模型的时候，`down` 和 `stop backend` 不停它，会说它在忙什么。确实要停，加 `-Force`。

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
./stack.sh down
tar -xzf /path/to/<新版包名>.tar.gz --strip-components=1 -C .
./stack.sh doctor
./stack.sh up
./stack.sh smoke
```

## 这一版没有的

- 开发档 Vite 前端与桌面版原生面板程序（离线生产包内置 nginx 前端与 Web 部署监控面板，已支持全套四服务编排、`init`、`rooms-rebuild`、`systemd` 自启、多站点与 `.tar.gz` 在线升级回滚）。
