# Ubuntu 监控部署包计划（2026-11-29，11-30 更新）

把 Windows 的离线安装包（`plant3d-web-offline-…-r11`，入口 `stack.ps1` 加部署面板）做成能在 Ubuntu 上装的包，
部署到 123.57.182.243 测三维校审。这份文档记已经做到哪、剩下什么、每一步怎么验。

## 完成标准

1. 一条打包脚本出 `tar.gz`，带版本清单和校验值，结构对齐 Windows 包。
2. 在服务器上解压到新目录，`./stack.sh up` 起得来，`doctor` 和 `smoke` 通过，面板网页能打开并显示各服务状态，`down` 停得干净。
3. 用包里的前端打开样例工程，三维校审的验收旅程（只读和建单）在这套新服务上通过。
4. 服务器上现有的服务前后不变。Windows 包的 stack 测试仍然全过。

现在的位置：第 1 条的脚本有了，正式的包还出不来，缺 0.1.56 的 Linux 版后端。第 2 条除面板以外，用 0.1.44 的后端走通了。
第 3 条没开始。第 4 条前半句每一轮都核对过，后半句还没有重跑（代理的改动编过之后要跑）。

## 已经做到的（都在 123.57.182.243 上实测，Ubuntu 24.04）

- `scripts/stack/linux/stack.sh`：bash 入口。
  - `doctor`、`up`、`down`、`status`（含 `-Json`）、`smoke`。全新目录跑通：三个服务起得来、停得干净，重复 `up` 不动已有进程，
    缺省端口和同机现有服务冲突时 `doctor` 报出占用者并拒绝。
  - `start`、`stop`、`restart <服务>`：只动一个服务，给面板的按钮用。33 组用例，含后端不应答时 `stop backend` 和 `down` 拒停
    （退出码 6）、`-Force` 强停、锁被占（3）。
  - 等必备数据（SYST 等）入库：照 `stack.ps1` 的 `essential_data` 逻辑。`up` 在后端起好之后等结论，没有全部入库时退出码 4；
    `status` 和 `smoke` 各多一项。用 0.1.44 的后端实跑走的是「老后端没有这一格，跳过」那条路；全部入库、还在入库、没入成
    这三条路只有测试里的样例应答走过。
- `scripts/stack/linux/tests/run.sh`：入口的函数级测试，不起服务。90 项全过；故意改坏两处后它报出的正是这两处。
- `scripts/stack/linux/pack-release.sh`：打包脚本。从解开的 Windows 包派生，平台无关的 392 个文件逐个对着 Windows 包的清单核对；
  后端的版本或提交和 Windows 包不一致时不出包。用 0.1.44 的后端加 `--allow-backend-mismatch` 试打了一个 TEST 包（165 MB，401 个文件），
  解到全新目录、不补任何文件：校验值和清单核对通过，第一次运行生成 `stack.toml`，改端口后 `doctor`、`up`、`smoke`、`down` 全过。
- `scripts/stack/linux/README.md`：随包带的安装说明。`scripts/stack/linux/stack.default.toml`：缺省配置。
- 数据库程序：服务器上已有 Linux 版的自家分支（`/opt/aios-database/bin/surreal`，`2.1.4+20250317.45013fc9e`），
  和 Windows 包里的是同一个提交，可以直接收进包。
- nginx：Ubuntu 自带的 `/usr/sbin/nginx`（1.24.0）拷进包里的 `bin/nginx/`，旁边放 `conf/mime.types`，能用。
- jq 1.8.2 的静态程序放在 `bin/jq`（官方发布页的校验值核对过）。

- 校审验收的演练（11-30）：把 TEST 包解到全新目录起起来（端口 18009 / 18022 / 13100，只听本机，限内存 3 GB，空库），
  从本机经 SSH 隧道访问包里的前端，跑 plant3d-web 的 `scripts/online-review-acceptance.mjs`：
  `smoke` 2/2、`tc1` 20/20、`tc2` 33/33、`resave` 23/23 步全过，三张单都走到 approved。nginx 记录里没有 5xx。
  404 有两种：`/api/v1/node/model-status`（0.1.44 的后端没有这个接口）和 `/review/config/model-display.config.json`
  （前端在嵌入页下按相对路径取配置，包里的 nginx 规则对找不到的 JSON 回 404；Windows 包是同一套规则）。
  这说明验收的跑法在 Linux 的包上走得通。它用的是 0.1.44 的后端，不能代替 0.1.56 的验收。

这些试验用的后端都是服务器上现成的 0.1.44 Linux 版。0.1.56 的 Linux 版还没有。

## 设计决定

- **Linux 上不用 PowerShell**（负责人 11-29 定）。入口是 bash 脚本，包里不带 PowerShell。
  试过让 `stack.ps1` 在 PowerShell 7 上跑（能跑通），已撤掉。
- **和 stack.ps1 对齐的东西**：`stack.toml` 的写法、命令和参数（`-Config`、`-Force`、`-Json`、`-WhatIf`）、退出码
  （2 配置或预检有问题，3 锁被占，4 服务没起好或必备数据没入全，5 状态或冒烟不正常，6 后端在忙拒停）、`run/state.json`、`status -Json`、
  拒停时「✗」和「·」开头的行。这样面板代理在两个系统上用同一套调用方式。
- **单个服务的起停由入口自己提供**。Windows 上代理是拼一段 PowerShell 去调 `stack.ps1` 里的函数；Linux 上没有这条路，
  所以 `stack.sh` 有 `start`、`stop`、`restart <服务>`，代理直接调。
- **进程由入口自己管**，和 Windows 一样，不交给 systemd。服务用 `setsid` 脱离终端会话。
  开机自启另写一个调 `stack.sh up` 的 systemd 单元（还没做）。
- **JSON 用 jq**，不手写解析。包里带一份，系统有的话也认。
- **程序路径不能是符号链接**：入口按 `/proc/<pid>/exe` 认进程。
- **Linux 包从 Windows 包派生**，不另起一份部件清单。前端、plant-ui、账号口令清空过的后端配置模板，在出 Windows 包时已经定了，
  打包脚本只核对它们和那个包的清单一致。

## 剩下的工作

按依赖排。每一项的「验」是过关条件。

### 1. Linux 版后端 0.1.56（卡在「在哪里编」，等负责人定）

- [ ] 定编译地点。三个办法：
  - Cursor 云端的 Linux 机器。照 CI 的步骤原样编，最稳。代价是 gen-model 和五个 vendor 仓的源码要离开本机。
  - 本机交叉编（zig 做 C/C++ 的交叉编译器）。源码不动地方。依赖里带原生代码的有 `manifold-csg-sys`（cmake 加 bindgen）、
    `libsqlite3-sys`、`ring`，没有 openssl。要给 `nightly-2026-08-02` 加 Linux 目标、下 zig 和 cargo-zigbuild。全量 release
    编一遍 1072 个包要一直占着编译锁，这段时间别的代理编不了；C++ 那几个包能不能一次编过没有把握。
  - 服务器的 Docker。可用内存 5.6 GB、没有交换区，同机有 Oracle 和 ERP，不建议。
  - 本机没有 WSL 和 Docker，gen-model 的 GitHub CI 自 11-23 起因账单全红。
- [ ] 照 `.github/workflows/linux-binary.yml` 的步骤编：`release/0.1.56-r11` @ `922a8b418`，五个 vendor 仓和 plant-ui 的 `web/public` 用编 Windows r11 时的那一版，
      `nightly-2026-08-02`，`--no-default-features --features ws,gen_model,manifold,project_hd,http_api`，`RUSTFLAGS="-Z threads=8 --cfg rustix_use_libc"`。
- 验：`aios-database version` 报 0.1.56 和 `g922a8b418`（打包脚本会核对这两样）；放进试验目录后 `stack.sh up` 起得来，必备数据入库，`smoke` 全过。
- 风险：非 Windows 的代码路径从 10-26 起没编过，可能要修编译错误。`issues/ISSUE-023` 的单实例锁在 Linux 真机上还没跑过。
- 能装到多老的系统：现成的数据库程序和 0.1.44 后端都要 glibc 2.39（Ubuntu 24.04）。要支持更老的系统，数据库和后端都得在老系统上重编。
  目标服务器是 24.04，现在不用管。

### 2. 面板代理 `deploy-dash-agent` 的 Linux 版

改动在工作树里，还没有提交，因为还没有编译验证过：

- `deploy-dash/src/winsys_unix.rs`：系统层的 Linux 那一半（监听端口表、进程采样、磁盘和内存余量、本地时间）。
- `deploy-dash/src/data/stack.rs`：入口按系统分。Linux 上用 bash 跑 `stack.sh`；单个服务的起停调它的 `start`、`stop`、`restart`。
- `deploy-agent/src/stack_cli.rs`：同上（升级流程里跑入口的那一份）。
- `deploy-agent/src/sys.rs`：探 `run/stack.lock` 改成试拿同一把 flock（`stack.sh` 拿的就是它）。
- `headless_agent.rs`、`data/remote.rs`、`data/upgrade.rs`：把 Windows 专有的引用分开；找包根目录时按系统认入口脚本的名字。

- [ ] 经编译锁跑通两条检查（在仓库的上一级目录、`RUSTUP_TOOLCHAIN=stable`）：
      `cargo check -p deploy-dash --bin deploy-dash-agent --target x86_64-unknown-linux-musl --offline --manifest-path <工作树>/tools/deploy-dash/Cargo.toml`，
      以及不带 `--target` 的同一条（确认 Windows 没编坏）。跑法见证据目录里的 `build\run-agent-checks.ps1`。
      本机的编译锁一直被别的代理占着，或者内存余量不到开工线，排了几轮都没轮到。
- [ ] Windows 上重跑 `tools/deploy-dash` 的测试，确认没有改坏。
- [ ] 用 `x86_64-unknown-linux-musl` 目标加 `-C linker=rust-lld` 在 Windows 上链出静态程序（stable 工具链已装这个目标）。
- 不做：开机自启的安装（Windows 用计划任务）、在线升级（那边还是拼 PowerShell 调 `stack.ps1` 里的函数）、桌面版面板（GPUI）、
  同一个目录只许一个代理的单实例锁（Linux 上现在是空实现）。
- 验：服务器上 `deploy-dash-agent --root <包目录> --listen 127.0.0.1:<端口>` 起得来，网页面板里三个服务的状态和 `stack.sh status` 一致，
  从面板停、起一遍。

### 3. rs-server

- [ ] 编 Linux 版（`rs-server` develop @ `e3aac12`）。
- [ ] `stack.sh` 接 rs-server：照 `stack.ps1` 的 `Initialize-RsServerFiles`、`Update-PlantUiWebConfig`、`Copy-RsServerPlantUi` 生成它的运行目录和配置，
      库版本对上之后才起（`wait_storage_version`）。现在配置里开着 rs-server 时 `stack.sh` 直接报错。
- 三维校审不依赖它，可以排在后面。

### 4. 出正式的包

- [ ] 后端编出来之后，在 Linux 上跑（要 x86_64，脚本会运行各程序核对版本）：

  ```sh
  scripts/stack/linux/pack-release.sh --from <Windows r11 包解开的目录> \
      --surreal <surreal> --backend <aios-database 0.1.56> --nginx <nginx> --mime <mime.types> --jq <jq> \
      [--agent <deploy-dash-agent>] --out <输出目录>
  ```

- 验：不加 `--allow-backend-mismatch` 能出包；在服务器上从 `tar.gz` 解到全新目录，不补任何文件，`doctor` 通过。

### 5. 部署到服务器并验收

- [ ] 并排部署：新目录、端口 18009 / 18022 / 13100、`loopback_only = true`、`protect_ports` 列上现有服务的端口、
      用 `systemd-run --scope -p MemoryMax=…` 限内存，工程用 `/data/plant-stack-dev/e3d` 这份副本。不碰现有的库和 60 张校审单。
- [ ] 从本机经 SSH 隧道访问（`ssh -N -L 43100:127.0.0.1:13100 root@<服务器>`），在 plant3d-web 的检出里设 `P3D_BASE=http://127.0.0.1:43100`、
      `P3D_BROWSER_CHANNEL=chrome`，跑 `node scripts/online-review-acceptance.mjs smoke`，再跑 `tc1`、`tc2`、`resave`（这套是独立的库，可以写）。
      这样测到的是包里自己的前端。用 0.1.44 的后端演练过一遍，全过（见上面）。
- [ ] 定包里带哪一版前端。r11 的前端是 `5034e4d0`，不含 11-29 合进 plant3d-web `main` 的四处校审修复（`42af59c0`）。
      打包脚本只认和 Windows 包一致的前端：要带新前端，得先出一版新的 Windows 包。
- 验：完成标准的 2、3、4 条。

### 6. `stack.sh` 补齐（按需）

`init`、`rooms-rebuild`、`watch`、`prepare`、`config`、认领游离进程、房间和库版本的细查（`status -Json` 的 `rooms` 现在是 null）、
开机自启的 systemd 单元、换新一版的做法（解压覆盖还没有验证过）。

## 服务器上的试验现场

`/data/plant-stack-dev/`，约 6.3 GB，都是这次建的，没有服务在跑：

- `e3d/`：样例工程和四个关联工程的副本（5.2 GB）。
- `proto/`：Linux 程序（surreal、后端 0.1.44、nginx）、r11 包里平台无关的文件和它的 `release.json`。可以直接当打包脚本的 `--from`。
- `sh2/`、`sh3/`：两次试验的运行目录，里面有 `stack.sh`、配置、日志和空库。
- `out/`：试打的 TEST 包（`tar.gz`、`.sha256`、`release.json`、打包日志）。
- `inst-test/`：TEST 包解出来的那一套，校审验收演练用的。库里有演练建的三张 `ACCEPT-20261129-…` 测试单。
- `dl/`：jq，以及 `scripts/stack/linux/` 的一份副本（含测试）。

要清掉：`rm -rf /data/plant-stack-dev`。现有的 `aios-database`、`aios-surrealdb`、`nginx` 没有动过。

## 证据和记录

- 决策日志：`D:\work\plant-code\old\_scratch\ubuntu-stack-20261129\decisions.tsv`。
- 撤掉的 PowerShell 方案的补丁：同一目录下 `dropped\`。
- Windows 测试对照：同一目录下 `stack-tests\`（未改动的 r11 在这台机器上是通过 129、跳过 3、不过 1）。
- 重跑入口的测试：在 Linux 上 `JQ=<jq> bash scripts/stack/linux/tests/run.sh`。
