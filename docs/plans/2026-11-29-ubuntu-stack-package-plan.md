# Ubuntu 监控部署包计划（2026-11-29，11-30 完结验收更新）

把 Windows 的离线安装包（入口 `stack.ps1` 加部署面板）扩展为原生支持 Ubuntu 24.04（`x86_64`）的离线包，
部署到 `123.57.182.243` 并排完成服务编排、面板监控与 `AvevaMarineSample` 外部流程三维校审验收。
后续运维增强与待拍板项统一收口至总控 Issue **#430** 及子单 **#431–#436**。

## 完成标准与达成结果

1. **一条打包脚本出 `tar.gz`，带版本清单和校验值，结构对齐 Windows 包** — **已达成**。
   产出正式离线包 `plant3d-web-offline-v0.2.13-backend-v0.1.57-20261130-r12-linux-x86_64.tar.gz`（167,169,306 字节，SHA-256 `1c9bb298457b8071c7cfc8a64fa74943ac85d8e597b4e403a95b05e574554b18`，带 `.sha256` 与 `.release.json`）。
2. **在服务器上解压到新目录，`./stack.sh up` 起得来，`doctor` 和 `smoke` 通过，面板网页能打开并显示各服务状态，`down` 停得干净** — **已达成**。
   在 `/data/plant-stack-dev/c376/inst-r12`（独立端口 `28009 / 28022 / 23100 / 28600`）跑通 `doctor`、`up`（13 个必备库全部自动入库、215 间房常驻空间模型就绪）、`smoke` 8/8、忙时拒停（退出码 6）、`-Force` 干净停服；`deploy-dash-agent 0.1.9` 面板网页（`0.3.1`）实时展示服务状态及「更新日志」汇总弹窗（4/4 运行版本绿牌一致）。
3. **用包里的前端打开样例工程，三维校审的验收旅程在这套新服务上通过** — **已达成**。
   针对 `AvevaMarineSample` 运行 `plant3d-web` 的 `scripts/online-review-acceptance.mjs`，`SMOKE`（2/2）、`TC1`（20/20）、`TC2`（33/33）、`RESAVE`（23/23）四套旅程全数通过。
4. **服务器上现有的服务前后不变；跨平台 CI 门禁通过** — **已达成**。
   同机生产服务 `aios-database`（PID `15604`）、`aios-surrealdb`（PID `15249`）、`nginx`（PID `78739`）零重启、零配置改动；新增 `.github/workflows/linux-stack-build.yml` 在 Ubuntu 24.04 与 Windows 双端跑绿编译及单测门禁。

## 已落地的核心改动

- **Linux 部署入口 `scripts/stack/linux/stack.sh`（v0.5.1）与函数级自测 `tests/run.sh`（100/100 通过）**：
  - 支持 `doctor`、`up`、`down`、`status`（含 `-Json`）、`smoke` 以及单服务 `start / stop / restart <服务>`。
  - 对齐 `stack.ps1` 的 `essential_data` 入库门控、`state.json` 进程启动时刻校验、受保护端口守卫与忙时拒停（退出码 6）。
  - **#431 低内存与无交换区保护**：检测到物理内存 `<= 20 GB` 或 `SwapTotal = 0` 时，自动为未在 `[backend.env]` 显式配置的 `RAYON_NUM_THREADS`、`MALLOC_ARENA_MAX`、`AIOS_MODEL_READ_CONNECTIONS` 注入默认值 `2` 并给出启动提示，避免冷库初始化内存峰值引发内核直接页回收抖动。
- **跨平台面板代理 `tools/deploy-dash`（v0.1.9，Web v0.3.1）**：
  - 补齐 `winsys_unix.rs`（端口表、进程采样、挂载点容量、内存余量）、Unix `0600` 令牌权限、`flock` 单实例锁与 Linux `stack.sh` 调用链；产出静态链接 `x86_64-unknown-linux-musl` 二进制 `bin/deploy-dash-agent`。
  - 顶栏与页脚新增「更新日志」汇总弹窗（`ChangelogModal.vue`），集中展示六大部件演进记录并与当前站点实测版本对表。
  - **#432 跨时区单测与增量注册表门禁修复**：`web-vue/vitest.config.ts` 固定 `TZ=Asia/Shanghai`（`pool: 'forks'`），消除 UTC runner 上的本地时间断言漂移；补入 `scripts/check_task_changes_parity.py` 恢复 `INC-F03` 注册表自检。
- **打包脚本 `scripts/stack/linux/pack-release.sh` 与跨平台工作流 `.github/workflows/linux-stack-build.yml`**：
  - 支持显式传入 `--backend-commit / --backend-version / --www-dir / --package-name / --package-version / --agent`，逐文件校验共享静态资产并写入 `release.json`。
  - CI 工作流仅构建与测试双端产物并上传制品，不触发 `linux-binary.yml` 的生产服务器切换步骤。

## 设计决定

- **Linux 上不用 PowerShell**（11-29 定）：入口为纯 Bash 脚本，仅依赖 Ubuntu Server 自带基础工具与随包静态 `jq`。
- **与 `stack.ps1` 保持契约一致**：`stack.toml` 节名与键名、参数（`-Config`、`-Force`、`-Json`、`-WhatIf`）、退出码（2/3/4/5/6）、`run/state.json` 与 `status -Json` 输出结构对齐，面板代理双平台共用一套协议。
- **进程由入口自管**：通过 `setsid` 脱离终端会话、按 `/proc/<pid>/exe` + 启动时刻（`.NET ticks`）精确识别本套进程，不误停其他实例。

## 后续跟踪切片（总控 #430）

- [x] **#431** — `stack(linux)`：无 swap 或低内存服务器启动后端时自动收窄并发与内存池配额（已在本分支实现并经 Ubuntu 24.04 100 项自测通过）
- [x] **#432** — `ci(gen-model,deploy-dash)`：固定 `web-vue` 单测时区并补入 `INC-F03` 对拍脚本以恢复 CI 门禁（已在本分支实现并验证通过）
- [ ] **#433**（`ready-for-human`）— `stack(windows)`：确认数据库缺省监听地址（`127.0.0.1` vs 局域网 IP）并对齐 `Run-StackTests.ps1` 的 4 条门禁测试
- [ ] **#434**（`ready-for-agent`）— `stack(linux)`：补齐 `init`、`rooms-rebuild`、`status` 房间明细与原地解压升级验证
- [ ] **#435**（`ready-for-agent`，Blocked by #434）— `stack(linux)`：编译 Linux 版 `rs-server` 并接入 `stack.sh` 编排与离线安装包
- [ ] **#436**（`ready-for-agent`，Blocked by #434）— `deploy-dash(linux)`：补齐 `systemd` 开机自启安装与 `tar.gz` 在线升级回滚支持

## 产物与证据索引

- 正式离线包（本机）：`D:\work\plant-code\old\gen-model\releases\plant3d-web-offline-v0.2.13-backend-v0.1.57-20261130-r12-linux-x86_64.tar.gz`（含同名 `.sha256`、`.release.json`）
- 服务器试验现场：`123.57.182.243:/data/plant-stack-dev/c376/`（验收后所有测试进程已停清，仅保留静态包与验收日志供复核）
- 决策日志与验收截图：`D:\work\plant-code\old\_scratch\ubuntu-stack-20261129\decisions.tsv` 及 `acceptance-0157-r12\`
