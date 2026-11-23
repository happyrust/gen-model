# 腾讯云双站验收第二轮（2026-11-24）

范围：第一轮未通过或部分的项。新版 `aios-database.exe`（HTTP Range 与 `duplicate_location` 消退）连同原有 `deploy-dash-agent.exe`、Mosquitto 2.1.2。全部进程只监听 `127.0.0.1`。本文不写公网地址、账户、口令或令牌。

沙盒 `C:\collab-sandbox` 已整目录删除。没有 junction。现役端口未动。

## 结论

| 项 | 结果 | 实测 |
|---|---|---|
| Range 206 | 通过 | `Range: bytes=0-15` → **206**，`Content-Range: bytes 0-15/1328`，`Accept-Ranges: bytes`，正文 16 字节，开头 `BITA1` |
| T322 / SC-1 | 通过 | A→B **10/10** 落盘 2.0–4.1 秒且 SHA256 一致；B 的增量任务 10/10 在落盘后 12.8–28.3 秒入队。B→A **1/1** 落盘 1.6 秒，A 的队列 28.5 秒见到 sesno 3。A 的自有库未被改写 |
| `duplicate_location` 消退 | 通过 | B 改成 `loc-a` 后 `peers.warnings` 出现该警告，`peers.conflicts=fail`。改回 `loc-b` 并激活、push 后，下一次采样两边警告都已空，`peers.conflicts=ok`，双向仍 `connected` |
| T324 / SC-6 | 通过（队列按水位合并） | **200/200** 次真实落盘，总耗时 **485.5 秒**，最终 SHA256 一致。读文件报错 **0**。`.incoming` / `.bak` 进入增量队列 **0**。增量任务是 17 次水位跳跃，不是 200 行 |
| SC-10 | 通过 | 占用 `127.0.0.1:29684` 时 `port_owner` 为 powershell；再绑该端口启动 broker 返回 **409** `broker_port_taken`。代理重启后 **0.6 秒** 把 Mosquitto 拉回 `running`，版本 2.1.2 |
| SC-5 | 通过 | 哨兵口令与共享密钥在沙盒文本里 **0** 命中（`relay.toml` 按设计持有，未计入）。日志、审计、`collab.json`、broker 状态文件、收件箱里带令牌的 `?t=` / `&t=` **0** 命中 |

## 产物与环境

远端解压后的 SHA256：

- `aios-database.exe` `9CF735C8C950091E4335B46E22D91EBE099E205ED18DC5777D71C5C74352F165`
- `deploy-dash-agent.exe` `230D33B3BA1D541A25B143C729446FA6322B7D9A3DE9B33E4E6131D52DFC4811`
- `mosquitto\mosquitto.exe` `DAA688DBC3685890999084DA72F98EA0FAE9557F7544A2CB96B44EF46563F2A2`

SurrealDB `2.1.4`，从现役安装目录只读复制可执行文件。Mosquitto `2.1.2`。本地临时 zip 在上传成功后已删除。

工程仍是 `C:\ams-deploy\E3D2.1\SCB` 的只读小副本：`scbsys`，自有库 `6002` 从 sesno 6（47104 字节）起，`6003` 从 sesno 2（18432 字节）起。原文件会话数：`6002` 共 18 段（1–18），`6003` 共 4 段（1–4），`6000` 共 33 段（本轮压测没有改用它）。MDB 名 `SCBALL`。`store_mode=rocksdb`，数据面是 ingest。schema 放在沙盒内，用 `AIOS_E3D_SCHEMA_ROOT` 指向。工作目录另放了一份只读复制的 `resource\surreal`，否则连接阶段定义函数会因找不到该目录失败。

协同：`detect_interval_secs=1`，`manifest_interval_secs=15`，`require_signature=true`。轮询改成 1 秒，是为了让 200 次真落盘能在几分钟内跑完；60 秒 / 30 秒的验收上限仍按原标准判。向导从开始到双向 `connected`、`peers=1`、警告为空是 **5 秒**。`test-broker` 两边 `connack=0`，时延 2 ms / 1 ms。broker 只听 `127.0.0.1:29683`。启动后空闲内存约 4440 MB。

## Range

第一个归档 `scb6002_0001.s7.cba`（1328 字节）带合法令牌请求 `Range: bytes=0-15`：

| 项 | 值 |
|---|---|
| HTTP | 206 |
| Content-Range | `bytes 0-15/1328` |
| Accept-Ranges | `bytes` |
| 正文长度 | 16 |
| 正文开头 | `42 49 54 41 31`（`BITA1`） |

## SC-1

时刻是测试机本地时间。落盘秒是 B（或反向时的 A）文件 SHA256 与提交方一致的时刻，相对提交。入队秒是落盘之后，对端 `task-history` 里该 `end_sesno` 的 `created_at` 相对落盘时刻。活队列行停留很短，30 秒轮询只撞上 sesno 13、16 和反向这一次；10 次正向的入队时刻以任务历史为准，全部 ≤ 30 秒。

| 方向 | sesno | 提交 | 落盘秒 | ≤60s | 字节 | SHA256 | 入队秒 | 队列终点 | ≤30s 入队 |
|---|---|---|---|---|---|---|---|---|---|
| A→B | 7 | 04:15:44 | 3.4 | 是 | 53248 | 一致 | 28.3 | 7 | 是 |
| A→B | 8 | 04:16:17 | 4.1 | 是 | 61440 | 一致 | 24.6 | 8 | 是 |
| A→B | 9 | 04:16:52 | 2.1 | 是 | 67584 | 一致 | 21.6 | 9 | 是 |
| A→B | 10 | 04:17:24 | 2.0 | 是 | 75776 | 一致 | 19.7 | 10 | 是 |
| A→B | 11 | 04:17:56 | 2.4 | 是 | 81920 | 一致 | 17.3 | 11 | 是 |
| A→B | 12 | 04:18:28 | 2.0 | 是 | 88064 | 一致 | 15.8 | 12 | 是 |
| A→B | 13 | 04:19:01 | 2.0 | 是 | 94208 | 一致 | 12.8 | 13 | 是 |
| A→B | 14 | 04:19:15 | 3.3 | 是 | 104448 | 一致 | 27.5 | 14 | 是 |
| A→B | 15 | 04:19:49 | 2.4 | 是 | 110592 | 一致 | 23.9 | 15 | 是 |
| A→B | 16 | 04:20:21 | 4.1 | 是 | 116736 | 一致 | 20.6 | 16 | 是 |
| B→A | 3 | 04:20:45 | 1.6 | 是 | 34816 | 一致 | 28.5 | 3 | 是 |

`OWN_6002_UNCHANGED=True`。反向入队秒来自 A 的活队列轮询（见到 `end_sesno=3`），不是任务历史。

## duplicate_location

B 的 `location` 改为 `loc-a`（自有库仍是 `6003`）并激活、两边 push。约 1 秒时 B 的 `peers.warnings` 含 `duplicate_location`，`doctor` 的 `peers.conflicts=fail`。同一拍 A 的警告还是空的，采样在 B 出现后就停了。

改回 `loc-b`，重新激活并 push。下一次采样（约 1 秒）A 和 B 的 `peers.warnings` 都不再含 `duplicate_location`，两边 `peers.conflicts=ok`。`publisher` / `subscriber` 仍是 `connected`。警告没有粘住。

## SC-6

`6002` 原文件只有 18 个会话，不够 200 次历史快照。SC-1 用到 sesno 16 之后，后 200 次是在真实的 sesno 17 / 18 两份快照之间交替，只改最新 session page 上的会话号，使会话号从 19 单调增到 218。每次都等 B 上该文件的 SHA256 与 A 一致再写下一次。中继 `detect_interval_secs=1`。落盘是真实 clone 加 `swap_in_place`（B 的 info 日志里「旧版本已备份」共 210 行：SC-1 的 10 次加上这 200 次）。

| 项 | 数 |
|---|---|
| 落盘成功 | 200 / 200 |
| 首次失败序号 | 无 |
| 总耗时 | 485.5 秒 |
| 最终 SHA256 | 一致 |
| 最终会话号 | 218 |
| `sesno_err` / sharing violation / `clone_failed` / `invalid header` / `swap_failed` | 0 |
| 队列 JSON 里 `.incoming` / `.bak` | 0 / 0 |
| 任务历史里 `.incoming` | 0 |
| info 日志「落盘窗口」 | 0（不是 debug 级别，这条本来就不会打出来） |
| info 日志 `empty_diff` | 3（整段运行，不是 200 次里的失败数） |

B 的 info 日志里 `.incoming` 出现 630 次、`.bak` 出现 210 次，都在中继自己的收包/备份句子里，没有进增量队列。

增量队列没有 200 行。B 的 `task-history` 里 `dbnum=6002` 且 `end_sesno≥19` 的批次是 **17** 条，终点依次为 32、47、56、69、84、93、106、121、129、143、156、165、179、191、201、215、218。落盘大约 2.4 秒一次，文件监视的头探测大约 30 秒一次，中间会话被收成「当前水位」。最后一条就是 218，和最终文件一致。读文件报错仍然是 0。

## SC-10

在 `127.0.0.1:29684` 上用临时 TcpListener 占端口。`GET /v1/broker/status?port=29684` 的 `port_owner` 为该 powershell 进程。`POST /v1/broker/stop` 之后 `POST /v1/broker/start` 绑定 `127.0.0.1:29684`，HTTP **409**，错误码 `broker_port_taken`，正文点明端口被该 pid 占用。停掉 Listener，再把 broker 拉回 `127.0.0.1:29683`，`running=true`，版本 2.1.2，`port_owner=null`。

随后直接结束 Mosquitto 进程（`desired` 仍是 `running`），结束并重启站点 A 的 `deploy-dash-agent.exe`。从新代理进程起来到 `running=true` 且 `127.0.0.1:29683` 重新在听，用了 **0.6 秒**。版本仍是 2.1.2，绑定地址仍是 `127.0.0.1`。

## SC-5

哨兵是本轮向导生成的 broker 口令与共享密钥。在沙盒文本中搜索这两串，跳过 `relay.toml`、`relay.toml.bak`、Mosquitto 的 `passwd`、可执行文件、库文件、schema 和 Surreal 数据目录。命中 **0**。扫描文件 214 个。

带令牌的 `?t=` / `&t=`：日志、审计、`collab.json`、broker 的 json/log/err、收件箱 **0**。两份 `relay.sqlite` 里有 `t=`，那是台账保存的同步消息原文（下载地址在消息里）。两份测试脚本源码里有 `&t=` / `?t=` 这几个字符，不是发出去的令牌。

## 清理

协同已 stop，两边配置已 DELETE，broker 账号已删，Mosquitto 已停。沙盒进程已结束（剩余 0）。`C:\collab-sandbox` 无 junction，整目录已删除（`sandbox_exists=False`）。broker 启动时写过的本机防火墙规则名 `AiosCollabBroker-29683` 已删除。

沙盒端口 `29601 / 29602 / 29611 / 29612 / 29621 / 29622 / 29683 / 29684` 都不再监听。

现役端口仍在监听：`28600`、`28900`、`28909`、`28922`、`28998`、`29000`、`29009`、`29022`、`29098`、`8009`、`9099`、`80`、`22`、`3389`、`5985`。其中本轮点名要核对的 `28600`、`28922`、`29022` 都在。

## 边界

1. 本轮 `detect_interval_secs=1`，不是规范示例里的 30。落盘 2–4 秒不能当成「30 秒轮询下的时延」。30 秒入队上限仍然满足，入队节奏更接近文件监视的头探测，而不是 1 秒的中继轮询。
2. 200 次落盘快于头探测时，增量队列合并水位，中间会话不会各占一行。读错误和临时文件入队仍是 0。
3. `6002` 只有 18 个历史会话。200 次里后一段是在两份真实快照上递增会话号，不是 200 个彼此不同的 PDMS 元素提交。每次都走了真实中继落盘，对端文件字节与提交方一致。
