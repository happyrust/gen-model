# SurrealDB 4.0.2 运行指南

本分支用于功能评估。生产保留 2.1.4-fork。4.x 已移除 RocksDB，禁止用 4.x 打开原有数据目录，也不要把旧库复制到新目录后直接启动。请单独准备运行目录、数据库目录、端口和账号。

## 构建

沿用主工程的同级 `vendor/` 依赖布局。Rust 依赖中的 `aios_core` 以 [Cargo.toml](../Cargo.toml) 与 [Cargo.lock](../Cargo.lock) 中一致的完整 Git 提交为准。打包时的 Core 资源也必须来自该提交。安装官方 SurrealDB 4.0.2 并核对版本，不要复用旧包中的数据库程序。

```sh
python3 scripts/ci_surrealdb.py
forge check --workspace --all-targets --locked
forge build --release --locked -p aios-server --bin aios-database
```

默认特性包含 HTTP 服务和校审。需要进程内数据库时，在上面的构建命令中增加 `--features kv_mem`，启动前设 `AIOS_STORE_MODE=mem`。运行含内嵌引擎的调试测试时设置 `RUST_MIN_STACK=16777216`。

## 启动独立实例

1. 在运行环境中设置 `AIOS_SURREAL_EXE` 指向官方可执行文件，设置 `AIOS_SURREAL_BIND` 为本机未占用的监听地址。通过 `SURREAL_USER` 和 `SURREAL_PASS` 注入本次评估专用的初始凭据。首次启动后保留凭据，重启已有实例不会重置账号。
2. 在独立运行目录准备一个全新的空目录，将其绝对路径放在 `AIOS_SURREAL_DATA_DIR`。下面的开发脚本会校验二进制版本和目录布局，拒绝旧 RocksDB 标记、链接以及格式不明的非空目录。使用真实路径。
3. 在仓库根目录的 PowerShell 执行下列命令。脚本在前台运行。若使用离线包，改用包内 stack 入口管理实例，不要同时启动第二个数据库。

```powershell
pwsh -File scripts/Start-Surreal8009.ps1 -Datastore "surrealkv://$env:AIOS_SURREAL_DATA_DIR"
```

4. 在仓库外的私有运行目录准备后端配置，设置 `DB_OPTION_FILE` 为其完整路径。根据项目配置 `project_name`、`project_code`、`surreal_ns` 和独立的 HTTP 监听地址，将 `v_ip`、`v_port`、`v_user`、`v_password` 对齐上一步实例。仅限当前用户读取，勿将本地配置、凭据或端点写入仓库。
5. 另开终端，在独立运行目录以构建出的 `aios-database serve` 启动服务。使用 `AIOS_STORE_MODE=surrealkv`。启动时先校验服务端版本，再登录并选择命名空间和数据库。已有的 4.x 评估库需要按新指纹重装 schema，保留可还原的独立备份。

## 确认数据库

介质按 `AIOS_STORE_MODE`、配置文件 `store_mode`、默认值 `surrealkv` 的顺序确定。保留旧的 `rocksdb` 配置名供识别，不提供 RocksDB 引擎或跨版本转换。`-Memory` 只用于一次性外部 SQL 验证，进程内模式由后端的 `kv_mem` 特性和 `mem` 配置控制。内嵌库随进程退出而消失，校审路由按持久化要求返回 HTTP 503。

检查后端 `GET /api/v1/health` 返回的 `sul_db` 字段。

| 字段 | 核对内容 |
| --- | --- |
| `connected`、`version` | 连接成功且版本为 4.0.2 |
| `medium`、`medium_source`、`durable` | 生效介质、配置来源和持久性。外部 SurrealKV 应显示 `surrealkv` 和 `true` |
| `engine`、`engine_source` | 内嵌时为 `mem` 和 `embedded`。外部实例需显式提供同机数据库的 `AIOS_SURREAL_PID`，按其启动参数识别 |
| `engine_matches_medium` | `true` 表示观测与配置一致。外部引擎无法确认时该字段和 `engine` 为 `null`，来源为 `unknown` |

PID 必须属于当前连接的实例。设置 PID 也会影响持久模式的数据库内存保护，请一并核对 `AIOS_SURREAL_HARD_LIMIT_MB`。远程实例无法通过本机进程确认引擎。

## 验证与回退边界

- 业务读回要对照最终记录、关系和水位。4.x 的事务语句下标包含 BEGIN 和 COMMIT，IF、INSERT IGNORE 的中间返回值可能不同。首读前应声明表，空集合和悬空记录需要单独处理。
- 祖先链 `anc` 存储打包后的数字 RefNo。4.0.2 对记录引用数组使用 `anc[*]` 索引时，`CONTAINS` 和 `CONTAINSANY` 可能漏行。核查旧数据时可用 `WITH NOINDEX` 对照。不要把数字祖先链替换成记录引用。
- `pe_owner` 关系键为 `[父节点, 序号]`。查询子节点顺序时在边上读取 `record::id(id)[1]`。4.x 会将 `->pe_owner.id[0]` 的下标应用到每一条边的键上。
- 评估环境只做隔离功能验证。全项目一致性、性能、内存上限、长期稳定性与跨版本数据迁移仍需单独验收。
- 停止本次评估启动的进程，保留评估目录和日志。原服务及数据应始终独立。用户、校审、权限、附件和历史数据须另行备份与校验，涉及正式迁移时按官方支持的升级路径演练恢复。
