# 腾讯云双站验收（2026-11-24）

范围：Spec 046 的 M3（T321–T325）和 T353。两套真实 `deploy-dash-agent`、两套真实 `aios-database`、一台由站点 A 托管的 Mosquitto 2.1.2。全部进程只监听 `127.0.0.1`。报告里不写公网地址、账户、口令或令牌。

## 结论

| 项 | 结果 | 实测 |
|---|---|---|
| T321 双站沙盒 | 通过 | 两台代理 `collab.v1`，A 同时有 `broker.v1`；两边站点 `code` 都是 `SCB`；broker `installed=true`，版本 2.1.2，`port_owner=null` |
| T353 向导 | 通过 | 按 8.4 顺序下发；`test-broker` 两边 `reachable=true`、`subscribe_ok=true`、`connack=0`（1 ms / 2 ms）；从开向导到首次收敛 **8 秒** |
| T322 / SC-1 | 未通过 | A→B 连续 10 次新会话，**0/10** 在 60 秒内落盘；B 的队列在测量点为 0 行 |
| T323 / SC-2 | 通过（冲突登记会粘住） | 库号重叠 3 秒；location 重名已记入警告；口令错即失败（`connack=5`，1 ms）；密钥不一致在对端 push 后 6 秒内 `peers.signature=fail` |
| SC-3 | 通过（穿越路径是 404） | 无令牌 403，错令牌 403，合法令牌 200；`..` 为 404 |
| T325 / SC-4 | 通过 | `intent=active` 重启后 **1.1 秒** 回到 `active=true` 且订阅已连接；停止后再重启，观察 40 秒仍是 `active=false`，`resume=skipped` / `intent_stopped` |
| SC-5 | 通过 | 77 个文本文件里哨兵口令与共享密钥 **0 命中**（`relay.toml` 按设计持有，未计入） |
| T324 / SC-6 | 未通过 | 成功落盘 0 次，做不到 200 次写回；B 端日志里 `.incoming` 0 次、`.bak` 0 次 |
| SC-8 | 通过 | 收敛 8 秒，小于 120 秒 |
| SC-10 | 部分 | broker 已在 `127.0.0.1:29683` 跑起来，版本 2.1.2；没有另做代理重启计时、升级停启和端口占用 409 |
| SC-7 / SC-9 / SC-11 / SC-12 | 本次未测 | 不在这轮真机步骤里；本轮不跑 `cargo`、不改源码 |

## 拓扑与环境

同一台 `<腾讯云测试机>` 上的沙盒 `C:\collab-sandbox`（已整目录删除）。没有 junction。

| 角色 | 监听 |
|---|---|
| 站点 A 代理 `loc-a` | `127.0.0.1:29601` |
| 站点 B 代理 `loc-b` | `127.0.0.1:29602` |
| 站点 A 后端 | `127.0.0.1:29611` |
| 站点 B 后端 | `127.0.0.1:29612` |
| 站点 A / B 的 SurrealDB 2.1.4 | `127.0.0.1:29621` / `127.0.0.1:29622` |
| Mosquitto 2.1.2（A 托管） | `127.0.0.1:29683` |

工程是 `C:\ams-deploy\E3D2.1\SCB` 的只读小副本：`scbsys`，加上自有库 `6002`（DICT，18 个会话，两边从 sesno 6、47104 字节起）和 `6003`（DESI，从 sesno 2、18432 字节起）。没有复制约 2.3 MB 的 `6000`。`project_code` / 站点 `code` 都是 `SCB`。MDB 名用 `SCBALL`（`ALL` 在这份 SYS 里 `named_matches=0`）。

介质用 `store_mode=rocksdb` 外接上述两台 Surreal。内存档会走 read-through，不起 `init_watcher`，增量队列不会出现库文件，所以没有用 `mem`。启动时空闲内存约 4909 MB / 8063 MB，运行中大约还剩 4600 MB。

发布包三个关键文件的 SHA256 与 `MANIFEST.txt` 一致：

- `aios-database.exe` `41F0043BDD5BE202E6FDD71403A999C480A0F8FEC538D2A273318E82EAAE5626`
- `deploy-dash-agent.exe` `230D33B3BA1D541A25B143C729446FA6322B7D9A3DE9B33E4E6131D52DFC4811`
- `mosquitto\mosquitto.exe` `DAA688DBC3685890999084DA72F98EA0FAE9557F7544A2CB96B44EF46563F2A2`

协同参数：`detect_interval_secs=30`，`manifest_interval_secs=15`，`require_signature=true`。代理要在 `run\state.json` 里写下真实后端 pid，才会把后端认成在跑；只听着端口、没有这份记录时，`/v1/collab/*` 回 409 `backend_down`。

## T321 / T353

`GET /v1/info`：`mock=false`，能力里有 `collab.v1`；默认站点同时报 `broker.v1`。`GET /v1/sites` 两边都是 `code=SCB`，后端 `enabled=1, ok=1`。`GET /v1/broker/status?port=29683`：`installed=true`，版本 `2.1.2`，`port_owner=null`。`netstat` 上 29683 只出现 `127.0.0.1`。

向导顺序：A `PUT /v1/broker/accounts`（`created=true`，用户名 `collab-scb-cloud`）→ `POST /v1/broker/start`（`bind=127.0.0.1`，`port=29683`，`running=true`）→ 两边 `PUT /v1/collab/config` 先 `check_only=true`（`saved=false`）再落盘（`saved=true`，应答只有 `password_set` / `shared_secret_set`）→ `PUT /v1/collab/group`（`rev=1`）→ `POST /v1/collab/test-broker` → `POST /v1/collab/activate`。激活本身 A 63 ms、B 94 ms。下一次状态轮询时两边已经是 `active=true`，`publisher.state=connected`，`subscriber.state=connected`，`peers.total=1`，`warnings` 为空。整段 8 秒。

当时 `GET /v1/collab/doctor` 两边都是 19 项：`ok=18`，`warn=1`，`fail=0`，`skip=0`。唯一警告是 `advertise.loopback`。这轮advertise 必须是回环地址，这项警告是预期的。

## SC-1

新会话用原库的历史快照推进（头指针改到该 sesno 的 session page，并截到该会话的 `latest_page`）。A 的 `6002` 从 sesno 6 连续推进到 sesno 16。每次提交后等最多 90 秒，比对 B 上同一文件的 SHA256。10 次全部等到超时，落盘秒数为 -1，**0/10 在 60 秒内落盘**，队列也没有样本。

| 方向 | sesno | 提交时刻 | 落盘秒 | ≤60s | 本站字节 | 已落盘 | 入队秒 | 队列终点 | ≤30s 入队 |
|---|---|---|---|---|---|---|---|---|---|
| A→B | 7 | 02:58:13 | -1 | 否 | 53248 | 否 | -1 | -1 | 否 |
| A→B | 8 | 02:59:44 | -1 | 否 | 61440 | 否 | -1 | -1 | 否 |
| A→B | 9 | 03:01:15 | -1 | 否 | 67584 | 否 | -1 | -1 | 否 |
| A→B | 10 | 03:02:45 | -1 | 否 | 75776 | 否 | -1 | -1 | 否 |
| A→B | 11 | 03:04:16 | -1 | 否 | 81920 | 否 | -1 | -1 | 否 |
| A→B | 12 | 03:05:47 | -1 | 否 | 88064 | 否 | -1 | -1 | 否 |
| A→B | 13 | 03:07:18 | -1 | 否 | 94208 | 否 | -1 | -1 | 否 |
| A→B | 14 | 03:08:48 | -1 | 否 | 104448 | 否 | -1 | -1 | 否 |
| A→B | 15 | 03:10:19 | -1 | 否 | 110592 | 否 | -1 | -1 | 否 |
| A→B | 16 | 03:11:50 | -1 | 否 | 116736 | 否 | -1 | -1 | 否 |
| B→A | 3 | 03:13:21 | -1 | 否 | 34816 | 否 | -1 | — | — |

反向一次：B 的 `6003` 写成 sesno 3（34816 字节），等满 90 秒后 A 仍未变成同一 SHA256。

A 的自有库没有被对端覆盖：`OWN_6002_UNCHANGED=True`。当时空闲内存 4507.6 MB。整段脚本约 17 分钟，退出码 0。

B 的 `GET /api/v1/queue` 在收尾测量时是 `rows=0`。没有成功落盘，也就没有「落盘后 30 秒内进队列」的样本。

B 的后端日志里有 **52** 行 `invalid header checksum`。收件箱对 `scb6002_0001.s14.cba`、`s15.cba`、`s16.cba` 多次重试，间隔按 4s / 8s / 16s / 32s / 64s / 128s 拉长，原因都是 `clone_failed`：`invalid archive: invalid header checksum`。日志里的 URL 已经去掉查询串，看不到 `t=`。

## 落盘失败的原因

CBA 文件本身能被完整下载。以合法令牌 `GET` `scb6002_0001.s16.cba` 得到 **200**，正文 2598 字节，与磁盘文件一致，开头是 `BITA1`（首字节 `0x42`）。

同一个 URL 加上 `Range: bytes=14-40` 仍是 **200**，没有 `Content-Range`，正文仍是 **2598** 字节，首字节仍是 `0x42`。文件偏移 14 处的字节是 `0x0a`。下载接口没有实现 Range，总是从文件头把整个归档流出去。

接收端 `dpcsync` 的 `HttpReader` 用 Range 分段读。服务端若回整文件，读端把这段正文当成「从请求偏移开始的字节」。偏移 0 的 14 字节头是对的，紧接着再读字典和头校验时拿到的仍是文件开头，Blake2 头校验对不上，于是每一次 clone 都在 `swap_in_place` 之前失败。

## SC-2

四种配错都打在站点 B 上，测完写回 `loc-b` / 自有库 `6003` 和原来的秘密。

| 配错 | 触发 | 结果 |
|---|---|---|
| 库号重叠（B 同时声明 `6002` 和 `6003`） | 激活后 3 秒 | `peers.conflicts=fail`，警告里有 `dbnums_overlap` |
| location 重名（B 改成 `loc-a`） | 激活后 3 秒 | 警告里有 `duplicate_location`，`peers.conflicts=fail` |
| broker 口令错误 | 写入后立即 `test-broker` | `reachable=false`，`auth=password`，`connack=5`，`latency_ms=1`；`broker.connect=fail`，`broker.acl=skip` |
| `shared_secret` 不一致 | 确认文件里的密钥已经换成另一串，再激活，并由 A `push` | 6 秒内 `peers.signature=fail`，`rejected=1` |

只改密钥、不 push 时，曾经空等 24 秒，`peers.signature` 仍是 `ok`（旧清单没有重验）。规范允许「对端 push 后 30 秒内」，push 这条达标。

冲突警告会粘住：把 location 和自有库改回去之后，`duplicate_location` 和 `dbnums_overlap` 仍留在 `peers` 的 warnings 里。所以后面的单因复测不是从空白清单开始的。口令错和密钥不一致是单独看 `broker.connect` / `peers.signature` 的，不受这条粘住影响。

密钥不一致那次，状态 JSON、收件箱 JSON 和日志尾部都不含 `t=`，也不含那串临时密钥。

## SC-3

对站点 A 的 `.../scb6002_0001.s16.cba`：

| 请求 | HTTP |
|---|---|
| 不带令牌 | 403 |
| `t=00` | 403 |
| 合法 `e` + `t` | 200，正文长度与文件相同 |
| 路径里的 `..` | 404 |

## SC-4

`intent=active` 时结束站点 B 的 `aios-database` 再拉起：从新进程起来到 `active=true` 且 `subscriber.state=connected` 用了 **1.1 秒**（另一次同样操作是 1.5 秒）。

`POST /api/v1/collab/stop` 之后再结束并拉起，**40 秒**时仍是 `active=false`，`intent=stopped`，`resume.state=skipped`，`reason=intent_stopped`。

有一次经代理的 `POST /v1/collab/stop` 回了 409 `backend_down`：`run\state.json` 里还是上一个后端 pid，代理不认新进程。直接打后端的 stop 才写下 `intent=stopped`。

## SC-5

哨兵是向导里那对 broker 口令与共享密钥，加上配错测试临时用过的错误口令和错误密钥。在两边站点目录和结果目录的 77 个文本文件里搜索，命中文件数 **0**。跳过了 `relay.toml`、`relay.toml.bak`、Mosquitto 的 `passwd`、可执行文件和拷进去的 `resource\surreal`。`broker.json`、审计、代理日志、后端日志、收件箱和状态应答里都没有这些明文。

## SC-6

因为 clone 在校验归档头时就失败，`swap_in_place` 一次都没有发生，200 次落盘压测没有执行条件。B 端后端日志里 `.incoming` **0** 次、`.bak` **0** 次。落盘窗口 `relay::landing::is_active` 没有被真实写回走进去。

## 清理

协同已 stop，两边 `relay.toml` 已通过 DELETE config 去掉，broker 账号已删，Mosquitto 已停。沙盒里的 agent、backend、surreal 都已结束。`C:\collab-sandbox` 已不存在。`29601 / 29602 / 29611 / 29612 / 29621 / 29622 / 29683` 都不再监听。

现役端口抽查仍在监听：`28600`、`28900`、`28909`、`28922`、`29000`、`29009`、`29022`、`8009`、`9099`。原来的 `SCB\scb000\scbsys` 和现役 `DbOption.toml` 都还在。沙盒拷贝用的是文件复制，不是 junction。
