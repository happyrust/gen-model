# 部署面板自动升级与服务推送接口规范（`UPGRADE-API`）

本文档汇总部署面板与代理在 `schema = 1` 下关于**自动升级**（`/v1/upgrade/*`、`POST /v1/jobs`）和**Web 单服务推送升级**（`/v1/services/*`）的 HTTP 接口、HMAC-SHA256 签名规范以及客户端状态流转约定。

- 协议数据结构定义：`tools/deploy-dash/deploy-dash-proto/src/upgrade.rs`
- 服务端实现：`tools/deploy-dash/deploy-agent/src/{upgrade_http.rs, upgrade_key.rs, upgrade_store.rs, upgrade_apply.rs, upgrade_run.rs, svc_upgrade.rs, server.rs}`
- 客户端编排与 CLI：`tools/deploy-dash/deploy-dash/src/{data/upgrade.rs, upgrade_cli.rs}`
- 基础监控协议：`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`

---

## 1. 通用鉴权、请求体上限与错误体

| 接口组 | `Authorization: Bearer <token>` | 升级密钥 HMAC 签名 | 请求体上限 | 说明 |
|---|---|---|---|---|
| `GET /v1/upgrade/inventory`、`history`、`sessions/<id>` | 必须（`--no-auth` 允许 `GET`） | 否 | — | 只读查看 |
| `POST /v1/upgrade/nonce`、`POST /v1/upgrade/sessions` | 必须 | 否 | 1 MiB | 写/状态创建，受令牌与密钥开关保护 |
| `PUT /v1/upgrade/sessions/<id>/manifest` | 必须 | 必须（用途 `manifest:<id>`） | 1 MiB | 提交升级清单并生成计划 |
| `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>` | 必须 | 否（按签名清单 SHA-256 校验） | **8 MiB** | 分块断点上传文件内容 |
| `POST /v1/jobs`（`upgrade` / `rollback` / `upgrade_agent`） | 必须 | 必须（用途 `job`） | 1 MiB | 且请求体必须含 `"confirm": true` |
| `GET /v1/services/versions` | 必须（`--no-auth` 允许 `GET`） | 否 | — | 四服务版本探测 |
| `POST /v1/services/compare-path` | 必须 | 按安全策略（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） | 1 MiB | 本地/共享路径版本对比 |
| `PUT /v1/services/upload` | 必须 | 必须（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） | **4 MiB** | Web 分块上传单服务文件 |
| `POST /v1/services/{stage-clear,upgrade,rollback}` | 必须 | 必须（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） | 1 MiB | 清暂存、应用升级、回滚单服务 |

统一错误返回体（`ErrorBody`）：

```json
{
  "schema": 1,
  "agent_version": "0.1.0",
  "error": "upgrade_signature",
  "message": "签名不对，或者三个 X-Upgrade-* 头没带全"
}
```

---

## 2. HMAC-SHA256 升级签名规范

凡需要升级密钥签名的端点，均要求先通过 `POST /v1/upgrade/nonce` 领取一次性随机数，并在请求中附带以下三个 HTTP 请求头：

```text
X-Upgrade-Key-Id:    <key_id>
X-Upgrade-Nonce:     <nonce>
X-Upgrade-Signature: <signature>
```

### 2.1 字段与计算规则

1. **密钥（`upgrade.key`）**：位于服务端 `<根>\run\gui\upgrade.key`，内容为 32 字节随机数的 64 位小写十六进制字符串。文件不存在表示升级关闭（返回 `403 upgrade_disabled`）。
2. **指纹 `key_id`**：对 32 字节原始密钥字节计算 `SHA-256`，取前 4 字节转为 8 位小写十六进制。
3. **一次性随机数 `nonce`**：调用 `POST /v1/upgrade/nonce` 获取 64 位小写十六进制随机数（有效期 120 秒，池容量 32，用一次即作废；**验签失败也会消耗作废该 nonce**）。
4. **请求体摘要 `body_sha256`**：对**实际发送的请求体原始字节数组**（`body_bytes`）计算 `SHA-256`，转为 64 位小写十六进制（空请求体则计算空字节数组 `b""` 的 SHA-256：`e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`）。
5. **签文构造**（四行使用 `\n` 连接，**末尾无换行符**）：

   ```text
   aios-upgrade-v1
   <use_>
   <nonce>
   <body_sha256>
   ```

   `<use_>` 枚举取值：
   - 交升级清单（`PUT /v1/upgrade/sessions/<id>/manifest`）：`manifest:<session_id>`
   - 下发升级类任务（`POST /v1/jobs`）：`job`
   - Web 单服务推送（`/v1/services/*` 的写接口）：`svc_push:<METHOD> <路径>[?k=v&k=v]`（方法大写；路径去掉末尾 `/`；查询参数解码后按键排序，键和值按 RFC 3986 重新编码——只留 `A-Z a-z 0-9 - _ . ~`，其余字节写成大写 `%XX`；没有查询参数就不带 `?`）。
     例：`svc_push:PUT /v1/services/upload?finalize=0&offset=0&rel_path=rs-server.exe&reset=1&service=rs_server&total=3145728`、`svc_push:POST /v1/services/upgrade`。
     代理从它实际收到的请求按同一规则重拼，所以一份签名不能挪到另一条路由，也不能换 `service`、`rel_path`、`offset` 等参数；同名查询参数出现两次直接回 `400`。

6. **签名 `X-Upgrade-Signature`**：计算 `HMAC-SHA256(key_32_bytes, utf8(sign_text))`，输出 64 位小写十六进制。代理使用常量时间比对验证。

### 2.2 验签顺序与错误码

代理按固定顺序逐级校验，任意一层不通过即返回 `403` 及对应错误码：

| 顺序 | HTTP | `error` 错误码 | 触发条件 |
|---|---|---|---|
| 1 | `403` | `upgrade_disabled` | 服务器端未生成 `upgrade.key` |
| 2 | `403` | `upgrade_signature` | 三个 `X-Upgrade-*` 请求头缺失或为空 |
| 3 | `403` | `upgrade_key_mismatch` | `X-Upgrade-Key-Id` 与本机密钥指纹不一致 |
| 4 | `403` | `upgrade_nonce` | `X-Upgrade-Nonce` 不存在、已消费或已超时失效 |
| 5 | `403` | `upgrade_signature` | HMAC-SHA256 签名不匹配（同时将该 nonce 作废） |

---

## 3. 自动升级端点（`/v1/upgrade/*`）

### 3.1 `GET /v1/upgrade/inventory?files=0|1`

查询当前服务器部署清单与磁盘实际文件摘要（供预览算差）。

- `files=0`（默认）：不返回文件明细列表，仅返回 `digest`（排序后 `路径\0sha256\n` 聚合哈希）供客户端判断是否发生变化。
- `files=1`：返回 `files[]`，每项包含磁盘实算 `bytes`、`sha256` 和 `state`（`same` / `modified` / `missing` / `unknown`）。
- `files[].installed_sha256`：已装清单里记的 sha256，只在 `state` 不是 `same` 时返回；`release_json_sha256`：`<根>\release.json` 文件本身的 sha256。两项只有 `/v1/info` 的 `caps` 含 `upgrade.skip_installed` 的代理返回（老代理没有，读出来是空串），客户端据此算要传多少。
- 关键状态字段：`enabled`（是否开升级）、`key_id`、`accept_channels`、`accept_dirty`、`managed`（是否存在合法 `release.json`）、`agent_exe`（`kind` 为 `headless` 或 `panel`）、`busy`（当前任务、后端队列与锁状态）、`services_running`、`can_rollback`、`last`（最近报告）。

### 3.2 `POST /v1/upgrade/nonce`

领取一个用于签名的一次性随机数。空请求体，需先通过 Bearer 鉴权且升级密钥已开启（否则 `403 upgrade_disabled`）。

应答 `200 OK`：

```json
{
  "schema": 1,
  "agent_version": "0.1.0",
  "nonce": "8f2a...",
  "expires_at": "2026-11-14T02:02:00+08:00"
}
```

### 3.3 `POST /v1/upgrade/sessions`

创建一次新的升级会话。若此前存在 `open` / `ready` 的旧会话，会自动将其置为 `superseded`，但已传完并入库的内容（`blobs/`）跨会话复用不删除。
- 非发布包部署（无合法 `release.json`）返回 `409 not_managed`；
- 代理正在执行其他任务返回 `409 busy`。

应答 `201 Created`：

```json
{
  "schema": 1,
  "agent_version": "0.1.0",
  "session": "u20261114-013000-a1b2",
  "max_chunk_bytes": 8388608,
  "expires_at": "2026-11-15T01:30:00+08:00"
}
```

### 3.4 `PUT /v1/upgrade/sessions/<id>/manifest`（需签名：`manifest:<id>`）

提交来源包清单（`UpgradeManifest`）：

```json
{
  "release": { "name": "pkg", "version": "v2", "channel": "release", "created_at": "2026-11-14T01:00:00+08:00" },
  "components": [
    { "id": "backend", "title": "后端", "version": "0.1.45", "path": "bin/aios-database.exe", "sha256": "...", "dirty": false, "bytes": 234799616 }
  ],
  "files": [
    { "path": "bin/aios-database.exe", "bytes": 234799616, "sha256": "..." }
  ],
  "release_json": { "bytes": 12345, "sha256": "..." },
  "agent": { "kind": "headless", "version": "0.1.0", "bytes": 6100000, "sha256": "..." }
}
```

> 若由 `scripts/stack/New-StackRelease.ps1` 打包并配置了 `deploy_agent_exe`，包内 `release.json` 会直接包含兼容 `UpgradeAgentExe` 结构的 `agent` 对象及各部件指纹。只升代理本身时，`release` 与 `release_json` 可为 `null`，`components` 和 `files` 为空数组。

代理校验项：
1. 路径安全把关：拒绝绝对路径、盘符、反斜杠、`..`、Windows 保留设备名（`CON`/`PRN`/`NUL`/`COM1`–`9` 等）、`stack.toml`、`release.json`、`run/`、`logs/`、`data/`、`work/`、`tmp/` 或大小写不敏感重名路径（违反返回 `400 bad_manifest`）。
2. 渠道与脏构建策略：若不满足 `agent.toml` 中的 `accept_channels` 或 `accept_dirty = false`，返回 `403 channel_refused`。
3. 代理种类检验：若提供 `agent` 且 `agent.kind` 与本进程不匹配（例如本机是以 `deploy-dash.exe --agent` 运行的 `panel`），返回 `409 agent_kind_mismatch`。
4. 磁盘可用空间核对：所需双倍空间（待收内容 + 备份）不足时返回 `507 disk_full`。
5. 若所有 `missing` 均为空（磁盘或内容库已有全部文件），会话状态直接进入 `ready`。

`missing` 只含**这次真要换、服务器上又没有**的内容（代理 `caps` 含 `upgrade.skip_installed`）：
- 磁盘上已是新内容的文件、本机改过而包没改的文件（`kept_modified`）、与磁盘一致的 `release.json`，其内容这次用不到，不计入 `missing`；清单里的 `agent` 总是计入（自更新要用）。
- 需要的内容若内容库已有、或磁盘上别的路径正好有同一份（代理在本机复制入库并复算 SHA-256），不计入 `missing`。
- 审计 `upgrade.manifest` 记录 `files`、`not_needed`（用不到的内容份数）、`staged_from_disk`（本机复制的份数）、`missing_bytes`。
- 不带该能力的老代理：清单里的内容全部计入 `missing`（仅内容库里已有的除外），客户端对它另有发法（见 6.3）。

应答 `200 OK`（`UpgradeSession`，`GET /v1/upgrade/sessions/<id>` 同结构）：

```json
{
  "schema": 1,
  "agent_version": "0.1.0",
  "session": "u20261114-013000-a1b2",
  "state": "open",
  "missing": [{ "sha256": "...", "bytes": 234799616, "have": 0 }],
  "missing_bytes": 234799616,
  "plan": {
    "add": 1,
    "replace": 3,
    "delete": 0,
    "kept_modified": ["config/DbOption.factory.toml"],
    "conflicts": [],
    "components_changed": ["backend"],
    "needs_stop": true,
    "agent_changes": true,
    "disk_needed_bytes": 469599232,
    "disk_free_bytes": 134000000000
  },
  "problems": []
}
```

### 3.5 `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>`

上传去重内容块（上限 8 MiB）。
- `sha256` 不在当前会话清单中，或者是这次用不到的内容（见 3.4，消息注明「这次用不到，不用传」） → `404 not_in_manifest`；
- 会话非 `open` / `ready` 状态 → `409 session_state`；
- `offset` 与服务端 `.part` 已收字节数不相等 → `409 offset_mismatch`（响应体含 `have`，客户端查询 `have` 续传）；
- 收齐全部字节后校验 SHA-256：不匹配则删除 `.part` 并回 `422 hash_mismatch`；校验通过落入 `blobs/<sha256>`，当会话全部缺失内容收齐时状态自动流转为 `ready`。

### 3.6 `GET /v1/upgrade/history?limit=10`

返回按时间倒序排列的升级与回滚历史 `items[]`（结构同 `UpgradeReport`，`limit` 范围 1–100）。

一次升级一条：换完文件接着换代理的那一次，`history.jsonl` 里有先后两行（`id`、`started_at` 相同，`outcome` 都是 `ok`），这里只返回后写的、补全了代理版本的那一条。

---

## 4. `POST /v1/jobs`：升级、回滚与自更新任务

三种升级任务均要求 **Bearer 令牌 + `confirm: true` + `job` 签名**：

```json
{
  "kind": "upgrade",
  "confirm": true,
  "note": "",
  "args": {
    "upgrade": {
      "session": "u20261114-013000-a1b2",
      "wait_idle_secs": 300,
      "allow_storage_rebuild": false,
      "ignore_unhealthy": false,
      "overwrite_modified": []
    }
  }
}
```

- `kind = "upgrade"`：应用会话并执行 `preflight → 关增量 → 等后端空闲 → stack down → 写 journal.jsonl 备份与替换 → stack up -NoInit → 连续两轮健康与库版本校验 → commit → 恢复增量`。
  - 若仅变更 `web/`、`www/` 或根下的 `.md` / `.txt`，`needs_stop = false`，直接替换不停服；
  - 若文件与当前一致，返回 `outcome: "nothing_to_do"`、`exit_code: 0`；
  - 预检还会核对要换上去的内容是否都在内容库里：不齐（交清单之后磁盘文件又变了）返回 `outcome: "failed"`、`failed_step: "preflight"`，不停服务、不动任何文件，重新升级一次即可；
  - 任意替换、启动、健康检查或存储版本校验失败（未开启 `allow_storage_rebuild`）时自动按 `journal.jsonl` 倒序回滚并拉起原服务，返回 `outcome: "rolled_back"`（若恢复也失败则为 `"failed"`）。
- `kind = "rollback"`：`args.upgrade.session` 不填，根据最近一次成功升级日志倒序回滚并恢复服务；回滚消费掉该次升级备份，当无备份可回滚时返回 HTTP **`409` `nothing_to_rollback`**。
- `kind = "upgrade_agent"`：用于将 `headless` 代理 exe 原地平滑自更新（`.new --version` 试跑校验 → 重命名 `.old` 与新程序 → 带 `--takeover <old_pid>` 启动新进程接管端口与单实例互斥量，失败回退旧 exe）。新进程等旧进程让位最多 15 秒；旧进程是放不掉互斥量的早期版本时（它自己就是接管起来的），新进程在端口让出后先接管、旧进程退出后补拿互斥量（设计第 6 节）。

任务收下后返回 `202 JobAccepted`（`job_id`），客户端轮询 `GET /v1/jobs/<id>` 直到终态。`job.result.upgrade`（`UpgradeReport`）字段要点：
- `outcome`：`ok` / `nothing_to_do`（任务 `exit_code = 0`）、`rolled_back`（`exit_code = 1`）、`failed`（`exit_code = 2`）
- `failed_step`：`""` / `preflight` / `wait_idle` / `down` / `swap` / `up` / `check` / `storage` / `agent_trial` / `agent_handover`
- `downtime_ms`：停服耗时（未停服时为 `null`）
- `kept_modified` / `conflicts`：本机改过未覆盖路径、冲突并另存到 `conflicts\` 的新版路径
- `key_id`：签发本次操作的升级密钥指纹

---

## 5. Web 单服务推送与管理接口（`/v1/services/*`）

为内置 Web 控制台提供单服务的版本比对、分块上传（`raw` + `.zip` 自动解包）、应用升级与回滚能力。目标服务限定为：`database`、`backend`、`rs_server`、`frontend`。

| 方法与路径 | 用途与参数 | 鉴权与签名 |
|---|---|---|
| `GET /v1/services/versions` | 查询四服务当前已安装版本、暂存区与备份信息 | Bearer（`--no-auth` 允许 GET） |
| `POST /v1/services/compare-path` | 请求体 `{ "service": "rs_server"\|null, "path": "...", "stage": false\|true }`，服务端路径探测（禁用 UNC/设备路径） | Bearer + 签名（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） |
| `PUT /v1/services/upload` | 查询参数 `service`, `rel_path`（或 `filename`）, `offset`, `total`, `reset`, `finalize`；体为原始二进制（块上限 4 MiB） | Bearer + 签名（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） |
| `POST /v1/services/stage-clear` | 请求体 `{ "service": "rs_server" }`，清空该服务暂存区 | Bearer + 签名（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） |
| `POST /v1/services/upgrade` | 请求体 `{ "service": "rs_server", "force": false, "auto_start": true }`，执行 `停服务 -> 备份 -> 原子替换 -> 启动校验`（失败自动回滚） | Bearer + 签名（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） |
| `POST /v1/services/rollback` | 请求体 `{ "service": "rs_server", "auto_start": true }`，从 `run\gui\svc-backup\<svc>` 还原上一版本；成功后该备份即用掉，没有备份回 `409 nothing_to_rollback` | Bearer + 签名（用途 `svc_push:<METHOD> <路径>[?查询串]`，见 2.1） |

> 注：以上写操作在服务端没有 `upgrade.key` 时统一返回 `403 upgrade_disabled` 并记审计；缺签名头、错 `key_id`、过期/重放 `nonce` 或签名不对时均返回 `403` 及对应升级签名错误码。

> 升级没成时备份不变：`upgrade` 没成、旧版本仍然在位（新文件没换上去，或者换上去以后起不来、自动换回去了）时，`run\gui\svc-backup\<svc>` 还原成这次尝试之前的样子——原来能 `rollback` 到哪一版，之后还是哪一版；原来没有可回滚的（没升过，或者那份已经用掉），之后也没有。只有连旧文件都没能换回去时，才留着这次升级前做的那份备份（那是旧版本唯一的一份），排除原因后用 `rollback` 换回。备份这一步本身没做成时不升级，已经停掉的服务原样起回来。

> 前端候选版本先检查：`upgrade` 的 `service` 是 `frontend` 时，停任何服务之前先看候选版本的 `index.html` 里有没有 `id="app"`（不分大小写，和升完以后健康检查的判据相同）。没有就直接回 `400`：服务不停，文件不换，备份不动，暂存的候选版本留着。

---

## 6. 状态机与客户端编排流转

### 6.1 服务端升级会话状态（`UpgradeSessionState`）

```text
  open ──(blobs 全部核对收齐)──▶ ready ──(POST /v1/jobs upgrade)──▶ applying ──▶ done / failed
   │                              │
   ├──(新开会话 POST /sessions)───┴──▶ superseded
   └──(超过 24 小时无活动)────────────▶ expired
```

### 6.2 代理后台任务状态（`JobState`）

```text
  queued ──▶ running ──▶ done (exit_code = 0 / 1 / 2)
    │          │
    │          └──(仅限等待空闲阶段 cancel)──▶ cancelled
    ├──(后端拒收/预检驳回)──▶ rejected
    └──(代理重启未完成或超时)──▶ lost
```

### 6.3 多机客户端编排流转（`deploy-dash/src/data/upgrade.rs`）

1. **预览（`preview`）**：拉取各台 `inventory?files=1`，检查 `enabled`、`managed`、`key_id`、在忙状态、渠道策略及包新旧时间，与来源包对比计算 `upload_bytes`、`needs_stop`、`modified` 与阻塞原因 `blocked`。同时定下这台**怎么发**（`Preview.send: SendMode`，`send_note()` 给出一句说明）：
   - `Full`：交整份清单，传代理说缺的；代理带 `upgrade.skip_installed`（`Preview.skips_installed`）时只缺有变化的内容。
   - `AgentOnly`：文件没有要换的，只是代理 exe 不同——只开含 `agent` 的会话并下 `upgrade_agent`。
   - `AgentFirst`：老代理、文件与代理都要换——先只发代理把它换成新的，确认新代理带 `upgrade.skip_installed` 后再交整份清单，只传有变化的文件；代理没换成就停（升级包不动），要整包传需带 `--no-agent` 重来。
   - `Nothing`：老代理、文件与代理都不用换——什么都不发，结果按 `nothing_to_do` 记。
   - `Preview.full_bytes` 是整份清单按内容去重后的总字节数（老代理照整份清单发时要传这么多）；`upload_bytes` 是估值，只会估多，实际以交清单时代理返回的 `missing_bytes` 为准。
2. **传输（`transfer`）**：仅对未被阻塞的目标开会话、用 `upgrade.key` 签名交清单（`manifest:<session>`），按去重 `missing` 分块上传（每块自动适配合并 `max_chunk_bytes`，遇 `409` 查询最新 `have` 断点续传）直到 `state == ready`。
3. **串行应用（`run_round`）**：
   - 按目标顺序逐台下发 `upgrade` 任务（用途 `job` 签名）并轮询任务直至结束；
   - 若某台返回 `UpgradeOutcome::Ok` **或 `UpgradeOutcome::NothingToDo`**，视为当前节点成功（`skipped = false`、`outcome` 成功语义）并继续推进下一台；
   - 若某台出现 `rolled_back` / `failed` / 传输出错，**立即停下**，后续服务器全部标为 `skipped: true`（`"跳过：前面那台没成"`），防止故障扩散；
   - 开启 `--canary` 时在第一台完成即暂停等待人工/定时器确认。
4. **CLI 汇总退出码**：`0`（全部成功或 `NothingToDo`）、`1`（任一失败或自动回滚）、`2`（参数或来源包校验异常）、`3`（无失败但全部跳过）。
