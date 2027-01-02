# 腾讯 Windows 与 Mac 的 AMS 增量验收

在腾讯 Windows 的临时目录中切出指定历史会话，经系统 SSH 将完整快照送至 Mac，在本机一次性工程内重放。后端自行发现保存，向隔离的 SurrealDB / RocksDB 写入。最后另建空库，用相同终点文件独立初始化。

此测试的远端输入是部署配置解析出的 AvevaMarineSample 工程。它不在正式工程写入，不重启远端服务，不依赖人工写接口。它能检验跨机取样、文件监听、增量摄入、模型和房间关系。MQTT 和 Relay 归档可另跑下文双站验收。在线 E3D 编辑、跨主机传输和 SMB 通知需分别现场验证。

## 运行准备

- Mac 需要 Python 3.11 以上、Forge、已配好 SSH 主机别名及主机密钥的 OpenSSH 客户端和可用 APFS 空间。首次构建建议至少预留 15 GiB。回放前检查空间，模板和工作目录应在同一 APFS 卷。
- 使用匹配 Cargo.lock 的 SurrealDB 2.1.4 fork（45013fc9）。后端构建需要同级 vendor 和 plant-ui。resource/surreal 或同级 vendor/old-aios-core/resource/surreal 应提供与锁文件匹配的 SurrealQL 脚本。
- 模板必须是独立物理目录，根下含 .increment-shadow 标记和 AvevaMarineSample/ams000。保留 amssys、门类库、目录库及 ALL 引用的其他配套工程。不要使用活动工程或把正式目录标为测试目录。模板不能有符号链接，目标文件不能是硬链接。
- 服务端配置应为 E3D 2.1、AvevaMarineSample、1516 和 ALL。SSH 账号应有读取配置与工程文件以及在自己临时目录建立副本的权限。远端只需 Windows PowerShell 5.1。主机或路径通过本机环境变量传入，不要把实际地址或凭据提交进仓库。

## 执行

从仓库根目录执行。预先在本机运行环境中提供 AIOS_REPLAY_SSH_HOST（现有 SSH 别名）、AIOS_REPLAY_REMOTE_CONFIG（服务器端配置文件完整路径）、AIOS_REPLAY_PROJECT_ROOT（模板绝对路径）、AIOS_REPLAY_SURREAL_EXE（本机原生程序绝对路径）及 AIOS_REPLAY_EVIDENCE（仓库与模板以外尚未创建的新目录）。

~~~bash
python3 -B scripts/replay/run_remote_ams.py \
  --source "$AIOS_REPLAY_PROJECT_ROOT" \
  --surreal "$AIOS_REPLAY_SURREAL_EXE" \
  --out "$AIOS_REPLAY_EVIDENCE"
~~~

首次运行会构建目标程序。刚在同一工作树执行过下列命令时，可以加 --built。

~~~bash
forge build --locked -p aios-server --bin aios-database -p aios-probes --bin db_session_fixture
python3 -B -m unittest discover -s tests/python -p test_remote_ams.py -v
forge test --locked -p aios-database --test increment_replay -- --test-threads=1
~~~

入口使用默认特性。它创建新的临时工作树副本，清除继承的监听加速和模型分组覆盖，只显式运行 remote::ams_dual_site。运行结束后检查输入和回执哈希，保留 summary.json、run.log、evidence/progress.json 和 evidence/result.json。失败时不要把部分进度当作验收通过。手动批量运行其他 ignored 测试时使用 --skip remote:: 排除依赖 SSH 的测试。

## 核验规则

| 库 | 回放窗口 | 期望结果 |
| --- | --- | --- |
| 1112 | 720 → 721 | 新面板 17496/161404 可查，两个模型单元完成 |
| 7998 | 203 → 204 | 设备 24382/1135 新增 BOX，长宽高 1000、800、600 mm |
| 7998 | 204 → 205 | 长度变为 1500 mm，世界坐标从 (1000, 2000, 500) 变到 (2500, 3000, 800) |
| 7998 | 205 → 206 | 设备及子件无模型残留，无房间边残留 |

1. 每库固定首次读取的终稿哈希，每次取样都在复制前后核对。出现会话缺口、错库、传输截断、哈希变化或终稿漂移立即中止。用 Rust 夹具独立检查会话，保留本地工作文件的 inode。当前模拟的是按会话推进的文件写入。由终稿重建的旧会话不保证与历史保存瞬间逐字相同。
2. 先把两库初始化到基线，随后交叉推进 1112 和 7998，不调用人工更新接口。每次都必须有新的 apply_window 成功任务，且文件、数据、模型三个会话号均等于目标。transfer_s 包含 SSH 取样、下载和本地校验。wait_ms 仅记录开始查询后等到任务完成的时长。observed_after_write_ms 从该文件写完并核验后开始，计至第一次确认完成。双库按顺序查询，因此后检查的库可能更早完成。
3. 终点另起一套进程直接建库，对比全库模型成员多重集、三张房间表、五个样本根的模型记录和四个历史视图。旋转四元数按正负等价比较。未全量逐网格比对。数据库初始化保留 16 根的生成并发上限，合并模型写入时按 1 MiB SQL 目标提前封笔，单根仍受 8 MiB 原硬上限约束。
4. 同一项目其他库来自本机模板。共享目录在验证期间变化时应固定新的测试窗口，重新准备配套文件。不可通过关闭校验或放宽探活绕过。

## 其他回归

- 目录回放的两个场景从 7000 库保留的实际会话链读取前一版，不再固定 273。设计库 8000 应仅推进目录落款且没有生成单元。监听范围外的 7998 只报告在健康信息中。若最新目录变化实际影响设计库，这组仅修改落款的前提不成立，测试仍应失败。
- 需要人工写接口的用例继续校验 SITE 权限。设置 AIOS_REPLAY_TICKET_FILE 指向仓库外、仅本人可读写的短期模型票据文件。由已登录的受信任 rs-server 签发并在本机按有效期更新。每次写请求重新读取，临时后端也必须通过原有部署方式获得对应的验签配置。不要把票据或签名密钥写进测试工程或日志。无票据仍然返回 401，权限不足返回 403，不能把这些响应当作业务异常通过。
- macOS 本地卷使用原生通知并保留周期轮询。网络挂载、无法识别和非目录路径不自动启用原生通知。监控范围、轮询间隔及关闭原生通知的显式配置仍然生效。

## Mac 上的双站自动验收

使用 `scripts/replay/run_ams_relay.py` 时，两个模型后端、两套独立 RocksDB 和一个临时 Mosquitto 都运行在 Mac 回环接口上。两站均启用模型和数据增量，只监听 7998。只有源站自有 7998，接收站不分配自有库。代理关闭匿名访问，使用本次随机组和口令，两端启用签名、只读副本及条件管理写入。入口只向源站副本重放输入，接收站使用正常的 MQTT 消息、HTTP 归档和文件监听路径。

准备上文要求的独立模板、匹配版本的数据库，以及 PATH 中的 `mosquitto` 和 `mosquitto_passwd`。将输出目录指向仓库、模板和样本以外、尚未创建的路径，放在与模板相同的 APFS 卷。以下命令使用临时构建启用 Relay，切换回上文的默认功能时重新构建默认后端。也可通过 `--server` 和 `--fixture` 传入对应独立程序的绝对路径。

~~~bash
forge build --locked -p aios-server --features collab_relay --bin aios-database
forge build --locked -p aios-probes --bin db_session_fixture
python3 -B scripts/replay/run_ams_relay.py \
  --source "$AIOS_REPLAY_PROJECT_ROOT" \
  --surreal "$AIOS_REPLAY_SURREAL_EXE" \
  --out "$AIOS_REPLAY_EVIDENCE"
~~~

默认使用上文 SSH 别名和远端配置环境变量，只读提取 7998 的历史会话 203 至 206，逐次锁定远端终稿 SHA-256。加 `--samples "$AIOS_REPLAY_CAPTURES"` 时改用仓库外的现场快照，不需要 SSH。两种模式都不登录远程 Design，不操作已经部署的代理或现役协同组。

样本目录下的 `index.json` 必须包含 `root`（EQUI 的 RefNo）、`child`（BOX 的 RefNo）和按写入顺序排列的 `files`。每个文件项包含 `file`（仅文件名，扩展名 `.db`）、`session`（实际保存号）及 `sha256`。使用 4 至 20 个独立物理文件。前四份依次为基线、新增、修改、删除，尺寸和坐标采用上表 7998 的数值。后续每份须为下一会话，或同一会话仅偏移 383 的字节变化。该限制用于识别本次捕获的登录样本。Relay 本身仍按完整文件的哈希验收。样本含工程数据，留在受控运行目录，不入库。

### 通过条件

1. 两端必须在基线三水位一致后互认。每次升版都要有唯一的新 `apply_window`，任务起止均为目标会话，几何完成、房间无待办。接收端还需有同一任务对应的落盘回执。只看 MQTT 连接或文件到达不能验收。
2. 修改前停止接收站 Relay，确认源站已发布、接收站文件和水位未变，再激活接收站。恢复后允许保留消息或清单补齐，回执会记录实际路径。核对 BOX 的身份、尺寸、世界坐标和包围盒。删除后检查逐次保存历史、模型记录、`inst_relate` 与 `room_relate` 残留。
3. 同会话变化应经清单修复。确认接收端字节一致且只读，经过下一轮清单后两站仍无新摄入批次。每一步按内容核对所有备份，包括同一个会话的两份备份。备份文件名冲突时可能使用时间戳和唯一标识。
4. 结果以 `result.json` 的 `passed` 和 `source_preserved` 均为真为准。`progress.json` 仅记录已完成步骤。`elapsed_s` 覆盖源站写入、传输、等待及核验，包含离线恢复或等待下一轮清单的时间。不要将它当作纯网络延迟。结束后销毁本轮进程、临时工程及配置。运行时不要强制杀死脚本。

~~~bash
forge test --locked -p aios-relay -- --test-threads=1
forge test --locked -p aios-server --features collab_relay --lib collab:: -- --test-threads=1
python3 -B -m unittest discover -s tests/python -p 'test_ams_relay.py' -v
~~~

### 现场跨机验收边界

跨机实测另需独立物理工程和运行目录、真实 E3D TTY、两端服务和临时测试组。将 Windows 源端与 Mac 接收端通过只绑定回环的 SSH 转发连通。只传一次初始基线，后续由 Relay 自动落盘。逐次核对项目、MDB、库号、DBWRITE、自建对象的引用及归属、SAVEWORK 成功标记、进程退出码、输入指纹和三水位。正式工程只读，测试前后核对源库哈希。登录可能改写头部，单凭修改时间无法证明保存。若测试发送端缓存修复，需让带新代码的进程担任源站。结束时撤销测试组，停掉测试进程与隧道，仅清理有本轮所有权标记的临时树。

## 本机 AMS 免票回放

在没有 SITE 票据的本机验证模型增量写入时，给 `scripts/replay/increment_acceptance.py` 加 `--local-writes`。它串行运行六项 AMS 8000 用例，覆盖数据失败停跑、房间补算、模型失败恢复、旋转、跨房间移动和连续删除。原有业务断言和耗时限制仍生效。

准备带 `.increment-shadow` 的独立工程实体副本。使用配套的 E3D 3.1 数据字典和本机 SurrealDB。Windows 上先核对非 C 盘的独立工作目录、缓存、输出、临时目录和剩余空间。为运行进程设置 `TEMP`、`TMP`、`TMPDIR` 并用 `[IO.Path]::GetTempPath()` 确认。以下命令假定已经在仓库根目录完成这些准备。

```powershell
cargo test --offline --locked -p aios-server --lib --no-run
cargo test --offline --locked -p aios-database --test increment_replay --no-run
cargo build --offline --locked -p aios-probes --bin db_session_fixture
```

把第一条命令输出的库测试可执行文件路径赋给 `$serverTest`，第二条输出的回放程序路径赋给 `$replay`。将夹具、工程副本、SurrealDB 和尚未创建的新输出目录分别赋给 `$fixture`、`$shadow`、`$surreal`、`$out`。

```powershell
python -B scripts/replay/increment_acceptance.py --server $serverTest --replay $replay --fixture $fixture --shadow $shadow --surreal $surreal --out $out --local-writes
```

加 `--list` 可以先核对六项计划。脚本隔离真实票据和验签密钥，关闭种子缓存。每个新进程通过专用管道获得本次回放标记。测试服务要求工程与标记、HTTP 和数据库的本机端口、实际连接对端都匹配。仅回放客户端对 `model/generate`、`pbs/rebuild`、`update/execute`、`dbnums/8000/model/rebuild` 和 `rooms/rebuild` 的 POST 请求免除 SITE 检查。浏览器来源、其他写操作和缺少标记的请求仍需鉴权。

检查输出目录的 `results.jsonl`。六项应全部 `ok=true`，并标明 `authorization=local_replay_without_site`。这组结果只证明隔离环境中的写入业务行为。验证正式登录和 SITE 权限时去掉 `--local-writes`，使用普通服务和获授权的票据。普通服务不包含回放入口。

## 使用正常服务验证 SITE 写入

用 `--site-writes` 在同一组六个场景验证受控写入。它使用普通 `aios-database` 程序，仍只向本机独立测试库写入。准备好带 `.increment-shadow` 标记的工程实体副本、E3D 数据字典、SurrealDB 和非系统盘的私有临时目录。不要指向运行中的正式工程。

### 准备身份

通过可信登录取得当前项目的访问令牌。与负责部署的人员核对 rs-server 已提供 `POST /auth/model-ticket`，两端的项目、MDB、命名空间和验签配置一致。此仓库对照过 rs-server 的 `91648e9`。实际运行的服务版本仍须独立确认。

仅向受保护的验收进程注入以下配置，不把令牌内容、密钥或真实地址写入仓库、命令参数和日志。

| 环境变量 | 来源与用途 |
| --- | --- |
| `AIOS_REPLAY_RS_SERVER` | 可信 rs-server 的 HTTPS 源，只含协议、主机和可选端口。禁止路径、跳转和代理转发。 |
| `AIOS_REPLAY_ACCESS_TOKEN_FILE` | 仓库外、当前用户受保护的单个普通文件，存放有效登录的访问令牌。只写令牌本身。拒绝共享链接。 |
| `PLANT_SITE_TICKET_SECRET` | 由部署环境提供给本机模型服务的项目验签配置，至少 32 字节。请勿发送到聊天窗口。 |

上游登录失效时停止本轮。程序不会自行登录、创建用户或签发凭据。已有外部轮换文件 `AIOS_REPLAY_TICKET_FILE` 的调用方可继续使用原流程。同一轮不能同时指定该文件和 `--site-writes`。

### 执行和判断

沿用上一节的构建准备。另用 `cargo build --offline --locked -p aios-server --bin aios-database` 构建普通模型服务，将其路径赋给 `$server`。重新编译本提交的回放程序。输出目录必须尚未创建。

```powershell
python -B scripts/replay/increment_acceptance.py --site-writes --server $server --replay $replay --fixture $fixture --shadow $shadow --surreal $surreal --out $out
```

加 `--list` 只列出计划，不请求票据。正式执行时先向 rs-server 换票，再创建输出和申请工程锁。按剩余有效期提前换票，每次重新读取原登录文件。短期模型票据在私有临时目录中原子替换，退出时清除。续签失败会使旧票据失效并阻止后续用例。

本机服务就绪后，回放客户端对每项用例调用 `site-access/check`。根据场景分别核对生成根、设计库或项目范围。只有接口明确返回 `allowed=true` 才进入后续断言。每个实际写入仍需通过服务端鉴权。预检不会重试业务写入，也不会切换到免票模式。

| 现象 | 要核对的条件 |
| --- | --- |
| 换票 401 或 403 | 可信登录是否有效，访问令牌是否只有只读能力 |
| 换票 404 或 503 | rs-server 版本、可信代理和项目签发配置 |
| 模型服务 401 | 票据是否缺失、失效或过期 |
| 模型服务 403 | 写入目标的 SITE、设计库、归属和团队授权 |
| 预检 409 或 422 | 项目、MDB、命名空间以及实际范围是否匹配 |
| 预检 503 | 模型服务验签配置和权限数据源是否可用 |

只有 `results.jsonl` 中六项均 `ok=true` 且标记为 `site_preflight_verified` 才能报告本组授权写入通过。首项失败即停止。`local_replay_without_site` 仅证明隔离回放的业务结果。默认的 75 次计划保持独立。
