# 腾讯 Windows 与 Mac 的 AMS 增量验收

在腾讯 Windows 的临时目录中切出指定历史会话，经系统 SSH 将完整快照送至 Mac，在本机一次性工程内重放。后端自行发现保存，向隔离的 SurrealDB / RocksDB 写入。最后另建空库，用相同终点文件独立初始化。

此测试的远端输入是部署配置解析出的 AvevaMarineSample 工程。它不在正式工程写入，不重启远端服务，不依赖人工写接口。它能检验跨机取样、文件监听、增量摄入、模型和房间关系。在线 E3D 编辑、SMB 通知、MQTT 和 relay 的归档投递分别需要现场联调。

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
