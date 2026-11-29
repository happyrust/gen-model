# Ubuntu 监控部署包计划（2026-11-29）

把 Windows 的离线安装包（`plant3d-web-offline-…-r11`，入口 `stack.ps1` 加部署面板）做成能在 Ubuntu 上装的包，
部署到 123.57.182.243 测三维校审。这份文档记已经做到哪、剩下什么、每一步怎么验。

## 完成标准

1. 一条打包脚本出 `tar.gz`，带版本清单和校验值，结构对齐 Windows 包。
2. 在服务器上解压到新目录，`./stack.sh up` 起得来，`doctor` 和 `smoke` 通过，面板网页能打开并显示各服务状态，`down` 停得干净。
3. 用包里的前端打开样例工程，三维校审的验收旅程（只读和建单）在这套新服务上通过。
4. 服务器上现有的服务前后不变。Windows 包的 stack 测试仍然全过。

## 已经做到的（2026-11-29，都是实测）

- `scripts/stack/linux/stack.sh`：bash 入口，`doctor`、`up`、`down`、`status`（含 `-Json`）、`smoke`。
  在 123.57.182.243（Ubuntu 24.04）上用全新目录跑通：三个服务起得来、停得干净，重复 `up` 不动已有进程，
  缺省端口和同机现有服务冲突时 `doctor` 报出占用者并拒绝。
- `scripts/stack/linux/stack.default.toml`：Linux 包的缺省配置。
- 数据库程序：服务器上已有 Linux 版的自家分支（`/opt/aios-database/bin/surreal`，
  `2.1.4+20250317.45013fc9e`），和 Windows 包里的是同一个提交，可以直接收进包。
- nginx：Ubuntu 自带的 `/usr/sbin/nginx`（1.24.0）拷进包里的 `bin/nginx/`，旁边放 `conf/mime.types`，能用。
- jq 1.8.2 的静态程序放在 `bin/jq`（官方发布页的校验值核对过）。

这些试验用的后端是服务器上现成的 0.1.44 Linux 版。0.1.56 的 Linux 版还没有。

## 设计决定

- **Linux 上不用 PowerShell**（负责人 11-29 定）。入口是 bash 脚本，包里不带 PowerShell。
  试过让 `stack.ps1` 在 PowerShell 7 上跑（能跑通），已撤掉。
- **和 stack.ps1 对齐的东西**：`stack.toml` 的写法、命令和参数（`-Config`、`-Force`、`-Json`、`-WhatIf`）、退出码
  （2 配置或预检有问题，3 锁被占，4 服务没起好，5 状态或冒烟不正常，6 后端在忙拒停）、`run/state.json`、`status -Json`、
  拒停时「✗」和「·」开头的行。这样面板代理在两个系统上用同一套调用方式。
- **进程由入口自己管**，和 Windows 一样，不交给 systemd。服务用 `setsid` 脱离终端会话。
  开机自启另写一个调 `stack.sh up` 的 systemd 单元（还没做）。
- **JSON 用 jq**，不手写解析。包里带一份，系统有的话也认。
- **程序路径不能是符号链接**：入口按 `/proc/<pid>/exe` 认进程。

## 剩下的工作

按依赖排。每一项的「验」是过关条件。

### 1. Linux 版后端 0.1.56（卡在「在哪里编」，等负责人定）

- [ ] 定编译地点。三个办法：Cursor 云端的 Linux 机器（源码要离开本机）；本机用 zig 交叉编（要占编译锁，C++ 依赖可能编不过）；
      服务器的 Docker（可用内存 5.6 GB，同机有 Oracle 和 ERP，不建议）。本机没有 WSL 和 Docker，gen-model 的 GitHub CI 自 11-23 起因账单全红。
- [ ] 照 `.github/workflows/linux-binary.yml` 的步骤编：`release/0.1.56-r11` @ `922a8b418`，五个 vendor 仓和 plant-ui 的 `web/public` 用编 Windows r11 时的那一版，
      `nightly-2026-08-02`，`--no-default-features --features ws,gen_model,manifold,project_hd,http_api`，`RUSTFLAGS="-Z threads=8 --cfg rustix_use_libc"`。
- 验：`aios-database version` 报 0.1.56 和 `g922a8b418`；放进试验目录后 `stack.sh up` 起得来，`smoke` 全过。
- 风险：非 Windows 的代码路径从 10-26 起没编过，可能要修编译错误。`issues/ISSUE-023` 的单实例锁在 Linux 真机上还没跑过。

### 2. 面板代理 `deploy-dash-agent` 的 Linux 版

工作树里有一批改动，还没有编译验证完：`winsys_unix.rs`（监听端口表、进程采样、磁盘和内存余量、本地时间），
`headless_agent.rs` 按系统选系统层，`data/stack.rs`、`data/remote.rs`、`data/upgrade.rs` 把 Windows 专有的引用分开。
第一次 Linux 目标的 `cargo check` 只报 1 处错（已修），第二次报 31 处（都在 `winsys.rs` 和三个 `data/*.rs`，上面的改动就是针对它们），
第三次在排编译锁时因为本机内存余量不够没有开跑。

- [ ] 经编译锁跑通两条检查（在仓库的上一级目录、`RUSTUP_TOOLCHAIN=stable`）：
      `cargo check -p deploy-dash --bin deploy-dash-agent --target x86_64-unknown-linux-musl --offline --manifest-path <工作树>/tools/deploy-dash/Cargo.toml`，
      以及不带 `--target` 的同一条（确认 Windows 没编坏）。
- [ ] 改成在 Linux 上调 `stack.sh`：`deploy-agent/src/stack_cli.rs` 和 `deploy-dash/src/data/stack.rs` 的 `spawn_ps_job` 现在还是去找 PowerShell。
      整套起停（`run_job`）参数不用变。单个服务的起停（`run_ps_script_job`）现在是拼一段 PowerShell 调 `stack.ps1 __lib` 里的函数，
      Linux 上要先给 `stack.sh` 加 `start <服务>`、`stop <服务>` 两条子命令，再让代理调它们。
- [ ] 用 `x86_64-unknown-linux-musl` 目标加 `-C linker=rust-lld` 在 Windows 上链出静态程序（stable 工具链已装这个目标）。
- 不做：开机自启的安装（Windows 用计划任务）、在线升级、桌面版面板（GPUI）。这些在 Linux 第一版里没有。
- 验：服务器上 `deploy-dash-agent --root <包目录> --listen 127.0.0.1:<端口>` 起得来，网页面板里三个服务的状态和 `stack.sh status` 一致，
  从面板停、起一遍。

### 3. rs-server

- [ ] 编 Linux 版（`rs-server` develop @ `e3aac12`）。
- [ ] `stack.sh` 接 rs-server：照 `stack.ps1` 的 `Initialize-RsServerFiles`、`Update-PlantUiWebConfig`、`Copy-RsServerPlantUi` 生成它的运行目录和配置，
      库版本对上之后才起（`wait_storage_version`）。现在配置里开着 rs-server 时 `stack.sh` 直接报错。
- 三维校审不依赖它，可以排在后面。

### 4. 打包脚本

- [ ] 从 Windows 包的摆包目录派生：平台无关的部分（`config`、`resource`、`schema`、`web`、`www`）原样拷，这样账号口令的清空和清单校验不用再做一遍；
      换上 Linux 的程序（`bin/surreal`、`bin/aios-database`、`bin/nginx/`、`bin/jq`、`deploy-dash-agent`）；放进 `stack.sh`、Linux 的 `stack.default.toml` 和说明；
      重写 `release.json` 里这几个部件的路径、大小、校验值。
- [ ] 用能写 Unix 权限位的工具出 `tar.gz`（Windows 自带的 tar 不记可执行位，目录还会是 777），另出 `.sha256`。
- 验：在服务器上从 `tar.gz` 解到全新目录，不补任何文件，`doctor` 通过。

### 5. 部署到服务器并验收

- [ ] 并排部署：新目录、端口 18009 / 18022 / 13100、`loopback_only = true`、`protect_ports` 列上现有服务的端口、
      用 `systemd-run --scope -p MemoryMax=…` 限内存，工程用 `/data/plant-stack-dev/e3d` 这份副本。不碰现有的库和 60 张校审单。
- [ ] 从本机经 SSH 隧道访问，跑 plant3d-web 的 `verify-plant3d-web` 技能：只读旅程，再跑建单旅程 tc1、tc2、resave（这套是独立的库，可以写）。
- 验：完成标准的 2、3、4 条。

### 6. `stack.sh` 补齐（按需）

`init`、`rooms-rebuild`、`watch`、`prepare`、`config`、认领游离进程、必备数据和库版本的细查（`status -Json` 的 `rooms`、`essential` 现在是 null）、
给 `stack.sh` 写自动化测试（Windows 那边有 `scripts/stack/tests`，Linux 这边现在只有服务器上的实跑）。

## 服务器上的试验现场

`/data/plant-stack-dev/`，约 5.7 GB，都是这次建的，没有服务在跑：

- `e3d/`：样例工程和四个关联工程的副本（5.2 GB）。
- `proto/`：Linux 程序（surreal、后端 0.1.44、nginx）和 r11 包里平台无关的文件。
- `sh2/`：最后一次试验的运行目录，里面有 `stack.sh`、配置、日志和一个空库。
- `dl/`：jq、`stack.sh`、缺省配置。

要清掉：`rm -rf /data/plant-stack-dev`。现有的 `aios-database`、`aios-surrealdb`、`nginx` 没有动过。

## 证据和记录

- 决策日志：`D:\work\plant-code\old\_scratch\ubuntu-stack-20261129\decisions.tsv`。
- 撤掉的 PowerShell 方案的补丁：同一目录下 `dropped\`。
- Windows 测试对照：同一目录下 `stack-tests\`（未改动的 r11 在这台机器上是通过 129、跳过 3、不过 1）。
