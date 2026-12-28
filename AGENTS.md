# gen-model 运维与领域指针

## 环境与安全红线（源码不可推导）

- **发布与并发工作区**：日常主线为 `dissolve-fast-model-v2`，合入常驻分支 `publish` 即触发 Linux 发布构建；主工作区有并发修改时须在独立 `git worktree` 开发，并保持同级 `vendor/` 软链使 `../vendor/*` 与 `../../../vendor/*` 正常解析。
- **持久层与校审闸**：持久层仅有外部 `rocksdb` 与进程内 `mem` 两档；`mem` 档默认由持久化闸整域拒绝三维校审路由（返回 `503`），联调校审须使用持久 `rocksdb`。
- **凭据红线**：禁止将端点地址、密码、私钥或 `agent.token`/`relay.toml` 写入任何仓库文件或提交记录，仅通过环境变量或本地运行目录注入。
- **测试编译与共享缓存**：增删 workspace 成员、修改 `Cargo.toml` 依赖/特性或更新 `Cargo.lock` 后，须运行 `python3 scripts/sync_workspace_hack.py --generate --include-host` 与 `--check`（仅挂载 `[dev-dependencies]`）；新增成员包须挂载 `aios-workspace-hack` 并按需在 `[dev-dependencies]` 对齐 `aios_core`（`["gen_model", "project_hd"]`）与 `surrealdb`（`["kv-mem"]`）；日常测试保持默认特性与各 worktree 默认 `./target`（不随意加 `--no-default-features` 或覆写 `CARGO_TARGET_DIR`），禁止在 `[profile.dev]` 配置 `line-tables-only` 或 `split-debuginfo = "unpacked"`。
- **Windows 监控部署发布**：默认按[监控部署包发布流程](docs/guides/windows-monitor-release.md)交付。本地开发和部署默认使用 rs-server `develop`（跟踪 `origin/develop`）和匹配的 HD 模型后端；不得自动切换到 `hh-develop`，也不更改远端默认分支。仅用户明确指定 HH 时才用 HH 专用发布流程。网页向导默认本机和外网可访问，数据库仅本机。用成品 ZIP 从解压起实录房间、模型、元数据和三维数据接口，并交付完整包、升级包、教程及校验记录。

## 上下文指针（按需读取）

- **核心领域词汇与契约不变量**：涉及 RefNo 路由与生成根口径、三维校审持久化闸、分组二级层级（`GPITEM`/`SCOSEL`/解析视图 `resolved`）、或异地协同 `relay` 自有库与对账清单规则前，先阅读 [`CONTEXT.md`](CONTEXT.md)。
- **仓库守卫与测试特征同步**：修改依赖、特性或提交前运行 [`scripts/check_repo_invariants.py`](scripts/check_repo_invariants.py)（加 `--check-features` 可联动校验 [`scripts/sync_workspace_hack.py`](scripts/sync_workspace_hack.py)）。
