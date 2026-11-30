# Ubuntu 监控部署包计划（2026-11-29，11-30 完结验收更新）

把 Windows 的离线安装包（入口 `stack.ps1` 加部署面板）扩展为原生支持 Ubuntu 24.04（`x86_64`）的离线包，
部署到 `123.57.182.243` 并排完成服务编排、面板监控与 `AvevaMarineSample` 外部流程三维校审验收。
后续运维能力已收口至总控 Issue **#430** 及全部子单 **#431–#436、#451**（上游构建配套 **happyrust/rs-server#6**），全部子单均已在本阶段完成并通过 PR **#437**（及 **happyrust/rs-server#7**）收口。

## 完成标准与达成结果

1. **一条打包脚本出 `tar.gz`，带版本清单和校验值，结构对齐 Windows 包** — **已达成**。
   产出正式离线包 `plant3d-web-offline-v0.2.13-backend-v0.1.57-20261130-r12-linux-x86_64.tar.gz`（167,169,306 字节，SHA-256 `1c9bb298457b8071c7cfc8a64fa74943ac85d8e597b4e403a95b05e574554b18`，带 `.sha256` 与 `.release.json`）。
2. **在服务器上解压到新目录，`./stack.sh up` 起得来，`doctor` 和 `smoke` 通过，面板网页能打开并显示各服务状态，`down` 停得干净** — **已达成**。
   在 `/data/plant-stack-dev/c376/inst-r12`（独立端口 `28009 / 28022 / 23100 / 28600`）跑通 `doctor`、`up`（13 个必备库全部自动入库、215 间房常驻空间模型就绪）、`smoke` 8/8、忙时拒停（退出码 6）、`-Force` 干净停服；`deploy-dash-agent 0.1.9` 面板网页（`0.3.1`）实时展示服务状态及「更新日志」汇总弹窗（4/4 运行版本绿牌一致）。
3. **用包里的前端打开样例工程，三维校审的验收旅程在这套新服务上通过** — **已达成**。
   针对 `AvevaMarineSample` 运行 `plant3d-web` 的 `scripts/online-review-acceptance.mjs`，`SMOKE`（2/2）、`TC1`（20/20）、`TC2`（33/33）、`RESAVE`（23/23）四套旅程全数通过。
4. **服务器上现有的服务前后不变；跨平台 CI 门禁全部通过** — **已达成**。
   同机生产服务 `aios-database`（PID `15604`）、`aios-surrealdb`（PID `15249`）、`nginx`（PID `78739`）零重启、零配置改动；Windows 与 Ubuntu 24.04 六项 CI 检查全绿。

## 已落地的核心改动

- **Linux 部署入口 `scripts/stack/linux/stack.sh`（v0.5.1）与函数级自测 `tests/run.sh`（122/122 通过）**：
  - 支持 `doctor`、`up [-NoInit]`、`down`、`status`（含 `-Json`）、`smoke`、单服务 `start / stop / restart <服务>`、`init <库号…> [-AllowDegradedRooms]` 与 `rooms-rebuild`。
  - **#431 低内存与无交换区保护**：物理内存 `<= 20 GB` 或 `SwapTotal = 0` 时，自动为未在 `[backend.env]` 显式配置的 `RAYON_NUM_THREADS`、`MALLOC_ARENA_MAX`、`AIOS_MODEL_READ_CONNECTIONS` 注入默认值 `2` 并给出启动提示。
  - **#434 库初始化、房间重建、状态细查、游离进程认领与原地覆盖升级**：`status -Json` 输出完整 `rooms`（12 字段）与 `storage_version` 结构；支持无 `state.json` 时的游离进程零重启认领；实测新版 `tar.gz` 原地覆盖旧版目录完整保留 `stack.toml` 与已有数据库数据。
  - **#435 `rs-server` Linux 构建、打包与四服务编排**：`linux-stack-build.yml` 在 Ubuntu 24.04 编译 `rs-server` Release 二进制，`pack-release.sh` 支持 `--rs-server` 核对并带入 `rs-server/` 资源与网页包，`stack.sh` 完整支持 `[rs_server]` 配置生成、`wait_storage_version` 门控、`plant-ui` `config.json` / `assets_url` 联动及 `status / smoke / down`。
- **跨平台面板代理 `tools/deploy-dash`（v0.1.9，Web v0.3.1）**：
  - 补齐 `winsys_unix.rs`、Unix `0600` 令牌权限、`flock` 单实例锁与 Linux `stack.sh` 调用链；产出静态链接 `x86_64-unknown-linux-musl` 二进制 `deploy-dash-agent`。
  - 顶栏与页脚新增「更新日志」汇总弹窗（`ChangelogModal.vue`），集中展示六大部件演进记录并与当前站点实测版本对表。
  - **#451 多站点新建与双站点隔离**：`sites::copy_release` 在 Unix 上自动为脚本与 ELF 可执行程序设置 `0755` 权限，Ubuntu 24.04 实测 `POST /v1/sites` 一键新建并自动拉起第二站点 `AvevaPlantSample`，双站点并排运行与独立停服互不干扰。
  - **#436 `systemd` 开机自启与 `.tar.gz` 在线升级回滚**：`install-boot-start` / `uninstall-autostart` 支持生成、校验（`systemd-analyze verify`）与移除 `aios-deploy-dash-agent.service` 及配套 `aios-plant-stack.service` 模板；单服务与整包在线升级支持 `.tar.gz` 解包、调用 `stack.sh` 忙闲探测与停起、可执行位保持及一键回滚，Ubuntu 24.04 实测 `0.2.13 -> 0.2.14 -> 0.2.13` 在线升级回滚闭环。
- **Windows 入口与跨平台 CI 门禁对齐（#432、#433）**：
  - **#432**：`web-vue/vitest.config.ts` 固定 `TZ=Asia/Shanghai`（`pool: 'forks'`）并重生成 `dashboard.html`；补入 `scripts/check_task_changes_parity.py` 恢复 `INC-F03` 注册表自检；同步 `e3d-model` 上游读取集。
  - **#433**：恢复 `scripts/stack/stack.ps1` 的 `[database] host` 缺省回环地址 `127.0.0.1` 与 `Show-Urls` 本机地址清单（附局域网地址提示），与 `stack.default.toml`、ADR-109 数据管理页及 `Run-StackTests.ps1` 门禁一致。

## 切片收口与剩余路线（总控 #430）

- [x] **#431** — `stack(linux)`：无 swap 或低内存服务器启动后端时自动收窄并发与内存池配额（PR #437）
- [x] **#432** — `ci(gen-model,deploy-dash)`：固定 `web-vue` 单测时区并补入 `INC-F03` 对拍脚本以恢复 CI 门禁（PR #437）
- [x] **#433** — `stack(windows)`：恢复数据库缺省回环监听 `127.0.0.1` 与地址清单口径，对齐 ADR-109 与 4 条门禁测试（PR #437）
- [x] **#434** — `stack(linux)`：补齐 `init`、`rooms-rebuild`、`status` 房间与库版本明细、游离进程认领及原地解压升级验证（PR #437）
- [x] **#451** — `deploy-dash(linux)`：新建多站点（`POST /v1/sites`）保留可执行文件权限并在 Ubuntu 验证双站点并排隔离（PR #437）
- [x] **#436** — `deploy-dash(linux)`：补齐 `systemd` 开机自启安装与 `tar.gz` / 单服务在线升级回滚支持（PR #437）
- [x] **#435** — `stack(linux)`：编译 Linux 版 `rs-server` 并接入 `stack.sh` 编排与 `pack-release.sh`（PR #437 + happyrust/rs-server#7）

## 产物与证据索引

- 正式离线包（本机）：`D:\work\plant-code\old\gen-model\releases\plant3d-web-offline-v0.2.13-backend-v0.1.57-20261130-r12-linux-x86_64.tar.gz`（含同名 `.sha256`、`.release.json`）
- 服务器试验现场：`123.57.182.243:/data/plant-stack-dev/c376/`（验收后所有测试进程已停清，仅保留静态包与验收日志供复核）
- 决策日志与验收截图：`D:\work\plant-code\old\_scratch\ubuntu-stack-20261129\decisions.tsv` 及 `acceptance-0157-r12\`
