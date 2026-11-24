# 腾讯云 E3D TTY 增量与异地同步（2026-11-24）

范围：同一台 `<腾讯云测试机>` 上的沙盒 `C:\collab-tty-sync`。两份独立的 `AvevaMarineSample` 副本、两套真实 `deploy-dash-agent`、两套真实 `aios-database`、两台 SurrealDB 2.1.4、一台由站点 A 托管的 Mosquitto 2.1.2。全部只监听 `127.0.0.1`。站点 A 用真实 E3D 3.1 TTY（`des.exe`）对库 `7998` 做创建、改位置与尺寸、删除三次 `SAVEWORK`。本文不写公网地址、账户、口令或令牌。

沙盒已整目录删除。没有 junction。现役端口与现役 `ams7998_0001` 未改。

## 结论

组网在修正 B 的空自有库字段后 **1.9 秒** 双向 `connected`、`peers=1`、警告为空。三轮库文件都在数秒内落到 B，SHA256 与 A 一致；B 的文件监视随后自动入队并完成增量。A/B 的构件名称、refno、名词、坐标和尺寸一致；删除后盒子在两端都消失，设备仍在。

`des.exe` 在修改和删除两轮的退出码是 `3221225477`（`0xC0000005`）。会话已经先写进库文件，同步和增量没有被这次退出码挡住。创建那一轮的退出码没有采到。

## 版本与环境

| 组件 | 版本 |
|---|---|
| `deploy-dash-agent` | 0.1.6，本机 debug 构建，2026-11-24 09:42，13 324 288 字节，SHA256 `D9FB96894E0A72679147A0DC732F25F063ADD9D61AF087B87E465CFAE27BC237` |
| `aios-database` | 0.1.53，`6318bf05f124` dirty，SHA256 `9CF735C8C950091E4335B46E22D91EBE099E205ED18DC5777D71C5C74352F165` |
| SurrealDB | 2.1.4 |
| Mosquitto | 2.1.2 |
| E3D | 预演用的 `C:\e3d31-runtime\des.exe` 3.1.9.0。宏按入口宏启动，没有写 `QUIT`、`FINISH` 或 `Q DB` |

工程副本只含 `ams000`（448 个库文件，2442.7 MB）、`amsdflts` 和项目 evars。两份初始 `ams7998_0001` 都是会话 192、2 676 736 字节、SHA256 `CA8766783965C44ACF2E2B6CDE4EFE3F82960C43AF2EE8B70C6BBB3BC4BC4947`，与现役原件相同。B 的目录不指向 A。

`DbOption.toml`：`project_code=AMS`，`e3d_version=e3d210`（与库头一致），`store_mode=rocksdb`，`watch_dbnums=[7998]`，`manual_db_nums=[7998]`，`data_incremental=true`，`model_incremental=false`。启动横幅写明 432 个库被监听限定跳过。两边初始化 6.8 秒 / 7.7 秒。显式执行把 `7998` 的 1→192 基线收入库，约 8 秒完成。空闲内存从约 4888 MB 降到运行中约 4000–4500 MB，两个后端工作集大约 80–110 MB。

监听：

| 角色 | 地址 |
|---|---|
| 站点 A 代理 `loc-a` | `127.0.0.1:29601` |
| 站点 B 代理 `loc-b` | `127.0.0.1:29602` |
| 站点 A / B 后端 | `127.0.0.1:29611` / `127.0.0.1:29612` |
| 站点 A / B SurrealDB | `127.0.0.1:29621` / `127.0.0.1:29622` |
| Mosquitto（A 托管） | `127.0.0.1:29683` |

## 组网

向导组标识 `tty-sync`，broker 用户名 `collab-tty-sync`。`detect_interval_secs=2`，`manifest_interval_secs=15`，`require_signature=true`。A 自有库 `[7998]`，B 自有库 `[]`。`advertise_base` 都是回环地址。

A 的账号、broker 启动、配置、预检和激活一次成功。`test-broker`：`connack=0`，2 ms。B 的第一次配置返回 400 `collab.invalid_config`：空的 `location_dbs` 被写成了 `null`。改成 `[]` 再保存后，`test-broker` 为 `connack=0`、1 ms，激活 219 ms。下一秒两边都是 `publisher` / `subscriber` = `connected`，`peers.total=1`，`warnings=[]`。从这次修正后的 B 配置到收敛是 **1.9 秒**。

`doctor`：A 为 18 项 ok、1 项 warn、0 fail；B 为 17 项 ok、2 项 warn、0 fail。警告是 `advertise.loopback`（两端）和 B 的 `config.location_dbs`（自有库为空）。这是回环沙盒和只收不发的预期项。

代理上的 `/v1/increment`、`/v1/increment/status`、`/v1/increment/history`、`/v1/queue`、`/v1/tasks` 都是 404。三轮增量记录在后端 `GET /api/v1/tasks?kind=data_batch` 和 `GET /api/v1/queue`。

## 三轮 TTY

落盘秒是 B 的文件修改时间减 A 的文件修改时间。入队秒是 B 的任务 `created_at` 相对 B 落盘时刻。完成秒是该任务 `finished_at` 减 `created_at`。构件对比来自两端 `GET /api/v1/search` 与 `POST /api/v1/element/attributes`（数据面，`sesno` 与库文件一致）。

| 轮次 | 会话 | A 字节 / SHA256 | 落盘秒 | SHA256 | B 入队秒 | B 完成秒 | A/B 构件 |
|---|---|---|---|---|---|---|---|
| CREATE | 192→193 | 2 691 072 / `FEE01C7126F573A44A613DB1E6F23ED69446AA768B8DF440DCD9E6715B4F3ABA` | 4.6 | 一致 | 28.2 | 0.3 | 一致 |
| MODIFY | 193→194 | 2 703 360 / `B1F71BF9A01936E1B0EB68E27C992C2FBCE5F8BED929602485FA5345F201BFA2` | 2.9 | 一致 | 13.4 | 0.3 | 一致 |
| DELETE | 194→195 | 2 717 696 / `713895C6F26FAB1315CE5D42F315885B50A3864CA6044EC51C18819785B06769` | 4.4 | 一致 | 11.1 | 0.2 | 一致 |

创建后两端都有：

| 名称 | refno | 名词 | 关键属性 |
|---|---|---|---|
| `/TTYCOLLAB1` | `24382/1123` | SITE | 属主 `16190/0` |
| `/TTYCOLLAB1-Z` | `24382/1124` | ZONE | 属主 `/TTYCOLLAB1` |
| `/TTYCOLLAB1-EQ` | `24382/1125` | EQUI | `POS=1000, 2000, 3000` |
| `/TTYCOLLAB1-BOX` | `24382/1126` | BOX | `XLEN=500` `YLEN=400` `ZLEN=300`，盒子自身 `POS=0, 0, 0` |

修改后盒子在两端都是 `POS=2500, 2000, 3000`、`XLEN=800`，`YLEN` / `ZLEN` 仍是 400 / 300，refno 不变。设备位置仍是 `1000, 2000, 3000`。

删除后两端都只剩 SITE、ZONE、EQUI 这三项，refno 与修改前相同。`/TTYCOLLAB1-BOX` 不再出现。

A 站自己的文件监视也入队并完成了这三窗（193、194、195，都是 `succeeded`）。B 的后端日志里 `sharing violation`、`sesno_err`、`clone_failed`、`invalid header`、`swap_failed` 为 0。任务历史里 `.incoming` 和 `.bak` 为 0。B 的日志里 `落盘` 1 次，`Range` 3 次。

## 进程退出码

修改和删除两轮，`launch_detached` 报 `des.exe` 退出码 **3221225477**（`0xC0000005`）。退出发生在对应会话已经写进 `ams7998_0001` 之后，B 仍按新字节落盘并完成增量。创建那一轮启动器没有等待进程，采样时进程已经结束，会话已是 193，退出码没有留下。

宏里按要求没有 `QUIT`、`FINISH` 和 `Q DB`。这个退出码是进程结束后的状态，不是库文件回滚。

## 秘密扫描与清理

哨兵是本轮 broker 口令和共享密钥。在沙盒文本中搜索这两串，跳过 `relay.toml`、Mosquitto 的 `passwd`、可执行文件、库文件、schema 和 Surreal 数据目录。扫描 1034 个文件，命中 **0**。日志、审计、`collab.json`、broker 状态和收件箱里的 `?t=` / `&t=` 为 **0**。B 的 `relay.sqlite` 里有 5 处 `t=`，是台账里的同步消息；A 的那份是 0。

协同已 stop，两边配置和组定义已删，broker 账号已删，Mosquitto 已停。沙盒进程已结束。`C:\collab-tty-sync` 无 junction，整目录已删除（`sandbox_exists=False`）。名为 `AiosCollabBroker-29683` 的防火墙规则不存在。沙盒端口 `29601 / 29602 / 29611 / 29612 / 29621 / 29622 / 29683` 都不再监听。

现役 `28600`、`28922`、`29022` 仍在监听。现役 `ams7998_0001` 仍是会话 **192**、2 676 736 字节、SHA256 `CA8766783965C44ACF2E2B6CDE4EFE3F82960C43AF2EE8B70C6BBB3BC4BC4947`。清理后空闲内存约 4948 MB，C 盘空闲约 118.1 GB。

## 边界

1. 模型增量是关的。对比的是数据面属性，不是网格。
2. 库文件监视的轮询大约 30 秒。B 的入队是落盘后 11–28 秒，不是 2 秒中继轮询的时延。落盘本身是 2.9–4.6 秒。
3. 代理 0.1.6 没有 `/v1/increment/*`。增量记录在后端任务接口。
4. `des.exe` 后两轮不是退出码 0。库会话和两端数据已经按这三轮前进。
