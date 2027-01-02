# Web 服务接口设计（axum REST + WebSocket）

- 状态：已评审通过（2026-07-26），按里程碑 M1→M4 实施；实现见 `src/web_service/`
- 日期：2026-07-26
- 决策：方案选型已定为 **axum 0.8.9 REST + WebSocket**（用户决策，见会话 gen-model-49）
- 相关规格：`docs/specs/manual-model-update.md`（手动更新语义）、`CONTEXT.md`（术语表）

> **实施基线（2026-09-11）**：后端基线 `757b23e94390ae202b4dabfda3c596c4b1e8dea7`
>（`refactor/retire-publish-stage`），前端基线
> `7cbc1cf65ae1c43c605513afbe3295999ea5b58d`（`main`）。后端工作树在本功能开工前已有
> 发布阶段退役、存储默认值和配置向导等未提交改动；本功能在该代码真值上前移植，不 reset、
> 不 cherry-pick 历史实现，也不把既有改动冒充本功能提交。下文凡仍提到
> `model_update_pending`、model drain、发布 run/ACK 的段落均为历史说明，以 §4.7.1 的退役清单
> 和本次新增的 §4.5.1B/§4.5.1C 为准。

> **修订注记（2026-07-27，ADR-011 合流落地）**：手动与自动已合流到一条数据批次队列，
> 本文以下与实现不符的点以 ADR-011 与 `plant-ui/docs/plans/task-queue-rollout.md`
> 第九节为准，全文修订随服务端 5–9 项（暂停端点 / health / dbnums 扩展）一并做：
> ① `/update/execute` 受理成功返回 202，过载重试见 §4.3。入队回执为
> `{scanned, enqueued:[{task_id,dbnum,position,…}], merged, already_covered, blocked, up_to_date, warnings}`；
> ② `TaskState` 新增 `queued`，kind 由 `manual_update` 改为 `data_batch` / `room_recalc`（`room_recalc` 其后已退役，ADR-073 D1，见 §6），
> `TaskEntry` 增加 `dbnum / db_type / start_sesno / end_sesno / started_at / units_done / total_units`；
> ③ `increments` 主题与 `incr_applied` 事件已删除（从未有过消费者），
> 任务注册表搬至 feature 无关层（`data_interface/task_registry.rs`），容量 1000、分层保留。

## 1. 背景与目标

`aios-database` 目前是长驻进程（`run_app -> run_cli -> async_watch`），增量数据落 SurrealDB，MQTT 仅做跨节点文件同步，**没有任何面向前端的服务层**。本设计为前端（浏览器 3D viewer / 桌面端）提供：

1. **触发模型生成**：手动更新预览与执行、按需生成单个构件模型；
2. **增量更新信息**：更新任务进度实时推送、增量结果（IncrResult 摘要）、水位与待重试单元查询。

非目标（本期不做）：鉴权与多租户、TLS、模型网格数据本身的下发（仍走 SurrealDB / 文件服务器现有通道）、MQTT 通道改造。

## 2. 总体架构

```
前端 --HTTP(JSON)--> axum Router ---> 数据批次调度器 ---> 批次 worker
     <--WebSocket--  /api/v1/ws          |                 |
                          ^              v                 v
                          +-------- TaskRegistry   任务内模型生成/落地
                                                 ↘ ModelMemoryStore
```

- 新增模块 `src/web_service/`，feature flag **`http_api`**（2026-08-27 起并入 `default`；`--no-default-features` 时需自行点名。是否真正监听仍由 `http_api_addr` 配置决定）。
- 服务与 `async_watch` 在 `run_cli` 内并行：`tokio::join!(mgr.async_watch(), web_service::serve(state))`，互不阻塞；`http_api` 未启用时行为与现在完全一致。
- **共享状态 `AppState`**：`Arc<AiosDBManager>` + `TaskRegistry` + `tokio::sync::broadcast::Sender<WsEvent>`（容量 1024，慢消费者掉线自补）。
- 手动提交与自动 watcher 只负责把数据范围交给同一调度器；进度与终态统一由批次 worker
  更新 `TaskRegistry` 并广播 tasks 事件（ADR-011 2026-08-09 修订：一个派发器 + 至多
  `data_batch_workers` 个在飞批次，默认 1、上限 8，同 dbnum 恒串行、特殊批次独占），
  不再保留 HTTP 直跑或 `incr_applied` 旁路。
- 数据批次选出的模型根在该 dbnum 任务内同步生成并落地；没有 durable model pending、
  drain 页、发布 run 或 ACK。单节点按需 ensure 复用同一生成执行层。
- memory-routed 整库 ensure 是独立的进程内异步任务：冻结一次源文件与根集合，只写
  `ModelMemoryStore`，不进入数据批次队列、不推进任何水位。

### 自动发现库文件变化

服务启动后检查日志中的 `RecommendedWatcher 策略`、原生挂载数和轮询目录数。原生通知用于提前发现候选文件，水位、执行范围、暂停、去重和合并仍由原来的增量流程判断。手动提交与自动发现使用同一队列。

| `AIOS_WATCH_NATIVE_EVENTS` | 原生监听范围 | 默认最小间隔 |
|---|---|---|
| 未设置或 `auto` | 仅已识别的本地目录 | 本地批次 1 秒，混合、远端和溢出批次 5 秒 |
| `1`、`true`、`on`、`yes` | 尝试监听全部轮询目录，包括共享目录 | 5 秒 |
| `0`、`false`、`off`、`no`、空串或未知值 | 关闭原生监听 | 5 秒 |

Windows 检查原路径与解析后路径的盘符，两者均为固定盘才自动启用。UNC、映射网络盘和无法确认的路径保留轮询。Linux 对照进程挂载表与目录设备号，仅自动启用 ext2/3/4、XFS、Btrfs、F2FS、tmpfs。其他平台和无法识别的挂载均保留轮询。

默认保留 30 秒轮询（`AIOS_WATCH_POLL_SECS`）和 300 秒周期对账（`AIOS_WATCH_RECONCILE_SECS`），原生挂载失败不会关闭它们。重挂时重新判断目录类型。显式配置的 `AIOS_WATCH_MIN_SWEEP_GAP_SECS` 优先，0 表示不限频。一次保存默认等待 350 毫秒合并事件（`AIOS_WATCH_SETTLE_MS`）。多次通知按路径去重，超过 64 个不同候选文件或收到系统重扫提示就转整面核对。共享目录上的远端写入可能没有系统通知，请保留轮询和对账。

## 3. 通用约定

- Base path：`/api/v1`，请求/响应均为 `application/json; charset=utf-8`。
- refno 一律用 PDMS 字符串形式 `"a/b"`（如 `"24381/100817"`），与领域结构体序列化一致。
- 枚举值一律 `snake_case`，直接复用领域结构体的 serde 输出（`ManualUpdatePreview`、`ManualUpdateResult`、`OnDemandModelResult` 等**原样透传**，不做二次映射——单一权威，避免字段漂移）。
- 错误响应统一结构：

```json
{ "code": "ref0_affiliation_conflict",
  "message": "Ref0 24381 同时归属 dbnum 7997 与 8001", "detail": null }
```

| HTTP | code | 场景 |
| --- | --- | --- |
| 400 | `bad_request` | 参数缺失 / refno 格式非法 |
| 404 | `not_found` | task_id 不存在，或模型依赖查询成功且 refno 确实不存在 |
| 409 | `ref0_affiliation_conflict` | 同一 Ref0 同时归属多个 dbnum；需修正项目文件 |
| 503 | `ref0_affiliation_unavailable` | 合法 Ref0 当前无法解析到所属 dbnum；模型任务保留待重试 |
| 503 | `model_dependency_unavailable` | 数据库查询、项目文件读取或 locator 临时不可用；可重试 |
| 503 | `update_scans_busy` | 8 个不同的更新范围已占满扫描名额，或扫描意外中断。按 `Retry-After: 2` 重试，见 §4.3 |
| 503 | `dependency_db_initializing` | 依赖库（典型是 CATA）还在入库：队列里有它的行，或数据面尚未收敛。`detail { dbnum, ingest }`，带 `Retry-After: 2` |
| 503 | `dependency_db_unreadable` | 依赖库的文件开不开 / 读不动（占用、损坏、权限）。`detail { dbnum }`，带 `Retry-After: 2` |
| 422 | `dependency_file_missing` | 数据面已收敛、队列里也没有它：这个 dbnum 在项目里就是没有文件。**重试无用**，去 MDB 补这个库或修路径。`detail { dbnum, ingest }` |
| 422 | `dependency_file_mismatch` | 路径上那份文件自报的是别的库号。**重试无用**，换文件或改定位。`detail { dbnum, actual_dbnum, file }` |
| 500 | `generation_failed` | 确定性的解析、数据损坏或模型生成失败；pending 保留 |
| 500 | `internal` | 未分类的服务端缺陷 |

- 上面四条 `dependency_*` 是 2026-09-13 从 500 `internal` 里分出来的：依赖库还在入库、
  文件根本不在、文件是别的库——三者以前长得一模一样，而出路分别是**等**、**改项目**、
  **换文件**。`detail.dbnum` 点名是哪个库，客户端不必从 `message` 里抠数字；
  `detail.ingest` 是判据本身（`queued` / `data_face_initializing` / `settled`），
  让「为什么说它还在入库」可被复核。判据只问进程内的批次队列与初始化阶段，不额外读库。
- `Retry-After: 2` 只给「等一等就有」的那几档（`overlay_rejected`、
  `dependency_db_initializing`、`dependency_db_unreadable`）。确定性失败不给——给了
  就是承诺一个并不存在的重试时刻。

> 旧的通用 409 `conflict` 与「`sync_live=true` 拒手动」的 422 随 ADR-011 §12 退役：数据批次
> 由派发器统一出队（默认单 worker 串行，ADR-011 2026-08-09 修订），受理成功返回 202，扫描范围超限时返回 503
> （见 §4.3）。`model/generate`（旧名 `model/ensure`，§4.5）的
> 422 `container` / `precondition` 以及归属不变量被破坏时的
> `409 ref0_affiliation_conflict` 不受影响。

## 4. REST 接口定义

### 4.1 `GET /api/v1/health`
`core` 从当前 MDB 路由账本读取，不初始化属性或树 provider，不打开源文件。
RefNo 原生路由改造后删除 `core.skeleton_elements` / `core.stale_reason`，使用
`route_count`、`open_db_count`、`open_dbnums`、`cached_elements`、`stale_dbnums`、
`failed_dbnums` 和 `last_targeted_refresh`。`snapshot_epoch` / `session_vector`
来自按 dbnum 的世代账本；目录尚未注册时 `core.status=initializing`。
`open_db_count` 是 HTTP 属性与树服务仍持有会话的不同 dbnum 数，不是累计文件打开数；
`source_reads` 单独报告进程累计 `database_opens`、`scan_calls`、`scanned_elements`
与 `index_point_lookups`，包含 SYS/DICT 等依赖读取。缺失的已声明文件进入
`failed_dbnums`，有旧世代但当前读取失败的库同时进入 `stale_dbnums`。

存活探针。响应：

```json
{ "status": "ok", "project": "HD", "version": "0.1.22",
  "build_id": "0.1.22+patch.1",
  "e3d_model_build_id": "0.1.52@gdbe3d76a1b2c",
  "started_at": "2026-07-27T21:02:11+08:00",
  "capabilities": {
    "dbnum_model_ensure": true,
    "dbnum_model_ready_roots": true,
    "model_lines": true,
    "model_records_batch_max_roots": 64,
    "mesh_formats": ["mesh", "glb"],
    "mesh_batch_max_keys": 1024,
    "mesh_batch_max_bytes": 33554432,
    "mesh_batch_lod_version": 1,
    "scene_manifest_version": 1,
    "mesh_purge_keeps_shared": true,
    "room_complete_publication_ack": true,
    "room_rebuild_executor": "memory"
  },
  "dabacon_tags": {
    "status": "ready", "scope": "startup", "refreshing": false,
    "sample_duration_ms": 360, "sample_age_ms": 8123,
    "discovered_databases": 3, "readable_databases": 3,
    "issue_count": 0, "issues": [], "issues_truncated": 0,
    "latest": {
      "tag_database_counts": {"2_35_23o": 1, "2_28_19_": 2},
      "untagged_databases": 0
    },
    "history": {
      "tag_session_counts": {"2_35_23o": 2, "2_28_19_": 5},
      "tag_database_counts": {"2_35_23o": 1, "2_28_19_": 2},
      "tagged_sessions": 7,
      "untagged_databases": 0, "untagged_sessions": 0
    },
    "release_selection": "diagnostic_only"
  },
  "queue_paused": false, "static_assets": false,
  "features": {
    "room": {"status":"initializing","generation":"...","executor":"memory"}
  },
  "blocking_conditions": [],
  "initialization": {
    "status": "running", "epoch_id": 7, "current_phase": "catalogue",
    "data_ready": false, "model_ready": false, "model_in_flight": false,
    "deferred_model_dbnums": [],
    "room_bootstrap": {
      "status":"initializing","dbnums_total":28,"dbnums_done":4,
      "roots_total":932,"roots_ready":601,"roots_failed":0,
      "current_dbnum":7997,"room_edges_written":1834,
      "max_transaction_bytes":481320,"elapsed_ms":41782,"rss_mib":862
    },
    "phases": {}, "blockers": [], "blocked_by": [], "shadowed": []
  } }
```

- `started_at`：进程启动时刻。队列不持久、重启由重扫重建（ADR-011 §4），界面靠它
  说出「服务 xx:xx 重启过，这条队列是按水位重建的；排队时长从重启起算」。
- `capabilities`：只加不改的能力协商块。两个整库能力同时为 `true` 才表示
  §4.5.1B/§4.5.1C 可用；老服务没有整块时客户端可以试探固定路由。批量 records 上限和 mesh
  格式与实际路由同源公布。`room_complete_publication_ack=true` 表示 ready 根已包含 process-store
  模型行/房间边/数据库回执的完整确认；`room_rebuild_executor` 在读透形态为 `memory`，摄入形态为
  `durable`。
  `mesh_purge_keeps_shared`（2026-11-11，GitHub #142）恒为 `true`，不是开关：这个后端清几何时不带走别的根、别的库
  共用的东西——「重新生成模型」（`force=true`）的先删、带 `purge_meshes` 的清理模型 / 整库清理、存储架构升级清库，都不删
  标准图元与管身按形状共用的 `inst_geo` 行，也不删还有 `geo_relate` / `tubi_relate` 边指着的 `inst_geo` 行及其 `.mesh`
  （两道闸见 §4.5.1）。**旧后端没有这个键 = 没修**：在那样的后端上做上面任何一件事，会把别的根、别的库挂在同一行几何上的
  `geo_relate` / `tubi_relate` 行一起删掉，而且不报错（冷读、重启之后那些支管没有管身）。客户端在发强制重新生成、
  带 `purge_meshes` 的清理之前应当先看这一格，没有就先警告。
- `dabacon_tags`：启动时对项目目录全部主数据库做的一次只读聚合。`latest` 按数据库
  统计最新 session tag，`history` 汇总全部保留 session；`issues` 最多 20 条，
  `issues_truncated` 说明其余数量。启动先登记 pending，实际文件扫描放进后台，
  health server 不等待它；扫描期间为 `status=pending, refreshing=true`，完成后
  `status=ready|partial|empty|unavailable, refreshing=false`。状态只描述这次
  诊断采样，不进入顶层 `status`、`degraded_sections` 或 `blocking_conditions`；
  `release_selection` 恒为 `diagnostic_only`，不得据此自动选择 `e3d210/e3d31`。
  每个数据库在它被打开时各自冻结 latest-session 指针，因此这不是跨文件事务快照。
- `model_scope_regen`（2026-10-21，issue #59）：强制范围重生成（§4.5 `force=true`，先删后生成）还没补回来
  的范围，进程内登记表的读数、不读库。`pending` = 被先删、还没全部生成回来或还没确认落盘的范围数；
  `samples` 最多 16 条，每条 `{refno, dbnum, run_id, root_count, failures, last_error, started_at, updated_at,
  in_flight}`；`resume` 是启动续跑的进度（`loading|waiting_for_readiness|running|finished|load_failed`，
  读透形态与服务刚起时为 `null`）。与两枚水位一样是仪表，不进 `status` / `degraded_sections` /
  `blocking_conditions`。
- `storage_version`（2026-10-28 ADR-091，2026-12-08 第三轮修订）：数据库架构版本（定义在 `aios_core`），
  只在进程启动时全局做兼容性检查。
  `{ expected, stored, caught_up, shape, rebuild }`。`stored = null` = 库里没有
  `storage_version:current.version`（已有数据的老库、或极少数空库早期写失败尚在重试）。全新空库会在启动写入 `pe`
  之前立即写入当前版本（2026-12-08 起已彻底移除 `storage_upgrade` 与 `upgrade` / `upgrade_required` 字段）。
  这一格**不参与** health gate：老库不该把后端标成不健康，但 `rs-server` 与运维编排据此明确阻断或给出检查结论。
  运行期读点集不再做任何版本判断。
- `gen_spatial_tree` 字段已于 2026-08-07 退役：空间/房间计算恒开启，界面不再需要
  「房间增量没开」的降级文案（历史语义见 ADR-011 §8）。
- `queue_paused`：随 §4.8 的暂停接口变化；重启后按持久化标志恢复。
- `node_generate_ingest`（2026-11-19，Spec 041，ADR-103）：节点缺数据、经人确认带出的整库入库此刻的样子。只读进程内的
  队列、阶段协调器与任务登记表，不碰库。老后端没有这一格。
  `{ enabled, applicable, queue_paused, released, active, blockers, running_under_pause, note, recent }`：
    - `enabled`：开关 `node_generate_data_ingest`（`DbOption.toml` 顶层键；环境变量 `AIOS_NODE_GENERATE_DATA_INGEST` 两个方向都压过它），
      代码缺省关；一键部署按 `stack.toml` 的 `[init] on_node_generate` 写这一键，安装包缺省开（`stack smoke` 核对两边一致）。
      `applicable = false` = 读透形态（数据直接读库文件、不入库），开关不起作用。
    - `released`：此刻带着节点来源标记的队列行（在跑的、排着的）：`[{dbnum, task_id, state, phase, refno, requested_at,
      blocked_by_phase, waiting_on}]`。`refno` / `requested_at` 是哪个节点、什么时候要的；`waiting_on` 是随它带出、还在队里的
      系统库批次 `[{dbnum, task_id, state}]`。`blockers` 只在 `released` 非空时取，与 `initialization.blockers` 同一份。
    - `active`：同一批库按库一条的摘要，与 `GET /api/v1/queue` 的同名块同一个构造（§4.8）。
    - `running_under_pause`：队列暂停着、有放行的行在跑。这时 `note` 写「队列暂停中：节点带出的批次照样在跑，其余批次等恢复」，
      其余时候 `note = null`——「暂停却在跑」不是故障。放行标记只在内存里：后端重启后不再放行，那一行按暂停照旧排着。
    - `recent`：最近 8 次判定（生成预检与新接口都记，新的在前）：`[{dbnum, refno, at, via, verdict, action, reason, task_id,
      task_state}]`，`via` = `precheck`（§4.5.3）| `ingest`（§4.5.4）；`task_state` 是那条任务此刻的状态，任务行已被挤掉时为 `null`。
      开关关着、读透形态时没有判定，不记。只在进程内，重启清空。
- `initialization`：ADR-025 的当前 epoch、严格数据阶段、数据/模型门、逐阶段计数、
  blocker 与被项目优先级遮蔽的 DICT/CATA。`data_ready=false` 时模型写保持待处理。
- `initialization.deferred_model_dbnums` 在模型许可关闭时列出等待补算的独立模型任务所属库号。数据已就绪时列表仍可能非空。许可打开后，模型和房间是否就绪以对应状态为准。
- `initialization.room_bootstrap`：算得了房间的进程（`room_membership=true`；2026-10-23 起不再是开关）的 kv-mem 冷启动屏障，状态为
  `idle|initializing|ready|partial|blocked`。只有 `ready` 才允许 `model_ready=true`；
  进度覆盖 MDB 全部可读 DESI，不受 `watch_dbnums` 限制。
- `features.room.status=available` 必须同时满足配置开启、resident ready、启动屏障 ready、
  process store 可用且对应执行器在线；仅数据库连通不能推出 available。
- `room_build`（2026-11-18 补记，Spec 036 / ADR-101）：房间这一面的读数，进程内读数、不套 2 秒预算。六格：`resident`（常驻房间模型的
  状态、代号、统计与进度）、`bootstrap`（同 `initialization.room_bootstrap`）、`parked`（停放给别的库的根级工作项）、
  `alignment_debt`（哪些库欠着整库房间重算；`null` = 这一面不作数，别当成零欠账）、`debt_sweep`（欠账清扫器最近一拍）、
  `reinit`（最近一次「重新初始化房间模型」的回执）。回执的结局与各库的欠账不进顶层 `status`：判断「房间就绪且已对齐」要读
  `resident.status`、`alignment_debt` 与 `reinit`。这里只写 Spec 036 新增或用到的格，其余格的口径见 `handlers.rs` 里拼
  `room_build` 那一段的注释与 `room_resident::resident_health`。
  - `resident.status`：`disabled | loading | ready | degraded | blocked | unsupported`。`degraded` = 装好了、带着已点名的缺口
    （个别库文件缺失、个别面板没有几何），房间照常算；`blocked` = 没建成，没有可用的当前代；`disabled` / `unsupported` = 本进程不算房间
    （刚启动、还没评估到房间时也是 `disabled`）。
  - `resident.progress`：`{phase, started_at, files_done, files_total, panels_done, panels_total, meshes_done, meshes_total,
    meshes_failed, dbnums_done, dbnums_total, edge_recompute_in_flight}`。`phase` 取 `clear`、`source-snapshot`、`panel-generate`、
    `mesh-warm`、`edge-recompute`。2026-11-18 新增：`panels_done` / `panels_total` 两格；阶段名 `clear`（只在重新初始化时出现）与
    `panel-generate`（确有面板要从设计文件生成时才有这一段——重新初始化，或启动首建时有面板没命中缓存；全部命中缓存的启动没有它，
    阶段序列与以前一样；任务开工前对齐的重建只报这两格计数、不换阶段名）。客户端遇到不认识的阶段名应当原样显示。
    每进一个装载阶段计数清零重记，进 `edge-recompute` 时不清；各阶段实际做了多少看回执，不要从做完之后的这一帧倒推。
    `edge_recompute_in_flight = true` = 逐库重算还在跑（此时 `status` 已经是 `ready` / `degraded`）。
  - `resident.funnel`（新增）：房间认定漏斗 `{candidates, keyword_hits, compliant}`——候选房间节点数（各设计库文件收到的分组数之和）
    → 其中名字含关键字的 → 其中房间号合规的。`compliant` 就是在册房间数；0 间房时看这三个数卡在哪一级。
  - `resident.rule`（新增）：现行认定规则 `{room_noun, panel_depth, key_words, name_rule, name_rule_text}`——房间节点的类型、面板离
    房间节点最多几层、关键字清单、房间号要满足的正则（`null` = 这一层级口径不校验房间号）与给人看的一句说明。只读，不能经接口改。
  - `resident.load`（新增）：最近一次装载的账 `{policy, groups_from_cache, groups_rescanned, panels, panels_from_cache,
    panels_regenerated, panels_without_geometry, panels_failed, failed_panels}`。`policy` = `reuse`（启动、任务开工前对齐：缓存命中就用）
    | `regenerate`（重新初始化：缓存一律不读，只认设计文件）。`groups_from_cache + groups_rescanned` = 有文件的设计库数；
    `panels_from_cache + panels_regenerated + panels_without_geometry + panels_failed = panels`（在册面板数）恒成立；
    `failed_panels` 是 `[{dbnum, panel, reason}]`，最多点名 50 块，总数看 `panels_failed`。
    `funnel` / `rule` / `load` 三格在没有装载账时（没有模型，或模型不是从文件装的）都是 `null`，不填 0。
  - `reinit`（新增）：最近一次重新初始化的回执——进行中的、做完的、没做成的都在这一格；库里另存一份
    （`room_build:main.reinit_receipt`），重启后读回。**从没跑过是 `null`**。回执里「没数出来 / 没做到」一律是 `null`，
    数出来是零才写 `0`。完整例子见 §4.7.3。
    - 顶层：`state` = `running | succeeded | failed | interrupted | completed_at_startup`（`succeeded` = 清理、生成、锚点回填、
      每个库的重算、更新记录全部做成；`interrupted` = 做到一半进程没了；`completed_at_startup` = 清理之后没成功收尾的那一次由
      后来的启动补齐做完了）；`stage` = 做到 / 停在哪一步：`clear | source-snapshot | panel-generate | mesh-warm | edge-recompute | done`
      （失败时停在第一处失败的那一步；还在生成的那一次跟着 `resident.progress.phase` 走）；`trigger`（`rooms_rebuild`）；
      `started_at`、`finished_at`、`duration_ms`；`error`（没成的每一处按发生次序连成一句，全成了是 `null`）；
      `persisted`（库里那一份是不是就是这一份；`false` = 没落库，重启后这一次查不到）；`clear_committed`（库内清理那笔事务
      提交了没有——提交之后库里已经没有旧的房间数据）；`cleared_before`（这一次开工时库里就已经是「清过、没补齐」的，
      更早一次留下的账）。
    - `clear`：清理之前各有多少 `{room_relate, room_panel_relate, room_panel_anchor, alignment_rows, cache_files}`——三张表的行数、
      带着房间对齐代号而被清掉代号的库数、盘上房间输入缓存删掉的条目数。
    - `generate`：新模型是怎么装出来的 `{libraries_declared, libraries_scanned, libraries_missing, rooms, anchors, generation,
      duration_ms}`，外加与 `resident` 同一份的 `funnel`、`rule`，以及摊平在这一段里的装载计数（`policy`、`groups_*`、`panels*`、
      `failed_panels`，键名与 `resident.load` 相同）。`anchors` = 面板锚点回填 `{rooms, panels, error}`，还没做到是 `null`。
    - `recompute`：逐库重算 `{sources, libraries_with_models, libraries_with_models_recomputed, targets, succeeded, failed,
      relations, libraries, record_written, duration_ms}`。`sources` = 库内三路清单来源各读到没有
      `{registered, model_rows, previous_record}`（`null` = 还没读，`"ok"` = 读到了，其余 = 读不出来的原因）；
      `libraries_with_models` 与 `libraries_with_models_recomputed` 相等 = 有模型的库全部重算到了；`libraries` 逐库全列，每行
      `{dbnum, stamped, detail, has_model_rows, roots, covered, relations, elapsed_ms}`（与 §4.4 `room_rebuild` 任务行的 `result`
      同一份）；`relations` 是写入数的累加，生成根有嵌套时大于实际行数；`record_written` = 房间更新记录写没写进库。
    - `rows_after`：收尾时库里三张房间表的实际行数 `{room_relate, room_panel_relate, room_panel_anchor}`；库内清理没提交的那一次
      不数，是 `null`。核对「库里现在有多少」看这一组。
    - `startup`：启动补齐最近一次做的情况 `{at, action, duration_ms, error}`，没轮到过是 `null`。`action` = `recompute`
      （按五路并集逐库重算）| `finish-only`（逐库重算其实已经做完，只补回执的收尾，一个库都不重算）| `recompute-fallback`
      （库内来源读不出来，只按启动原有的清单重算；不算补齐，下一次启动再补）。
    - 欠不欠补齐：`state` 是 `interrupted` 或 `failed`，并且 `clear_committed` 或 `cleared_before` 为真。欠着的时候房间数据是缺的，
      不能当成「已就绪且已对齐」，哪怕 `resident.status = ready`。
- `initialization.blockers` / `initialization.blocked_by`：同一批阻断的两副面孔。
  前者是渲染好的 `"<phase>: <message>"` 字符串数组，形状与结构化之前一字不差；
  后者是结构化那份，每条形如
  `{ "phase": "meta", "dbnum": 8191, "project": "JEU", "task_id": "db-…",
  "reason_ref": "db-…", "message": "读取增量数据失败: …" }`。
  `dbnum` 为 `null` 表示这条阻断本来就指不出某一个库（目录清单不可读、整轮重扫
  失败），消费者不得替它挑一个。`reason_ref` 非空时，该 task 的全文原因可经
  `GET /api/v1/batch-failures?dbnum=<dbnum>`（§4.8.2）从磁盘取回（重启后仍在）；为 `null`
  表示这条阻断没有对应的落盘失败记录，`message` 就是全部原因。
- `static_assets`：当前是否找到可服务的前端资源目录。`false` 只表示 UI 静态资源不可用，
  不降低 REST/WS 与增量 worker 的健康状态。
- `model_update_pending` 整格已退役，不再出现；根级失败留在所属任务的 `result` 与失败账本，
  库级追平看两枚水位。`blocking_conditions` 不再从模型 pending/drain 拼装。
- `geom_errors`：数据库 `geom_error` 的当前错误摘要。除 `bool_pos` / `bool_neg` 布尔降级外，
  `primitive` 表示基本体缺失/非法 BREP 或 NaN 变换；记录以 `(kind, target)` 唯一，
  `noun` 保存元素类型，`last_error` 保存包含尺寸的原始失败，成功生成后按类别自动销账。
- `degraded_sections` 表示 health 子查询失败或超过统一 2 秒预算；另有一项 `sul_db_link`（2026-11-20，Spec 043）：
  常驻探活已判断库连接断了（见下面的 `sul_db.link`）。
- `ref0_affiliation_conflicts`：locator 构建时发现的冲突 Ref0 数量；非零时只阻断命中这些
  Ref0 的工作，不代表整个项目停止服务。
- `sul_db.endpoint`（2026-08-12 新增）：本服务连接的 SurrealDB 端点（配置的
  `v_ip:v_port` 原样字符串）。`aios_db.full_init` 的跨部署互踩探测靠它区分
  「同名工程、不同库」的隔离沙箱与真共享一个库的部署——老版本服务端没有该键时，
  探测端退回只按 `project` 保守判。`sul_db` 其余五键（connected / ping_ms /
  disconnects_total / last_disconnect_at / last_disconnect_error）语义不变。
- `sul_db.link`（2026-11-20，Spec 043，ADR-104）：后端常驻探活对库连接的判断，写入 lane 与派发门认的也是这一份。
  `{ state, since, misses, last_ok_at, settled, probe_ms }`。每 5 秒发一次 `RETURN 1;`、4 秒为限，连续 3 次没回判断开，
  一次回来判恢复。只在进程里，重启从 `unknown` 起。
    - `state`：`unknown`（刚起、还没探到）| `up` | `down`。库在进程里（mem 形态）恒为 `up`。
    - `since`：进入这个状态的时刻。`down` 是这一串没回的第一次，`up` 是第一次探到或恢复的那一次；`unknown` 为 `null`。
    - `misses`：连续没回的次数，回来一次清零；没到 3 次时状态不变。
    - `last_ok_at`：最近一次探活回来的时刻，从没回来过为 `null`。
    - `settled`：连着、且离最近一次「断开 → 恢复」已过 180 秒；进程起来第一次探到就是 `true`，`down` /
      `unknown` 恒为 `false`。派发门等的就是它：没落定一条不出队。
    - `probe_ms`（T004 加）：常驻探活自己的耗时，只给人看、不进判定。`{ count, p50, p99, max, last, missed }`：
      前五样取最近回了的至多 720 次（约一小时），毫秒、一位小数，一次都没回过时 `count` 为 0、其余为 `null`；
      `missed` 是进程起来以来没回的次数。库在进程里（mem 形态）不探活，`count`、`missed` 恒为 0。
- 顶层 `status`（2026-11-20，Spec 043 FR-030）：库连接断了一律 `degraded`——这一次现场探活没回
  （`sul_db.connected=false`；2 秒为限，比常驻探活的短），或常驻探活已判断开（`sul_db.link.state=down`，
  记 `sul_db_link`）。还没探到、恢复后还没落定都不降级。此前现场探活没回时顶层跟着 `core` 走，读面就绪就报 `ok`；
  改口径时核过，plant3d-web、plant-ui 都不读顶层。

### 4.2 `POST /api/v1/update/preview` — 手动更新预览
- 映射：`AiosDBManager::preview_manual_update(project)`（只读，可能刷新扫描观察字段，故用 POST）。
- 请求：`{ "project": "HD" }`（缺省取当前 `db_option` 项目）。
- 响应 200：`ManualUpdatePreview` 原样序列化：

```json
{
  "project": "HD",
  "dbnums": [{
    "dbnum": 7997, "db_type": "DESI", "file_name": "des000.db",
    "file_path": "...", "applied_sesno": 80, "file_latest_sesno": 82,
    "applied_sesno_time": "2026-07-30T18:24:07+00:00",
    "file_latest_sesno_time": "2026-08-07T14:10:33+00:00",
    "sessions": [], "net_added": 3, "net_modified": 5, "net_deleted": 1,
    "model_affecting": 6, "units": [], "zones": [],
    "sites": [{
      "site_refno": "24381/2", "name": "/1WCC-PIPE",
      "added": 2, "modified": 3, "deleted": 1, "moved_in": 0, "moved_out": 0,
      "model_affecting": 5, "units": []
    }],
    "anomaly": null, "blocked": false
  }],
  "shadowed": [{
    "project": "ZDJ", "dbnum": 7001, "file_path": "...",
    "selected_project": "AvevaCatalogue"
  }],
  "warnings": [],
  "up_to_date": false
}
```

> **已退役格 `pending_model_retries`（ADR-072 D5）**：pending 表整表退役，预览回执不再带这一格；`src/` 里只剩读透形态那一支为兼容恒回
> `[]`（`src/web_service/handlers.rs:2016-2030`），新客户端不要读它。原元素形状
> `{action, target_refno, dbnum, revision, noun, source_dbnum, source_end_sesno, attempts, last_error}` 仅供追溯。

`version` 是发布线；`build_id` 定位该发布线内的一次具体构建。生成二进制 patch 时
同时记录 `build_id` 与 EXE SHA-256，真正的准入判据是后者。`e3d_model_build_id`（2026-10-27，GitHub #73）是
编进这次构建的 e3d-model vendor 身份（`<crate 版本>@g<提交号>`，工作树脏 / 没有 git 时补源码哈希；
`unknown` = 构建时找不到 vendor 目录），部署后核「换了哪一版 vendor」看它；它也是模型回执里生成器指纹的
`e3d-model:` 段。`/health.generator_reconcile`（同日）是运行期生成器身份核对的最近一次回执（`/update/execute`
触发；启动那一次在 `initialization.startup.reconcile.generator_stale_dbnums`）：`stale` 是库级生成器落款
（`dbnum_watermark.model_generator`）与本进程不一致的库，`enqueued` 是已排整库重排（`ModelOnly` 起点 0）的那几个；
开关 `model_rebuild_on_generator_change`（默认开）关着时只点名。`null` = 本进程还没跑过。
- 错误：500（项目目录不存在等）。`sync_live=true` 时同样可用（ADR-011 §12 合流：
  预览与数据批次并发时「待应用」可能偏大——正在被应用的会话也会算进去，界面按
  队列快照里的运行中批次数标注「N 个库正在应用，数字可能偏大」。
- ADR-020（2026-08-07）新增三个字段，全部 `serde(default)` 向后兼容：
  `sites[]`（净变化按最近 SITE 祖先分桶，`ZoneSummary` 同款做法；空 `site_refno` =
  「SITE 归属未知」桶；S2-G 预览树的顶层语言）；`applied_sesno_time` /
  `file_latest_sesno_time`（**那个会话在 E3D 里被写入的时刻**，RFC3339，同一把尺子，
  相减 = 文件里没被吸收的时间跨度；从未应用 / 会话页读不到 → `null`）。
  预览请求**不变**：预览永远全范围扫描，勾选是 execute 的事。
- ADR-031（2026-08-18）统一净窗口口径：`sessions[]` 来自本次冻结范围内的会话页
  清单，按 sesno 升序去重，不能从净操作 key 反推（所以空保存/自我抵消会话仍可见）；
  `warnings[0]` 固定自报“ADR-031 单一口径”的净窗口，并携带终稿不可解析、不可读
  子页与层级异常等全部容忍计数。索引根页不可读或 last-touch 缺失则该 dbnum 预览
  失败，不伪造空窗口。

### 4.3 `POST /api/v1/update/execute` — 扫描 + 入队（ADR-011 合流后）
- 房间加载期间返回 `409 room_init_loading` 和 `Retry-After: 2`，调用方可等待后限时重试。入口和合并后的扫描启动前都会检查，后者可能已计入扫描轮数。该响应不代表受理。`room_init_blocked` 和 `room_init_degraded` 不应自动重试。
- 每个服务实例按 `dbnums` 去重排序后的集合、监听范围、调试范围及 `allow_degraded_rooms` 合并请求。省略 `dbnums` 与显式空数组分开处理。项目、MDB 和命名空间在合并前校验。
- 每个范围最多同时有一轮扫描和一轮待复扫。扫描已开始时到达的请求等待下一轮，以覆盖请求前的保存。同轮客户端收到相同回执，不能把多份回执里的 `enqueued` 数量相加。断开连接不取消已受理的工作。
- 同一范围首次请求立即启动。重复请求按上次启动时间合并，扫描的最小启动间隔为 400 毫秒。目录和生成器核对分别串行合并，扫描完成后不再增加等待间隔。后来请求不延后截止时间。若上一轮已超过间隔，待处理的下一轮可立即启动。没有请求时不补跑，读透刷新不加间隔。每组最多记住 8 个已空闲范围的下次启动时间，淘汰后可立即启动。不会沿用上次扫描的结果。
- 最多同时处理 8 个不同范围。满载时同范围仍可合并，新范围收到 `503 update_scans_busy` 和 `Retry-After: 2`。扫描异常中断也返回该错误，重试前可查队列及任务号。
- `202` 表示已受理。摄入模式的目录核对与生成器核对、读透模式的模型和缓存刷新分别合并并在后台执行。`GET /health` 与 `GET /queue` 的 `update_work` 均给出 `scans`、`catalogue`、`generator` 和 `read_through` 四组计数。`active_scopes` 为占用的范围数，`pending_rounds` 为待启动轮数，`oldest_ms` 为最长活动轮年龄。`started`、`completed`、`merged`、`rejected`、`failed` 为进程内累计值，`failed` 统计异常退出。业务核对结果另见 `catalogue_reconcile` 和 `generator_reconcile`。
- 普通人工更新分组读取文件，按页核对已选库。候选唯一、文件身份与大小和修改时间一致、正的文件水位与显式应用水位相等，且有实际数据或同水位的空基线凭据时，未运行的库可跳过重复观察写入。此时不刷新 `scanned_at`、`updated_at` 或 `state_revision`。核验出错、资料不全或检测到变化时仍逐库裁决。重新解析和节点触发沿用各自的完整流程。
- 空扫描及局部扫描保留当前轮次，已追平的库只放行模型重试，保留在跑批次的失败记录。人工数据重试必须实际排上后继，才解除该库的失败阻断。

- 映射：`AiosDBManager::enqueue_manual_update(project, mdb, dbnums)`；执行由进程内唯一的数据批次
  派发器从队列取走并派给 worker（`batch_worker`，至多 `data_batch_workers` 个在飞、默认 1
  ——ADR-011 2026-08-09 修订；与 `async_watch` 自动发现共用同一条队列与冻结语义）。
- 请求：`{ "project": "HD" }`；可选 `"dbnums": [7997, 8000]`（ADR-020：**范围内的
  子集选择**，S2-G 勾选折算出的库号名单）。缺省（不带字段）= 全范围，行为不变。
- 响应 202（入队回执，rollout 第八节第 7 条）：

```json
{
  "project": "HD",
  "scanned": 3,
  "enqueued": [{ "task_id": "db-20260727-210301-7f3a", "dbnum": 7997, "db_type": "DESI",
                  "phase": "design", "epoch_id": 7,
                  "intent": "apply_window", "position": 1,
                  "start_sesno": 85, "end_sesno": 92 }],
  "merged": [],
  "already_covered": [],
  "blocked": [{ "dbnum": 8004, "reason": "库类型变更（登记 DESI → 现场 SYST），已阻断" }],
  "shadowed": [],
  "up_to_date": 2,
  "model_retry_released": [],
  "unselected": [],
  "warnings": ["dbnum=8003: 检测到文件回退（file_latest_sesno=812 < applied_sesno=1005），已按整库重建入队：worker 执行时将清空该库数据并按首次导入重新解析当前文件"]
}
```

- 语义：手动触发**不插队**（ADR-011 §6）——对已在队里的库只是并入会话（`merged`），
  可以立即核对文件，无需等下一次自动发现。阻断与排除的库不入队（`blocked`）。
  `sync_live=true` 时同样可用（422 已退役）。
- 库连接没落定时（2026-11-20，Spec 043 FR-022）：入队照旧，但派发门关着（§4.8「派发门」），这次排上的行不会
  马上出队。回执 `warnings` 里多一句在等什么：「库连接已断（自 HH:MM:SS），恢复后开工」/「库连接刚恢复，
  HH:MM:SS 落定后开工」/「库连接还没探到，连上后开工」，与节点确认回执那句同一个来源。这次一行都没排上
  （`enqueued`、`merged`、`already_covered` 都空）时不说。
- **人工执行是通用的「再试一次」（2026-11-12，用户定）**：数据已是最新的库（算在 `up_to_date` 里）若模型侧欠着重试——
  停在失败账上（§4.8.1，多半是 `model_only` / `whole_library_retry_limit`）、整库重排的次数在数、或有失败的根还在退避期——
  该库没有在跑批次且没有数据失败账时，本次执行清除以上模型重试限制，并当场按稳态补偿的同一判据把它的模型补算重新排队，不等下一拍周期对账（默认 300 s）。
  清的只是**重试资格**：不碰数据、不碰模型，已放弃（判死）的根不动，没被勾选的库（`unselected`）不清。
  此前「已是最新」在清账之前就早退，模型侧停下来的库人工执行解不开，只能整库重排、保存新会话或重启。
  - 回执 `model_retry_released[]` 逐库列出清了什么：`{ dbnum, cause, streak, parked, whole_library_failed_runs, backoff_cleared_roots }`
    ——`cause` 是清掉的失败账的原因（`model_only` / `whole_library_retry_limit`；`null` = 这个库没停，清的只是次数或退避），
    `streak` / `parked` 是清账前 `/health.batch_failures.<dbnum>` 的那两格，`whole_library_failed_runs` 是清账前
    `/health.whole_library_retries.<dbnum>.failed_runs`，`backoff_cleared_roots` 是清掉退避、这就可以重算的失败根数（连败数不动：
    再败，退避接着上一档翻倍，同错连败照样数到判死线）。没有这种库时为 `[]`，行为与此前完全一致。
  - `warnings` 里每个放行的库一句，说清模型补算排上了没有：「模型补算已重新排队（task …：会话 M → N）」（模型水位从没盖过的库是
    「整库重排到会话 N」），或「这次没有另排模型补算：<原因>」——模型水位已追平、队列里已经有这个库的任务（最常见：它的任务
    正在排 / 在跑）、不在监听范围内、不在当前 MDB 的 DESI 成员里、取不到文件最新会话等；没另排时同一句里指到
    `/api/v1/tasks` 与 `/api/v1/health`，并点名「要从头重算全库」的那条路 `POST /api/v1/dbnums/{dbnum}/model/rebuild`。
  - 清的不是病因：原因没修好，它会照原样再停一次。整库重排到上限的库清账后次数从头数，即至多再自动重排
    `model_whole_library_retry_limit` 次（缺省 3）。
  ```json
  "model_retry_released": [{ "dbnum": 7997, "cause": "whole_library_retry_limit", "streak": 1, "parked": true,
                             "whole_library_failed_runs": 3, "backoff_cleared_roots": 4 }],
  "warnings": ["dbnum=7997: 数据已是最新；人工执行是显式重试，已清：失败账（原因 whole_library_retry_limit，同右端连败 1 次，自动重跑已停）、整库重排连败 3 次的计数、4 根失败根的退避。模型补算已重新排队（task db-20261112-101500-000041：模型水位从没盖过，整库重排到会话 1139）。清的是重试资格不是病因——原因没修好，它会照原样再停一次"]
  ```
- 回退默认整库重建（ADR-021，2026-08-13，取代 2026-08-12 的 watermark_realign 档位）：
  判定为**回退**的库不进 `blocked`——按首次导入形状（窗口 `1..file_latest`）入队并经
  `warnings` 报告（样例见上）。入队本身**不删任何数据**；worker 出队后在冻结点复核，
  仍判回退才整库清空（`wipe_dbnum_for_reinit`）并按首次导入重新解析，清库失败该批次
  终态 `failed`（水位未动，下一轮幂等重放）。`type_changed` / `duplicate` / `missing` /
  归属不符照旧 `blocked`，形状与措辞不变。
- `enqueued` / `merged` / `already_covered` 的每一行都带只读 `intent`：普通窗口为
  `"apply_window"`，已裁决回退重建为 `"reinitialize"`。它只描述调度意图，不是新状态；
  旧客户端忽略新增字段即可。`reinitialize` 在合并时占优，运行中同库则排一条后继行。
- `dbnums` 子集语义（ADR-020）：每个请求的 dbnum 先过 `UpdateScope::admits`，不在当前
  MDB 声明名单里的**直接拒**（回执 `warnings`，不给绕过 ADR-0013 统一范围门的第二条路）；
  未勾选的常规库不扫描、不入队、水位不动（回执 `unselected`），预览之后新产生的会话不会
  被偷偷并入；SYS meta（SYST/DICT/GLB/GLOB）不是勾选对象，永远随批（S2-H「会一并处理」段）。
  202 回执、排队中合并、运行中冻结全部照旧——过滤只决定谁入队。
- 每个数据批次是一条 `kind = "data_batch"` 的任务：`queued -> running -> succeeded|partial|failed`；
  进度经 WebSocket 推送（第 5 节），终态 result 为 `{ project, status, batch: DataBatchResult,
  units: [ModelUnitResult], warnings, model_verdict?, model_caught_up_at?, remainder_task_id? }`（一行任务一个批次，
  「一次运行」的复数形态随 ADR-011 退役）。双水位字段在任务收尾那一笔之后读取（ADR-072 D4
  之前是「模型与文件轮次发布之后」——文件轮次退役了）；`model_caught_up_at` 只在
  `model_verdict = in_sync` 时出现，取自水位行的 `model_settled_at`。回执里文件轮次 /
  pending / drain / publish 那一族格随 ADR-072 一并消失，逐条见 §4.7.1。
- 被冻结任务吸收的排队行以 `result.status = absorbed_by_running` 结束。沿 `result.absorbed_by_task_id` 查询执行结果。预算拆窗时，`detail.frozen_target_sesno` 保留冻结时的目标，已应用的 `end_sesno` 和 `result.batch.end_sesno` 记录本段实际提交的右端。沿 `result.remainder_task_id` 跟踪余量，承接失败会出现在承接任务上。未确认余量受理时当前任务返回部分成功或失败并附告警。

- **已退役（ADR-072 D5）**：pending 表退役后不再创建 `model_drain` 新行，常量仅供兼容既有事件 / 测试（`src/data_interface/task_registry.rs:20-21`）；
  模型随数据任务同步生成（§4.7.1）。以下原描述仅供追溯——模型持久工作由正式消费者 `kind = "model_drain"`（已退役）分页认领（每页至多 16 根）。状态为
  `running -> succeeded|partial|failed|yielded`；`yielded` 表示初始化门或数据优先级要求让位，
  是本次进程内任务的终态，但未执行的 durable pending 行、revision 与 attempts 均保持原值。
  `detail` 带 `epoch_id` 和 `roots[] { dbnum, source_end_sesno, target_refno, action, revision }`，
  `result` 带完成、失败、未执行数量及让位原因。重启恢复只认 `model_update_pending`，不恢复
  瞬态 task 行。

### 4.4 `GET /api/v1/tasks` 与 `GET /api/v1/tasks/{id}`
- 列表支持 `?state=running&kind=data_batch&limit=50`（`limit` 夹到 160）。注册表本身仍是进程内的 UI 视图
  （durable 状态以应用 / 模型水位为准），但 **2026-10-24 起终态行落盘**：收口那一刻按行的同一形状追加到
  `logs/task-history-YYYY-MM-DD.jsonl`（除已退役的 `model_drain`，ADR-072 D5），进程内归档首次访问时从最近 30 天预热（上限 5000 条），
  所以重启后这个列表照样列得出重启前收口的批次。一页 = 注册表里的（含未收口的）⊕ 归档里注册表已经没有的，
  按 `created_at` 倒序截 `limit`；还在进程里的行以注册表为准。
- 翻页：`?before=<RFC3339>`（入队时刻上界，不含）——把上一页最老那条的 `created_at` 传回来就是下一页。响应
  `{ "tasks": [...], "has_more": bool }`；`has_more = true` 表示还有更早的。`GET /tasks/{id}` 在注册表里找不到时同样翻归档，
  列表里列得出的行详情也答得出；两边都没有才 404。
- 补排链（增量记录页）：没收口的失败数据批次（`state = failed` 且 `result.batch.status != "applied"`，水位没推进）
  在同库下一条数据批次排进来 / 扩窗到盖住它的 `end_sesno` 时，两行互指：失败行 `"superseded_by": "<task_id>"`，后继行
  `"supersedes": ["<task_id>", ...]`。只在服务端自己排出后继时写，不按时间猜；一条失败批次只被认领一次；
  `partial`（数据已应用、单元失败）不进链。两格缺席不序列化，老客户端不认也不坏。
  失败行可能先于后继入队落盘。重启或注册表淘汰后，列表和详情会用归档内同项目、同库后继行的
  `supersedes` 补回缺失的 `superseded_by`，即使后继不在当前页。后继尚未归档或已超出归档范围时，无法据此补回。
- 单元的房间前后（2026-10-24）：`result.units[]` 每条可带 `rooms_before` / `rooms_after`，形状
  `[{"room_num":"R113","panel_refno":"24381_1204","members":2}]`——这根（根 + 子树全部构件）开工前 / **durable ACK + 房间重算之后**按
  房间 × 面板有几个构件被判在里面（读 `room_relate` 边，开工前那一份在落库事务删边之前拍；「后」那一份在任务等到 durable ACK、
  房间重算跑完之后、收尾那一笔之前拍：`await_units_durable` → `run_room_recompute` → `snapshot_rooms_after` → `commit_task_end_on`，
  `src/data_interface/batch_worker.rs:1657` / `:1691` / `:1732` / `:1742`，先后顺序有源码钉 `:7188-7194`；`run_unit_worklist`
  收尾那一刻库上还是旧边、只许拍「前」，`:7159`）。两格同生共死：
  缺席 = 没拍（读透形态 / 本进程算不了房间 / 一批超过 64 根（初始化、整库重建）/ 读失败）；`[]` = 拍了、不属于任何房间。
- 单元的几何前后（2026-10-24）：`result.units[]` 每条可带 `geometry_before` / `geometry_after`（形状
  `{"records": 9, "aabb": [min_x, min_y, min_z, max_x, max_y, max_z]}`：这根名下模型行数与全部行的并集世界包围盒，一行都没有就没有 `aabb`）
  与 `geometry_diff`（`{"moved": 1, "added": 0, "removed": 0, "sample": ["24384_23262"]}`：前后按构件 refno 对，位置或盒任一分量
  差过 0.5 mm 算「动了」，`sample` 至多 8 个——先动的、再多的、再少的，各按 refno 排；三数全零时 `sample` 缺席。一个构件名下
  有几条行时——隐式管身挂在支管的 refno 下，一根支管几段就几条——逐条配对：条数变了、或有一条在另一边配不上，才算这个构件
  动了，样本里是支管自己；条与条读回来的先后不算（GitHub #75：库上冷读按槽位排、投影按记录 id 排，同一组管身两条读路给的顺序
  不同。此前取「并集盒 + 读到的第一条的平移」，「前」读库、「后」读投影的那一批里没动的支管会被数成 `moved=1`，
  不是第一条的那段在并集盒里面变了又数不出来））。读法与
  `/model/records` 同一条（进程投影里有回执以它为准，没有再读库）：「前」= 开工那一刻进程对外答的样子、「后」= 收尾那一刻；
  冷重启后第一批的「前」是库上的行。回执不带逐条记录。三格同生共死：缺席 = 没拍（读透形态 / 一批超过 64 根 / 这根读失败）；
  `records = 0` = 拍了、这根一条模型行都没有。
- 元素级变化清单（2026-10-24）：数据批次行可带 `changes_total`（账本上的不同元素数，数据窗口落地那一刻写）；清单本身走
  §4.4.1，不内联进列表。缺席 = 没有清单（非数据批次 / 非 DESI / 崩溃回放的窗口 / 老版本收口的），客户端不画入口。
- `kind = "room_rebuild"`：整库房间重算（`recompute_dbnum_room_edges_now`：启动对齐 / 完整房间初始化 / `POST /rooms/rebuild`
  逐库那一轮）每库一行：`running -> succeeded | failed`（按「盖上对齐代号没有」定），`dbnum` 在，
  `detail = {"scope": "dbnum_full", "trigger": "startup_alignment" | "startup_full_init" | "rooms_rebuild"}`，
  `result = {"status", "stamped", "trigger", "detail", "dbnum", "has_model_rows", "roots", "covered", "relations", "elapsed_ms"}`
  （`detail` 是与 stderr 同文的那一句：「整库重算完成并盖章：根 N、成员边 M」
  或失败原因）。它不是退役的 `room_recalc`（§4.7.2）。
  后六格是 2026-11-18 加的（Spec 036），不论哪种触发都带，与重新初始化回执里逐库那一行是同一份
  （§4.1 `room_build.reinit.recompute.libraries[]`）：`has_model_rows` = 这个库有没有模型行（进程内投影，或库里的
  `inst_relate` / `tubi_relate`），`null` = 没走到那一步或查不出来，是「不知道」不是「没有」；`roots` = 这一轮要覆盖的生成根数，
  `covered` = 实际覆盖到的根数；`relations` = 这一轮**写入**的成员关系数（生成根有嵌套时同一条边会写不止一次，所以它可以大于
  库里实际的行数，实际行数看回执的 `rows_after`）；`elapsed_ms` = 这个库这一轮的用时。这一行是在该库算完的那一刻才登记并随即
  收口的，实际上看不到停在 `running` 的 `room_rebuild` 行；用时看 `result.elapsed_ms`，不要拿行上的起止时间算。
- 详情响应：

```json
{
  "task_id": "db-20260729-100301-7f3a", "kind": "data_batch",
  "state": "succeeded", "project": "HD",
  "dbnum": 7997, "start_sesno": 85, "end_sesno": 92,
  "created_at": "2026-07-29T10:03:01+08:00", "finished_at": "2026-07-29T10:04:12+08:00",
  "events_seen": 42,
  "result": {
    "status": "success", "batch": {}, "units": [], "warnings": [],
    "model_verdict": "in_sync", "model_caught_up_at": "2026-09-05T17:01:43Z"
  }
}
```

- `kind = "dbnum_model_ensure"`：memory-routed 库的整库即时任务，
  `running -> succeeded|partial|failed`。`total_units` 是任务创建前从同一冻结源枚举出的固定根数，
  `units_done` 是其中已有完整根 ACK 的数量；读透且房间开启时，ACK 必须同时匹配冻结源会话与
  resident generation。`detail` 带 `purpose`（`on_demand|startup_room_bootstrap|forced_rebuild`）、
  数量、冻结源摘要和失败数，
  不把完整根数组塞进每次任务 JSON；完整集合由 §4.5.1C 按 `task_id` 查询。
- 这类任务与投影一样只活在进程内。终态根快照短期、有界保留，服务重启后旧 task id 与快照
  同时返回 404。
- 入库进度（2026-11-19，Spec 041 FR-060 – FR-065，ADR-103 决策 5）：整库解析保存的数据批次（初始化 / 首次导入 / 整库重建，
  不论是节点带出的还是按库执行带出的）在跑时多两组数，每秒从写者那边抄一次、收尾时再抄最后一次：
    - `data_progress = {"done": 61234, "total": 80210, "unit": "elements"}`：数据段**已写进库**的元素数 / 设计文件索引里
      要写的元素总数。数的是写成的，不是解析出来、还在队里等的。`total = null` = 索引还没读完，只报已写多少。
      一次初始化里只有叶子文件那一条基线流计数；父层补缺那一趟不计，那一段只有步骤名。
    - `units_done` / `total_units` / `units_failed`：模型段完成的根数（成 + 败）/ 总根数 / 其中失败的。`units_failed`
      是新格子；前两格沿用原来的。模型段开工前三格都不出现。
    - `dependency_write_progress = {"done": 7, "total": 68, "unit": "transactions"}`（2026-11-20，Spec 043 FR-041）：目录依赖一段
      （`current_stage = dependency_closure`）已写成的事务笔数 / 渲完时定下的总笔数。总数定下之前整格不写，一笔都不用写时
      也不写；不算进 `data_progress`；父层补缺那一趟不计。
  数只增不减，总数只在头一次出现时写，分子封顶在分母；失败时停在那一刻的数，收尾时模型段三格按逐根回执清单对齐。
  只报数量，百分比由客户端算。`data_progress` 与 `units_failed` 只有这一路写；增量窗口与别的 kind 的 `units_done` /
  `total_units` 照旧。缺席的格子不序列化（老后端也是这样），客户端只写步骤名（`current_stage`）与已用时间。
  `GET /api/v1/queue` 的行按任务号并上同样的格子（§4.8）。

### 4.4.1 `GET /api/v1/tasks/{id}/changes` — 一批的元素级变化清单（2026-10-24）

- 来源是窗口规划器那份 e3d-model L3 账本（`UpdatePlan::ledger`）：一个元素一条，按 refno 升序；不含内容没变的「虚候选」
  （索引说重写过、逐字节比一个字没动的）。只有数据窗口**落地了**的批次有；崩溃回放（不重新规划）、非 DESI 窗口没有。
- `?cursor=&limit=`（`limit` 夹 1..=1000，缺省 200）。任务不存在 404；任务在、清单没有也 404，文案分开。
- 落盘：`logs/task-changes-YYYY-MM-DD.jsonl` 一任务一行（与 `task-history-*` 同目录同形制），进程内只缓存最近 64 个任务；重启后按任务
  `created_at` 那一天（及次日）的文件找，所以 `/tasks` 里翻得到的历史批次清单也答得出。清单封顶 5000 条，超出 `truncated = true`，
  `total` 仍是全数。
- 响应：

```json
{
  "task_id": "db-20261024-122006-000001", "dbnum": 8000, "start_sesno": 684, "end_sesno": 685,
  "total": 3, "truncated": false, "next_cursor": null,
  "items": [
    {"refno": "24384/23262", "noun": "FTUB", "op": "modified", "attrs": ["POS", "SPAMAP"],
     "root_refno": "24384/23257", "disposition": "rolled_up",
     "details": ["属性修改: POS / SPAMAP 变了"], "placement_only": true},
    {"refno": "24384/23257", "noun": "BRAN", "op": "modified", "attrs": ["CACHID"],
     "root_refno": "24384/23257", "disposition": "no_model", "no_model_reason": "cache_stamp",
     "details": ["属性修改: CACHID 变了"]}
  ]
}
```

- `op`：`added | deleted | type_changed | reparented | members_changed | modified | opaque | unresolved`（账本 `ChangeKind` 的对应；一个元素
  几条账时取最「重」的那条，按这个次序，其余留在 `details`）。`attrs`：值变了的属性名（只有改过属性的条目有）。
  `root_refno`：折进的生成根——自身或 T 端属主链上第一个进 `regen` 的；删除 / 改挂 / 换类型的再沿 S 端链找进 `delete` / `regen` 的旧根；
  折不到（去向 `no_model`、根没进计划、链读不动、一窗超过 512 条要读 S 端链的）就缺席，不猜。
  `disposition`：`rolled_up | no_model | unresolved`（账本去向原词）；`no_model_reason`：`metadata_only | unread_attribute | cache_stamp`，
  只有元数据门判过的才有（门关着 / 落在没有模型归属的元素上的 `no_model` 缺席）。`placement_only`：这一窗只动了 `POS` / `ORI`。
  缺席的格一律不序列化。

### 4.5 `POST /api/v1/model/generate`（旧名 `/api/v1/model/ensure`）— 按需生成节点范围的模型（同步）

> 2026-10-09 ADR-086 D4 改名：请求体、回执、`force` 语义一字不变，只是名字说的事从「确保有」改成「生成」。
> `/api/v1/model/ensure` 作为别名指向同一 handler、每次命中打一行 `deprecated`，保留一个版本后删除。下文凡写
> `/model/ensure` 处均同时适用于 `/model/generate`。
- HTTP 层从 e3d-io direct tree 枚举请求子树的生成根，再交给同一模型执行层。
- 每根所属库先经 `model_read_route::route_for(dbnum)`；读源与发布目标分开判：
  ingest 中尚未完成的 durable 库使用 `ProjectionOnly`（就绪只看进程内投影，不走同步的逐根发布事务），
  read-through 的 spawned/embedded kv-mem 使用 `ProcessStore{durable:false}`，会把模型行与可选房间边逐根同事务
  写入本进程 store（逐根回执不落库，记进进程内的生成根账本，ADR-079）。
- **基线没落的库，按需生成的结果也会写进库**（2026-11-11 用户定；此前这里写的是「只留投影」，与现在的代码对不上）：
  持久层是外部那台库（`store_mode = rocksdb`）时，`ProjectionOnly` 只管「就绪以投影为准」，每个发布的根照样登记进
  写后台、随后整根一笔落库（模型行，算得了房间的进程里连同房间边）；不盖水位、不等初始化，读者也不读它们
  （基线没落的库不回读库，§4.12）。代价与去处：
  - 初始化入口先把这个库的模型面清掉再建（`pe` 圈不到的行按残留行自己的 id 圈 Ref0、按位解码核对归属；清的时候
    又落进来的再清一遍，最多三遍）——初始化直写是 `INSERT IGNORE`，不清旧行会赢。先清后建不丢东西：初始化把每一根
    都重新生成，其间投影照常供数；
  - 两条清理接口认得它们：§4.5.1D 的整库模型清理在这种库上连它们一并清（`database = "residue"`），
    `DELETE /dbnums/{dbnum}/data` 在 `pe` 删光之后补一刀（`model_residue_rows`）；§4.5.1 的子树清理与 `force=true`
    的先删在内存路由下仍只清投影，库上那几根留到重生成时被整根先删后插换掉；
  - 回执里的 `durable = false` 说的是读者不能指望重启后还读得到，不是库里没有行。
- 请求：`{ "refno": "24381/100677" }`，可选 `"force": true`。
- 响应 200：`OnDemandModelResult` 原样，含 `generation_root`、`model_instance_count`（画得出来的实例数）与 `generated_instance_count`（生成写出的实例数，含画不出来的）。`status` 三种：
  - `AlreadyAvailable` — 已经有画得出来的实例，没跑生成；
  - `Generated` — 这次跑了生成，拿到了画得出来的实例；
  - `NoRenderableGeometry` — 这次跑了生成，但没有一条画得出来（`model_available` 为 false）。两种形态都归这里：写出了实例却全都画不出来，以及**一条都没写出**（无子件的 BRAN、纯作层级用的 STRU，`generated_instance_count` 为 0）。这是数据的终局不是失败，所以走 200 而不是 5xx：底下的几何不修好，重发只会把同样的生成再跑一遍。
- 逐根的生成会话（2026-11-10，ADR-099）：回执多一格 `generation_root_sesnos`，与 `generation_roots` **逐项对应、等长**——
  这一根在本进程投影里的回执是按哪个会话生成的（`RootReceipt.source_sesno`）；这一根此刻没有回执（生成失败、
  或刚被别的请求清掉）记 `null`。命中缓存没重新生成的根给的是它原来的生成会话。前端拿它记「装的时候是哪一版」，
  与 §4.5.3 的 `generated_at` 同一个来源。分组回执（见下）不带这一格。
- 两档等待，**分开读**（都不回 `202`）：
  - **逐根飞行等待 110 秒**（`src/data_interface/on_demand_model.rs:397-398`）：等一根的生成超过 110 秒即映射为
    `ModelGenerationInProgress` → **`409 conflict`**；那一根的生成照跑、不取消。多根范围里它按下文「逐根记错」进
    `failed_roots`，全部失败才按首错整次回（`on_demand_model.rs:744-819`）。
  - **HTTP 等待 120 秒**（`src/web_service/handlers.rs:2979`，`await_background_without_cancelling`，`:2892-2912`）：
    整次请求 120 秒内没完成回 **`504 timeout`**（消息「按需生成超时(120s)，后台继续执行…」，`:3015-3021`），后台生成不取消。
  - 两种情形客户端都稍后以 `force=false` 重查，命中已经落下的投影回执时直接复用。
- `force` 只给「人明确要求重生成」用（S4-C 的重试；plant-ui 右键「重新生成模型」）：
  **先删后生成**（2026-10-10 定）——解完根、逐根加锁之前，先把请求子树下已发布的产物全部
  清掉（范围与 §4.5.1 相同：按祖先链取记录，含根已解不出来的孤儿产物；受影响根的回执作废），
  再逐根重新发布。不先清的话执行层会拿旧回执走「目标没变只重盖章」/「清单没变几何不动」
  两条捷径，库里的产物根本换不掉。清理按形态分路：「只写内存」作用域只清进程内投影、不过
  初始化门；读透形态另进 mirror spool 墓碑；摄入形态走 §4.5.1 同一条删法（库 + 投影 + 账本）。
  这次先删**连几何一起清**（2026-10-22，与 §4.5.1 `purge_meshes=true` 同一份实现）：这片范围引用过的 `inst_geo`
  行与 `.mesh` 随产物行一起清掉，重生成后还在用的由生成写回；单位几何永不删，其余共享键的取舍同 §4.5.1。
  范围内任一根正在生成时整次请求按 `409 conflict` 回，不与它抢。代价有意为之：清掉到重新
  发布之间该范围在 §4.5.2 上为空；某根重算失败时其旧产物不再保留，回执按失败报、要重试再发
  一次。显示补齐**不要**传，否则每显示一次都会清掉重算；超时后的重查也不得继续携带
  `force=true`。
- 范围内逐根生成、逐根记错（2026-10-20）：一根失败不中止整片，200 回执里 `failed_root_count` /
  `failed_roots`（`{generation_root, error, retryable}`）点名。`retryable=true`（根锁被占、刚生成完被判过期、
  初始化门、房间参照模型在建、写后台不收、依赖库在入库或读不开）等一等以 `force=false` 重发即可补齐；
  全部失败时按首错分型整次报错。只有 `force=true` 那一轮里 `retryable=false` 的失败根记进进程内生成根
  账本（下一窗并进 regen，同一错误连败 5 次判死，ISSUE-029）；可重试的不记，`force=false` 的补齐轮次（客户端
  续跑、接手上一轮的留痕、启动续跑）也不记——它们在同一次点击里会把同一根反复重试，记了会在几秒内
  把连败数抬到判死线。判死的根没有旧模型可看：批任务在判死那一窗把它的旧模型撤掉（与 §4.5.1 同一条
  撤法；强制重生成那一路本来就先删了）。此后它在 §4.5.2 上为空，按需生成照样重试、照样报错，直到数据
  改好、重新生成成功。
- 进程级中断（2026-10-21，issue #59）：摄入形态下 `force=true` 在清理**之前**落一行
  `model_scope_regen:scope_{ref0}_{ref1}`，范围内全部根生成成功且 write-behind 确认落盘之后才删；进程死在
  「删完、还没生成完」之间时，下次启动就绪（初始化门放行、启动凭证复核落地、房间参照模型在位）后
  服务端自行以 `force=false` 续跑同一范围，成了照样删。其间同一范围的 `force=false` 请求也接手这一行。
  只写内存 / 读透不落这一行；§4.5.1 显式清理的范围连同被它覆盖的留痕一并撤掉。进度见 §4.1
  `model_scope_regen`。
- 按需边界使用一个最小领域错误枚举完成以下分型，不把所有 `anyhow::Error` 压成
  `not_found` 或 `internal`，也不扩建全局错误框架：
  - `422 container` — **子树无生成根才 422 container**：粗层级容器（`COARSE_HIERARCHY_NOUNS` = WORL / WORLD / SITE / ZONE，
    `src/data_interface/generation_root.rs:35`）本身恒不做生成根；请求它时先在子树里解生成根，**子树有生成根就照常逐根生成、回 200**；
    子树里一根都解不出、向上也解不出时才回 `422 container`（`on_demand_model.rs:992-1040`）。**这不是失败**：客户端应展开一层，
    对子节点逐个 generate（ADR-0009）。
  - `404 not_found` — 依赖查询成功，并确认库里没有这个 refno；只有该情形允许负缓存。
  - `422 precondition` — 构件在、不是粗层级容器，但子树里与向上都找不到任何合法生成根（`on_demand_model.rs:992-1040`）。
  - `422 group_scope` — `refno` 是分组（`GPWL` / `GPSET`）且请求了 `force=true`：重新生成要先清理，分组只登记成员、不拥有模型、不做清理；请对成员或它们的主链节点重新生成（`handlers.rs::model_generate`）。
  - `503 ref0_affiliation_unavailable` — refno 合法，但当前缺少 `Ref0 → dbnum` 库归属；客户端不得按 404 负缓存，可稍后重试。
  - `409 ref0_affiliation_conflict` — 同一 Ref0 同时出现在多个 `dbnum`；需先纠正项目文件。
  - `503 model_dependency_unavailable` — SurrealDB 查询、项目文件读取或 locator 暂时失败；
    客户端可重试，不得负缓存。
  - `500 generation_failed` — 确定性的解析、数据损坏或生成失败；不写成功回执。
  - `400 bad_request` — refno 连格式都不对。
- 单根生成通常秒级，同步等待即可；HTTP 层等待预算为 120s，耗尽回 `504 timeout`（见上「两档等待」），
  不取消后台生成；本端点不回 `202`。实测 AMS 8000 的 SUPPO 与风管 BRAN 冷生成要 99–104s，贴着这条线，
  客户端自身超时不能设得比它更短。

**分组回执（`refno` 是 GPWL / GPSET 时）**

分组（`GPWL` / `GPSET`）不拥有模型，请求它时服务端展开成员、按成员的生成根逐个生成（`force=true` 直接回 `422 group_scope`）。回执在
`OnDemandModelResult` 之外多这五格（`handlers::group_generate_receipt`；另带 `dbnum` / `model_source` / `model_source_reason` / `durable` / `publication_status`，跨库时前三格为 `null`、`durable` 仅在非空且全部库均为 `database` 时为 `true`）：

| 格 | 形状 | 说明 |
|---|---|---|
| `scope_kind` | `"group"` | 这一份是分组回执 |
| `scope_refnos` | `["24381/100677", …]` | 展开到的设计元素，**斜杠形**，按前序、去重 |
| `unresolved_count` | 整数 | 展开时坏槽的条数 |
| `unresolved` | `[{via, target, reason}]` | 坏槽明细；**空表时这一格不出现**（不是 `[]`） |
| `routes` | `[{dbnum, model_source, model_source_reason, durable, generation_roots}]` | 逐库路由明细（`handlers::group_route_entry`）；每项列出该库的读源（`"database"` \| `"memory"`）、`model_source_reason`、`durable` 与本批涵盖的 `generation_roots`（斜杠形）；空组为 `[]` |

`unresolved[]` 每项的字段与 §4.10 的 `/tree/children?resolved=1` **逐字段同形**，客户端共用一份解析：

- `via` — 字符串，**下划线形**（`"24381_100677"`）。GPREF 族坏槽是那个 GPITEM；规则族坏槽（`scosel_*`）
  与空分组（`group_empty`）没有经由的 GPITEM，此时它记分组自己的 refno。
- `target` — 字符串（下划线形）或 `null`。GPREF 族坏槽是它指向的元素（`gpref_missing` 时为 `null`）。
- `reason` — 原因码，取值域**只有这 7 个**（`UnresolvedReason::as_str()`），不得增删：
  - GPREF 族（引用链断）：`gpref_missing`（GPITEM 没写 GPREF 或空引用）、`db_not_in_mdb`（目标库不在本 MDB）、
    `target_missing`（库在、元素不在）；
  - 规则族（`SCOSEL`）：`scosel_eval_failed`（规则字节解不出，整条没参与求值）、`scosel_unsupported`
    （规则解出来了但有形状求值器认不出；已算出的合法成员**仍然返回**）、`scosel_no_match`
    （规则完整解出、无认不出的形状，但**一个成员都没命中**）；
  - 空分组：`group_empty`（分组既没有存储成员、也没有规则）。

**为什么要有这一格**：`unresolved_count` 只是个数字，`group_empty`（分组真的空）与 `scosel_no_match`
（规则一个也没命中）在只有计数时**逐字段完全相同**（`status` / `generation_roots` /
`generation_root_count` / `scope_refnos` / `unresolved_count` / `dbnum` / `routes` 全一样），
前端只能回一句含糊的「分组为空或成员不可解析」。有了 `reason` 才能分流文案。

**显式关闭时（`group_scosel = false`，或 `AIOS_GROUP_SCOSEL=0` / `false`）**：E3D 没有这道开关。
gen-model 默认有非空 `SCOSEL` 就求值；开关只用于回退。关掉之后规则组不追加规则成员、也不产生规则族坏槽，
分组本身又没有存储成员，所以 `unresolved` 这一格自然不出现；`unresolved_count` 与旧口径逐字相同，其余字段一字不改。
若某个分组在开关关时确有 GPREF 族坏槽（有 GPITEM 但引用链断），`unresolved` 会出现——那是数据事实，
不是开关带来的行为变化。

### 4.5.1 `DELETE /api/v1/model/subtree` — 清理指定 refno 的模型子树（plant-ui 右键「清理模型」）

- 查询参数：`refno=24381%2F100677&confirm=24381%2F100677`；`confirm` 必须与
  `refno` 原文完全一致，否则返回 `400 bad_request`。身份三件套（`project` / `mdb` / `namespace`）同 §4.5。
- **分组拒绝（`422 group_scope`）**：`refno` 是分组（`GPWL` / `GPSET`）时返回 `422 group_scope`——分组只登记成员、不拥有模型，不做子树清理；清理请对成员或它们的主链节点做（`handlers.rs::model_subtree_clear`）。
- **与 §4.5 `force=true` 的「先删」是同一份实现**（2026-10-10 定，`AiosDBManager::clear_model_scope`）：
  入口先按 `model_read_route::route_for(dbnum)` 路由，与 `/model/generate` 同一段——
  - `Database`（摄入形态、已追平的库）：库 + 投影 + 账本一起清，过初始化门；
  - `Memory`（初始化未落 / 数据任务在飞 / 模型落后 / 读透）：进「只写内存」作用域，只清进程内投影、不过初始化门、
    不碰 durable 权威库；读透形态另把同一笔删除渲成墓碑进 mirror spool。此前这条端点不路由，在这些库上会撞初始化门
    或删到 durable 库那边，而同一库上 `force=true` 清的是投影——同一个范围两条入口两种行为。
  - 同库已有整库模型任务（§4.5.1B）在飞时 `409 conflict`。
- 删除范围严格是传入 refno 自身及其全部 PE 后代，不向上归一到 generation root。
  范围内的 generation root（e3d-io 骨架解出）只用于取得与按需/增量生成相同的互斥锁；任一覆盖根正在生成时
  **三种形态都**返回 `409 conflict`、一行不删，不与生成并发互相覆盖（读透形态此前只等库级锁、不回 409，2026-10-10 修）。
- 删除模型关系、无剩余引用的实例信息、直管边和空间树条目；不删除 PE、
  内容寻址共享的 `inst_geo`（d-8：级联删只针对产物行；几何行与 `.mesh` 只在下面 `purge_meshes=true` 那一格里
  显式回收）。被删除来源的 `room_relate` /
  `room_panel_relate` 随模型对账同事务清理（§4.7.2）。
- **`purge_meshes=true`（2026-10-22，plant-ui 确认框上的「一并删除网格文件（.mesh）」，默认勾上）**：
  产物行删完之后，连这片范围引用过的内容寻址几何一起清：库里的 `inst_geo` 行（摄入形态）与盘上的 `.mesh`
  （三种形态）——这一档此前承诺的「不删 `inst_geo`、不删磁盘 `.mesh`」只对不勾这一格的调用成立。收键 /
  删行 / 删几何的先后都在 `AiosDBManager::clear_model_scope` 里（HTTP 层只传开关）：键集在删行之前收
  （`inst_relate` 的 `booled_id` 与 `insts_flat.geo_hash`，摄入形态另收库上那一份；`tubi_relate.out` 的管身单位圆柱按段数全项目共用、重生成写回的还是同一个键，**不收不删**；
  **标准图元（BOX / CYLI 一类）的键同理不收不删**——全库的 BOX 共用一行 `inst_geo`，圆柱用的就是管身那一套键；投影里只收烘焙实体的记录，
  库上模型面写的、带 `out` 的 `inst_relate` 行不交出 `geo_hash`，2026-11-11，GitHub #142），
  收不动整趟中止、一行不删（错误按 §4.5 的分型：库查询失败 `503`、其余 `500`）；几何在行之后删。
  网格是内容寻址的，同一个键可能被范围外的模型复用，**不做跨范围引用计数**（2026-10-22 定）：别处还在
  用的那份随这次没了，等那片范围自己重新生成时写回；这片范围重生成后还在用的行与文件由生成写回。这句话说的是烘焙网格
  （一件一份的成品网格，库上没有 `inst_geo` 行）。**库上还有 `geo_relate` / `tubi_relate` 边指着的 `inst_geo` 行不删，它的 `.mesh` 也留着**
  （2026-11-11，GitHub #142）：这两张表是 `out` 指着 `inst_geo` 的边，SurrealDB 删节点会把它身上的边一起删掉——删了就是把别的根、
  别的库的 `geo_relate` / `tubi_relate` 行一起删了，而且不报错。留下的键只进日志（「别处还在用留下 N 个」），不进回执。
  带着这两道闸的后端在 `/health` 的 `capabilities` 里声明 `mesh_purge_keeps_shared=true`（§4.1）；没有这一格的旧后端仍会连带删。
  **单位几何 `1` / `2` / `3`（`BOXI_GEO_HASH` / `TUBI_GEO_HASH` / 单位球）永不删**：全项目所有管段共用，而且没有
  生成路径会把文件写回来。回执多四格 `mesh_files_removed` / `mesh_files_absent`（本来就不在盘上）/
  `mesh_files_failed`（字符集非法或删除失败，逐条 `log::warn!`）/ `inst_geo_removed`（发出删除的行数，按键数计；
  只写内存 / 读透恒为 0）；不勾时这四格不出现。
- 进程内 overlay 上，这一根的几何记录与发布回执在同一把写锁里一起摘掉。只摘记录、
  留下回执会让 `/model/records` 报 `memory overlay root … is incomplete: receipt expects N, store has 0`；
  记录已经是 0 的再次删除仍然摘掉残留回执。摘掉之后该根不再挡住冷读，库侧墓碑落完则为空
  （与 d-6「清掉到重新发布之间为空」一致），直到再次发布。
- 重复调用幂等，响应
  `{ "requested_refno": "24381/100677", "scope": "exact_subtree", "status": "deleted", "dbnum": 8000,
  "model_source": "database" | "memory", "model_source_reason": null | "read-through" | … }`
  （后三格只在解得出所属库时有，口径同 §4.12）。
- 本端点只清理、不重算。需要重建时，由调用方随后调用 §4.5，并显式传 `force=true`。清理成功后，这个范围及其
  子范围上还挂着的 §4.5 强制重生成留痕一并撤掉，启动续跑不会把它生成回来。
- 同步执行、没有 120 s 预算包装：客户端超时时服务端可能已删一部分；重查 §4.5.2 即知。

### 4.5.1A `POST /api/v1/dbnums/{dbnum}/model/rebuild` — 指定库模型全量重建

请求体复用 `ProjectReq` 的 `project` / `mdb` / `namespace` 身份字段；端点本身即表示
强制重建，不接收 `force`。入口先按 `model_read_route::route_for(dbnum)` 分派：

- `Database`：保留 durable `model_rebuild` / batch worker 路径，继续受 `watch_scope` 与
  `model_full_rebuild_enabled` 约束；
- `Memory`：走与 §4.5.1B 相同的进程内整库执行器（purpose=`forced_rebuild`），不向没有消费者的
  durable queue 入队；同库已有启动/整库任务时复用 single-flight。

成功返回 `202 Accepted`：

```json
{"task_id":"model-rebuild-7997-...","dbnum":7997,"expected_roots":2720,"state":"new"}
```

`state` = `new` 表示新任务，`merged` 表示承接到排队行或复用活动重建。数据库路径按库、源版本、目标会话和生成器区分在途重建。人工重建和生成器核对可复用同一目标。若任务被吸收或拆窗，后续相同请求会返回当前承接任务号，原回执可沿 §4.3 的任务链查询。
`expected_roots` 是受理时的预估数，执行时按冻结目标重新枚举全部生成根。与数据窗合并时保留数据阶段和轮次，`intent` 可为 `apply_window` 或 `reinitialize`。`model_start_sesno = 0` 表示显式整库重算，重初始化原因单独记录在 `detail.reinit_trigger`。

有显式模型请求的任务可带以下诊断字段。被吸收的任务只记录交接关系，生成根数量从实际执行任务查询。

| 位置 | 含义 |
|---|---|
| `detail.model_request_kind` | `full` 整库、`incremental` 从正起点补算、`roots` 指定根或目录版本。整库和指定根合并后显示 `full`。 |
| `result.model_request_outcome` | `covered` 已完整执行、`partial` 部分完成或未获提交确认、`not_executed` 未执行、`handed_off` 已交接。 |
| `result.model_roots_planned`、`result.model_roots_succeeded` | 冻结后本任务的计划根数和生成成功根数。合法空工作单可为 0，水位拒盖时即使生成数齐全也不算完成。 |
| `result.model_successor_task_id` | `handed_off` 时的承接任务。可沿此字段查询截窗余量、冻结吸收或源替代后的执行结果。 |

模型阶段暂停时，原任务号保留给模型请求，数据可另起任务先行。重建期间同库 `/model/ensure` 返回 409。持久库在返回 202 前登记人工请求，响应增加 `persistent=true`、`rebuild_request_id`、`target_sesno`，重启恢复时还可带 `recovered_from_task_id`。内存模型路径返回 `persistent=false`，请求只在本进程执行。

重启后按 `rebuild_request_id` 在 `GET /api/v1/dbnums` 的 `rebuild_request` 中查询。每库保留最近一次请求，`task_id` 表示当前承接者。状态有 `pending`（含等待许可和退避）、`completed`（整库成功并提交模型水位）、`review`（文件身份或版本异常需核对）、`failed`（执行重试已达上限）。同源新增会话时先补数据，后按新目标整库生成。替换、回退或无法证明来源时不自动以新文件履行旧请求。模型水位相等不能代替一次人工重算。请求视图的 requested_at_ms 记录首次受理时间，probe_failures 统计连续源核对失败，attempts 统计当前目标的生成失败。只有生成失败消耗 model_whole_library_retry_limit，0 表示不限。处于 review 的请求再次提交时仍会核对原始源身份。

数据窗口在业务写入前被同源新保存取代时，`state=yielded`、`result.yield_reason=source_advanced`。`frozen_sesno` 与 `successor_sesno` 分别标记两次目标，`superseded_by` 指向承接任务，后者的 `supersedes` 包含原任务。只有成功交接才报告让位。来源文件被同库、同类型的新文件替换且已排好重初始化时，使用 `yield_reason=source_replaced`，`replacement_task_id` 与 `superseded_by` 指向同一后继。

`model_full_rebuild_enabled=false` 时返回 `409 unsupported`（配置性拒绝，不是 500）。本端点只重算模型，
**不写 `storage_version:current`**，也不触发任何架构升级。

「重新生成房间」（§4.7.3）在做时——从它占门到逐库重算走完，启动补齐在跑时同样——返回 `409 updating`、不建任务（2026-11-18，
Spec 036 FR-031）：`message` 以 `RESIDENT_MODEL_UPDATING: ` 打头并带当前阶段与进度，做完再调。两条路由都过这道门；`Database`
路由下 `watch_scope` 之外的 `400` 先于它，`model_full_rebuild_enabled=false` 的 `409 unsupported` 在它之后（那一段里先看到的是
`updating`）。常驻房间模型装载中或未通过不归这道门管，那两种情形下本端点的行为不变。

### 4.5.1B `POST /api/v1/dbnums/{dbnum}/model/ensure` — 整库即时生成

请求体复用 `ProjectReq`。入口先调用 `model_read_route::route_for(dbnum)`：

- `Memory`：允许，返回 `202 Accepted`；
- `Database`：返回 `409 conflict`，本端点不会改走 rebuild，也不会推进水位；
- 不受 `watch_scope` 限制，与单节点按需显示同轴。
- 「重新生成房间」（§4.7.3）在做时，`Memory` 路由返回 `409 updating`、不建任务（2026-11-18，Spec 036 FR-031；范围与文案同
  §4.5.1A 的那一段）；`Database` 路由的 `409 conflict` 先于它。

任务创建前只冻结一次设计文件的稳定身份、库类型与源会话，并从这份冻结源枚举固定、去重保序的
生成根集合。`expected_roots`、`TaskRegistry.total_units`、后台生成和 §4.5.1C 的任务 roots
查询全部消费这一集合；后台不得重新读取“当前最新”根集合。

```json
{
  "task_id": "dbnum-model-ensure-7997-...",
  "dbnum": 7997,
  "expected_roots": 2720,
  "already_ready": 18,
  "source_sesno": 264,
  "state": "running",
  "model_source": "memory",
  "model_source_reason": "read-through",
  "durable": false
}
```

同库并发 POST 在 `TaskRegistry` 的同一把锁内按 `(kind, dbnum)` get-or-create，只能有一个
创建者启动 worker；其余请求返回同一个 task id、固定分母和当前状态。worker 自身运行在
`scope_memory_only`：读源在内存、不等初始化队列、不盖水位，但它不等价于“不写任何数据库”——
read-through kv-mem 会复用逐根 process-store 事务；ingest + 外部持久层下每个发布的根照样经写后台落库
（§4.5「基线没落的库，按需生成的结果也会写进库」，2026-11-11）。所有未 ready 根一次交给
`ModelRefreshPolicy::generate_roots_report_from_frozen_source`，不进入数据批次队列、不调用
rebuild、不推进应用/模型水位。

初始 `units_done` 等于已满足完整根 ACK 判据的根数；生成期间每秒用同一判据刷新。
零根立即成功。终态规则：

- 全根 ready 且没有生成报告失败：`succeeded`；
- 至少一根 ready，但有报告失败或缺失：`partial`；
- 非空集合一根都未 ready：`failed`。

`result` 至少带 `expected`、`already_ready`、`newly_ready`、`ready`、`failed`、`missing`、
有界的 `failure_samples` 与 `missing_samples`。顶层错误和 generation task panic/JoinError
也必须收成一个终态，不能留下永久 running 行。

### 4.5.1C `GET /api/v1/dbnums/{dbnum}/model/roots` — 冻结根与 ready 状态

- `task_id=<id>`：读取该整库任务固定的冻结根集合；任务运行中与终态短期对账都用这一形态。
- 不带 `task_id`：冻结当前文件并返回一次诊断快照，不得拿它与某个既有任务的分母/进度对账。
- `ready=1|true|yes|on`：响应只保留 ready 根，但 `total` 恒为全根数、`ready_total` 恒为全根中
  当前 ready 数，`only_ready` 回显过滤形态。
- ready 的判据：候选几何回执不早于任务冻结源、记录数与回执相符；若发布策略是
  `ProcessStore`，还必须有同源的 `RootPublicationAck`。`room_membership=true` 时 ACK 还须匹配
  任务冻结的 resident generation。几何候选可用于诊断预览，但数据库/房间事务失败时不得冒充 ready。
- `ready` 是**本进程投影**的判据（`ready_source = process_projection`，2026-10-27，GitHub #74）：冷重启后一律
  false，不是丢数据。不带 `task_id` 的诊断快照另给 `durable_ready_total` 与每根的 `durable_ready`：库级凭证 ∨
  进程账本（`model_coverage::generation_roots_cache_current`，ADR-079）——「0 ready」到底是没生成过还是只是
  重启了，看这两格。任务快照（带 `task_id`）不补这两格（`durable_ready_total = null`，根上没有 `durable_ready`）。

```json
{
  "source": "direct",
  "task_id": null,
  "dbnum": 7997,
  "source_sesno": 264,
  "total": 2720,
  "ready_total": 0,
  "ready_source": "process_projection",
  "durable_ready_total": 2720,
  "only_ready": false,
  "roots": [
    {"generation_root":"24381/100677","noun":"BRAN","name":"/B1","ready":false,"durable_ready":true}
  ]
}
```

### 4.5.1D `DELETE /api/v1/dbnums/{dbnum}/model` — 整库模型清理

只删这个库的模型面，不重算、不碰数据面。与 `DELETE /dbnums/{dbnum}/data` 的分界：那条清的是整个库（含 `pe` / noun / 数据水位），而且要求队列先暂停；这条不要求暂停。

- 查询参数：`confirm={dbnum}`，必须与路径 dbnum 相等，否则 `400 bad_request`。身份三件套同 §4.5。
  另一格 `purge_meshes`（缺省 `false`）见下；数据面那条 `DELETE /dbnums/{dbnum}/data` 共用同一个请求结构，
  但不收这一格（它删的是数据面行，网格由重解析自己收拾）：带了 `purge_meshes=true` 回 `400 bad_request`，不静默忽略。
- `watch_scope` 之外 `400`，与 §4.5.1A 同一判据。
- 闸门（任一不满足则 `409 conflict`、一行不删）：队列快照里该库有行；该库有在飞整库重建（§4.5.1A）或整库即时生成（§4.5.1B）；该库生成锁拿不到（有按需生成在飞）。
- 删什么：`RANGE_TABLES` 去掉 `pe` / `ref_rev` 的表按 Ref0 区间删（`inst_relate` / `tubi_relate` / `room_relate` / `room_panel_relate` / `geo_relate` / `inst_info` / `aabb` / `trans` / `pe_ptset`；`aabb:<mesh id>` 共享盒不在区间内），再按 `in.dbnum` 删房间两边。不碰 `pe`、noun 表、`ref_rev`、交付台账、目录 memo。
  - **复合键的两张边表另删（2026-11-12，GitHub #147）**：上面那条区间是字符串 id 的区间 `<表>:<ref0>_0..<ref0>_9999999999`，
    而管身边 `tubi_relate` 的 id 是 `[pe:⟨分支⟩, 槽位]`、几何边 `geo_relate` 的 id 是 `[inst_info:⟨键⟩, inst_geo:⟨网格⟩]`，都不在里面。
    此前在已初始化的库上（`database = "model_face"`）这条接口回 `deleted`，库里这个库的管身行一行没少（清完的核对用同一段区间去数，
    也数不到），而且清完到重建之间读路径照样读得到它们——模型水位归零后读路由是 `memory` / `model_lagging`，这一档允许按根回读库
    （§4.5 的回读）。现在两档（`model_face` / `residue`）都另按两种圈法删管身行：按 `dbnum` 列，和按本库 Ref0 的复合键区间
    `tubi_relate:[pe:<ref0>_0, NONE]..=[pe:<ref0>_9999999999, ..]`；几何边按 `geo_relate:[inst_info:<ref0>_0, NONE]..=[inst_info:<ref0>_9999999999, ..]` 删
    （登记成图边的几何边本来会随 `inst_info` 顶点被带走，历史上普通 `INSERT` 写的不会）。
  - **管身行连同它指着的盒与变换一起删**：隐式管身没有 refno，它的 `aabb` / `trans` 行按身份（分支、起止构件、序号）的 SHA-256 做键，
    不在任何 Ref0 区间里，只有顺着管身行上的指针才找得到；而模型行的插入一律 `INSERT IGNORE`。只删行的话，重建出来的同一段管身
    沿用旧盒、旧变换。所以每种圈法是三句：先顺着指针删盒、删变换，再删行（与按根重算时的分支重置同一条纪律）。
  - **清完的核对**逐处数：每张表在每个 Ref0 上的字符串区间、两张复合键边表的区间、`tubi_relate WHERE dbnum = N`、房间两边；
    哪一处不为零就 `500`，报错点名是哪张表的哪一段（`model face wipe incomplete: `<表与范围>` still has N rows`），水位那半句已经发出去了
    不回滚——再清一遍是幂等的。
- 水位：只把模型半边归零（`model_sesno = 0` 及 `model_sesno_time` / `model_settled_at` / `model_lazy_roots` / `model_dead_roots` / `model_roots_observed_at = NONE`），与回退重建那一句的模型半边逐字相同；`state_revision` 加一。数据水位不动。
- 路由（回执 `database` 一格说库上那一侧做了什么）：
  - `model_face`：`route_for(dbnum)` 是 `Database`，照上面两条清库上的模型面；
  - `residue`（2026-11-11，GitHub #146）：读路由是 `Memory`、理由是基线没落（`data_watermark_unestablished`），而且持久层是
    外部那台库。这种库没有已收尾的快照，库里的模型行只可能是残留——按需生成经写后台落的（§4.5）、初始化中途留下的——
    而且本库 `pe` 圈不到它们。此前这一档回 `status = deleted`、`ref0s = []`，库上一行没删。现在范围另从残留行自己的 id
    圈（`inst_relate` 取 id、`tubi_relate` 取 `in`）、逐个按位解码核对确实属于本库，与 `pe` 圈到的合在一起清，管身边照上面
    「复合键的两张边表另删」那一条删（2026-11-12 起两档共用，连同盒与变换），模型水位那半句照发。解到别的库的 Ref0 上就拒绝、
    一行不删（这些行的 `dbnum` 列与 id 对不上，先人工核对）。清之前同样先摘写后台、攥着生成锁；
  - `untouched`：其余——读透，或 `Memory` 路由的另外几档（任务在飞被闸门挡在前面；模型落后 / 水位缺席或倒挂时库里那份
    是已收尾任务落过的旧快照，不归这条清理管）。不写库，只作废进程内投影、生成根账本并标空间树脏；读透另对该库投影里
    每个根渲一条 spool 墓碑。这一档 `ref0s` 为空、`range_statements` 为 0 不是「清了、没东西」，是根本不动库。
    水位行在读透下不写。
- **`purge_meshes=true`（2026-10-22，库行「清理模型（整库）」的确认框那一格，默认勾上）**：连
  **这个库引用过的**几何一起清——库上有行要清的两档（`model_face` / `residue`）删 `inst_geo` 行 + `.mesh`，`untouched` 只删投影指向的 `.mesh`——
  与 §4.5.1 那一格同一份实现（`mesh_purge`），先后都在 `fast_delete::wipe_dbnum_model_face` 里：闸门 → 生成锁
  → 收键（`inst_geo` 不按 Ref0 寻址，行一删掉就再也收不出来；收不动整趟中止、一行不删）→ 按 Ref0 区间删行
  → 删几何（反过来会先把模型还要用的几何删掉、而产物还在）。范围是整个库，比子树那一档更容易撞上共享网格
  （同一个内容寻址键被别的库复用），不做跨范围引用计数：别的库还在用的那份随这次没了，等它自己重生成时写回。
  单位几何 `1` / `2` / `3`、管身单位圆柱（`tubi_relate.out`）与标准图元的键永不删；别的库还有边指着的 `inst_geo` 行连同它的 `.mesh` 也不删
  （§4.5.1，2026-11-11）。回执多四格 `mesh_files_removed` / `mesh_files_absent` /
  `mesh_files_failed` / `inst_geo_removed`，口径同 §4.5.1；不勾时这四格不出现。
- 成功 `200`：

```json
{"dbnum":8000,"scope":"model_face","status":"deleted","database":"model_face","ref0s":["24381"],"range_statements":18,"elapsed_ms":40,"model_source_after":"memory"}
```

`range_statements` 是这一趟发出去的删除语句数：一个 Ref0 时 18 句 = 管身三句组两组（按列、按区间）6 + 几何边区间 1 + 九张表的字符串区间 9
+ 房间两句 2；每多一个 Ref0 多 13 句。基线没落的库（`database = "residue"`）：`ref0s` 是 `pe` 圈到的与残留行自己圈出来的合在一起；
只作废了投影的那一档是 `"database":"untouched","ref0s":[],"range_statements":0`。

```json
{"dbnum":7997,"scope":"model_face","status":"deleted","database":"residue","ref0s":["16189","24381"],"range_statements":31,"elapsed_ms":310,"model_source_after":"memory"}
```

勾了 `purge_meshes` 时同一次回执多四格（数字是这一趟的账，与 `elapsed_ms` 同口径）：

```json
{"dbnum":8000,"scope":"model_face","status":"deleted","database":"model_face","ref0s":["24381"],"range_statements":18,"elapsed_ms":40,"model_source_after":"memory",
 "mesh_files_removed":389,"mesh_files_absent":0,"mesh_files_failed":0,"inst_geo_removed":389}
```

清完之后库行是「落后 + 内存」。要把模型算回来，调用方再点 §4.5.1A，或等服务重启的自动恢复。本端点不排重算。

`ref0s` 的元素是**字符串**（这张表的主键就是字符串前缀），与 §4.7 行上那个同名的整数数组
**不是同一个形状**。只拿得到 refno 的客户端（浏览器）两边都要认：整库清理的回执这一格此前
只被当成整数收，整条回执会在解析阶段就失败。

### 4.5.1D `POST /api/v1/storage-version/upgrade`（2026-12-08 已下线移除）

为落实「版本统一定义于 `aios_core`，服务端启动仅做兼容性校验、不触发升级」的原则，原 `storage_upgrade`
流水线与 `POST /api/v1/storage-version/upgrade` 端点已于 2026-12-08 彻底移除（仅保留 `/health.storage_version`
及启动日志校验）；数据库版本不兼容时需对齐部署包版本或备份数据目录后重起新库初始化。

### 4.5.2 `POST /api/v1/model/records` — 按生成根分页取模型记录（单根现状 + 多根批量草案）

实现 `handlers::model_records`；取数源按**这根所属的库**选（§4.12），不按进程介质。
本节前半是单根契约（此前只散见于 §4.12，这里补齐），后半是 **多根批量**
（plant3d-web 收口计划 2026-09-09 §3 P9-1/P9-2，决策 d-181 按 A 拍板；服务端 2026-09-09 深夜落地，
只改 `handlers::model_records` 与 `ModelRecordsReq`，路由不动）。

**单根（现状）**

- 请求：`{ "generation_root": "24381/100677", "limit": 1000, "cursor": 0 }`，外加 `ProjectReq` 的
  `project` / `mdb` / `namespace` 身份字段。`limit` 夹在 `1..=5000`（缺省 1000），`cursor` 缺省 0。
- 响应 200：

  ```json
  {"source":"model-database","dbnum":7997,"model_source":"database","model_source_reason":null,
   "durable":true,"complete":true,"incomplete_roots":[],
   "generation_root":"24381/100677","snapshot_epoch":3,
   "session_vector":[{"dbnum":7997,"sesno":812}],
   "items":[{"refno":"24381_100678","old_refno":null,"owner":"24381_100677","world_aabb":{"mins":[0,0,0],"maxs":[1,1,1]},
             "world_trans":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},
             "insts":[{"geo_hash":"…","transform":{"…":"…"},"is_tubi":false,"is_invalid_tubi":false}],
             "has_neg":false,"generic":"ELBO","pts":null,"date":null}],
   "total":22,"truncated":false,"next_cursor":null}
  ```

  `items` 是 `GeomInstQuery` 原样，`owner` 填的是**生成根**（不是直接属主）；`total` 是这根的全部条数，
  `items` 是 `[cursor, cursor+limit)` 那一段，`truncated = next < total`，`next_cursor` 只在还有下一页时给。
  `source` 为 `model-database`（读 rocksdb）或 `model-memory`（读进程内投影）；
  `dbnum` / `model_source` / `model_source_reason` / `durable` 四格见 §4.12。
  `complete` 表示这些记录对应的完整根发布已提交；`model-memory` 可在数据库/房间事务失败后仍返回
  候选几何供诊断，此时 `complete=false` 且 `incomplete_roots` 点名根，绝不能把候选 receipt 当成功。
  **内存路由上按根回读**（GitHub #74，2026-10-27 起；GitHub #407，2026-11-27 补全）：`model_source_reason` 是
  `model_lagging`、`initialization_publishing`、`data_watermark_unestablished` 这三档时，请求的节点名下，投影里有回执的根
  读投影，其余的读库里的行，每条记录一遍；一条回执都没有就是整个回读（冷重启、初始化直写不留投影）。读过库的请求节点在
  `durable_fallback_roots` 里点名（请求里的写法），这时 `source = "model-memory+rocksdb-fallback"`，`durable` 仍为 false。
  从库里读出来的记录 `owner` 是请求的那个节点（与库路由按同一个节点问时相同），从投影读出来的 `owner` 是生成根；一份应答里
  两种可以都有。此前只在节点名下一条回执都没有时才回读：名下有一部分根有回执（任务跑着时已经重新生成的根、模型落后
  期间重新生成成的根、这一世按需生成的根）时，没回执的根整个不见。其它 memory 理由（读透 / 水位缺席或倒挂）不回读，
  `durable_fallback_roots` 恒空。
- **`tube`**（2026-09-22，plant3d-web 方案 B T2；实现 `model_record_reader::model_records_of_root` / `ModelRecord`）：隐式管身的记录
  （`generic = TUBI`、`insts[0].is_tubi = true`，挂在容器 BRAN 自己的 refno 上）在**记录一级**多一格
  `"tube": {"ordinal": 0, "from": "24381_100678", "to": "24381_100679"}`——两端管件的 `a_b` 与同 `(from, to)` 内的序号，
  与房间层级树 `tubes=1` 的直段身份 `(BRAN = refno, from, to, ordinal)` 是**同一个四元组**（§4.13.5），前端拿它把树里的直段行与
  场景里的直管对象对上。构件记录没有这一格（键不出现），别的字段一字不改。投影路来自 `ProjectedTube`；冷读路来自 `tubi_relate` 的
  `leave` / `arrive` / `route_ordinal`——`route_ordinal` 自本日起随行落盘（`model_db_adapter::render_records`），此前的老行没有这一格，
  读侧按同 `(容器, from, to)` 内的出现序（记录 id 序）补 0、1、2…；两端缺失的历史行没有 `tube`。放在记录一级而不是 `insts[]` 里：
  `ModelHashInst` 是 `aios_core` 的类型，这一格只属于本仓的读面，且一条管身记录恰好一个实例。
- 错误：refno 连格式都不对、或解不出所属库（不在 MDB）→ `400 bad_request`。
- **根按祖先理解（ADR-086，2026-10-09）**：`generation_root` 不必是生成根——给 ZONE / SITE 也行，给生成根以下的一个件
  （BRAN 里的一个 VALV）也行。库路由本来就按 `anc CONTAINS` 取子树；内存形态下没有回执的节点分两种，先看头上、再看名下
  （GitHub #407）：在一个有回执的根里面的，取头上那根的记录、按祖先链只留它名下的；其余的展成投影里它名下**最外层的**、
  盖过章的生成根再逐根取——外层根的记录已经含着里层根的（STRU 与它名下的 SUBS 都是生成根），只列最外层每条记录才是一遍
  （这两种情形下每条记录的 `owner` 都是生成根）。允许按根回读的三档里，名下没有回执的根还要读库里的行（见上）。名下一条
  都没有 → **`200` 空数组**；`409 conflict` 只剩该库正被整库任务占用。`not_generated:` 退役——
  「没生成过」在读接口上不是错误，要生成走 §4.5 `/model/generate`。

**分组回执（`generation_root` 是 GPWL / GPSET 时）**

分组不拥有模型，记录取它管到的设计元素（服务端展开）。回执在单根形状上多这五格
（`handlers::group_records_body`），与 §4.5 的分组回执**同源同形**：

| 格 | 形状 | 说明 |
|---|---|---|
| `expanded_from_group` | `true` | 这一份是分组展开后的记录页 |
| `scope_refnos` | `["24381/100677", …]` | 展开到的设计元素，**斜杠形**，按前序、去重 |
| `unresolved_count` | 整数 | 展开时坏槽的条数 |
| `unresolved` | `[{via, target, reason}]` | 坏槽明细；**空表时这一格不出现**（不是 `[]`） |
| `routes` | `[{dbnum, source, model_source, model_source_reason, durable}]` | 逐库取数来源（如 `"model-database"` / `"model-memory"`）与读写路由明细（`handlers::group_records_route`）；空组为 `[]` |

`unresolved[]` 每项的字段、`via`/`target` 的下划线形、`reason` 的 7 个取值域、
「空表省略该键」与「开关关时逐字不变」的口径，与 §4.5 的分组回执**完全一致**（同一份
`handlers::unresolved_slots_json`），两个端点对同一分组给出的 `(via, target, reason)`
三元组集合必须相等（`validation-contract.md` VAL-GEN-005）。分组跨库时顶层 `dbnum` /
`model_source` / `model_source_reason` 记 `null`（各库 `source` 不同时顶层 `source` 记 `"mixed"`，逐库明细看 `routes[]`；`durable` 仅在非空且全部库均为 `database` 时为 `true`）；空组 `source` 记 `"none"`。

**多根批量（已实现，2026-09-09）**

动机：整库入口一根一次 `records` 是瓶颈（plant3d-web 母计划 §8.9：200 根预算 269 s，单次 0.5 s–4 min 长尾），
服务端一次拿一批根能把往返与逐根建连的开销一起省掉；方案 A 只在既有端点上加一个可选字段，
plant-ui 的单根调用零影响。

- 请求体加可选 `"generation_roots": ["24381/100677", "24381/100691", …]`：
  - `1..=64` 条、**不重复**；与 `generation_root` **互斥**——两个都给、都不给、空数组、超 64 条、同一根出现两次
    → `400 bad_request`（`MAX_MODEL_RECORDS_ROOTS`；判定在 `requested_generation_roots`，有单测钉着）。
  - 一批根须属**同一 dbnum**（客户端手里的根本来就出自同一次 `ensure` 解出的 `generation_roots`
    或同一次整库收集），跨库 → `400 bad_request`。于是一个响应仍只有一个 `source`。
  - plant3d-web 的口径（2026-09-09 用户拍板）：前端只吃 **`ensure` 即时生成、`records` 原样回**的数据，
    不区分也不依赖记录是从哪种介质回的；批量契约因此不对存储形态作任何承诺，`source` 等回执格
    只是可观测信息。
- 响应 `items` **平铺**：顺序 = 请求里根的顺序 × 每根现有的稳定顺序；客户端按 `owner`（就是生成根）分组，
  不需要另一层嵌套。
- 分页：`cursor` 是平铺列表的下标，**跨根连续**；`limit` 仍是总条数（`1..=5000`）；`total` 是这一批的总条数，
  `truncated` / `next_cursor` 语义与单根相同。翻页时原样带同一批 `generation_roots`（顺序也不变）。
- 响应回显 `"generation_roots": [...]`（替代单根的 `generation_root`），并多一格
  `"roots": [{"generation_root":"24381/100677","total":22}, …]`——整批逐根总数，每页都带，
  让「这根就是 0 条」显式可见，不用靠 `items` 里缺席去猜。
- 批里的根同样按祖先理解（ADR-086）：没有回执的根展成名下的生成根，一根都没有的那一项 `total = 0`、`items` 里缺席，
  **不再整批 409 `not_generated`**。
- 单响应体积：64 根 × 每根几百条，靠分页（`limit` ≤ 5000）兜住，不另设上限。
- 不动的：单根请求 / 响应形状一字不改；`/model/ensure` 不变；不新开 `model/records/batch` 端点（B 案已否）。
- `Server-Timing` 响应头（2026-11-10）：`read;dur=<毫秒>;desc="<条数> rows", total;dur=<毫秒>`。`read` 是取记录那一段
  （读库或读投影，含把行解成记录），`total` 是从进 handler 到交出响应体之前，都不含序列化与传输。浏览器开发者工具的
  Timing 面板直接显示。只加头，响应体不变。
  2026-11-11 起多一格 `conn;dur=<毫秒>;desc="<连接>"`：这次读库走的是哪条连接——`pool-<连接数>`（只读连接池，见下一条）/
  `shared`（进程那一条共享连接）/ `mixed`（两条都走过，多半是读连接上失败后重读）/ `none`（没读库，记录全在进程内投影
  里）；`dur` 是等空闲读连接的时间，已含在 `read` 里。分组请求（单根是 GPWL / GPSET）逐库取数，不报这一格。
- 库路由的冷读走只读连接池（2026-11-11，`fast_model::model_read_pool`）：后端到数据库原本只有一条连接，而数据库把同一条
  连接上的请求放在同一个任务里轮着算，前端并发几路到了库这一头仍是一句一句地算（实测一条连接上 6 句同时发与依次发一样
  慢，6 条连接各发一句快 4.2–4.6 倍）。现在另开几条连接专给本接口的冷读用，一条连接同一时刻只借给一个读，所以库里同时
  在算的冷读语句数不超过连接数。连接数由环境变量 `AIOS_MODEL_READ_CONNECTIONS` 给：缺省 `4`，上限 `16`，`0` = 不开
  （一切照旧走共享连接，回退用）；只在持久层是外部那台库（`store_mode = rocksdb`）时开，第一次有冷读时才建。读连接只发
  `SELECT`；增量批次的写入仍全部走共享连接。读连接开不出来、借不到（等 30 秒）、读失败时，这次读照旧在共享连接上重做，
  连着失败 3 次整池收掉、60 秒后重开。回的内容与共享连接上读的逐字相同（同一句 SQL，只换了连接）。8 万件的 SITE
  （ams7333 `23717/2`，531 个 ZONE、79,409 行，6 个 ZONE 同时在途）直连库实测：一条连接 7.9 s，4 条 2.4–2.8 s，6 条
  1.6–1.7 s；多开连接不抬库的内存（1–6 条量下来工作集都在 ±6 MB 内）。
- 库路由的冷读先读行上的扁平副本（2026-11-10）：`inst_relate` 行的包围盒与世界变换取 `aabb_d` / `world_trans_d`，没有副本
  的行（老行）再解引用 `aabb.d` / `world_trans.d`；游标谓词排在「有几何」的谓词之前。回的内容逐条不变，只是每行少四次
  点查。环境变量 `AIOS_MODEL_RECORDS_FLAT_READ=0` 退回旧写法（给前后对比和回退用）。实测与依据见
  `output/model-load-20261110/a6-measure/`。
- 实现说明：所属库逐根解（`dbnum_for_roots`，跨库 400）→ 一次 `route_for(dbnum)` → 内存形态先按 receipt 收齐缺的根
  再决定 409 → 逐根取记录（库形态 `model_record_reader::records_of_root`，内存形态投影 → `GeomInstQuery`）→
  `page_records_across_roots` 平铺切页（单根 = 一根的特例，切页与原来逐字相同）。单测：
  `model_records_request_takes_exactly_one_root_form_and_bounds_the_batch`、
  `model_records_pages_flatten_across_roots_with_a_continuous_cursor`（`cargo test --lib -- web_service` 62 passed）。
  **未 live**：本机在跑的 `:9099` 是 0.1.21 出厂包，没有这段代码；起新构建后
  `curl -X POST :8022/api/v1/model/records -d '{"generation_roots":["24381/145018","24381/145052"],"limit":5}'`
  应回 `generation_roots` + `roots[]` + 平铺 `items`，单根请求回执与之前逐字段相同。

### 4.5.2B `POST /api/v1/model/lines` — 按生成根取独立 3D 线框（JSON / `PML1` 二进制流，2026-11-27）

实现 `web_service::model_lines::model_lines`；`/api/v1/health` 通过 `capabilities.model_lines = true` 宣告可用，老后端无此能力时客户端自动跳过。

- **隔离不变量**：3D 线框（`REFGLN`/`REFGAR`、`AIDLIN`/`AIDCIR`/`AIDARC`、`TRNCUR`、`SNOD`/`RNODE`/`CNODE`、目录 `LINE`/`SLINE` 与无规格中心线）存储于独立投影 `ProjectedLine`、独立内容寻址 `<line_id>.lines` 与独立持久表 `model_line`，绝不进入 `ProjectedGeometry`、`inst_relate`、`tubi_relate`、`GLOBAL_AABB_TREE`、房间归属、净距碰撞或体积表。
- **请求体（JSON）**：与 `/api/v1/model/records` 同一套身份与根校验：
  - `generation_root` 或 `generation_roots[]`（互斥，批量上限 64）；
  - `kinds?: ("grid" | "drafting_aid" | "terrain" | "node" | "centreline")[]`（缺省全类）；
  - `format?: "json" | "bin"`（缺省 `"json"`；传 `"bin"` 或请求头带 `Accept: application/octet-stream` 时返回 8 字节对齐 `PML1` 二进制流）；
  - `include_points?: boolean`（JSON 模式缺省 `true`）。
- **JSON 响应**：返回 `{ source, dbnum, generation_root | generation_roots + roots[], total_entries, total_segments, items[] }`。
- **二进制流响应（`application/octet-stream`，小端 8 字节对齐，前端可零拷贝直建 `Float32Array`）**：
  - 流头（16 B）：`"PML1"` | `u16 version=1` | `u16 flags=0` | `u32 group_count` | `u32 total_segments`；
  - 每组帧（按 `(root, kind)` 聚合）：`u8 kind_code (0..4)` | `u8 root_len` | `u16 reserved(0)` | `u32 entry_count` | `u32 segment_count` | `u32 dbnum` | `[f32; 6] world_bounds`（共 40 B）+ `root` UTF-8 补零至 8 B + `segment_count * 6 * f32` 世界系端点（mm，每段 24 B 天然 8 B 对齐）；
  - 流尾（8 B）：`"PMLE"` | `u32 group_count`。

### 4.5.3 `GET /api/v1/node/model-status` — 节点模型状态与生成预检（只读、不落库，ADR-099，2026-11-10）

- 为什么有它：前端显示一个节点（含 SITE / ZONE）之前和之后，要知道三件事——这个节点下的模型**生成过没有**、
  **是不是最新**、**要生成的话有多少**。此前只能拼：库一级看 `/dbnums`，节点一级看 `node/versions`，生成过没有
  只能整库枚举 `dbnums/{dbnum}/model/roots`（15–40 秒）。这条路一次回答，并且未初始化的库也答得出。
- 它是**按需算的派生量**：从水位行、库文件的会话链、进程内的回执与账本、任务登记表现算；不建表、不写任何东西、
  不进任何放行判据（生成、增量规划、水位都不读它）。只读 `GET`。
- 实现在 `fast_model::node_model_status`（判定）与 `web_service::node_model_status`（HTTP）。

**请求**

`GET /api/v1/node/model-status?refno=24381/535`

| 参数 | 要求 |
|---|---|
| `refno` | 必填。`a/b` 或 `a_b`。任意节点：SITE、ZONE、生成单元的根、生成单元里面的构件 |
| 身份字段 | 可省，同 §3 |

不需要 `dbnum`：所属的库由服务端从 `refno` 解出，回在 `dbnum` 里。

**响应 200**

```json
{ "refno": "24381/535", "noun": "SITE", "dbnum": 7997, "unit_root": null,
  "verdict": "partial", "verdict_reason": null,
  "library": {
    "file_latest_sesno": 447, "file_latest_time": "2026-11-09T10:12:00+08:00",
    "applied_sesno": 0, "model_sesno": 0, "model_sesno_time": null, "initialized": false,
    "model_verdict": "not_judged", "model_verdict_reason": "data_watermark_unestablished",
    "model_source": "memory", "model_source_reason": "data_watermark_unestablished",
    "data_batch_running": false, "model_task_running": false, "in_watch_scope": true },
  "units": { "total": 12, "generated": 5, "missing": 7, "failed": 0, "lagging": 0, "exact": true },
  "generated_at": { "sesno_min": 447, "sesno_max": 447,
                    "time_min": "2026-11-09T10:12:00+08:00", "time_max": "2026-11-09T10:12:00+08:00",
                    "basis": "own_generation" },
  "changes": null,
  "precheck": { "units_to_generate": 7, "needs_confirm": false, "confirm_threshold_units": 20 },
  "data_ingest": { "enabled": true, "libraries": [ {
    "dbnum": 7997, "verdict": "missing", "missing_reason": "never_ingested", "checked": 0, "missing": 0, "truncated": false,
    "action": "would_enqueue", "intent": "first_import", "task_id": null, "prerequisites": [],
    "released_under_pause": false, "reason": null,
    "message": "这个库没有入库数据，可以先解析保存（首次导入，整库）",
    "applied_sesno": 0, "file_latest_sesno": 447, "last_failure": null } ] },
  "cached": false, "elapsed_ms": 41 }
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `refno` / `noun` / `dbnum` | string / string / number | 请求的节点（`a/b`）、它的类型、所属的库 |
| `unit_root` | string \| null | 请求的节点在某个生成单元**之内**（BRAN 里的一个 VALV）时，是那个单元的根；此时下面的数字说的都是这一个单元。其余情形 `null` |
| `verdict` | string | 总判定，七个值之一，见下表 |
| `verdict_reason` | string \| null | 判定的原因码，见下表；没有可说的为 `null` |
| `library` | object | 所属库的事实，见下 |
| `units` | object | 子树里生成单元的计数，见下 |
| `generated_at` | object \| null | 已生成的那部分对应到哪些会话；`units.generated = 0` 时为 `null` |
| `changes` | object \| null | 生成之后到库文件最新之间，这个节点下变了什么；不需要比（没有已生成的单元，或它们都已对应到库文件最新）时为 `null` |
| `precheck` | object | 生成预检 |
| `data_ingest` | object | 节点缺数据时要不要先解析保存（2026-11-19，Spec 041），见下；老后端没有这一块 |
| `cached` | bool | 这一次没有做文件侧的计算（根清单与差分都命中了进程内缓存） |
| `elapsed_ms` | number | 服务端用时 |
| `warnings` | string[] | 至多 20 条；空时不出现 |

`library`（数值与 `GET /api/v1/dbnums` 那一行同源、同义，§4.7）：

| 字段 | 说明 |
|---|---|
| `file_latest_sesno` / `file_latest_time` | 库文件最新会话与它的保存时刻（时刻读不出为 `null`）。读的是库文件头上此刻的数，与 `GET /api/v1/dbnums` 两种形态的 `file_latest_sesno` 是同一个数（§4.7「两种形态的一致性」；2026-11-11 之前全量形态报的是登记表里上次扫描的旧观察值，对被排除的库会偏小） |
| `applied_sesno` | 数据水位。读透形态与未初始化的库是 0 |
| `model_sesno` / `model_sesno_time` | 模型水位与它对应的保存时刻。0 = 从没追平过 |
| `initialized` | 这个库有没有建立过数据水位 |
| `model_verdict` / `model_verdict_reason` | 库级判决 `in_sync` / `lagging` / `not_judged`，与 `/dbnums` 同一个函数算出 |
| `model_source` / `model_source_reason` | 这个库的模型从哪读：`database` / `memory`，及落在 `memory` 的原因（§4.12） |
| `data_batch_running` | 这个库此刻有数据批次任务在跑 |
| `model_task_running` | 这个库此刻有整库模型任务在跑（`dbnums/{dbnum}/model/ensure`、整库重建） |
| `in_watch_scope` | 这个库在不在本进程的监听范围里。不在的库 `update/execute` 会拒绝 |

`units`（「生成单元」= `/model/generate` 对这个节点会枚举出的生成根，同一段遍历）：

| 字段 | 说明 |
|---|---|
| `total` | 子树里（库文件最新会话上）的生成单元数。恒有 `total = generated + missing + failed` |
| `generated` | 有模型的单元数。判据见「一个单元算不算已生成」 |
| `missing` | 没有模型的单元数 |
| `failed` | 最近一次生成失败、还没重新成功的单元数（含已放弃的）。它们的旧模型不可信，不算已生成 |
| `lagging` | 已生成的单元里，生成之后被改到了的个数（`lagging ≤ generated`）。判据见「落后」 |
| `exact` | `lagging` 与 `missing` 是不是精确的。`false` 的三种情形见「落后」末尾 |

`generated_at`：

| 字段 | 说明 |
|---|---|
| `sesno_min` / `sesno_max` | 已生成的单元各自对应到的会话里，最小的和最大的 |
| `time_min` / `time_max` | 这两个会话的保存时刻；读不出为 `null` |
| `basis` | `library_watermark`：全部靠库的模型水位担保（已初始化的库的常态，两个号都等于 `library.model_sesno`）；`own_generation`：全部是本进程按需生成的（未初始化的库）；`mixed`：两种都有 |

`changes`（比的是从 `from_sesno` 到 `to_sesno` 的**净**差分；数字与 `GET /api/v1/node/diff-summary?a=<from>&b=<to>&scope=subtree`
对同一个节点的回执相同，§4.15.6）：

| 字段 | 说明 |
|---|---|
| `from_sesno` | 比较的起点：已生成的单元对应到的会话里最早的那个（就是 `generated_at.sesno_min`） |
| `to_sesno` | 比较的终点：`library.file_latest_sesno` |
| `units_changed` | 这一段里有几何变化的交付单元数（含新增的、被删的），等于 `diff-summary` 的 `units.changed` |
| `units_added` / `units_removed` | 其中新增的、被删的单元数 |
| `elements` | 元素级计数 `{added, deleted, modified, noop}`，等于 `diff-summary` 的 `elements`。`noop` = 记录改了但不影响几何 |
| `unattributed` | 有不属于任何生成单元的构件发生了几何变化（例如 ZONE 自己挪了位置），这类变化算不到某个单元头上 |

`precheck`：

| 字段 | 说明 |
|---|---|
| `units_to_generate` | 对这个节点发一次不带 `force` 的 `/model/generate` 至少要生成的单元数：`missing + failed` |
| `needs_confirm` | 要不要先让人确认：`阈值 > 0 且 units_to_generate > 阈值` |
| `confirm_threshold_units` | 阈值。与 §4.15.6 是同一个（环境变量 `MODEL_HISTORY_CONFIRM_UNITS`，缺省 20，0 = 从不要求确认） |

`data_ingest`（2026-11-19，Spec 041，ADR-103）：节点所在的库里有没有这个节点的入库数据；缺的话，人确认之后能不能经
§4.5.4 排一次整库入库。只读：不入队，不动水位、失败账、队列与暂停标志；查询失败报「没查成」，不让预检本身失败。
前端只在 `action = would_enqueue` 时问人（「先解析保存 / 直接生成 / 取消」），人选「先解析保存」才调 §4.5.4；
`/model/generate` 照常生成显示，不等入库。老后端没有这一块：客户端按「不问、只生成模型」处理。

| 字段 | 说明 |
|---|---|
| `enabled` | 开关 `node_generate_data_ingest`（§4.1 `node_generate_ingest.enabled`） |
| `libraries` | 现在恒为一条：节点所在的库。形状见下表，§4.5.4 的回执同一个形状 |

`libraries[]`：

| 字段 | 说明 |
|---|---|
| `dbnum` | 库号 |
| `verdict` | `present`（行都在；只是版本旧也算在）/ `missing` / `unknown`（没查成：读水位或点查失败、5 秒内没有结果；不当有，也不当没有）/ `not_applicable`（读透形态，不入库）/ `disabled`（开关关着） |
| `missing_reason` | `missing` 时：`never_ingested`（没有数据版本；或有数据版本、库里却一行 `pe` 都没有——按首次导入排）/ `node_rows_missing`（入过库，但选中节点或生成根在库里查不到 `pe` 行——按增量排）；其余为 `null` |
| `checked` / `missing` / `truncated` | 点查了几个记录号（选中节点 + 生成根，去重后最多 2000 个）、缺几个、有没有因为上限没查全。没点查时（从没入库、没查成、不适用、关着）为 0 / 0 / `false` |
| `action` | 见下表 |
| `intent` | `first_import` / `incremental` / `reinitialize`（落到的那条批次是整库重建——重启恢复、回退检出或人工重新解析排的；并进去的也按整库重建跑）；不用排时为 `null` |
| `task_id` | 在跑 / 排着 / 会并入的那条任务；§4.5.4 排上后是新排或并入的那条 |
| `prerequisites` | §4.5.4 随这次带出或并入的系统库批次 `[{dbnum, task_id}]`；预检里恒为 `[]` |
| `released_under_pause` | 队列暂停中、这个库的行带着节点标记被放行 |
| `reason` | `action = not_enqueued` 时的原因码，见下表；其余为 `null` |
| `message` | 给人看的一句话，前端状态条原样显示 |
| `applied_sesno` | 读到的库内数据版本；没读成为 `null` |
| `file_latest_sesno` | 库文件最新会话，与 `library.file_latest_sesno` 是同一个数 |
| `last_failure` | 失败账上这个库的那一页 `{reason, at, cause, streak, parked}`：`cause` 与 `/health.batch_failures.<dbnum>.cause` 同一个词，`parked` = 按巡检的规矩此刻已停自动重跑；没有失败为 `null` |

| `action` | 何时 |
|---|---|
| `would_enqueue` | 只在预检里：缺数据，各道只读检查都过了，人确认后 §4.5.4 会去排 |
| `enqueued` | 只在 §4.5.4：排上了（新排一行，或并入这个库被暂停 / 挂起挡着的排队行） |
| `already_queued` / `already_running` | 这个库已有批次排着 / 在跑，不再排一条；`task_id` 指向它 |
| `not_enqueued` | 缺数据却排不了，原因见 `reason` |
| `none` | 不用排：数据在、没查成、读透形态、开关关着 |

只读检查的顺序固定，有结论就停：判定 → 这个库的队列行（在跑的 → `already_running`；排着、并且带着节点标记或没被暂停 /
挂起挡着的 → `already_queued`；被挡着的记下，入队时并进去）→ 失败账（已停自动重跑）→「已是最新却缺行」→ 房间初始化门
（不放宽）→ 执行范围 → 增量开关。失败账每次都窥一眼，带出 `last_failure`，不改它。

`reason`（逐一可辨。前八个预检与 §4.5.4 都可能有；后七个要到扫描工程目录、入队时才知道，只在 §4.5.4 的回执里）：

| 值 | 含义 |
|---|---|
| `parked_after_failures` | 这个库的入库此前连续失败、已停自动重跑。这里不重试、不清失败账；修好原因后在部署面板按库执行 |
| `up_to_date_rows_missing` | 库内数据版本已是文件最新，却缺这个节点的行。要补得由人发起重新解析，这里不自动清库重建 |
| `room_init_loading` / `room_init_degraded` / `room_init_blocked` | 房间参照模型正在初始化（等它完成后再排）/ 有缺口（没人确认之前不入队）/ 初始化受阻 |
| `out_of_scope` / `scope_unresolved` | 这个库不在本期执行范围内 / 解不出本期执行范围。范围与扫描入队同一个谓词：MDB 没声明、`watch_dbnums` 监听限定、`--debug-dbnum` 调试限定、别的项目的库都算；`message` 里带是哪一道门（与 §4.7 的 `excluded_detail` 同一句，都经 `AiosDBManager::exclusion`）。被限定划掉的库不报 `no_candidate_file`（2026-11-20，T603） |
| `data_incremental_off` | 数据增量消费已关（`data_incremental = false`），排了也不会跑 |
| `no_candidate_file` / `duplicate_files` | 工程目录里没找到这个库的文件 / 这个库号对应了不止一个文件 |
| `file_identity_blocked` / `file_rolled_back` / `file_unreadable` | 库文件身份异常 / 库文件回退了（这里不自动清库重建，请人工处理）/ 库文件读不开 |
| `watermark_unreadable` | 这个库的入库状态（水位、扫描观察、有没有数据）读写失败 |
| `prerequisite_blocked` | 前置的系统库过不去，这次一行都不排；`message` 里点名是哪个库、为什么 |

**总判定**（`verdict`，从上到下第一条成立的为准）：

| 值 | 含义 | 何时 | `verdict_reason` |
|---|---|---|---|
| `unknown` | 未知 | 判不了：两枚水位失配或读不到（库里那份不可信） | `watermarks_inconsistent` / `model_watermark_unavailable` |
| `updating` | 更新中 | 这个库此刻正在被写：`data_batch_running` 或 `model_task_running` | `data_batch_running` / `model_task_running` |
| `unknown` | 未知 | 判不了：要比的那一段差分算不出来（会话不在链上、超时） | `changes_unreadable` |
| `empty` | 没有生成单元 | `units.total = 0`：这个节点下没有任何会产出模型的东西，不需要生成 | `null` |
| `not_generated` | 未生成 | `units.generated = 0` | `null` |
| `partial` | 部分生成 | `0 < units.generated < units.total` | `null` |
| `lagging` | 落后 | 全部生成过，但生成之后这个节点下有影响模型的改动 | `units_changed`（`units.lagging > 0`）/ `other_changes`（只有归不到单元上的变化或被删的单元） |
| `latest` | 最新 | 全部生成过，生成之后这个节点下没有影响模型的改动 | `null` |

`unknown` 与 `updating` 时其余字段照常给出、按读到的事实计数，只是不下「最新 / 落后」的结论。

**一个单元算不算已生成**（与 `/model/records` 读得到读不到是同一套依据）：

1. 进程内账本里这个单元最近一次生成失败、还没重新成功 → `failed`。
2. 进程内投影里有它的回执 → `generated`，对应到的会话是回执的生成会话。
3. 库里的整库模型读得到（`model_source = database`，或 `memory` 且原因是 `model_lagging` / `initialization_publishing`，
   并且 `model_sesno > 0`），而这个单元在 `model_sesno` 那个会话上已经存在 → `generated`，对应到 `model_sesno`。
   模型水位的意思就是「到这个会话为止每个生成单元都已生成并落库」（ADR-079）。回执比水位旧的单元也对应到水位：
   它没被之后的批次碰过，那份模型到水位仍然有效。
4. 其余 → `missing`。包括：未初始化的库里本进程没生成过的单元；模型水位之后才新建、还没人生成的单元。

后端重启后回执和账本都是空的：已初始化的库仍按第 3 条答；未初始化的库回到全部 `missing`——它们的模型本来就只在
进程内存里，重启即失。

**落后**（用户 2026-11-10 定的口径）：只有生成之后**真的有会话改到了这个节点下面的构件**——网格变、位置变、新增、
删除——才算落后。E3D 登录产生的记账会话、只改名字或描述的修改都不算。所以库文件比模型水位新，不等于节点落后。

- 算法：对每个已生成的单元，取它对应到的会话 V；V 等于库文件最新就不用比。否则做一次 V → 库文件最新的净差分
  （与 `node/diff-summary` 同一份计算，影响判定用的是生成那条路自己的那把尺子），落在某个单元名下的几何变化把那个
  单元记为 `lagging`。
- 净差分：先改后改回、净结果没变的不算。
- 这把尺子只看**节点子树里的记录**。两类情形它看不到，要等下一次数据批次由增量规划器裁决：上级节点挪了位置
  （查 ZONE 时 SITE 动了）；跨节点的级联（连接对端、电缆端点、设计引用）。
- `units.exact = false`：归不到单元上的变化被截断（`diff-summary` 每组最多列 500 行）；已生成的单元对应到 4 个以上
  不同的会话（只比最早和最近的几段，其余按最早那一段算，可能多报）；或者要比的那一段差分算不出来
  （`verdict_reason = changes_unreadable`，此时 `changes` 为 `null`）。
- 「生成单元」比「交付单元」宽：交付单元（BRAN / HANG / SUPPO / EQUI 等）之外，不在任何交付单元下、自己有模型的构件
  也各成一个生成单元（结构件多半如此）。`units.*` 数的是生成单元；`changes.units_changed` 数的是交付单元（与
  `diff-summary` 同口径）。后一类生成单元**内部**的改动算不到它头上，记在 `changes.unattributed`，节点照样判 `lagging`
  （`verdict_reason = other_changes`）。本机实测：1112 的 SITE `9304/2` 有 18 个生成单元、0 个交付单元；7999 的
  `24383/80211` 是 3362 对 910；7333 的 `23717/2` 是 12433 对 12433。

**与别的接口的关系**

- `latest` **不保证** `/model/generate` 会跳过：它在库水位落后于库文件、或后端重启过时会把根整根重算一遍
  （§4.5，ADR-089）。所以不要拿 generate 去「刷新到最新」。已初始化的库追到最新走 `POST /api/v1/update/execute`
  （只重算被改到的根，并推进水位）；未初始化的库才对节点发不带 `force` 的 generate。
- `node/versions?since_sesno=<model_sesno>` 没有非 `noop` 的行 ⇒ 这里一定不是 `lagging`。反过来不一定：那张表逐会话
  算，先改后改回会各记一行，这里按净差分不算。
- 分组（GPWL / GPSET）不展开：对分组问会回 `empty`。要看成员请逐个问。
- 范围强制重生成（右键「重新生成模型」）进行到一半时不单列 `updating`，按当时读到的计数回（通常是 `partial`）。

**错误**（信封同 §3，码沿用 §4.15 那一族）

| HTTP | code | 场景 |
|---|---|---|
| 400 | `INVALID_REFNO` | `refno` 缺失或解不出 |
| 404 | `REFNO_NOT_FOUND` | 库文件最新会话上没有这个元素；或它解出的库不在当前 MDB、不是设计库 |
| 503 | `SOURCE_NOT_FOUND` | 库文件打不开，或水位读不到（数据库暂时不可用） |
| 500 | `internal` | 其余 |

**缓存与代价**

- 进程内缓存两类**只由库文件决定**的中间结果：子树的生成单元清单；一段会话之间的净差分。键里带库文件指纹
  （路径 + 长度 + 修改时刻），文件一动就失效；各最多 256 项，满了整体清空；重启即失。
- 水位、回执、账本、任务登记每次现读，不缓存——它们变了，下一次请求就看得到。
- 库文件已经追平（`model_sesno = file_latest_sesno`）时不做差分。

### 4.5.4 `POST /api/v1/node/data-ingest` — 人确认后带出节点所属库整库入库（2026-11-19，Spec 041，ADR-103）

- 为什么有它：在模型树上生成一个节点的模型时，它所在的库若还没解析进数据库（或缺这个节点的行），生成走「只写内存」的路，
  库里没有 `pe` / 属性 / 属主边。§4.5.3 的 `data_ingest` 报 `would_enqueue` 时前端先问人，人选「先解析保存」才调这一条，
  把**整个库**排进数据批次队列（ADR-011 那一条）；模型照常经 §4.5 生成显示，不等入库。
- 排的是整库，走人工执行（§4.3）同一份扫描与入队：同一套门（执行范围、文件身份、房间初始化、系统库先行），结果与按库初始化
  相同。与人工入口不同的五处：不清失败账、不放开模型重试、已停自动重跑的库不重试、文件回退不清库（只报
  `file_rolled_back`）、按库给结构化回执；目标库或任何一个前置系统库过不去，就一行不排。
- 队列暂停（§4.8）时只放行这个库带节点标记的行，以及阶段早于它的系统库行，别的行照旧不出队；持久化的暂停标志不改，
  做完队列仍是暂停。标记只在内存里：后端重启后不再放行，这一行按暂停照旧排着；再确认一次会重新打上。
- 只有这一条排节点来源的入库。节点生成（§4.5）本身不判、不排、回执不变；显示查询、整库模型接口、启动续跑、增量与
  初始化内部的生成也都不排。

**请求**

`POST /api/v1/node/data-ingest`，JSON 体：`{ "refno": "24381/535" }`

| 字段 | 要求 |
|---|---|
| `refno` | 必填。`a/b` 或 `a_b`，任意节点（同 §4.5.3）。只带一个节点，所属的库由服务端解出 |
| 身份字段 | 可省，同 §3。执行范围按这里的 MDB 判 |

**响应 200**：开关关着、读透形态、排不了、已在排 / 在跑，都回 200，结论在 `data_ingest.libraries[0]`（形状同 §4.5.3 的
`data_ingest`）：

```json
{ "refno": "24381/535", "dbnum": 7997,
  "data_ingest": { "enabled": true, "libraries": [ {
    "dbnum": 7997, "verdict": "missing", "missing_reason": "never_ingested", "checked": 0, "missing": 0, "truncated": false,
    "action": "enqueued", "intent": "first_import", "task_id": "db-20261119-153012-a1b2",
    "prerequisites": [ { "dbnum": 8191, "task_id": "db-20261119-153012-c3d4" } ],
    "released_under_pause": true, "reason": null,
    "message": "这个库没有入库数据，已排入库（首次导入，整库，任务 db-20261119-153012-a1b2）；一并带出前置库 8191（任务 db-20261119-153012-c3d4）；队列暂停中，节点带出的这几批照样放行，其余批次仍等恢复",
    "applied_sesno": 0, "file_latest_sesno": 447, "last_failure": null } ] } }
```

- 判定与只读检查和 §4.5.3 同一份、同一顺序；走到「可以排」才扫描入队，排上报 `enqueued`。这里不会出现 `would_enqueue`。
- `enqueued` 时 `task_id` 是新排的一行，或并入的那一行（被暂停 / 挂起挡着、没带标记的排队行：并进去并打上标记）。区间已被
  在跑 / 排着的批次覆盖时报 `already_queued` / `already_running`。`intent` 照落到的那一行报：并进整库重建的报 `reinitialize`。
- `prerequisites` 是这次一并带出或并入的系统库批次（第一次入库时系统库先行，ADR-025）。
- 扫描之后才知道的门（找不到文件、同号多文件、文件身份、回退、读不开、入库状态读写、前置系统库）只在这里出现。
- 不重复：同一库已有在排 / 在跑的行时不再排，回执指向那条任务；连着点几次也只有一条。
- 进度看 §4.4 的任务行（`data_progress`、`units_done` / `total_units` / `units_failed`）或 §4.8 的队列快照；
  `/health.node_generate_ingest`（§4.1）列出此刻带着节点标记的库与最近几次判定。

**错误**（信封同 §3；与 §4.5.3 同一套解析与映射）

| HTTP | code | 场景 |
|---|---|---|
| 400 | `INVALID_REFNO` | `refno` 缺失、为空或解不出 |
| 404 | `REFNO_NOT_FOUND` | 库文件最新会话上没有这个元素；或它解出的库不在当前 MDB、不是设计库 |
| 503 | `SOURCE_NOT_FOUND` | 直读树或库文件打不开 |
| 500 | `internal` | 其余 |

请求体不是 JSON（或没带 `Content-Type: application/json`）时由框架直接回 4xx，不带信封。旧后端没有这条路由（裸 404）：
客户端按「排不了」处理，模型照常生成。

### 4.6 `GET /api/v1/update/pending-units` — 待重试模型单元（已退役，ADR-072 D5）

> **已退役（ADR-072 D5）**：pending 表整表退役，本节与 §4.6.1 两条路由已从路由表卸下（`src/web_service/mod.rs:541`
> 注释）；服务端不再注册这两个路径，现在请求它们得到什么**未核**。以下为原描述，仅供追溯。

- 映射：`load_pending_model_units()`，响应 `{ "units": [...] }`，元素为 `PendingModelUnit` 原样。

### 4.6.1 `POST /api/v1/update/pending-units/retry` — 显式复活一个待重试单元（已退役，ADR-072 D5）

- 请求：`{ "action": "regen_root", "target_refno": "24381/100677" }`。
- 只允许操作已经存在的 `(action, target_refno)` pending；不存在返回 `404 not_found`，
  不根据请求凭空创建任务。
- 在一个原子更新中执行 `revision += 1`、`attempts = 0`、清除 `last_error` 并恢复 pending，
  返回 `202 { "action": "...", "target_refno": "...", "status": "pending" }`。
  正在执行旧 revision 的 worker 随后不能删除或标记这条已复活记录。
- 不提供批量重试；新数据触发仍走正常 enqueue，不调用本端点。

### 4.7 `GET /api/v1/dbnums` — 水位状态 + 阻断/排除（rollout 服务端第 8 项）
- 映射：`AiosDBManager::dbnum_statuses(project)`（登记表 ∪ 项目扫描；只读头部与
  最新会话号，不收集增量窗口）。可选 `?project=`，缺省当前项目。
- **引导形状**（2026-10-22；读透形态下不读水位表，只回骨架那几格）：身份三件套**一个都不带**时走廉价支——不扫项目目录、不碰
  源文件，只把「有哪几个库」说出来，外加**不扫目录也拿得到**的那几格：两枚水位
  （`applied_sesno` / `file_latest_sesno`）、`initialized`、模型判决那一组
  （`model_sesno` / `model_verdict` / 四格根数）与 `model_source`。回执多一格
  `"summary": true` 与 `snapshot_epoch`。队列面板按 1–5 秒一拍，拿的就是这一份；库行
  「重算模型（整库）」「清理模型（整库）」据 `initialized` 判灰，所以那一格**必须**在。
  2026-11-11 起还带 `excluded` / `excluded_reason` / `excluded_detail`（与全量形态同一个谓词、同一套代号，
  见下「两种形态的一致性」）；`not_in_project` 恒为 `false`（这一份只列有文件的库）。
  持久库两种视图均可带 `rebuild_request` 和 `room_pending_reason`。房间待核对时轻量视图也返回 `room_alignment.current=false`。
  通常不补 `blocked` / `anomaly` / `write_state` / `room_alignment` / `cached_pe_rows`
  ——它们要扫源文件、拿登记身份对现场文件才答得出来，缺席时客户端按 `false` / 不画处理。
  要全量就带上身份三件套（本项目全量实测约 50 s；监听名单收窄到 5 个库的现场 2026-11-11 实测约 5 s）。
  引导形状的行集是模型树骨架钉的 MDB 元素库（`direct_tree` `element_databases`）——SYST/COMM 等 meta 库不是 MDB
  成员，即使已被监听并有水位也不在这一份里出现；它们的水位在 `dbnum_watermark` 表里照常落账（2026-11-17）。
- **两种形态的一致性**（2026-11-11）：同一个库在两种形态里都有行时，下面这些格是同一个答案——
  - `file_latest_sesno` / `file_size`：**库文件头上此刻的数**。引导形状读模型树骨架钉的会话；全量形态读 MDB 成员
    绑定的那份文件的头（`model_source::latest_source_version_of_file`，与 §4.5.3 节点模型状态的
    `library.file_latest_sesno` 同一个函数），不是成员的库（目录库、系统库、补充名单里的库）取这一趟扫描读到的头，
    都拿不到才退回登记表里上次扫描的观察值并在 `warnings` 里说明。此前全量形态一律报登记表里的观察值：被监听名单
    排除的库不再被扫，那个数就停在排除之前（现场 1112 / 7999 / 7333 报 739 / 219 / 1724，文件已到 748 / 236 / 1732）。
  - `db_type` / `file_name` / `file_path`：登记行没有文件身份时（只被房间盖章一类的写入碰过、从没被扫描登记过的库）
    取 MDB 成员绑定的那份文件，于是这些行在全量形态里同样带模型判决与 `room_alignment`。
  - `applied_sesno` / `initialized` / `model_*` / `model_source*`：同一趟水位读（本来就一致）。
  - `excluded` / `excluded_reason` / `excluded_detail`：见下面 `excluded` 那一条。
  全量形态独有的行（不在当前 MDB 里的登记行、目录库、系统库）不受影响。MDB 声明了、成员绑定里有文件、却因为被排除
  而没被扫到也没登记过的库，全量形态现在按「排除」报并带上身份与文件最新会话号，不再报成 `not_in_project`。
- 响应：`{ "dbnums": [...], "warnings": [...] }`，每行：

```json
{ "dbnum": 8003, "db_type": "DESI", "file_name": "ams8003_0001", "file_path": "...",
  "file_size": 57948160, "file_latest_sesno": 812, "applied_sesno": 1005,
  "model_sesno": 1001, "model_sesno_time": "2026-09-06T10:15:00+08:00",
  "model_caught_up_at": null,
  "model_verdict": "lagging", "model_verdict_reason": null,
  "model_caught_up_roots": 956, "model_chasing_roots": 1,
  "model_dead_roots": 0, "model_lazy_roots": 12,
  "initialized": true,
  "write_state": { "status": "finished", "start_sesno": 1001, "end_sesno": 1005,
                   "intent": "apply_window",
                   "started_at": "2026-09-10T17:02:11+08:00",
                   "finished_at": "2026-09-10T17:06:48+08:00" },
  "room_alignment": { "generation": "efd4ebe1…", "resident_generation": "efd4ebe1…",
                      "current": true },
  "anomaly": { "kind": "rollback", "file_latest_sesno": 812, "applied_sesno": 1005 },
  "blocked": false, "excluded": false, "excluded_reason": null, "excluded_detail": null }
```

- `write_state`（2026-09-10，ADR-072 D1）：**这个库有没有一次没写完的任务**。它不回答
  「欠什么」——欠什么仍由两枚水位回答。一库一行（`dbnum_write_state:{dbnum}`），任务第一笔
  写库之前置 `writing{S,T}`，任务收尾那一笔与两枚水位同事务置 `finished`（行留着，不删）。

  | 字段 | 类型 | 取值 / 含义 |
  |---|---|---|
  | `status` | string \| null | `writing`（正在写库，或上一次死在写库中途）\| `finished`（那一次任务的写库结束了）\| `null`（这个库从没被任务写过；等价于整格缺失，见下） |
  | `start_sesno` | int ≥ 0 | 本次任务的起点 **S**。崩溃后回退删的是 `sesno > S` 的痕迹、两枚水位退回它。初始化 / 重初始化恒 `0`；`apply_window` 是任务开工时的 `applied_sesno`；`model_only` 是起点 `model_sesno` |
  | `end_sesno` | int ≥ 0 | 目标 **T**。回退之后按 `S→T` 重排 |
  | `intent` | string | `initialize` \| `apply_window` \| `model_only` \| `reinitialize`。决定回退走哪条清理路：前者与 `reinitialize` 整库清空重排，其余按 sesno 谓词删。`room_only` 随房间流程退役（§4.7.2），不再作为取值出现 |
  | `started_at` | RFC3339 \| null | 置 `writing` 的时刻 |
  | `finished_at` | RFC3339 \| null | 置 `finished` 的时刻；`status = writing` 时恒 `null` |

  **整格缺失 / `status: null` 是同一件事**：这个库从没被任务写过，或上一次回退把标记行删掉了、
  下一次任务还没开工。两种形态客户端都要认，处置一样——那一栏留空，**别退回 `finished` 再据此
  画绿灯**。

- `room_alignment`（2026-09-16，ADR-073 D14）：**这个库的房间边整库对齐到哪一代常驻房间模型**。
  它是「`e3d.room.lookup` 为什么对这个库回 `not_computed`」的唯一出处：进程内没有该根的发布 ACK 时
  （ACK 不持久，落盘形态冷重启后一条都没有），那一层就是查询的就绪判据（§4.7.2）。**DESI 行才有**，
  其余整格缺失。

  | 字段 | 类型 | 取值 / 含义 |
  |---|---|---|
  | `generation` | string \| null | 库上那一格（`dbnum_watermark.model_room_generation`）。`null` = 从没整库对齐过：旧行、关着房间开关生成的、或这个库一路只跑过普通增量窗口（它们按 D14 不盖这一格） |
  | `resident_generation` | string \| null | 此刻本进程常驻房间模型这一代。`null` = 房间体制此刻说不出代号（开关关着 / 还在装 / `Blocked`） |
  | `current` | bool | 两者同一代且形态落盘。为真时 `e3d.room.lookup` 对这个库的根答得出 `ready_empty` / `ready_nonempty`，哪怕进程内一条 ACK 都没有；为假时那一层不成立，只能靠本进程刚发布过的根 |

  **它不是第三枚水位**：没有自己的推进规则，只随 `model_sesno` 由能替整库说话的任务同一笔盖
  （初始化 / 整库重排的 ModelOnly / 跑过整库房间重算的任务），算不了房间的进程（`room_membership=false`）盖水位时清空。
  `current: false` 而两枚水位相等是正常状态，不是告警——该库的下一个 dbnum 任务会按这一格欠着
  跑一次整库房间重算（不在投影里的根回读库上几何，2026-09-17）并把它盖上；不想等就给该库跑一次
  `POST /api/v1/dbnums/{dbnum}/model/rebuild` 或重初始化。

  `status` 与两枚水位的分工要分清：`finished` 只说「本任务的写库结束了」，**不说这个库追平了**
  ——欠什么仍由 `applied_sesno` / `model_sesno` 回答。一个模型失败的任务照样以
  `finished` 收尾（`model_sesno` 不动），那不是矛盾。反过来 `writing` 也不表示数据坏了：它只说
  「这一次写库还没结束」，启动水化段或该库下一次任务开工前会把它回退到 `start_sesno` 再从
  `start_sesno → end_sesno` 重跑。

  界面读法：`status = writing` 且这个库**不在** `/queue` 的运行行里 = 上一次死在写库中途。
  回退期间这一行会短暂缺失、两枚水位往回走、`state_revision` 已经前进——那不是异常，是回退在进行。

  字段真值以 `src/data_interface/write_state.rs` 的 `WriteState` 为准（`dbnum` 那一格是行主键，
  不重复出到 JSON 里；库里还有一个 `updated_at` 是写入时刻的运维痕迹，不进契约）。
- `model_verdict` 是双水位的唯一判决：`in_sync` 表示 `model_sesno == applied_sesno`
  且没有根仍在追赶；`lagging` 表示数据与模型暂时不同步；`not_judged` 表示当前形态
  没有可比较的两枚水位。读透形态的 reason 为 `read-through`，这是中性状态。
  **字段名与取值不变，来源换了**（ADR-072 D4）：判决此前由 `dbnum_consistency::verdict_for`
  在任务收尾之后回问库算出来，现在由水位镜像算——任务内不回读库。消费者不受影响。
- `model_sesno_time` 表示对应 E3D 保存时刻；`model_caught_up_at` 表示模型水位真正写下的
  挂钟时刻，只在 `model_verdict = in_sync` 时非空。
- `model_dead_roots` 与 `model_lazy_roots` 不阻断水位，但必须并排展示；后者为 `null`
  表示尚未观察，不等于零。
- `ref0s`：这个库拥有的全部 Ref0（升序）。`dbnum → Ref0` 是一对多（`CONTEXT.md`
  「Ref0 库归属」），这是那张归属表的反向视图，给只拿得到 refno 的客户端（浏览器）
  自己算库号用。骨架没预热过的形态下**整格不写**——不写空数组，空数组读起来是
  「这个库一个 Ref0 都没有」，那是另一句话。

- `anomaly` 七种（`FileAnomaly`，`src/data_interface/dbnum_state.rs:552-617`，按 `kind` 标签序列化；spec §文件异常；逐词见下「异常与换代词表」）：`rollback` / `path_migrated` / `type_changed` /
  `duplicate`（带 `paths[]` 交给人挑）/ `missing` / `name_changed` / `foreign_project`。`path_migrated` 不阻断；
  `rollback` 自 ADR-021（2026-08-13）起也不再表现为阻断——它转成整库重建（见下），`anomaly`
  证据（判据两端与两端保存时刻）照带，界面据此把它与普通新库区分开。
- `name_changed`（2026-10-27）：同一个 dbnum，现场文件名与登记的不同。库的身份是 dbnum + 约定文件名
  （`<三位前缀><库号>[_<四位序号>]`、`<前缀>sys/com/mis/glb`），只换目录、或母库换成它自己的 extract
  （`ams7355` → `ams7355_0001`，ADR-028）才算 `path_migrated`；其余一律当作另一份文件**跳过**：不入队、
  不清库、不改登记、连观察值也不写，`old_path` / `new_path` 随 `anomaly` 带出。它先于回退判——不拿另一份
  文件的会话号去判回退、转整库重建。
- `blocked`：阻断的库压根不入队，队列面板没有它们的行——这里是「这个库的水位为
  什么一直不动」的唯一出处。`excluded`：不在本期执行范围（增量摄入不处理它），与阻断不是一回事，界面上不许合成一行。
  判定只有一处（`increment_manager::in_scope_with`，两种形态都经 `AiosDBManager::exclusion` 问它）。
  `excluded_reason`（2026-11-11）说是哪一道门，没被排除时为 `null`：

  | `excluded_reason` | 含义 |
  |---|---|
  | `watch_dbnums` | 监听名单没点这个库（`DbOption.toml` 的 `watch_dbnums` 或启动参数 `--watch-dbnum`）。名单是人为收窄的范围：库在 MDB 里、文件也在，只是这个进程不摄入它 |
  | `debug_dbnum` | 启动参数 `--debug-dbnum` 的调试限定没点这个库 |
  | `not_declared_by_mdb` | 当前 MDB 没声明这个设计库，`extra_element_dbnums` 补充名单里也没有（2026-08-06 起范围由 MDB 定，`manual_db_nums` 一类手写名单不参与） |
  | `db_type_not_ingested` | 这种库类型不参与增量摄入；登记行没有类型、成员绑定里也找不到它时也落在这一档 |
  | `foreign_project` | 别的项目的库（库号只在项目内唯一，本库按库号做键） |

  几道门同时关着时报排在前面的那一道（次序同上表前三行，与跳过日志的分发点 `increment_manager::skip_reason`
  相同）。`excluded_detail` 是同一件事说给人听的一句，与跳过日志是同一句，监听名单的内容与来源（配置文件还是命令行）
  都在里面。被排除的库照样报得出 `file_latest_sesno`（文件此刻到了哪个会话）与两枚水位（它上次被摄入时停在哪）：
  「落后多少」算得出来，只是这个进程不会去追。读透形态不做增量摄入，两种形态下 `excluded` 恒为 `false`。
- `rollback` 的库在下一轮扫描/执行时按首次导入入队（窗口 `1..file_latest`），由 worker
  冻结点复核后整库清空重建，不再长期停留在 `blocked: true`；其余五种异常照旧阻断：`name_changed`（跳过该文件）/ `type_changed` / `duplicate` /
  `missing` / `foreign_project`（`FileAnomaly::blocks()` = 除 `path_migrated` 外全阻断，`dbnum_state.rs:627-629`；回退在查 `blocks()`
  之前已转整库重建，`blocks()` 只兜清库失败那一种，`:620-626`）。
  原 `watermark_realign` 档位与单库对齐端点（曾为 §4.9）随 ADR-021 移除。

**异常与换代词表**（两套词不是一回事：`anomaly.kind` 来自 `FileAnomaly`，`src/data_interface/dbnum_state.rs:552-617`；
`GenerationChange` 是两次观察之间发生了什么，`src/data_interface/db_generation.rs:117-140`，三种互斥、会话号为先、身份只在会话号不变时说话）：

| 词 | 所属枚举 | 判据 | 处置 |
|---|---|---|---|
| `rollback` | `FileAnomaly` | `file_latest_sesno < applied_sesno`：文件回退或被换成旧备份；带判据两端与两端保存时刻 | 转整库重建（ADR-021）；只有清库失败才停在阻断 |
| `path_migrated` | `FileAnomaly` | 同 dbnum、同库类型，路径变了、水位没退、文件身份没变：只换了目录，或母库挪到它自己的 extract 叶（`ams7355` → `ams7355_0001`，ADR-028） | **不阻断**；登记路径可自动更新 |
| `name_changed` | `FileAnomaly` | 同 dbnum，现场文件名不是登记的那一个（不是只换目录，也不是母库换成它自己的 extract）；库的身份是 dbnum + 约定文件名 | 阻断：跳过该文件——不入队、不清库、不改登记，连观察值也不写，等人处理 |
| `type_changed` | `FileAnomaly` | 同 dbnum 观察到不同的库类型 | 阻断；永不自动覆盖登记身份 |
| `duplicate` | `FileAnomaly` | 项目里多个文件同 dbnum（带 `paths[]`；由项目扫描器给出） | 阻断，不替人挑 |
| `missing` | `FileAnomaly` | 登记的文件不在登记路径上了（由项目扫描器给出） | 阻断 |
| `foreign_project` | `FileAnomaly` | 这个 dbnum 的登记行归另一个项目所有（带 `stored_project` / `observed_project`） | 阻断；连观察值都不许写 |
| `session_advanced` | `GenerationChange` | 会话号变大，且新会话不是踩在比上次更旧的会话上：正常 `SAVEWORK`（文件身份通常也变，但不是判据） | 正常增量 |
| `rolled_back` | `GenerationChange` | 内容回到更旧的会话：会话号变小（整份恢复 / 换成旧备份），或会话号变大但新页 `BASESN` 低于上次观察到的会话号（BACKTRACK 后 SAVEWORK） | 已生成的 roots 全部按新会话重生成，不能拿旧凭证当覆盖 |
| `file_replaced` | `GenerationChange` | 会话号不变、文件身份变了：路径上换了另一个文件 | 冻住的 `sesno` 从此指向另一个文件里的同号会话，清空该 dbnum 的一切缓存与 pin |

`name_changed` 与 `file_replaced` 分列，不可混读：

| | `name_changed` | `file_replaced` |
|---|---|---|
| 所属 | `FileAnomaly`（`anomaly.kind`） | `GenerationChange` |
| 看什么 | 文件**名**不是登记的那一个 | 名字没变、会话号不变，文件**身份**变了 |
| 处置 | 跳过该文件，等人处理 | 清空该 dbnum 一切缓存与 pin |

`rollback`（水位比较）与 `rolled_back`（两次观察的会话比较）同理不可互换。`GenerationChange` 的三个值是否经 HTTP / WS 对外出现：未核。
- `model_source` / `model_source_reason`：这个库的模型现在该从哪儿读（§4.12）。
- `dependency_rows` / `dependency_sesno`（2026-09-06，plan §3 D6/D7）：**目录库才有**——按 DESI 依赖入库的
  CATA 行数与它们按哪一版目录文件渲染（`cata_dependency_state:{dbnum}`，不是水位、不进 `applied_sesno`）。
  `dependency_rows` 是**累计送入**的依赖行数（`Fresh` 命中已有行也计，版本前移的 `Replace` 重渲不计），是量级
  不是精确行数；要精确数就对子查询计数：`SELECT count() FROM (SELECT id FROM pe WHERE dbnum = … AND dependency = true) GROUP ALL`。
  不能直接对 `pe` 写 `count() … WHERE dbnum = … AND dependency = true GROUP ALL`：SurrealDB 2.1.4 命中 `pe_dbnum_noun`
  时只算索引键上的条件，`dependency = true` 被丢掉，得到的是整个库的行数（见 `common.surql` 里那句索引的注释）。
  没有依赖行的库**整格不写**——写 0 读起来像「一个依赖都没有」，那是另一句话。
- 旧字段是新形状的子集，既有消费者不受影响。

#### 4.7.1 随发布阶段退役的格（ADR-072 D4/D5，2026-09-10）

发布阶段（文件轮次屏障）与第二条异步账整体退役之后，下面这些格**从回执与 `/dbnums` 里消失**。
它们不是改名、不是置空，是不再出现——客户端读不到就是读不到，按「没有这一格」处理，
别退回默认值再据此画状态。

| 消失的格 | 出处 | 为什么没了 |
|---|---|---|
| `file_round` / `file_round_status`（`collecting` / `pending` / `done`）、`published_version`、`published_input_manifest` | 任务回执、`/dbnums` | 屏障退役：同库单写者同步写，没有「让三条异步路看到同一版本」这回事。想知道「这一次写完没有」看 `write_state.status` |
| `model_pending` / `model_pending_status` / `model_pending_phase`、`abandoned`、`attempts` / `MAX_ATTEMPTS` 那一族 | `/dbnums`、`web/ops.html` | `model_update_pending` 整表退役。任务的单元清单就是真值；「已放弃」改由镜像的失败根集回答 |
| `model_drain_*`（`telemetry` / `page_starved` / `starved_pages`）、`drain_report`、`drain_page_progress` | `/dbnums`、WS `task_started` / `task_finished` 的 `model_drain` 分支 | 没有 drain 了（`model_drain` 已退役，ADR-072 D5）：模型随任务同步生成 |
| `spatial_pending` / `spatial_reconcile_*` / `published_spatial_version` | `/dbnums`、`/health` | 空间树随 `persist_roots_batched` 就地收敛，不再留意图行 |
| `room_published_*`（`room_published_version` / `room_topology_source`） | 房间查询面 | `room_published_inst` / `room_published_topology` / `room_topology_source` 三表退役。当时的替身是 `room_sesno`，而 `room_sesno` 本身随房间流程一并退役（§4.7.2）——整条房间查询面不再有「已发布到哪一版」这个问题 |

**不动的格**：`applied_sesno` / `model_sesno` 两枚水位、`model_verdict` /
`model_caught_up_at`（名字与取值不变，来源换镜像）、`credential_advance`、`anomaly` / `blocked` /
`excluded`、`model_source` / `model_source_reason`。契约上这一轮**只加一格 `write_state`**，
其余全是减法。

> 本节写成时水位是三枚。第三枚 `room_sesno` 与整条房间对外面随后一并退役，见 §4.7.2
> ——那是另一刀，不在 ADR-072 的账上。

##### 逐条对照表（T4 改 `handlers.rs` / `ops.html` 时按这张表判真假）

「定义点 / 消费点」一栏给的是**当前源码里 grep 得到的位置**；改完之后那一栏应当查无此项。

| 端点 · 格 | 定义点 / 消费点（grep 得到） | 数据来源 | 退役依据 | plant-ui / ops 侧处置 |
|---|---|---|---|---|
| `/health` · `model_update_pending`、`model_update_pending_observation` | `handlers.rs:771`（`sampled_model_pending_status`，:528）、`:979`、`:581` | `model_update_pending::model_pending_status()` | ADR-072 D5（整表退）；计划 C.1 第 2 行 | 整格删；「欠什么」看两枚水位 |
| `/health` · `model_drain`、`blocking_conditions` 里的 `model_drain.page_starved` | `handlers.rs:726`、`:956`、`:803`–`:804` | `model_update_pending::model_drain_telemetry_snapshot()` / `model_drain_page_starved()` | 计划 C.1 第 2 行（没有 drain 了，`model_drain` 已退役） | 整格删；`blocking_conditions` 少一档 |
| `/health` · `spatial_reconcile` | `handlers.rs:755`–`:764`、`:974`；`ops.html:1390`（`m.h.spatial_reconcile`） | `SideEffectCompensator::spatial_reconcile_status()` | ADR-072 D4（空间树随 `persist_roots_batched` 就地收敛）；计划 C.2 第 4 行 | 整格删；树是否落后看下面那两格 |
| `/health` · `spatial_tree.pending` / `published_version` / `published_input_files` / `published_input_sha256` | 已落 —— 提交 `f2bdaa21c` | 发布输入 manifest（`published_file_input`） | ADR-072 D4；计划 C.2 第 3 行 | **已退**；换成同一节新增的 `snapshot_watermarks` / `db_watermarks` 两格（快照头记的各库 `(applied, model)` 数对 vs 库里现值，不等即重建） |
| `/health` · `window_blocks` | 已落 —— 提交 `0025edaa4`（`handlers.rs` 取数与回执键）与 `588e71915`（`ops.html` 的「窗口阻断」卡、`renderStaging` 与三处读取整块删） | `staging::attempts::load_window_blocks()`（`increment_update_attempt` 的 `kind = 'window_block'` 行） | 计划 §5 R4（`staging/attempts.rs` 整文件退，`increment_update_attempt` `REMOVE TABLE`） | **已退**：ops 那三处随 R4 一起删了；写了一半的库看 `/dbnums` 每行的 `write_state`（ops.html KPI「写入中 / 未写完」） |
| 任务回执 · `file_round` / `published_version` / 文件轮次一族 | `handlers.rs:3292`–`:3307`（回执测试里的 `file_rounds` / `published_version`） | `side_effect_pending::CompletedFileRound` | ADR-072 D4/D5 | 不画 |
| 任务回执 · `model_verdict` / `model_caught_up_at` | `handlers.rs`（`/dbnums` 与 `/tasks` 两处同名） | 由 `dbnum_consistency::verdict_for` 回问库 → **改读水位镜像** | ADR-072 D4（任务内不回读库） | **名字与取值不变，照画**；只是不再等模型那一段 |
| 任务回执 · `credential_advance` | `window_root_plan::CredentialAdvanceOutcome` | 数据尾事务之后的凭证前移 | 不在本轮（d-427） | 照画 |

判真假的方法：表里每条「定义点」都能 `rg -n "<字段名>" src/web_service/handlers.rs web/ops.html`
命中；T4 / R4 改完之后同一条命令应当查无此项（`window_blocks` 那一行随 R4 在 `588e71915` 收掉）。

### 4.7.2 房间流程退役后保留的对外契约（2026-09-11 修订）

退役的是独立房间流水线，不是房间结果：`room_sesno` 一族、`room_recalc` 任务/队列、
`model_update_pending.room_phase` 与 `model_source_reason=room_lagging` 不再出现。房间归属改为
每个模型根产出的一部分，写者是 `persist_roots_batched` 的逐根事务；`room_relate`、
`room_panel_relate` 及数据库函数继续保留。

`POST /api/v1/query` 的 `tool="e3d.room.lookup"` 继续存在。它直接按
`room_relate.out = type::thing('pe', member)` 读关系边，因此 read-through kv-mem 不需要摄入
`pe` / `ATT_*` / `pe_owner` 属性行。响应保留：

- `memberships[]`、`room_membership`；
- `published_version` / `stale` / `publication_status`：版本三元组语义不变，read-through 为
  `null / null / "unsupported"`，本进程算不了房间（`room_membership=false`；2026-10-23 起不再是开关）为 `null / null / "disabled"`；
- `calculation_status`：`ready_nonempty|ready_empty|not_computed|initializing|failed|disabled`。

空 `memberships` 只有在 `calculation_status=ready_empty` 时才表示“已经计算且不属于任何房间”；
`not_computed`、`initializing` 与 `failed` 不能被客户端画成空归属。

ready 判据有两层，先进程后库上（ADR-073 D14，2026-09-16）：

1. 当前根的 `RootPublicationAck`——房间开启时还要求 ACK 匹配当前 resident generation；
2. ACK 够不着时（ACK 不持久，rocksdb 冷重启后一条都没有）看库上的整库对齐承诺
   `dbnum_watermark.model_room_generation`：与当前 resident generation 同一代，且本进程的生成根账本里
   这根没欠着。落盘形态（`AIOS_STORE_MODE=rocksdb`）才有这一层；进程内嵌 `mem://` 活不过重启，仍只认第 1 层。

两层用的是同一个代号，所以房间 / 面板真变过时两层一起作废 → `not_computed`。库上那一格由能替**整库**
说话的任务（初始化 / 整库重排的 ModelOnly / 跑过整库房间重算的任务）随 `model_sesno` 同盖，
算不了房间的进程（`room_membership=false`）盖水位时清空；普通增量窗口不动它。**它不是第三枚水位**，`DbnumStatus`
的水位仍是两枚。

plant3d-web 的 `/api/room/*` 与 `/api/room-tree/*` 属于另一套旧后端，本服务仍不实现。

### 4.7.3 `POST /api/v1/rooms/rebuild` — 重新生成房间（全库）

出处：路由 `src/web_service/mod.rs:720`；handler `rooms_rebuild`（`src/web_service/handlers.rs:1117`：占门、开回执、回 202），后台本体
`run_rooms_rebuild`（同文件 `:1226`），库内清理 `clear_room_rebuild_edges_on`（`:1172`）；回执与启动补齐在
`src/fast_model/room_reinit.rs`，装载策略在 `src/fast_model/room_load.rs`。202 立即返回，进度看
`/health.room_build.resident.progress`，结果看 `/health.room_build.reinit`。决策记录：ADR-101。

- 请求：无请求体、不校验身份。
- **顺序**（2026-11-18 起，Spec 036 / ADR-101）：先清、再全部重新生成、后逐库重算。一趟依次是：占门并开回执（此刻回 202）→
  读库内三路清单来源 → 清盘上的房间输入缓存 → 库内清理（一笔事务）→ 作废进程内的房间缓存 → 不读任何缓存、从设计库文件把全部房间
  与面板重新生成并装上新模型 → 回填面板锚点 → 定逐库清单 → 逐 dbnum 整库重算 → 全部库成功才写房间更新记录 → 回执收尾落库。
  此前的顺序是先建模型（读缓存）、再清库、再逐库重算。装载仍是与启动同一条 `rebuild_resident_model` 路径，只多带一个装载策略
  `RoomLoadPolicy::Regenerate`：进程内分组缓存、盘上分组工件、面板的两种几何工件一律不读，生成之后照旧写回；启动与任务开工前对齐
  用 `Reuse`，行为不变。房间的认定规则不变。
- **阶段**（`/health.room_build.resident.progress.phase`）：`clear` → `source-snapshot` → `panel-generate` → `mesh-warm` → `edge-recompute`。
  从 `clear` 到新模型装上，常驻状态一直是 `loading`；之后翻 `ready`（或带缺口的 `degraded`），
  逐 dbnum 重算在它之下跑（`progress.edge_recompute_in_flight = true`），某库失败不盖 `model_room_generation` 章。逐库产生
  `kind = room_rebuild` 任务（`trigger = rooms_rebuild`，见 §4.4）。各阶段看哪一对计数：`source-snapshot` 看 `files_done / files_total`，
  `panel-generate` 看 `panels_done / panels_total`，`mesh-warm` 看 `meshes_done / meshes_total`，`edge-recompute` 看
  `dbnums_done / dbnums_total`；`clear` 不计数。
- **清边范围**：`room_relate` / `room_panel_relate` / `room_panel_anchor` 三张表整表清空，并把整表 `dbnum_watermark.model_room_generation`
  写成 `NONE`（同一笔事务，见 `handlers::clear_room_rebuild_edges_on`）。
- **逐库清单口径**：清边是全表删除，所以重算清单必须是「库上可能有房间边的库」的全集，而不是 MDB 声明的 DESI 库号。
  取五路并集（`room_recompute::room_rebuild_targets`，清边**之前**读齐）：
  `expected_dbnums`（MDB 声明的设计库）∪ 常驻参照此刻含房的库 ∪ `dbnum_watermark` 有行的库 ∪
  `inst_relate` / `tubi_relate` 有行的库（`room_recompute::dbnums_with_model_rows`，即「已经生成过模型」的持久证据）∪
  上一笔 `room_update_record` 记过的含房库。只看 MDB 声明会漏掉副本库 / 只经读透注册过的库 / 别的会话生成过模型的库——
  它们的边被全表清掉后无人补算（2026-11-17）。
- **空清单不算算齐**：库上有模型行（投影或持久层）却一根根清单都折不出来时，该库记失败、不盖对齐章，欠账留给
  `/health.room_build.alignment_debt` 点名；只有「库上确实没有任何模型行」才允许空清单算齐（`room_recompute.rs`）。
- **清理范围**（2026-11-18，Spec 036）：上面那笔事务一直还做两件事——`dbnum_watermark.model_room_stray_generations` 写成 `[]`，
  `room_build:main` 的 `room_update_record` / `room_updated_at` 写成 `NONE`。这次在同一笔里新加三样：`room_build:main.resident_reference`
  写成 `NONE`；先数出清理之前三张表各多少行、多少个库带着对齐代号；把回执写成「进行中、清理已提交」
  （`room_build:main.reinit_receipt`）。事务之外还清两处：盘上 `<meshes_dir>/room-input-cache` 里的全部条目（逐项删除并计数，
  目录本身留着；遇到链接只删链接、不跟过去）；进程内的房间缓存（分组缓存、已装上的房间模型与面板网格缓存、停放的反查链、
  面板锚点同步代号、更新记录与水位的镜像）。不碰：构件模型行、空间树、与构件模型共用的 `.mesh` 文件、队列与水位里和房间无关的字段。
- **清单的读取时机**（2026-11-18，Spec 036）：顺序改成先清后建之后，「逐库清单口径」里的「清边之前读齐」只对库内三路成立——
  `dbnum_watermark` 有行的库、`inst_relate` / `tubi_relate` 有行的库、上一笔 `room_update_record` 记过的含房库在清理之前读
  （读不出来就能在动库之前中止，而且上一笔更新记录会被这次清理抹掉）；`expected_dbnums` 与「常驻参照此刻含房的库」取自新装上的
  模型，在重新生成之后取。五路并集不变。库内三路里有一路读不出来，这一趟在清理之前中止（见下一条），不再当成空集往下走。
- **失败语义**（2026-11-18，Spec 036）：库内清理那笔事务的提交是不可回头点。
  - 提交之前失败（清单来源有一路读不出来 / 盘上缓存有一项删不掉 / 清理事务没成）：中止。库与旧模型原样，常驻状态放回触发之前
    那一帧，回执 `state = failed`、`stage = clear`、`clear_committed = false`，`error` 点名是哪一路、哪个路径、什么原因。
  - 提交之后失败：不回滚，也不拿旧数据顶上。重新生成整体失败 → 常驻状态 `blocked`，库里没有房间数据、没有对齐代号、没有更新记录；
    某个库算不成 → 该库不盖章并在回执里点名，其余库照算，更新记录不写；面板锚点回填失败 → 记入回执、结果失败，逐库重算照做。
    修好原因后再触发一次；**后端重启时也会自动补齐**（下一条）。补齐之前房间数据是缺的。
- **启动补齐**（2026-11-18，Spec 036）：清理已提交而没有成功收尾的那一趟（回执 `state` 是 `interrupted` 或 `failed`，且
  `clear_committed` 或 `cleared_before` 为真），下一次启动在房间检查的第一步接着做完：按五路并集逐库整库重算（任务行的
  `trigger = startup_full_init`），全部做成后回执改记 `completed_at_startup`，`startup` 一格写明做的是哪一种（§4.1）。进程被杀时
  库里写着 `running` 的回执，读回来一律记 `interrupted`。启动的装载仍读缓存——缓存目录在清理时已经清空，里面只可能有被打断的
  那一趟自己写下的条目。没有欠账回执时启动行为与之前相同。
- **期间的互斥**（2026-11-18，Spec 036）：从占门到逐库重算结束是一趟独占（启动补齐在跑时同样）。
  - 再次 `POST /rooms/rebuild` → 409 `updating`（下表）。
  - 同步的生成接口 `POST /api/v1/model/generate`（§4.5，含旧名 `/api/v1/model/ensure` 与按分组生成）→ 409 `updating`。`message` 以
    `RESIDENT_MODEL_UPDATING: ` 打头并带当前阶段与进度，例如「房间模型正在重新初始化（阶段 panel-generate，已完成 120/230 块面板），
    做完之前不接生成任务，请稍后重试」；另有一句防线文案「房间关系正在逐库重算（…），算完之前不接生成任务，请稍后重试」，用于
    逐库重算在飞而独占不在手里的情形。此前这道门只看常驻状态，逐库重算阶段（`ready` 之下）不拦。
  - 整库的两条异步入口 `POST /api/v1/dbnums/{dbnum}/model/rebuild`（§4.5.1A）与 `POST /api/v1/dbnums/{dbnum}/model/ensure`
    （§4.5.1B）→ 409 `updating`，不建任务，`message` 是上一项的那两句（2026-11-18 补，Spec 036 FR-031）。补之前这两条入口
    不看「有一趟在做」：`Memory` 路由在建模型的几个阶段因为冻不出房间计算器回 500 `internal`，到逐库重算阶段照常受理（202）；
    `Database` 路由的整库重算只往队列里排一行，不看房间状态。这道门只看「有一趟重新初始化在做 / 逐库重算在飞」，不看常驻模型
    是否装载中或未通过——那两种情形下这两条入口的行为没有变。各自的范围 / 路由拒绝先于它：§4.5.1A 的范围外 `400`，§4.5.1B 对
    `Database` 路由的 409 `conflict`。
  - 后台增量任务不另加闸：建模型期间它们算不了房间（原有行为，与启动段正在建模型时一样），逐库重算阶段靠库任务锁与逐库重算
    串行；清理之后还按旧模型写边的在途任务，由「逐库重算等它结束再把该库整库重写」与「对齐代号与常驻代号不等即欠账」两条
    原有机制兜住。触发之前已经受理、此时还在跑的整库任务同样对待。代价：期间在跑的整库任务会让逐库重算在那个库上等它，
    这一趟相应变长。
- **结果以回执为准**（2026-11-18，Spec 036）：202 只表示受理。做没做成、清了多少、生成了多少、哪个库没算成，看
  `/health.room_build.reinit`（字段见 §4.1）；`state = succeeded` 才是整套做成。0 间房不算失败：回执的 `generate` 段与
  `resident.funnel` / `resident.rule` 给出候选、关键字命中、合规三个数与现行认定规则，说得出为什么是 0。
- **用时**（2026-11-18 实测）：清理与重新生成几秒到十几秒，其余是逐库重算，随有模型的库的生成根数增长。本机样例
  （29 个设计库、215 间房、230 块面板，有模型的库 2 个、共 7,726 个生成根）一趟约 2 分 40 秒到 3 分 5 秒。

| 响应 202 字段 | 类型 | 说明 |
|---|---|---|
| `status` | string | `"accepted"` |
| `phase` | string | 起步阶段，恒 `"clear"`（2026-11-18 之前是 `"source-snapshot"`） |
| `progress_in` | string | `"/api/v1/health -> room_build.resident"`：进度去这里看 |

| HTTP | `code` | 何时 |
|---|---|---|
| 409 | `unsupported` | 本进程没有房间体制（编译时没有 `project_hd`·`project_hh` 特性） |
| 409 | `unsupported` | 房间归属被关（「{原因}，没有可重建的参照模型」） |
| 409 | `updating` | `try_begin_rebuild` 拿不到门：启动首建、开工前对齐的换代、上一趟重新初始化（直到它的逐库重算走完）或启动补齐在跑。`message`：「房间参照模型正在装载、重新初始化或逐库重算中，等它翻篇再试」 |

```json
{ "status": "accepted", "phase": "clear", "progress_in": "/api/v1/health -> room_build.resident" }
```

做完之后的回执（`GET /api/v1/health` → `room_build.reinit`；2026-11-18 本机样例，逐库结果只留一行）：

```json
{ "state": "succeeded", "stage": "done", "trigger": "rooms_rebuild",
  "started_at": "2026-11-18T19:39:20.700078400+08:00", "finished_at": "2026-11-18T19:42:25.821319300+08:00",
  "duration_ms": 185121, "error": null, "persisted": true, "clear_committed": true, "cleared_before": false,
  "clear": { "room_relate": 63632, "room_panel_relate": 230, "room_panel_anchor": 230, "alignment_rows": 29, "cache_files": 489 },
  "generate": { "libraries_declared": 29, "libraries_scanned": 29, "libraries_missing": [], "rooms": 215,
    "anchors": { "rooms": 215, "panels": 230, "error": null }, "generation": "9b655a48…e168", "duration_ms": 11484,
    "funnel": { "candidates": 7339, "keyword_hits": 215, "compliant": 215 },
    "rule": { "room_noun": "FRMW", "panel_depth": 2, "key_words": ["-RM"], "name_rule": "^[A-Z]\\d{3}$",
      "name_rule_text": "房间号（名称里最后一个 - 之后的一段）须为 1 位大写字母加 3 位数字，如 R972" },
    "policy": "regenerate", "groups_from_cache": 0, "groups_rescanned": 29, "panels": 230, "panels_from_cache": 0,
    "panels_regenerated": 230, "panels_without_geometry": 0, "panels_failed": 0, "failed_panels": [] },
  "recompute": { "sources": { "registered": "ok", "model_rows": "ok", "previous_record": "ok" },
    "libraries_with_models": 2, "libraries_with_models_recomputed": 2, "targets": 29, "succeeded": 29, "failed": 0,
    "relations": 72265,
    "libraries": [ { "dbnum": 7997, "stamped": true, "detail": "整库重算完成并盖章：根 6451、成员边 67936",
      "has_model_rows": true, "roots": 6772, "covered": 6772, "relations": 67936, "elapsed_ms": 157004 }, … ],
    "record_written": true, "duration_ms": 168452 },
  "rows_after": { "room_relate": 63632, "room_panel_relate": 230, "room_panel_anchor": 230 },
  "startup": null }
```

### 4.7.4 `/api/v1/project/meta*` — 必备数据库（Meta 库）的状态、元素与批量重新解析（ADR-108，2026-11-26）

部署面板「项目管理」页的后端（`src/web_service/project_meta.rs`）。范围是 Meta 阶段整组（`DataPhase::of_db_type(..) == Meta`：
SYST / COMM / MISC / GLB / GLOB / DICT），名单取登记表里 Meta 类型的行（后端启动重扫做完之前可能是空的）。身份三件套
（`project` / `mdb` / `namespace`）可省；给了就必须与本进程一致，否则 422 `identity_mismatch`（§3）。

#### `GET /api/v1/project/meta`

- 不走 `dbnum_statuses` 全量（§4.7 全量形态要扫整个工程）：文件最新会话只读这些库自己的文件头
  （`model_source::latest_source_version_of_file`，与 §4.7 全量形态同一个函数；读不到退回登记表里上次扫描的观察值并在 `warnings` 说明），
  水位读登记表，写状态读 `dbnum_write_state`，队列取快照；元素数逐库一句
  `SELECT noun, count() FROM pe WHERE dbnum = … AND deleted != true GROUP BY noun`（`pe_dbnum_noun` 索引）。读库分项各有 15 秒上限。
- 响应 200：

```json
{ "project": "AvevaMarineSample", "mdb": "/ALL", "namespace": "1516", "data_face": "ingest", "queue_paused": true,
  "libraries": [{ "dbnum": 8191, "db_type": "SYST", "project": "AvevaMarineSample", "file_name": "amssys", "file_path": "…",
    "file_latest_sesno": 1512, "applied_sesno": 1512, "applied_sesno_time": "2026-11-26T11:31:02+08:00", "initialized": true,
    "write_state": { "status": "finished", "intent": "initialize", "start_sesno": 0, "end_sesno": 1512,
                     "started_at": "…", "finished_at": "…" },
    "queue": [{ "task_id": "db-…", "state": "queued", "intent": "reinitialize", "reinit_trigger": "manual",
                "start_sesno": 1, "end_sesno": 1512 }],
    "excluded": false, "excluded_reason": null, "excluded_detail": null,
    "elements": 1207, "nouns": [{ "noun": "DB", "rows": 640 }, { "noun": "USER", "rows": 12 }] }],
  "warnings": [] }
```

- 次序：SYST、COMM、MISC、GLB、GLOB、DICT，同类按库号。`project` 是库文件所属的项目（DICT 可以来自 MDB 引用的别的项目）。
  `elements` 数不出来（读库失败、超时）是 `null`，不是 0；`nouns` 多的在前。`write_state` 同 §4.7；`queue` 是队列里这个库的行
  （排队的、在跑的各至多一行）；`excluded*` 同 §4.7（`AiosDBManager::exclusion`，按库所属的项目判）。
- 读透形态：`data_face = "read-through"`、`libraries = []`、`warnings` 说明不摄入数据。

#### `GET /api/v1/project/meta/{dbnum}/elements?noun=&q=&limit=&start=`

- 只收 Meta 库：登记表里没有这个库 404，不是 Meta 库 400，读透形态 409。
- 从 `pe` 取一页：`dbnum = {dbnum} AND deleted != true`，`noun` 精确（大写），`q` 是名称子串（不分大小写），名称升序；
  `limit` 缺省 50、上限 500（超过夹到上限），`start` 缺省 0。父元素取 `->pe_owner.out`。
- 属性取 `pe.refno` 链着的 noun 属性行（`refno.*`，每 25 个元素一条语句——COMM 的元素一个就带几十 KB 的 `UCURD`，
  几百个放进一条语句会把连接上的单条消息撑断），经 `NamedAttrMap` 按属性元数据解码；引用一律写成 `a_b` 形的 refno。
  **属性键名含 `PASS` / `PASEXT` / `PSW` / `PWD` / `SECRET` / `TOKEN`（不分大小写）的一律不出**（样例工程里是
  USER 的 `PASS`、`PASEXT` 与 USWL 的 `LCKPSW`），被隐去的键名列在 `redacted`；值太长的（数组超过 64 项、字符串超过 2000 字）
  只给开头，键名列在 `truncated`。
- 响应 200：

```json
{ "dbnum": 8191, "db_type": "SYST", "noun": "USER", "q": null, "start": 0, "limit": 50, "total": 12,
  "items": [{ "refno": "8191_12", "name": "/ALICE", "noun": "USER", "sesno": 1500, "owner": "8191_1",
              "attributes": { "NAME": "/ALICE", "TYPE": "USER", "DESC": "…" } }],
  "redacted": ["PASEXT", "PASS"], "truncated": [] }
```

#### `POST /api/v1/project/meta/reinitialize`

- 请求：`{ "dbnums": [8191, 8001] }`，可带身份三件套；`dbnums` 缺省＝本项目全部没被排除的 Meta 库。名单里有别的库（设计库、
  被排除的库、不认识的库号）→ 400，一个都不排；登记表里还没有 Meta 库 → 400；读透形态 → 409。
- 走 `/dbnums/{dbnum}/data/reinitialize` 同一条路（`enqueue_manual_update_with(selected, reinitialize = true)`），一次扫描、一次入队：
  点名的库按首次导入形状入队（`intent = reinitialize`、`reinit_requested`），清库仍只在 worker 冻结点做；其余 Meta 库照「随批」
  规则只追新会话，设计库不动。响应 202，回执与 §4.3 `/update/execute` 同形。
- 队列暂停时照样出队（`batch_queue::is_manual_meta_reinit`），队列行注记 `pause_release = "manual_reinit"`（§4.8）；回退检测排出来的
  Meta 重建、设计库的人工重新解析与 Meta 增量窗口仍听暂停。

#### 单库人工重新解析 `POST /api/v1/dbnums/{dbnum}/data/reinitialize` 的范围门（2026-11-26 起）

- 契约见 §4.9 末尾与 handler 注释：排一条整库重建批次，清库在 worker 冻结点做，不要求先暂停；读透形态 409；身份歧义进回执 `blocked`。
- 范围门改成与发现、调试限定同口径（`increment_manager::watch_scope_admits(db_type, dbnum)`）：**SYS meta 不受监听限定**；
  库类型取登记行，登记表里没有这个库时只能按库号判（配了监听名单、名单外的库 400，原因原文不变）。没配监听名单时与此前逐位相同。

### 4.8 `GET /api/v1/queue`、`POST /api/v1/queue/pause`、`POST /api/v1/queue/resume`（ADR-011 §9）
- 默认保留逐行 `waiting_on`。大队列可用 `GET /api/v1/queue?compact=true`，每个阶段只输出一次依赖数组，按 `waiting_on_by_phase[row.waiting_on_phase]` 读取。行上 `waiting_on_count` 是库数，空依赖省略。
- `wait.queued` 统计排队行，排除挂起和运行中。`oldest_queued_ms` 取最早排队行的年龄，没有可用时间时为 `null`。`running_task_id` 指向当前执行任务，`waiting_for_worker` 统计其他门已放行但前面还有执行中批次的行数。直写阶段保持独占。
- `/health.worker_idle_secs` 表示距最近一次 worker 推进的秒数。初始化期间，数据、目录依赖和模型实际完成数增长时也会更新心跳。仅采样、补齐总数或重复上报不算推进。判断长批次是否停滞时，结合当前任务的阶段、完成数和最后进展时间。
- `queued_ms` 从 `created_at` 计算，含暂停和前置等待。`wait_reason` 可能为 `held`、`data_disabled`、`model_disabled`、`paused`、`link`、`room_resident`、`full_model`、`phase`、`running_batch` 或 `queued`。`waiting_on_gate` 标出常驻房间或全模型工作。运行行可查 `stage_started_at`、`stage_last_progress_at` 和 `stage_idle_ms`，耗时取决于阶段更新进度的频率。

- `GET /queue` → `{ "paused": false, "epoch_id": 7, "blocked_by_phase": "catalogue",
  "blockers": [], "shadowed": [], "rows": [{ "task_id": "db-…", "dbnum": 7997,
  "db_type": "DESI", "phase": "design", "epoch_id": 7,
  "blocked_by_phase": "catalogue", "intent": "apply_window", "state": "queued",
  "start_sesno": 85, "end_sesno": 92 }, …] }`：
  队列快照，行按队列序（运行中在前），经 `task_id` 与 §4.4 的任务行对得上。
  `intent` 取值同 §4.3；`reinitialize` 明示该行冻结点仍需复核回退后才清库。
- 行的 `state` 三种（`QueueRow.state`，`src/data_interface/batch_scheduler.rs:299-318`，映射 `:1097-1103`）：`running`（正在跑）/
  `queued`（排着，派发器按序取走）/ **`held`（挂起）**——`startup_autorun` 关着时重扫排出来的积压行，**不会自己往前走**：
  派发器跳过它（`batch_queue.rs:343`），等这个 dbnum 真的来一次增量、并进同一行时才清掉挂起标志照常派发
  （`batch_queue.rs:63-72` / `:116-120` / `:145-147`）。单列一态而不混进 `queued`：显示成排队会让人以为消费者卡住了，
  而那是完全不同的故障（`batch_scheduler.rs:1097-1103` 注释）。
- 行上的 `blocked_by_phase` 只说得出「这行在等哪一相」。挡住那一相的是谁，在顶层
  `blockers` 里——与 §4.1 `initialization.blocked_by` 同一份结构化清单，同相取第一条
  带 `dbnum` 的那条即肇事库。带在这里是为了让「读队列」和「找肇事者」不必分两趟
  请求：不这样的话消费者得再取一趟 `/health` 才拼得出因果。
- `POST /queue/pause` → `{ "paused": true }`：**只挡出队与空闲轮**，正在跑的那条会
  跑完为止（服务端没有中止接口，界面文案只能说「不再出队」）。标志持久化在
  `queue_control:main`（与水位同库，不进队列表），**活过重启**：重启后 worker 起跑
  前恢复它，队列重建完成也不开吃，直到 `resume`。
- `POST /queue/resume` → `{ "paused": false }`：恢复出队并立即唤醒 worker。
- 暂停的一个例外（2026-11-19，Spec 041，ADR-011 文末修订、ADR-103 决策 3）：人在节点上确认「先解析保存」（§4.5.4）排进来
  的库，它的排队行带着节点来源标记，暂停时照样出队；阶段早于某条带标记排队行的行（随它带出的系统库）也放行。别的行
  照旧不出队，持久化的暂停标志不改，做完仍是暂停。标记只在内存里，重启后不再放行。被放行的排队行带 `pause_release`（见下）。
- 暂停的另一个例外（2026-11-26，ADR-107）：Meta 库（SYST / DICT / COMM / MISC / GLB / GLOB）从没应用过的首载窗口
  暂停时照样出队，`pause_release` 写 `essential`。初始化过的库的增量窗口与回退重建仍听暂停，暂停标志不改。
- 暂停的第三个例外（2026-11-26，ADR-108）：人工点名的 Meta 库重新解析（部署面板「项目管理」页，§4.7.4）暂停时照样
  出队，`pause_release` 写 `manual_reinit`。回退检测排出来的 Meta 重建、设计库的人工重新解析仍听暂停，暂停标志不改。
- 派发门（2026-11-20，Spec 043 FR-020 – FR-022，ADR-104）：库连接不是「连着并已落定」（§4.1 `sul_db.link` 的
  `state = up` 且 `settled = true`）时一条也不出队。排着的行留在队里、不进失败账，行上写 `waiting_on_link`（见下）；
  落定后照常出队。暂停先于派发门：暂停挡着的行只算暂停，不写 `waiting_on_link`；暂停时照样出队的那几行（上一条）
  同样要等库连接。在跑的那条不归派发门管，它遇到断开怎么收尾见 ADR-104。库在进程里（mem 形态）时这道门不关。
- 没有单条取消：队列是派生态，从队里移掉一行不会推水位，下一轮轮询照样把它发现
  回来——那是个会自己撤销的按钮（ADR-011 §9）。

行字段（`QueueRow`，`src/data_interface/batch_scheduler.rs:299-318`，`#[derive(Serialize)]` 原样）：

| 字段 | 类型 | 说明 |
|---|---|---|
| `task_id` | string | 任务 id（§6），与 §4.4 任务行对得上 |
| `dbnum` | number | 库号 |
| `db_type` | string | 库类型（`DESI` / `CATA` / …） |
| `phase` | string | 该行所属的初始化相（与 `blocked_by_phase` 同一套相名，如 `design` / `catalogue`） |
| `epoch_id` | number | 初始化纪元 |
| `blocked_by_phase` | string \| null | 这行在等哪一相；不等时为 `null`（不省略） |
| `intent` | string | 取值同 §4.3（如 `apply_window` / `reinitialize`） |
| `reinit_trigger` | string，可缺席 | 只有 `intent = "reinitialize"` 的行才有：`manual`（人工重新解析）/ `rollback`（回退检出）；其余行不序列化（`batch_scheduler.rs:154-162`，契约 C4） |
| `model_start_sesno` | number \| null | 这条任务须从哪一枚模型完成水位起恢复；意图合并时独立于数据窗口（`batch_queue.rs:44-46`）；没有时为 `null`（不省略） |
| `state` | string | `running` / `queued` / `held`，见上 |
| `start_sesno` / `end_sesno` | number | 数据窗口两端 |

示例（三种 `state` 各一行；顶层其余字段同上，取值仅示意）：

```json
{ "paused": false, "epoch_id": 7, "rows": [
  { "task_id": "db-20261027-101500-000041", "dbnum": 7997, "db_type": "DESI", "phase": "design", "epoch_id": 7,
    "blocked_by_phase": null, "intent": "apply_window", "model_start_sesno": 85, "state": "running",
    "start_sesno": 85, "end_sesno": 92 },
  { "task_id": "db-20261027-101502-000042", "dbnum": 8001, "db_type": "DESI", "phase": "design", "epoch_id": 7,
    "blocked_by_phase": null, "intent": "reinitialize", "reinit_trigger": "manual", "model_start_sesno": null,
    "state": "queued", "start_sesno": 1, "end_sesno": 40 },
  { "task_id": "db-20261027-101503-000043", "dbnum": 8002, "db_type": "DESI", "phase": "design", "epoch_id": 7,
    "blocked_by_phase": null, "intent": "apply_window", "model_start_sesno": null, "state": "held",
    "start_sesno": 12, "end_sesno": 15 }
] }
```

2026-11-19 起（Spec 041），`rows[]` 每行按 `task_id` 并上任务行的几格与面板队列表要的注记；`QueueRow` 本身不加字段
（日志与别的读者还是原来的形状）。缺席的格子不写（不写 `null`）：

| 字段 | 说明 |
|---|---|
| `stage` / `started_at` | 任务行的 `current_stage` / `started_at`（§4.4） |
| `data_progress` / `units_done` / `total_units` / `units_failed` | 任务行的入库进度（§4.4「入库进度」）；排着的行没有 |
| `source` | 这一行是怎么来的：`node_generate`（节点带出，优先；带到整库重建行上也写它）/ `manual` / `rollback`（整库重建行是谁排的，同 `reinit_trigger`）/ `rescan`（重扫发现、还没有真实触发并进来，面板写「巡检」）/ `trigger`（真实触发：保存事件、人工执行、余量续跑） |
| `origin` / `origin_refno` | 行上有节点来源时：`origin = "node_generate"`，`origin_refno` 是带出它的节点（`a/b`） |
| `pause_release` | 队列暂停时这一排队行照样出队的缘由：`node_generate`（自己带着节点来源）/ `essential`（Meta 库的首载，ADR-107）/ `manual_reinit`（人工点名的 Meta 库重新解析，ADR-108）/ `prerequisite`（阶段早于某条带标记的行）。没暂停、在跑的行都没有 |
| `waiting_on` | 被阶段闸挡着时在等的库号：队里阶段比它早、还排着或在跑的库（挂起的不算，它们不会自己往前走），加上协调器记着的、挡在它之前的库（失败 / 停放）；没被挡时不写 |
| `dependency_write_progress` | 任务行的目录依赖写入进度（2026-11-20，Spec 043，§4.4「入库进度」）；排着的行没有 |
| `waiting_on_link` | 派发门因库连接关着时这一排队行在等什么（2026-11-20，Spec 043 FR-021）：`{reason, since, until}`。`reason` = `unknown`（进程刚起、探活还没回过）/ `down`（断着，`since` 是判断开那一串里第一次没回的时刻）/ `settling`（恢复了、还没落定，`since` 是恢复的时刻，`until` 是落定放行的时刻）；没有时刻的那一格不写。在跑的、挂起的、暂停挡着的行都没有 |

顶层多一块 `node_generate_ingest = { "active": [...] }`：此刻带着节点来源标记的库，每库一条
`{dbnum, task_id, origin_refno, requested_at, state, prerequisites: {total, done, failed, running_dbnum}}`。`state` =
`running` / `waiting_prerequisites`（被阶段闸挡着，或带出的系统库还没跑完）/ `queued`；`prerequisites` 按带出时记下的系统库
任务号逐个查任务行：成了（含 `partial`）算 `done`，败了算 `failed`，在跑的报 `running_dbnum`，任务行已经不在的按做完算。
与 `/health.node_generate_ingest.active`（§4.1）同一个构造。老后端没有这些格子，也没有这一块。

### 4.8.1 `/health.batch_failures` — 数据批次连败账（进程内）

出处：`src/data_interface/batch_worker.rs:47-51`、`:412-434`、`:548-573`；`/health` 在 `handlers.rs:1000` / `:1189` 带出。

- 数据批次失败一次即停跑（`DATA_BATCH_PARK_AFTER = 1`）。请先处理 §4.8.2 中 `reason` 记录的原因。更高版本到达或人工执行成功登记重试窗口后可继续。重启会清空进程内账本。
- **停法只有这一套，进来的原因有三种**（`cause`，`batch_worker::ParkCause`）：
  - `data_batch`：数据窗口没收口；
  - `model_only`：`ModelOnly` 失败，且没有一根还会按退避重试——失败的根都已判死（同一错误连败 5 次），或败在没有逐根的账可托付的地方。
    有根还在按退避重试的 `ModelOnly` **不进这本账**（ADR-090 D1）；
  - `whole_library_retry_limit`：**整库重排到次数上限**（2026-11-11）。模型水位从没盖过的库，稳态补偿每次重排都是整库
    （起点 0 的 `ModelOnly`，7997 一遍约 8 分钟）；败在还会重试的根上时照上一条不停跑，但连着失败到
    `model_whole_library_retry_limit`（`DbOption.toml`；环境变量 `AIOS_MODEL_WHOLE_LIBRARY_RETRY_LIMIT` 压过；缺省 **3**，`0` = 不限）
    就停下等人。没到上限时的次数在 `/health.whole_library_retries`（下）。
  - 三种谁先到谁算。缺省上限 3 小于判死线 5，所以从没盖过水位的库上先到的是第三种；盖过水位的库重试只重算欠账的根，
    不数第三种。
- 数据窗口失败时，选中该库调用 `POST /api/v1/update/execute`。只有实际排上后继数据窗口，才可通过人工重试解除该库阻断。空选择、仅选其他库或没有后继时，原有阻断保留。
- 模型失败时，修复原因后选中该库执行更新。数据已追平、同库没有在跑批次且无数据失败账时，才可释放模型重试和退避。请核对 `model_retry_released` 和 `warnings`，详见 §4.3。
- 需要重算全库模型时可调用 `POST /api/v1/dbnums/{dbnum}/model/rebuild`。排队后仍受系统库、房间、全模型及适用的失败阻断约束，受理本身不会解除这些阻断。
- 账为空时整格为 `null`；否则按 dbnum（字符串键）一项（这里的每一项都是「已经停了」的库）：

| 字段 | 类型 | 说明 |
|---|---|---|
| `streak` | number | 同右端连续失败次数；成功 / 右端前进 / 人工执行清零 |
| **`parked`** | bool | `streak >= DATA_BATCH_PARK_AFTER`（`:430-434`）：不再自动重跑，等清账 |
| **`cause`** | string | `data_batch` / `model_only` / `whole_library_retry_limit`（见上） |
| `unblock` | array | 这种原因的三条解除路 |
| `end_sesno` | number | 失败那批的窗口右端；不前进 = 没人往这个库里存新会话 |
| `reason` | string | 最近一次失败的一句话。只跑模型的任务（`cause` 是 `model_only` / `whole_library_retry_limit` 的那两种）里有没生成成的根时，是它们的摘要：「N 根没生成成：根（noun）：错误原话；…；另有 K 根」——点名前三根，错误原话压成一行、截 200 字，与上一根同一句的写「同上」（2026-11-12 起，GitHub #154；此前根还在按退避重试的失败，这里是告警里不相干的最后一条或兜底话）。其余——带数据窗口的任务、没有失败的根——是 `warnings.last()`（`batch_failure_log.rs:16-24`）。全文看 §4.8.2 的 `batch_failure` 记录。到上限停的库，这一句写明「整库模型重排已连续失败 N 次，到上限」、最近一次败在哪（就是上面那句摘要）、怎么解除 |
| `first_at` / `last_at` | string | 本轮连败首次 / 最近一次失败时刻；右端前进时 `first_at` 重置（`:465-492`；时间格式未核） |

```json
"batch_failures": {
  "7997": { "streak": 1, "parked": true, "cause": "data_batch",
            "unblock": ["文件长出新会话（右端 sesno 前进）", "POST /api/v1/update/execute（选中该库，排上重试窗口后清账）", "重启进程（账本在进程内）"],
            "end_sesno": 92, "reason": "读取增量数据失败: …",
            "first_at": "2026-10-27T10:15:00+08:00", "last_at": "2026-10-27T10:15:00+08:00" }
}
```

`/health.whole_library_retries` — 整库重排连败的次数（进程内；没有这种失败时为 `null`）。与 `batch_failures` 分两格：那一格只列已经停了的库，
这一格是「还在自动重试、第几次了」；`capped` 为真的库同时也在那一格里。两格同生共死：清账、右端前进一起清。

| 字段 | 类型 | 说明 |
|---|---|---|
| `failed_runs` | number | 同右端连着失败了几次整库重排（成了 / 右端前进 / 清账归零） |
| `limit` | number | 记这一次时生效的上限；`0` = 不限 |
| `capped` | bool | 到没到上限（到了就停，见 `batch_failures.<dbnum>.cause`） |
| `end_sesno` / `reason` / `first_at` / `last_at` | | 同 `batch_failures` |

```json
"whole_library_retries": {
  "7997": { "failed_runs": 2, "limit": 3, "capped": false, "end_sesno": 1139, "reason": "3 根生成失败 …",
            "first_at": "2026-11-11T19:00:00+08:00", "last_at": "2026-11-11T19:09:00+08:00" }
}
```

### 4.8.2 `GET /api/v1/batch-failures` — 数据批次失败的落盘记录

出处：路由 `mod.rs:690`（与 `GET /api/v1/error-log`，`:691`，共用一个查询结构）；handler `handlers.rs:1320-1336`；读盘
`src/data_interface/batch_failure_log.rs:344-421`。只回本族（`batch_failure` / `batch_park`）；队列停摆 `queue_stall` 只并进 `/error-log`
（`mod.rs:688-689`、`handlers.rs:1320-1324`）。

| 参数（`ErrorLogQuery`，`handlers.rs:1296-1318`） | 类型 | 说明 |
|---|---|---|
| `dbnum` | number，可选 | 只看这个库 |
| `limit` | number，可选 | 缺省 20，夹到 200；`0` = 不截断 |
| `project` | string，可选 | 缺省 = 本服务项目；`all` = 不按项目滤；不带 `project` 字段的老记录不被滤掉（`batch_failure_log.rs:357-358`） |
| `kind` | string，可选 | 本端点忽略（只 `/error-log` 用） |

| 响应 200 字段（`read_recent`，`batch_failure_log.rs:363-421`） | 类型 | 说明 |
|---|---|---|
| `records[]` | array | 按 `at` 倒序；每条是一行 JSONL 原样（`batch_failure` 或 `batch_park`，见下两表） |
| `sources` | array | 扫了哪些文件族（`batch-failures-*.jsonl` 与 `queue-stalls-*.jsonl` 都列；`records` 只留本族） |
| `project_filter` | string \| null | 实际生效的项目过滤；`all` 时为 `null` |
| `error` | string，可缺席 | 部分文件读失败的原因（`; ` 拼接）；日志目录整个读不开时回 `{records: [], sources, error}`，没有 `project_filter` |

- 落盘：`logs/batch-failures-*.jsonl`（按日，`batch_failure_log.rs:35-38`），重启后仍在；每次最多扫最近 14 个日文件
  （`MAX_FILES_SCANNED = 7` × 两个文件族，`:40-41`、`:391-395`）；解析不了的行跳过（`:443-446`）。

`batch_failure` 记录（一批失败一条，`BatchFailure` / `to_record`，`batch_failure_log.rs:47-90`、`:282-315`）：

| 字段 | 类型 | 说明 |
|---|---|---|
| `event` | string | `"batch_failure"` |
| `at` | string | 记录时刻（RFC3339） |
| `task_id` / `project` / `dbnum` / `db_type` / `phase` / `epoch_id` | | 任务身份 |
| `state` | string | 任务终态：`failed` / `partial` |
| `start_sesno` / `end_sesno` | number | 数据窗口 |
| `save_time` | string \| null | 窗口右端那次保存在 E3D 里的时刻（回答「这批对应我哪次 SAVEWORK」） |
| `file_path` | string \| null | |
| `died_at` | string \| null | 死在哪一步（`TaskEntry::current_stage`） |
| `reason` / `reason_from` | string | 权威失败原因及其来源。来源依次是：`result.batch.message`（数据批次自己的原话）；`result.units（没生成成的根）`（没有数据批次的消息、单元清单里有失败的根时：根摘要，形状同 §4.8.1 的 `reason`；2026-11-12 起，GitHub #154）；`warnings.last()（…）`；三样都没有才是 `无` |
| `warnings` | array | **不截断** |
| `streak` | number \| null | 同右端连败第几次；数据窗口已收口、失败只在模型侧时为 `null` |
| `max_attempts` | number | `DATA_BATCH_PARK_AFTER`（= 1） |
| **`parked`** | bool | `streak >= max_attempts`；`streak` 为 `null` 时为 `false` |
| `park_cause` | string \| null | 这次失败让这个库停了时是哪种原因：`data_batch` / `model_only` / `whole_library_retry_limit`（§4.8.1）；没停为 `null` |
| `auto_retry_left` | number \| null | `max_attempts - streak`（不小于 0）；`streak` 为 `null` 时为 `null` |
| `whole_library_failed_runs` / `whole_library_retry_limit` | number \| null | 整库模型重排败在还会重试的根上时：同右端连续第几次、上限多少（`0` = 不限）。没到上限的那几次 `parked = false`；到上限的那一次 `parked = true`、`park_cause = whole_library_retry_limit`。别的失败两格都是 `null` |
| `elapsed_ms` | number | |
| `staging` | array | 该 dbnum 名下还挂着的暂存窗口，与 `/health` 的 `staging_windows` 同形；空 = 记录时已无窗口，非空 = 残留 |
| `steps` | array | 每阶段一行 `{name, at, ms, ok}`；空 = 从没报过阶段；字段缺席 = 老版本记录 |
| `steps_dropped` | number | 被环形上限（32 步）挤掉的更早步数；0 = 账是全的 |

`batch_park` 记录（每次 park 一条、去重，`BatchPark` / `to_park_record`，`batch_failure_log.rs:98-166`）：

| 字段 | 类型 | 说明 |
|---|---|---|
| `event` | string | `"batch_park"` |
| `at` | string | RFC3339 |
| `dbnum` / `db_type` / `project` / `phase` | | |
| `streak` / `max_attempts` | number | |
| `cause` | string | 为什么停的：`data_batch` / `model_only` / `whole_library_retry_limit`（§4.8.1） |
| `end_sesno` | number | 它不前进，就说明没人往这个库里存新会话 |
| `file_path` | string \| null | |
| `last_reason` | string | 失败账上的那一句（同 §4.8.1 的 `reason`：只跑模型的任务有失败的根时是根摘要，其余是 `warnings.last()`）；权威那句在同 dbnum 的 `batch_failure` 记录里 |
| `first_at` / `last_at` | string | |
| `auto_retry` | bool | 恒 `false` |
| `unblock` | array | 三条解法，按 `cause` 给。`data_batch`：「文件长出新会话（右端 sesno 前进）」/「POST /api/v1/update/execute（选中该库，排上重试窗口后清账）」/「重启进程（账本在进程内）」；`model_only` 与 `whole_library_retry_limit`：人工那一条是「修好原因后 POST /api/v1/update/execute（选中已追平且无在跑批次或数据失败账的库，清除模型重试限制并尝试补算。整库重算用 POST /api/v1/dbnums/{dbnum}/model/rebuild）」（2026-11-12 起；此前的记录里这一条是整库重排） |
| `unblock_note` | string | 「三条路清的是重试账不是病因；先修 batch_failure 记录里那句 reason，否则解开后仍会再 park 一次。」 |

```json
{ "records": [
    { "event": "batch_park", "at": "2026-10-27T10:15:01+08:00", "dbnum": 7997, "db_type": "DESI", "project": "HD",
      "phase": "design", "streak": 1, "max_attempts": 1, "cause": "data_batch", "end_sesno": 92, "file_path": "...",
      "last_reason": "读取增量数据失败: …", "first_at": "...", "last_at": "...", "auto_retry": false,
      "unblock": ["文件长出新会话（右端 sesno 前进）", "POST /api/v1/update/execute（选中该库，排上重试窗口后清账）", "重启进程（账本在进程内）"],
      "unblock_note": "三条路清的是重试账不是病因；先修 batch_failure 记录里那句 reason，否则解开后仍会再 park 一次。" },
    { "event": "batch_failure", "at": "2026-10-27T10:15:00+08:00", "task_id": "db-20261027-101500-000041",
      "project": "HD", "dbnum": 7997, "db_type": "DESI", "phase": "design", "epoch_id": 7, "state": "failed",
      "start_sesno": 85, "end_sesno": 92, "save_time": "2026-10-27T10:14:40+08:00", "file_path": "...",
      "died_at": "...", "reason": "读取增量数据失败: …", "reason_from": "...", "warnings": ["..."],
      "streak": 1, "max_attempts": 1, "parked": true, "auto_retry_left": 0, "elapsed_ms": 5300,
      "staging": [], "steps": [ { "name": "...", "at": "...", "ms": 120, "ok": true } ], "steps_dropped": 0 } ],
  "sources": ["logs/batch-failures-*.jsonl", "logs/queue-stalls-*.jsonl"], "project_filter": "HD" }
```

### 4.9 `POST /api/v1/dbnums/{dbnum}/realign` — 已移除（2026-08-13，ADR-021）
- 2026-08-12 引入、次日随 ADR-021 退役：回退的处置改为默认自动化——扫描/手动入队
  把回退库排成整库重建批次，worker 冻结点复核后 `wipe_dbnum_for_reinit` 清库并按
  首次导入重新解析，端点没有剩余职责（服役期间无对外消费者，plant-ui 未接入）。
- 调用该路径现在返回 404。手工兜底保留同家族的 `DELETE /dbnums/{dbnum}/data`
  （整库快删），操作契约（暂停队列 → 等该库空闲 → 精确 confirm）不变。
  回执（`FastDeleteDbnumResult`：`dbnum` / `ref0s` / `pe_rows` / `noun_tables` / `range_statements` / `elapsed_ms`）
  2026-11-11 起多一格 `model_residue_rows`（GitHub #146）：整库快删的范围取自本库 `pe` 行，`pe` 从来没圈到过的模型行
  ——按需生成对基线没落的库落的（§4.5）、初始化中途留下的——它够不着，此前回成功、那些行原样留着。现在 `pe` 删光之后
  补一刀：范围从残留行自己的 id 圈、逐个按位解码核对确实属于本库（解到别的库就报错、不删），这一格是清掉的行数
  （`inst_relate` + `tubi_relate`，按 `dbnum` 列数）；没有残留为 `0`，不多发一句写库。
  **2026-11-12 起整库清库在删任何东西之前先清复合键的两张边表**（整库快删、回退重建、人工重新解析、升级清库同一条路，
  `fast_delete::wipe_dbnum_rows_on`）：本库的管身行按 `dbnum` 列与按 Ref0 的复合键区间两种圈法删，每种三句——先顺着管身行上的
  指针删它的盒与变换，再删行；几何边按复合键区间删（语句与 §4.5.1D 那一栏相同）。原因：隐式管身的 `aabb` / `trans` 行按身份的
  SHA-256 做键，不在任何 Ref0 区间里；此前清库删 `pe` 顶点时管身边跟着顶点没了，盒与变换留在库里，随后的初始化一律
  `INSERT IGNORE`，新盒写不进去——回退重建之后，身份没变、几何变了的管身停在回退之前的位置，直到那根分支下一次被重算。
  所以这一格 `model_residue_rows` 里从此不会再有管身行（它们在前面就删了），只剩 `pe` 圈不到的 `inst_relate`。
- **`DELETE /dbnums/{dbnum}/data/above/{watermark}`（按水位删残留）随「恢复即整库
  重初始化」退役**（2026-09-10，决策 d-747）：削库一律改走
  `POST /dbnums/{dbnum}/data/reinitialize`——它排一条整库重建批次，清库在 worker
  冻结点做，与「按水位删掉一段」不是一回事，别当同义替换。
  **同一路径的 `GET` 半边保留**：它只 SELECT，是清库之后自证「真的干净了」的唯一
  现成只读工具。同一句话的规格出处见 `specs/002-watermark-data-backing/spec.md`
  的 FR-012 / FR-012a。

### 4.10 `GET /api/v1/tree/{roots,children,ancestors}`、`GET /api/v1/search` — 模型树与名称搜索（支持双数据源切换）
- 支持可选查询参数 `?source=direct|db`（大小写不敏感，别名支持 `e3d` / `database` / `surreal`；缺省或空串默认 `direct`；其它值回 `400 bad_request`）：
  - **`source=direct`（默认）**：数据源是 e3d-io 直读（`DirectTreeService` + 进程级骨架），**不查 `pe` / `pe_owner`**：
    读透形态（`data_face = read-through` / `store_mode = mem`）下 SurrealDB 里根本没有元素行，树只能从文件解。
  - **`source=db`**：直接查询 SurrealDB 中的 `MDB` / `pe` / `pe_owner` 表（`data_interface::db_tree`），响应顶层返回 `"source": "db"`。
    该模式**要求 `store_mode = rocksdb`（持久化模式）**；若服务端运行在 `store_mode = mem`（读透）模式，请求 `source=db` 会回 **422 `precondition`**。`source=db` 不进行 `GPWL` / `GPSET` / `SCOSEL` 分组规则展开（`resolved=1` 仍按存储关系返回），`ancestors` 不附带 `secondary_parents`，`search` 采用 `pe.name` 索引友好前缀区间扫描（窗口上限 2500）。
  - 能力探测：`GET /api/v1/health` 响应附加 `tree_sources: { "direct": true, "db": <bool>, "default": "direct" }`，其中 `db` 指示当前部署是否允许 `source=db`。
- 四条端点都只读，可选 `?project=&mdb=&namespace=`——给了就必须与本进程身份一致，
  否则 422 `identity_mismatch`（§3）。`?refno=` 收 `a/b` 与 `a_b` 两种写法。
- `GET /tree/roots[?nouns=SITE,APPLDW,GPWL]` → `{ "source": "direct"|"db", "project": "…", "mdb": "/ALL", "nouns": ["SITE", …], "nodes": [...] }`：
  每个 DESI/ISOD 库 WORL 下的直接成员平铺。可选 `?nouns=`（逗号分隔、大小写不敏感、自动去重），
  仅接受 `SITE` / `APPLDW`（WORLD 直接成员里的生成根）与 `GPWL`（分组入口，只供树导航、自身不是生成根），
  缺省 `["SITE"]`，响应通过 `nouns` 原样回显生效列表；传空串或未知 noun 回 `400 bad_request`。
  **没有单一 WORL 根**——一个 MDB 挂多个库、每库一棵，客户端要单根就自己合成一个虚拟根。
- `GET /tree/children?refno=a/b` → `{ "source": "direct"|"db", "parent": "a/b", "view": "stored", "nodes": [...] }`：直接成员，
  未传 `resolved=1` / `resolved=true` 时默认返回存储视图（`"view": "stored"`），
  按元素记录里成员表的存储顺序（`db` 模式按 `pe_owner` 边有序序号），服务端不截断（要分页的自己截）。
- `GET /tree/ancestors?refno=a/b` → `{ "source": "direct"|"db", "refnos": ["a_b", …], "secondary_parents": [...] }`：自己在前，
  沿 OWNER 向上到库顶（`db` 模式上限 64 层，不返回 `secondary_parents`）。
  - `secondary_parents`（数组）：主链 `refnos` 上每一级被哪些分组经 `GPITEM` 显式收录，每项形状
    `{ "member": "a_b", "group": "g_b", "group_noun": "GPSET", "group_name": "/..." | null, "via": "i_b" }`
    （`member` / `group` / `via` 均为 `RefnoEnum` 下划线形，`group_name` 无名时为 `null`；只收有 `via` 的显式 GPITEM 成员，
    不含无 `via` 的 `SCOSEL` 规则成员；`group_scosel` 默认开，嵌套规则组会继续向下展开以索引其内显式成员，显式关闭时不展开）。
    反查表（`GroupIndex`）建不出来时**省略整个 `secondary_parents` 键**（不回 `[]`），避免前端把「反查不可用」误判为「不在任何分组里」，
    且不阻断主链定位。
- `children` / `ancestors` 的 `refno` 不在本 MDB 时回 **404 `not_found`**：既包括库里索引不到
  这个 refno，也包括其 Ref0 在定位器里反查不到任何 dbnum（`1/1` 这类）——后者是确定性的
  「不在这个 MDB」，与前者同码，客户端可负缓存（2026-09-08 前这一种误回 500 `internal`）。
  定位器 / 会话文件的暂时故障仍是 500。
- 节点 = `EleTreeNode` 原样序列化 + HTTP 层外包的一格 `dbnum`：

```json
{ "refno": "24381_2", "noun": "SITE", "name": "/1WCC-PIPE", "owner": "24381_1",
  "order": 0, "children_count": 12, "op": "…", "mod_cnt": null,
  "children_updated": null, "status_code": null, "dbnum": 7997 }
```

- `dbnum` 不加在 `EleTreeNode` 类型上（plant-ui 用 serde 解那个类型，多余字段忽略即
  兼容），而是 handler 在 JSON 层外包一格。它必须由服务端给：refno 的前半段是 Ref0
  不是库号（`CONTEXT.md`「Ref0 库归属」），而浏览器端的几何缓存、可见性、选中全按
  库号分桶。Ref0 不在本 MDB 骨架里时为 `null`——那是「答不出」，不是 0 号库。
- `GET /tree/children?refno=a/b&resolved=1` → 解析视图（`"view": "resolved"`）：`GPWL` / `GPSET`
  的 `GPITEM` 换成 `GPREF` 指向的设计元素，规则组有非空 `SCOSEL` 时默认求值并回出命中成员
  （E3D 没有 `group_scosel` 这道开关；gen-model 的开关只用于显式关闭回退）。行上按类型多出 `via` / `secondary` / `rule` 三格：主链子节点三格都不出现；
  `GPITEM` 解析成员是「那个 GPITEM 的 refno + `secondary: true` + `rule: false`」；规则成员是
  「`via: null`（键必须出现）+ `secondary: true` + `rule: true`」。
  展开时解析不出的坏槽在顶层 `unresolved` 数组里，每项 `{ via, target, reason }`（`via` / `target`
  **下划线形**，`reason` 是 7 个原因码之一），**空表时整个键不出现**。这一格与 §4.5 / §4.5.2 分组回执的
  `unresolved[]` 逐字段同形，同一个 `handlers::unresolved_slots_json`。
- `GET /search?query=&limit=&cursor=`：
  - `direct`（默认）→ `{ "source": "snapshot", "epoch", "session_vector", "items": [{ "name", "refno": "a/b", "dbnum", "noun" }], "total", "truncated", "next_cursor" }`：
    NAME 子串、大小写不敏感、全库扫描；`limit` 默认 100、夹在 `1..=500`；`query` 为空 400。
  - `source=db` → `{ "source": "db", "project", "mdb", "items": [{ "name", "refno", "dbnum", "noun" }], "total", "truncated", "next_cursor" }`：
    使用 `pe.name` 索引友好区间前缀扫描（`name >= $lo AND name < $hi`，覆盖带 `/` 与大小写变体，单次扫描窗口上限 2500），受 `store_mode = rocksdb` 约束（`mem` 回 `422 precondition`）。
- `noun` 只给**这一页**解：名称索引里没有类型，要它就得回元素记录读一次 `TYPE`——
  搜「PIPE」在大库上命中几万条，对全集解会把搜索拖成秒级。读不出来给空串而不是
  `null`：plant-ui 那边 `noun: String` 带 `serde(default)`，缺省可以，`null` 会让整页
  反序列化失败。

### 4.10.1 `POST /api/v1/group/write` — 分组写侧异步任务（GPWL / GPSET / GPITEM / SCOSEL）

把一批分组变更（建 `GPWL` / `GPSET`、加显式成员 `GPITEM` 写 `GPREF`、写规则 `SCOSEL`）登记为后台异步任务落盘（`web_service::group_write::group_write_start` → `data_interface::group_write_task::run` → `vendor/e3d-io` `Transaction`）。

- **请求体**（`GroupWriteReq`）：
  - 可选身份三件套（`project` / `mdb` / `namespace`，平铺在顶层；不一致回 `422 identity_mismatch`）；
  - `ops`（必填、非空数组；空数组回 `400 bad_request`）：按 `kind`（`snake_case`）区分 4 种操作：

| `kind` | 字段 | 语义 |
|---|---|---|
| `create_world` | `world`: refno、`name`: string | 在 `WORL` 下新建 `GPWL` |
| `create_set` | `gpwl`: container、`name`: string | 在 `GPWL` 下新建 `GPSET`（落在父 `GPWL` 所在库） |
| `add_member` | `gpset`: container、`target`: refno、`at`?: `MemberPosition` | 新建 `GPITEM` 并写 `GPREF` 隐式槽（`word_offset=11`）指向 `target`（可跨库，`target` 排除 `GPWL`/`GPSET`/`GPITEM`/`WORL`/`MNUM`）；同一 `target` 已在本组时幂等跳过 |
| `set_rules` | `gpset`: container、`scosel`: `i32[]` | 写入 `SCOSEL`（type-20 二进制 hunk；写前经 `scosel::decode` 校验，空/截断/畸形/未支持 opcode 回 `invalid_scosel`；底层 `e3d-io` `[]` 写 len=0 hunk，不是删除属性） |

  - **refno 语法**：推荐 PDMS 形式 `"a/b"`（如 `"24381/100677"`，也接受 `"a_b"` / `"a:b"`；格式非法回 `400 bad_request`）。
  - **容器引用语法（`gpwl` / `gpset`）**：
    - `"existing:<refno>"` — 引用库里已有的 `GPWL` / `GPSET`；
    - `"in_batch:<N>"` — 引用本批 `ops[N]`（0-based，必须排在当前 op 之前）的 `create_world` / `create_set` 产物。
  - **成员位置（`at`，缺省 `{ "kind": "last" }`）**：`{ "kind": "last" }` | `{ "kind": "first" }` | `{ "kind": "after", "anchor": "<gpitem_refno>" }` | `{ "kind": "before", "anchor": "<gpitem_refno>" }`。`anchor` 必须是成员表里已有的 `GPITEM` refno（不能是 `target`，也不能是本批新建的 `GPITEM`；存在性由 `e3d-io` 在执行期检查）。
- **并发与受理**：
  - 进程级单飞：同一时刻只允许一个 `kind = "group_write"` 任务处于 `running`，并发发起返回 **`409 conflict`**（`"已有一批分组写在进行"`）；
  - 校验请求体通过并受理后立即返回 **`202 Accepted`**：`{ "task_id": "group-write-..." }`；进度与结果通过 `GET /api/v1/tasks/{task_id}`（§4.4，`kind = "group_write"`，阶段 `"validating"` → `"writing"` → `"done"`）查询。
- **两阶段校验与任务结果（`GroupWriteReport`）**：
  - **阶段 0（写前全量只读校验，`validate_ops`）**：基于 `DirectTreeService` 钉住的 `TreeStore` 视图逐条校验容器 noun、target 存在性、target noun（排除 `GPWL`/`GPSET`/`GPITEM`/`WORL`/`MNUM`）、本批重复及 `SetRules` 的 `scosel::decode` 合法性。任一条被拒即整批拒绝、**一条都不写**，任务终态 `state = "failed"`，`result = { "error": "写前校验拒绝整批（N 条不通过，一条都没写）：ops[i]=<reason>, ..." }`。拒绝原因码（`RejectReason::as_str()`）：`target_missing`、`db_not_in_mdb`、`not_a_group`、`duplicate_member`、`not_an_element`、`invalid_scosel`。
  - **阶段 1/2（按库顺序执行，`plan_stages` → `group_exec::execute`）**：每个库开一个独立 `Transaction` 顺序提交；跨库无两阶段回滚，某个库出错即停在当前库并记入 `errors`。`errors` 为空时任务终态 `state = "succeeded"`，非空时为 `state = "partial"`。任务 `result` 为 `GroupWriteReport`：

```json
{
  "committed": [250204],
  "created": [[0, "2013286748/100"], [1, "2013286748/101"]],
  "added": [[2, "2013286748/102", true]],
  "rules_set": [[3, "2013286748/101"]],
  "skipped": [[4, "already_member"]],
  "errors": []
}
```

| 字段 | 形状 | 说明 |
|---|---|---|
| `committed` | `u32[]` | 已成功提交的库号（按提交顺序） |
| `created` | `[usize, string][]` | `(原批次 ops 下标, 新建容器 refno 的 a/b 串)` |
| `added` | `[usize, string, bool][]` | `(原批次 ops 下标, GPITEM refno 的 a/b 串, inserted)`；`inserted = false` 表示目标早已在组里 |
| `rules_set` | `[usize, string][]`（可选） | `(原批次 ops 下标, 写入规则的 GPSET refno 的 a/b 串)`；空时省略（`skip_serializing_if = "Vec::is_empty"`）以保持向后兼容 |
| `skipped` | `[usize, string][]` | `(原批次 ops 下标, 原因码)`；当前原因码为 `"already_member"` |
| `errors` | `[usize \| null, u32, string][]` | `(出错 op 下标或 null, 库号, 错误文本)`；开库 / 提交级错误下标为 `null` |

### 4.11 `GET /api/v1/meshes/{geo_hash}.mesh | {geo_hash}.glb` — 网格的两种线上形态
- 同一个路由、同一道门、同一次读盘，按后缀选输出形态（`web_service::handlers::mesh_glb`）：
  - **`.mesh`（默认口径，plant3d-web 2026-09-09 拍板）**：原样吐 rkyv 归档字节，零转换，
    `Content-Type: application/octet-stream`。前端 `parseMeshGeometry.ts` 手解——布局是
    **冻结契约**：语料按内容寻址落盘，rkyv 一升级连本服务都读不了旧文件；两头各有一道钉
    （本仓 `mesh_glb.rs` 单测、plant3d-web 金样单测，2026-09-09 全量 48,590 份语料扫描通过）。
  - **`.glb`（过渡口径，留一个发布周期）**：现场转 glTF 二进制，
    `Content-Type: model/gltf-binary`。输出**一个三角面 primitive**：`POSITION` + 可选
    `NORMAL`（f32 VEC3）+ `indices`（u32）。法向量数量与顶点数不等时整段省掉 `NORMAL`
    ——错位的法向量比没有法向量更坏。`wire_vertices` 不进 GLB。
- 与 `/assets/meshes/{geo_hash}.mesh`（静态 `ServeDir`，plant-ui 口径）是同一份文件：
  API 版多了 geo_hash 字符集门、404/400 分型与 `immutable` 缓存头，且走 `/api/v1` 前缀，
  plant3d-web 的反向代理 / baseUrl 拼接不必另开一条静态路径。
- 坐标是 E3D 原生 mm、Z-up，不做单位换算（两种形态一致）。
- `geo_hash` 只放行 `[0-9A-Za-z_]{1,128}`。这既是内容寻址键的真实字符集，也是唯一一道
  目录穿越的门——`..`、`/`、`\` 连门都进不了。网格目录取 `get_meshes_path()`，与生成侧
  同一份配置。
- 响应头（两种形态相同）：`Cache-Control: public, max-age=31536000, immutable`、
  `ETag: "{geo_hash}"`。内容寻址键对应的几何永不改变，所以缓存可以给到 `immutable`；
  `.glb` 的转换成本只付第一次，`.mesh` 连这一次都没有。
- 错误：路径不是 `{hash}.mesh` / `{hash}.glb` 或字符集不合 400 `bad_request`；文件不在
  404 `not_found`（与「refno 不存在」同码，客户端可负缓存）；`.glb` 下文件在但编不成
  三角网格（没有顶点、索引数不是 3 的倍数、索引越界）422 `precondition`——那是数据的
  终局，重发同一个键还是同一个结果，不该让客户端当 500 重试。`.mesh` 不解析不转换，
  文件在就按字节交付（空网格这类终局由前端解析器判 null，与 `.glb` 的 422 同一语义）。
- `1` / `2` / `3` 是仓内三份单位几何（单位盒 / 单位圆柱 / 单位球）。客户端本地造这三份
  几何时，参数须与它们对齐，见 `web_service::mesh_glb` 的
  `repository_unit_meshes_convert_end_to_end`（`cargo test -- --nocapture` 打印包围盒）。
- **`?lod=`（显示用粗网格，ADR-096，2026-11-06）**：`lod=0` / 缺省 = 上面的原网格；`lod=1` = 同一个键的
  **显示用粗精度副本**，读 `meshes_dir()/lod1-v1/{geo_hash}.mesh`（`fast_model::mesh_lod1`；目录名带策略版本，
  容差 / 比例 / 门槛一变就换目录）。两种形态（`.mesh` / `.glb`）都认。粗网格是在弦高容差下限 4 mm 下重求的
  同一件几何，至少比原网格少 30% 三角形才存在；只有原网格 ≥ 256 三角形的件才会有（plant3d-web 的
  `DTX_LOD1_MIN_SOURCE_TRIANGLES` 同值，它据此决定要不要来问）。**粗网格不是内容寻址的**——文件名借 L0
  的键，内容随策略版本变——所以这一档**不给 `immutable`**：`Cache-Control: public, max-age=604800`、
  `ETag: "{geo_hash}-lod1v1"`；`lod=0` 的缓存头照旧。没有粗网格 → `404 not_found`「网格 {geo_hash} 没有粗精度
  副本」（太小 / 省不够 / 还没回填；客户端负缓存后用原网格）；`lod` 不是 0 / 1 → `400 bad_request`，在读盘之前判。
  粗网格不进任何身份键、投影、房间判定与 RVM 对拍；清理网格（§4.5.1D）时随 L0 一并删。生成期开
  `AIOS_MESH_LOD1=1` 才顺手产；开关之前生成好的库用 §4.11.3 回填。

### 4.11.1 `POST /api/v1/element/ptset` — 构件目录 P 点集（E3D `PTSET`）

给 plant3d-web 测量捕捉（P-Point 吸附、点→线垂距的轴线）用。此前浏览器端的 P-Point 只有
legacy 模型包的 `ptsets.parquet` 或旧后端 `:3100` `/api/pdms/ptset/{refno}` 两条来源，
gen-model-v1 读透形态两样都没有（投影只存网格与世界矩阵，`ptset` 从未落库）。这条端点**不经
投影、不连库**：与 `element/attributes` 同一口径直读 dabacon 文件，用 e3d-model 的目录链
`SPRE → SCOM → PTRE → PTSE`（`e3d_model::catalogue_point_set`）解出整个点集——与隐式管身两端
所用的 P 点是同一份求值环境算出来的数字（`web_service::ptset`）。

> **库里的副本：`pe_ptset`（2026-10-27，plant-ui #2，ptset 分表计划 W2 / W3）**。这条端点仍不连库；但 SurrealQL 侧的长度函数
> （`resource/surreal/gy_common.surql` 的 `fn::bran_comp_len` / `fn::elbo_len` / `fn::tee_len`，`aios_core`
> `query_bran_fixing_length` 走它们）在烘焙网格的新库上取不到 `inst_info.ptset`，一律算 0。现在由生成服务在
> **整根发布的同一笔事务里**把每个路由成员（BRAN / HANG 等容器的直属管件）与类 28 NOZZ 的点集写进
> `pe_ptset:⟨word0_word1⟩ = { pe, root, dbnum, noun, ptset: { "<P 号>": { pt, dir, bore, noun } }, count, unresolved: [{ number, reason }], sesno, generator, reason, written_at }`
> （局部系 mm，与本端点 `points[]` 同源：e3d-model `GenerationOutcome::point_sets`，`fast_model::ptset_rows`），三个函数改读这张表（`fn::pe_ptset_of`）。
> 没有行 = 这根还没按新版发布过（没有后台补写；需要补齐时用 `POST /api/v1/dbnums/{dbnum}/model/rebuild` 重算该库模型，架构升级另走 §4.5.1D）；有行但 `ptset: {}` = 这件真没有 P 点（`reason` 说明）。

- 请求：`{ "refno": "24381/145031", "include_members": false }`（`refno` 收 `a/b` / `a_b` /
  带 `=` 前缀；身份三元组可选，同 §3）。`include_members=true` 一并解**直属成员**的点集：
  BRAN / EQUI 这类容器自身没有 `SPRE`，测量悬停在容器上时要显示的是成员的 P 点（E3D 元素级
  捕捉的等价口径），前端用这一发代替逐成员请求。
- 响应（构件字段平铺；`members` 仅 `include_members=true` 时出现）：

  ```json
  {
    "source": "e3d-model",
    "refno": "24381/145031", "dbnum": 7997, "noun": "ELBO", "name": null,
    "catalogue": { "component": "24380/1234", "point_set": "24380/1235" },
    "world_transform": [16 个数], "unit": "mm",
    "points": [{ "number": 1, "noun": "PTAX", "pt": [x, y, z], "dir": [x, y, z], "bore": 100.0 }],
    "unresolved": [{ "number": 3, "reason": "P3（PTCA）方向解不出" }],
    "members": [ …同形，每个直属成员一条… ]
  }
  ```

  `pt` / `dir` 在**构件局部系**（mm，`dir` 已归一化）；`world_transform` 是局部→世界的列主序
  16 元素矩阵（THREE `Matrix4.fromArray` 布局，平移在 12–14，mm），与 `model/records` 的
  `world_trans` 同一折叠（`e3d_model::transform::world_matrix`）。`points` 按 `PTSE` 成员原序；
  `unresolved` 是 `PTSE` 里有、但位置 / 方向表达式求不出的点，`reason` 区分「点不在 PTSET」
  与「解码缺口」。
- 状态：`200` 构件存在（没有 `SPRE` 链或目录件没有 `PTRE` → `catalogue: null`、`points: []`，
  那是「这个构件没有 P 点」，E3D 也不画，不是错）；`400 bad_request` refno 写法不对；
  `404 not_found` refno 在所钉会话里不存在；`500 internal` 读库出错。
- 数据时点同 `/api/mbd/v2/pipe`：目标库按 ADR-054 取**文件最新会话**（每次请求新开 `DbSet`），
  MDB 视图进程内只建一次。

### 4.11.2 `POST /api/v1/element/plines` — 型材 PLINE 线（E3D `PLSTART / PLEND pline`）

给 plant3d-web 测量拾取层的 **Pline 过滤器**用（E3D `EDGPLINE.line(dbRef, pline)`：Snap 吸最近端、
Mid-Point / Fraction / Proportion / Distance 沿线派生、Intersect 当 LINE、Perpendicular to 取这条线）。
gen-model-v1 读透形态只存烘好的网格；PLINE 是目录 `SPRF.PSTR`（PTSS）里的二维 p-line（`PLIN`：`PKEY` /
`PX` / `PY`），从未落库，前端从网格上也认不出「哪条棱是 NA」。这条端点**不经投影、不连库**：与
`element/ptset` 同一口径直读 dabacon，复用 e3d-model 建型材实体的那条链
（`section_catalogue → evaluate_section_profile → section_placement | spine_path`，`web_service::plines`），
把每条 p-line 放进截面标架再乘世界矩阵——与画出来的梁是同一份 `JUSL` 对齐、`LMIRR` 镜像、`BANG` 与
中性轴旋转，所以线一定落在梁的实体上。

- 请求：`{ "refno": "24381/177301" }`（`refno` 收 `a/b` / `a_b` / 带 `=` 前缀；身份三元组可选，同 §3）。
- 响应（世界系，mm）：

  ```json
  {
    "source": "e3d-model",
    "refno": "24381/177301", "dbnum": 7997, "noun": "SCTN", "name": "/COL-1", "unit": "mm",
    "justification_line": "NA",
    "plines": [
      { "key": "NA",  "offset": [0.0, 0.0],   "start": [x, y, z], "end": [x, y, z], "dir": [x, y, z], "length": 3000.0 },
      { "key": "TOS", "offset": [0.0, 150.0], "start": [x, y, z], "end": [x, y, z], "dir": [x, y, z], "length": 3000.0,
        "start_cut": [x, y, z], "end_cut": [x, y, z] }
    ],
    "snap_points": [
      { "refno": "24381/177316", "noun": "SNOD", "kind": "node",  "zdis": 435.56, "position": [x, y, z] },
      { "refno": "24381/177317", "noun": "SJOI", "kind": "joint", "zdis": 435.56, "position": [x, y, z] }
    ],
    "notes": []
  }
  ```

  `start` / `end` 是 E3D `PLSTART pline` / `PLEND pline`：p-line 在 `POSS` / `POSE` 两个截面平面上的点
  （`EDGPLINE.line` 缺省 `cut = false` 取的就是这两个），**不**按 `DRNS` / `DRNE` 斜切；斜切后的端点
  `PLSTCUT / PLENCUT` 另给在 `start_cut` / `end_cut`，只在端面不垂直于轴时出现（E3D Pick Settings「Pline End
  Position = Cut」时前端拿它当端点）。`offset` 是 p-line 在截面平面里、`JUSL` 对齐与 `LMIRR` 镜像之后的位置
  （`JUSL` 那条线恒为 `[0, 0]`，它就是 `POSS → POSE`）。`plines` 按 `PSTR` 成员原序；`notes` 是截面求值 / SPINE
  建路径的非致命记录（与实体生成的 notes 同源）。
- `snap_points`（2026-09-14 起）：E3D Pick Settings「Significant Snap Points」（Fittings / Joints / Nodes 三档）
  的分段点来源——`EDGPLINE.snapLine` 在 Significant Snaps 开着时 `COLLECT ALL (FITT | SJOI SUBJ | SNOD) FOR sctn`，
  把每个成员的位置 `LINE.near` 投到 p-line 上，Snap / Distance / Proportion / Fraction 只作用在光标所在的那一小段。
  这里只给**成员与它的位置**（分不分段、哪几档算是前端 Pick Settings 的事）：走遍 SCTN 名下全部后代，
  `kind` 按 noun 归档（`FITT` → `fitting`，`SJOI` / `SUBJ` → `joint`，`SNOD` → `node`；PJOI / SCOJ 等其余成员不算），
  `zdis` 是沿轴离 `POSS` 的距离（自己的 `ZDIS`；SJOI / SUBJ 的模板没有 ZDIS，取属主链上最近 SNOD 的——E3D 的关节挂在
  节点上），`position` 是世界系 mm：SNOD / SJOI / SUBJ 取对齐线（`JUSL`）上 z = ZDIS 的点，FITT 取它的目录标架原点
  （`section_fitting_placement`，与画出来的配件同一处）。按 `zdis` 升序、同一 ZDIS 节点先于关节。
  **只 SCTN 给**——E3D 的 GENSEC 分支不调 `snapLine`，GENSEC 与 `plines` 为空时一律 `[]`。老构建没有这一格，
  前端按空处理。
- GENSEC 只接**直 SPINE**（一段 `POINSP → POINSP`，两端 + `BANG` 走 `placement_between`）；含弧的 SPINE 在 E3D
  里是 `edgPline.arc()` 不是 `line()`，回空并在 `reason` 说明。GENSEC 的 `DRNS / DRNE` 在 SPINE 上，本期不给 cut 端点。
- 状态：`200` 构件存在——不是 SCTN / GENSEC、没有 `SPRE`、目录链断、SPRF 无 `PSTR`、GENSEC 含弧 →
  `plines: []` 且带 `reason`（E3D 同样没有 p-line 可拾，不是错）；`400 bad_request` refno 写法不对；
  `404 not_found` refno 在所钉会话里不存在（含其 db 不在项目 / MDB 里）；`500 internal` 读库出错。
- 数据时点同 §4.11.1。

### 4.11.3 `POST /api/v1/mesh-lod1/backfill`、`GET /api/v1/mesh-lod1/backfill/{task_id}` — 给已有库补显示用粗网格（ADR-096，2026-11-06）

- 为什么有它：开着 `AIOS_MESH_LOD1` 的生成会顺手产粗网格，但开关之前生成好的库一个都没有，而目标与上一轮
  逐位相同、缓存命中的根不会再生成。整库重生成太贵；这条路**只求值、只写 `lod1-v1/`**，L0 文件与库里的行
  一个字节都不动。
- `POST` 体：`{ "project"?, "mdb"?, "dbnums": [7997, 7999] }`（身份字段同 §3；`dbnums` 去重、空表 400）。
  回 `202 { "task_id" }`。`AIOS_MESH_LOD1` 没开 → `412 precondition`（本进程不产粗网格，也不回填）；已有一次
  回填在跑 → `409 conflict`（回填按根走几何闸，两次并行只会互相抢）。
- 任务体：先把**标准单位圆柱**的粗网格一次写全（234 个键，幂等；服务启动时若开着开关也会跑一次），再逐库：
  交付单元根按初始化同一条路从文件枚举（`initialization_roots`）；每根在几何闸下 L0 只求值、只算网格身份——
  **不写 L0、不算房间、不碰库**——L0 文件不在盘上的件视为未发布、跳过；其余按盘分拣：已有 `.mesh` 计 reused、
  有 `.none` 标记（此前求过、省不够）计 skipped、都没有的才在 4 mm 容差下限下把整根再求值一遍落盘。
  一根失败只记账、不中断；一个库连根都枚举不出来（不在当前 MDB）记进 `dbnums_failed`，别的库照补。
- `GET` 回任务行（形状同 §4.4）：`state` 为 `running / succeeded / partial / failed`（有根失败、有件写失败或有库
  起不来 → `partial`），`stage` 为 `prepare-canonical` / `dbnum-{n}`，`units_done / total_units` 按根累计，
  `result` 是账：`{ dbnums, dbnums_failed: [[dbnum, reason]], roots, roots_failed, unpublished, identity_failed,
  bake: { written, reused, known_skipped, skipped, unmatched, failed } }`。`unmatched` = L0 要粗网格的件在粗精度
  快照里对不上（粗容差下 CSG 失败 / 被丢 / 变成了标准图元），不留标记、下次再试。
- 幂等：再跑一次全是 `reused` / `known_skipped`，耗时只剩枚举与 L0 求值。同一账也进生成报表
  （`E3dPersistReport.lod1_*`）与逐根日志 `model root generated: … lod1={ms}`。

#### 空间分块快照与实例包

`capabilities.scene_manifest_version = 1` 表示提供以下两条只读路由。身份字段与 §4.5.2 相同。空间分块只读取已有记录，不触发生成、补算或粗网格回填。客户端应保留旧的按根分页路径。

1. `POST /api/v1/scene/manifest` 接收 `project`、`mdb`、`namespace` 和单个 `generation_root`。该字段表示记录查询的祖先范围，可以为 SITE。返回 `version`、`generation_root`、`snapshot`、`origin`、`nodes`、`assets` 和 `lod_version`。来源包含库、模型来源、会话向量和快照代次。网格表按内容键给出原文件的估算字节数及是否有粗网格。空结果使用空节点数组。
2. 节点 0 是根。`bounds` 是毫米制世界坐标的最小 XYZ 和最大 XYZ。`records`、`instances`、`estimated_bytes` 描述子树总量。内部节点给 `children` 两个数组下标，叶给 `tile`。按最长轴中位数划分，每条记录只归一个叶。512 条记录、512 个实例、4 MiB 估算几何是拆分目标，单条大记录保持完整。
3. `POST /api/v1/scene/instances/batch` 接收相同身份、清单返回的 `snapshot` 和 1 至 32 个不重复的 `tiles`。返回 `application/octet-stream`，禁止缓存。包最大 32 MiB，按请求顺序排列。无效请求返回 400，版本不一致、已过期或被淘汰返回 409，构建繁忙返回 503。失败时丢弃整个候选快照。
4. 单次构建最多 250000 条记录、128 MiB 记录 JSON，最多并行构建两份。实例包在进程内保留至多 5 分钟、16 份、合计 128 MiB。跨进程部署需将两次读取路由到同一实例，或由客户端回退。服务不会创建长期空间索引。

**PSC1 二进制格式**

所有长度、数量和索引均为小端 u32。包以四字节 ASCII `PSC1` 和叶数量开头，每个叶为 ID、载荷长度及载荷，末尾为 `PSCE`。载荷是记录数量，随后每条是一组有类型的 `[ordinal, 原始记录]`。序号从零开始，以同一快照的原查询顺序为准。重复 RefNo、同位置管段、`tube` 和 `owner` 均保留。

值首字节 0、1、2 表示 null、false、true。3、4、5 后接小端 u64、i64 或 f64。6 后接字典字符串，7 后接元素数及各值，8 后接字段数及各组字典键和值。每叶有独立的空字典。字符串先写索引，等于字典长度时后接 UTF-8 字节数和字节并按序追加，小于长度时复用，大于长度为错误。不得接受未消费尾部、非有限数、重复属性、重复序号或数量不符的包。

### 4.11.4 `POST /api/v1/meshes/batch` — 一次取一批网格（`.mesh` 原样字节，2026-11-10）

- 为什么有它：一个节点常有上千种网格，逐个 `GET`（§4.11）在浏览器里就是上千次请求——本机实测 1486 种网格
  要 1.42 秒；生产的 nginx 只有 HTTP/1.1、同一主机 6 条连接，会更慢。这条路一次请求带一批键，响应是一段
  二进制流，一个键一帧。**§4.11 的单个路由不变**：两条路读同一份文件、过同一道字符集门。
- 默认给原网格。指定 `lod=1` 时必须同时传当前策略版本，仅读取已有显示副本。`.glb` 仍走 §4.11。
- 实现在 `web_service::mesh_batch`。

**请求**

`Content-Type: application/json`，体：

```json
{ "keys": ["e3d_baked_v2_6f0c…", "1", "2"] }
```

| 字段 | 要求 |
|---|---|
| `keys` | 必填。`1..=1024` 条；每条 `[0-9A-Za-z_]{1,128}`（与 §4.11 的 `geo_hash` 是同一道门）；不许重复 |
| `lod` | 省略或 0 读取原网格，1 读取已有粗网格，其他值返回 400 |
| `lod_version` | 仅限 `lod=1`，此时必须与 `capabilities.mesh_batch_lod_version` 一致。缺失或不匹配返回 400 |

其余字段忽略。不需要 `project` / `mdb`：网格键是内容寻址的，和 §4.11 一样不过身份门。

**响应 200**

`Content-Type: application/octet-stream`、`Cache-Control: no-store`，分块传输（没有 `Content-Length`）。
体由一个流头、N 帧、一个流尾依次拼成，**整数一律小端**：

| 段 | 长度 | 内容 |
|---|---|---|
| 流头 | 4 | 魔数，ASCII `PMB1`（`50 4D 42 31`）；末位是格式版本 |
| | 4 | `u32` 帧数 N，等于请求里 `keys` 的条数 |
| 帧 × N | 见下 | 第 i 帧对应 `keys[i]`，顺序与请求一致 |
| 流尾 | 4 | 魔数，ASCII `PMBE`（`50 4D 42 45`） |
| | 4 | `u32` 帧数 N，与流头相同 |

一帧：

| 相对帧首的偏移 | 长度 | 内容 |
|---|---|---|
| 0 | 1 | `u8` 状态，见下表 |
| 1 | 1 | `u8` 键的字节数 `key_len`（1..=128） |
| 2 | 2 | `u16` 保留，恒为 0 |
| 4 | 4 | `u32` 内容字节数 `payload_len`（状态不是 0 时为 0） |
| 8 | `key_len` | 键，ASCII，与 `keys[i]` 逐字节相同 |
| | 0..7 | `00` 补齐到 8 的倍数 |
| | `payload_len` | 内容 |
| | 0..7 | `00` 补齐到 8 的倍数 |

帧长 = `8 + ceil8(key_len) + ceil8(payload_len)`，`ceil8(n)` 是不小于 n 的最小的 8 的倍数。流头也是 8 字节，
所以**每一帧、每一段内容相对响应体起点的偏移都是 8 的倍数**：整段收完再拆的话，可以直接在整块缓冲上
按偏移建 `Float32Array` / `Uint32Array` 视图，不必先把每个网格拷出来。边收边拆的话，一帧有多长在收到它的
前 8 个字节时就确定了。

状态：

| 值 | 含义 | 客户端怎么办 |
|---|---|---|
| 0 | 有。内容是这个键 `.mesh` 的原样字节，与 `GET /api/v1/meshes/{键}.mesh` 的响应体逐字节相同 | 解析；内容寻址，可以按键长期缓存 |
| 1 | 没有这个文件 | 同 §4.11 的 404，可负缓存 |
| 2 | 文件在，但这一次没读出来（I/O 错误，原因在服务端日志里） | 稍后重发，或对这个键走 §4.11 |
| 3 | 没读：这一批的内容总量到了上限 | 把这一帧起的所有键再发一次 |
| 其他 | 保留 | 当成这个键这次没拿到，走 §4.11 |

**上限**

- 个数：一次最多 1024 个键。超了整次 400，一个都不读。
- 总字节：一次响应里状态为 0 的内容字节数之和不超过 32 MiB（33 554 432；帧头和补齐不计）。服务端按请求
  顺序逐键累计：某个键的文件加上去会超、而此前已经给出过内容，那么**这一帧和它之后的所有帧**都是状态 3。
  由此有两条保证：第 0 帧永远不是 3（单个网格再大也取得到）；3 一旦出现就一直到末尾，不会夹在中间。
  现有网格的中位数是 5 KB、最大 2.3 MB，256 个键一批通常是几 MB，正常用法碰不到这条线。
- 这两个数在 `/health` 的 `capabilities` 里：`mesh_batch_max_keys`、`mesh_batch_max_bytes`（§4.1）。
  没有这两格的后端就没有这条路由。

**完整性**

响应体必须以流尾（`PMBE` + N）结束。没有流尾 = 中途断了（连接断开，或服务端异常）：已经收全的帧可用，
其余的键重发。

**错误**（都在发出任何响应体之前）

| HTTP | code | 场景 |
|---|---|---|
| 400 | `bad_request` | 体不是 JSON 或形状不对；`keys` 缺失、为空、超过 1024 条、有重复、有键不合字符集；`lod` 不是 0。形状同 §3 |
| 405 | — | **没有这条路由的旧后端**：路径落到 §4.11 的 `GET /api/v1/meshes/{file}` 上，方法不对，回 405（`Allow` 里只有 `GET`、`HEAD`，没有响应体）。客户端见 405（或经代理变成的 404）就退回逐个 `GET` |
| 413 | `payload_too_large` | 请求体超过 2 MiB（框架的缺省上限）。1024 个键的合法请求不到 140 KB。形状同 §3 |

有了这条路由之后，`GET /api/v1/meshes/batch`（方法不对）回 405，此前是 400；`batch` 不带后缀，本来就不是
合法的单个网格路径。

**服务端的做法**

- 网格目录和 §4.11 是同一个解析口（`options::meshes_dir()`），键过了 `is_valid_geo_hash` 才拼路径。
- 读盘限并发：一次请求同时在读的文件不超过 16 个，全进程这条路由同时在读的不超过 32 个。响应按请求顺序
  流出，先读完的靠后的帧在队里等前面的。
- 建议的用法：一批 256 个键上下，3–4 批并发。

### 4.12 模型取数源路由（`model_source`）——未初始化的库由 API 供数，已初始化的以 rocksdb 为准

出处：`docs/plans/2026-09-06-rocksdb-batch-write-and-cata-dependency-plan.md` §8（共识 d-29）；
实现 `data_interface::model_read_route`。

- **判据只有一处**（`model_read_route::route`）：`database` ⇔ 数据面是 `ingest` ∧ 该库
  `applied_sesno > 0` ∧ 该库没有数据批次任务在跑（`task_registry`）∧ `model_sesno == applied_sesno`
  （ADR-071 D8 原文是「三水位相等」；第三枚 `room_sesno` 随房间流程退役后只剩两枚，仍是同一次
  读进程内镜像）；其余 `memory`，理由**六选一**、按此优先序只报最靠前的一条（`MemoryReason`，`src/data_interface/model_read_route.rs:80-107`；逐条判据见下表）：
  `read-through` / `data_watermark_unestablished`（基线未落）/
  `initialization_publishing`（基线落了、该库的 dbnum 任务在飞；字面值沿用，含义 = 「这个库正在被写」）/
  `model_lagging`（数据到了 T、模型水位没追上：库里的模型行是旧版，进程内投影更全）/
  `watermarks_inconsistent`（模型水位跑到数据前面：水位超前 = 不一致，见下）/
  `model_watermark_unavailable`（读不到模型水位：缺席不是相等，见下）。
  `room_lagging` 随房间流程退役（§4.7.2），不再作为理由出现。
  原文「模型水位跑到数据前面不算落后（那是 M2 违反，另有对账管）」作废，以下表与「水位超前 = 不一致」一条为准。

| 序 | `model_source_reason` | `MemoryReason` | 判据（`src/data_interface/model_read_route.rs`） |
|---|---|---|---|
| 1 | `read-through` | `ReadThrough` | 数据面是读透形态 |
| 2 | `data_watermark_unestablished` | `DataWatermarkUnestablished` | `applied_sesno <= 0`：基线未落 |
| 3 | `initialization_publishing` | `InitializationPublishing` | 该库的 dbnum 任务在飞（「这个库正在被写」） |
| 4 | `model_lagging` | `ModelLagging` | `model_sesno < applied_sesno` |
| 5 | `watermarks_inconsistent` | `WatermarksInconsistent` | `model_sesno > applied_sesno`：模型水位**超前**（`:206-207`） |
| 6 | `model_watermark_unavailable` | `ModelWatermarkUnavailable` | 读不到模型水位（`None`）：1–3 照常先判，命中不了就报这条，取代 4 / 5（`route_with_optional_model_watermark`，`:222-259`） |

判定次序见 `route`（`:186-220`）；字面值见 `MemoryReason::as_str`（`:97-107`）；路由结果 `{dbnum, source, reason}`（`ModelReadRoute`，`:110-117`）
经 `columns()` 落成 `model_source` / `model_source_reason` 两列（`:133-138`）。

- **水位超前 = 不一致**（`model_read_route.rs:190`：「两枚水位必须严格相等；模型水位落后或异常超前时，持久层都不能冒充权威读源」）：
  模型水位跑到数据前面报 `watermarks_inconsistent`、走 `memory`，不再按「不算落后」放行读库。模型水位缺席同理
  fail closed 到内存读源（「缺席不是相等」，`:222-259`），报 `model_watermark_unavailable`。
- **按根回读 durable 给三档**（`ModelReadRoute::allows_durable_fallback`）：`model_lagging`（GitHub #74，2026-10-27）、
  `initialization_publishing`（2026-10-28）、`data_watermark_unestablished`（2026-11-11，GitHub #146）。三档里库上的行都是
  一根一笔事务写下的完整的某一版：模型落后时是 S 时刻整库落过的旧快照，加上此后逐根落成的新行；任务在飞时，在飞的写者替换
  一根要么整根成、要么一行不落；基线没落时是按需生成经写后台整根落下的（没有水位作保，§4.5）。`/model/records` 对请求的节点：
  投影里有回执的根读投影，其余的读库里的行（GitHub #407，2026-11-27；此前只在节点名下一条回执都没有时才回读）。
  其余三档不许：读透的库从来不是权威；水位缺席 / 倒挂说明库行不可信。
- **`memory` 库上的 `POST /model/generate`（旧名 `/model/ensure`）**：不等初始化队列、自己不进数据批次队列、不盖水位；
  库里缺这个节点的数据时，入库只在人确认之后经 §4.5.4 排（整库，2026-11-19，Spec 041，ADR-103）。ingest 的
  内存路由以进程内投影为准；持久层是外部那台库时，每个发布的根另由写后台整根落库（2026-11-11 用户定：基线没落的库，
  按需生成的结果也会写进库，§4.5；内嵌 kv-mem 下只有投影）。read-through 则把同一候选投影逐根事务发布到 spawned/embedded
  kv-mem（仍不落 rocksdb），连同房间边（逐根回执不落库，ADR-079）。回执多四格：
  `dbnum`、`model_source`、`model_source_reason`、`durable`（`false` = 读者不能指望这批行活过进程重启——重启后投影是空的，
  基线没落的库又不回读库；它不是“没有写 process store”，也不是“库里没有行”）；`publication_status` 取 `ready` / `empty`。
- **`memory` 库上的 `POST /model/records`**：从进程内投影回，`source = "model-memory"`；请求的根按祖先理解，
  投影里它名下盖过章的生成根逐根取；一根都没有回 `200` 空数组（ADR-086，2026-10-09 起；此前是 409
  `not_generated:`，客户端先 ensure 再查的顺序已随 plant-ui ADR-0030 取消）。
- **`database` 库上**两条接口与 §4.5 逐字相同：`records` 读 rocksdb（`source = "model-database"`），
  `generate`（旧名 `ensure`）落库后读库。一次 `records` 请求是单根、或一批同库的根（`generation_roots`，跨库 400，§4.5.2），
  只落在一个库上，所以一个响应只有一个源；
  回执同样带 `dbnum` / `model_source` / `model_source_reason` / `durable`。
- **`GET /dbnums`** 每行加 `model_source` / `model_source_reason`（§4.7），喂给判据的是行上自己的
  `applied_sesno` / `model_sesno`；没有模型判决列的行（非 DESI 库、这一次
  普查失败）**不判落后**——「不知道」不写成 `model_lagging`。读透形态的冷行恒 `memory` / `read-through`。读不到模型水位的行前三档照常先判，其余报
  `memory` / `model_watermark_unavailable`（`handlers.rs:3869` 调 `route_with_optional_model_watermark`），不按相等放行。
- **翻面事件**：该库的 dbnum 任务跑完（收尾那一笔把两枚水位盖齐）→ `database`；回退重建清库 →
  `memory`。两处都在 WS `tasks` 主题发 `model_source_changed { dbnum, model_source }`（§5.3）。
  客户端只刷那一格、不重载场景——内存投影与刚落的行是同一版文件算出来的，下一次范围重载自然读到 rocksdb。

### 4.13 `GET /api/v1/spatial/{nearby, nearby/refnos, nearby/tree, nearby/branches, negative-nouns, nearest-clearance, centerline, surface-clearance, rooms, rooms/{refno}/tree}` — 进程内空间树的邻近查询

出处：`plant3d-web/docs/plans/2026-09-13-spatial-range-query-gen-model-v1-memory-tree-plan.md`（§3.1 契约、§3.2 流水线，
§5 六项拍板均按推荐项 (a)）；实现 `fast_model::spatial_query` + `web_service::handlers::spatial_*`；消费方是 plant3d-web
`model-source/genModelV1/spatialSource.ts`（抽屉「按范围查找」在 `?model_source=gen-model-v1` 下走这三条，legacy 源仍走旧后端
`/api/sqlite-spatial/*`）。2026-09-16 起（本仓 `docs/plans/2026-09-16-bran-centerline-nearest-clearance-v1-dev-plan.md` §3.1 / §3.2）
`nearby` 与 `nearby/refnos` 多一档 `source_mode=bran_centerline`（§4.13.1），并新增第四条 `nearest-clearance`（§4.13.2）；
同日晚再加第五条 `centerline`（§4.13.3：把一条 BRAN 的中心线线段表原样给前端，只读库、不碰树）；第六条 `surface-clearance`
见 plant3d-web `docs/plans/2026-09-17-component-to-wall-surface-clearance-plan.md` §5。**2026-09-20 起**（plant3d-web ADR 0067 /
`docs/plans/2026-09-20-spatial-query-room-and-discipline-filter-plan.md`）`nearby` 与 `nearby/refnos` 多两个过滤维度 **`rooms=`（房间）**
与 **`spec_values=`（所属专业）**，结果多 `spec_value` / `spec_groups` / `filter_options.spec_values` / `by_spec_value` / `room_status`，
并新增第七条 `rooms`（§4.13.4：在册房间清单 + 房间体制状态）。**同日晚**（plant3d-web ADR 0068 /
`docs/plans/2026-09-20-spatial-room-hierarchy-tree-plan.md`）再加第八、九条 **`nearby/tree`**（§4.13.5：同参的一次查询折成
房间 → 专业 → 最小交付单元类型 → 单元 → 构件 的层级树）与 **`rooms/{refno}/tree`**（§4.13.6：一间房的同一棵树，给房间浏览）。
**2026-10-22 起**（`fix/nearby-branches` 快进并入 `refactor`，`d3145d26a`）再加第十条 **`nearby/branches`**（§4.13.7：以一条 BRAN 为源，
把候选折成所属 BRAN 根、并把当前投影里的隐式管身一起算进去，答「周边有哪些管道」）。
本节的邻近查询使用只读 GET。支吊架接口见 §4.13.9。

- **候选只来自进程内的 `GLOBAL_AABB_TREE`**（`aios_core::room::room`）：拿**读锁**、锁内只把候选 `collect()` 成一个 `Vec`、
  随即放锁；不取空间串行锁、不写树（`aabb_tree.rs` 的写点白名单测试只认三个文件，本模块不在其中；
  `spatial_query_never_writes_the_tree_or_takes_the_serial_lock` 另钉一道源码扫描）。dbnum / name 都在锁外补——补属性要回
  元素记录读盘，不该压在树的读锁下拖慢写侧收敛。三条都只读、都是 GET，可选 `?project=&mdb=&namespace=`，与 §4.10 同一道
  身份门（不一致 422 `identity_mismatch`）。
- **覆盖面 = 「已生成过模型的构件」**（响应 `coverage: "global-tree"`）：树里只有经 `converge_tree_after_persist` 进过树的盒；
  没 `ensure` 过的构件、隐式管身 `tube`、`ModelMemoryStore`-only（`ProjectionOnly` / memory-only 库）的盒第一版都不是候选
  （计划 §5-5 按 (a)）。客户端在结果区提示「结果仅含已生成过模型的构件」，要更全就先 `/model/ensure` 或整库生成。
- **门禁**：`spatial_state::current_state()` 不在 `Ready` / `ReadyEmpty` → **503 `spatial_not_ready`**，带 `Retry-After: 5`，
  `detail.state` 是状态字面值（`uninitialized` / `loading` / `rebuilding` / `replay_required` / `degraded_reuse` /
  `degraded_blocked`）。`handlers::SpatialApiError` 仍单独成型，但理由只剩退避时长与统一信封那个固定的 2 秒不同
  （`detail` 与 `Retry-After` 自 2026-09-13 起统一信封也带得动，见 §3 的 `dependency_*`）——客户端按 `code` 分型重试，
  不要当 500。`ReadyEmpty` 放行、直接回空结果
  （`spatial_state: "ready_empty"`）；`AIOS_SPATIAL_COMPUTE` 已退役，空间树恒开装载。

`GET /spatial/nearby` 的 query 参数（全部按字串收、服务端自己解；错误直接是 400 `bad_request`，`message` 直说哪一格错）：

| 参数 | 说明 |
|---|---|
| `refno` \| `x,y,z` | 二选一，同时给 400。`refno` 收 `a/b` 与 `a_b`；`x,y,z` 三个一起给，f32、mm、E3D 世界坐标 |
| `radius` | 必填，mm，`0 < r ≤ 100000`（100 m；再大就是整库扫描，不是「邻近」） |
| `shape` | `sphere`（默认）\| `cube` |
| `nouns` | 逗号分隔，大小写不敏感（服务端按大写比较） |
| `keyword` | 分页前过滤，大小写不敏感；只匹配 refno（`a_b` / `a/b` 两种写法）与 noun，**不匹配 name**（计划 §5-2 按 (a)） |
| `sort` | `distance`（默认：距离升序，同距按 dbnum、refno 兜底）\| `name`（名字只对本页解，全集按 noun、refno 作近似序）\| `spec_distance`（2026-09-20：先按 `spec_value` 升序、0「其他」在前，同专业再按距离 / dbnum / refno——legacy `/api/sqlite-spatial/nearby` 的同名档，抽屉「按专业」排序用它；只在页内按专业分组给不出跨页的专业序）；三种都是全序，翻页稳定。`nearby/refnos` 的全集不看它、恒按距离 |
| `include_self` | 默认 `false`：refno 模式剔除目标自身与祖先链含目标的整个子树；点模式无意义 |
| `include_negative` | 默认 `false`：按 `aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES` 剔除负实体（NBOX / NCYL …） |
| `dbnums` | 逗号分隔 u32，限定库；给了它时答不出库号的条目一律剔除 |
| `rooms` | 逗号分隔的**房间 refno**（`a/b` / `a_b`，2026-09-20）：只保留房间归属含**任一**所选房间的候选（横跨两间房的构件两边都算；材料表取的「主归属」不在这里用）。不在册的房间 → 400 `bad_request`（消息指去 `/spatial/rooms` 看清单）；房间体制此刻答不出来（本进程算不了房间 / 模型未就绪 / 非 hd·hh 构建）→ 422 `precondition`，`detail.reason = rooms_unavailable`、`detail.status` 同 §4.13.4 的 `status`。成员集怎么解见下文「房间归属」 |
| `spec_values` | 逗号分隔的专业值整数（2026-09-20；0 = 其他）：只保留派生专业在其中的候选。专业怎么派生见下文「所属专业」 |
| `dedup_refno` | 默认 `false`，按索引条目返回。设为 `true` 时，`nearby` 和 `nearby/refnos` 按构件计数，同一 Refno 保留满足筛选条件且距离最近的盒，再排序、分组、分页或截断。筛选选项按构件计，`candidate_count` 仍表示原始候选条数。房间树始终按构件去重 |
| `page` / `per_page` | `page` 从 1 起；`per_page` 默认 500、夹在 `1..=1000`（超出钳位，不报错） |
| `source_mode` | `aabb`（默认：源 = 目标含子树的并集盒）\| `bran_centerline`（源 = 这条 BRAN 的真实中心线走廊，见 §4.13.1）；大小写不敏感；只能与 `refno` 搭配，与 `x,y,z` 同给 400 |

- **中心**。点查询直接使用世界坐标，`center.source = "position"`。Refno 查询以目标及其子树的有效几何并集盒为范围，
  `center.source = "refno_aabb_center"`。`include_self=false` 排除目标和贡献几何的子树成员。
  在册房间优先使用常驻面板的并集盒，排除全部在册面板。完整投影按目标或上级生成根的当前回执读取，限定在目标子树内。
  缺少完整回执时，即使目标自身有索引盒，服务端也会在空间树读锁外按 `/model/records` 的路由读取已有模型记录。
  缺少完整回执且未读到有效记录时，依次尝试局部投影和目标索引盒。此时 `warnings` 会提示子树完整性无法确认，距离与自身排除可能有误。
  完整回执已确认子树没有有效几何，或所有来源都没有可用几何时，返回 **404 `not_found`**。
  查询不触发生成。BRAN 中心线的范围与排除规则见 §4.13.1。
- **命中版本**。`nearby` 和 `nearby/refnos` 仅在 `dedup_refno=true` 时返回顶层字符串 `match_revision`。
  `nearby/tree` 和 `rooms/{refno}/tree` 始终返回该字段。同一项目中，查询起点、有效过滤条件和去重命中相同的请求可跨接口比较。
  服务端按距离、库号、Refno 的固定顺序计算摘要，覆盖起点几何、半径、形状、过滤条件、候选是否截断，以及每个命中的
  Refno、noun、专业、库号、距离和最近盒。等距的多个盒按坐标确定唯一结果。版本在分页和 `result_cap` 截断前计算。
  `sort`、`page`、`per_page`、树的明细选择器和 `tubes` 不影响命中版本。
  客户端只比较版本字符串是否相等。版本不锁定数据，也不能代替 `truncated_candidates` 或 `truncated_results` 检查。
- **距离口径**（与前端本地扫描 `aabbMinDistanceToPoint` 同口径，两条纯函数有单测钉住）：点模式是候选盒到点的最小表面距离
  （盒内为 0；sphere 走 rstar `locate_within_distance(p, r²)`，即 `sqrt(distance_2)`；cube 是与 `center ± r` 的盒相交）；
  refno 模式是候选盒到目标并集盒的最小表面距离（逐轴 `max(0, a.min − b.max, b.min − a.max)` 的欧氏范数；sphere 再按 `≤ r`
  过滤，cube 只要与目标盒外扩 r 相交）。`within_radius = distance ≤ radius`，cube 下角落上的条目可以是 `false`。
- **过滤顺序固定**（2026-09-20 起多两格）：`include_self` → 负实体 → `dbnums` → **`rooms`** → 记 `filter_options.nouns` /
  **`filter_options.spec_values`** 计数 → `nouns` → **`spec_values`** → `keyword`。两个 facet 计数落在 `nouns` / `spec_values` /
  `keyword` 之前：它们是给筛选器画可选项用的，选中一个不能让别的从清单上消失；落在 `rooms` 之后：房间是与 `dbnums` 同级的范围收窄。
- **所属专业（`spec_value`，ADR 0067）**：候选属主链上 `TYPE = SITE` 那一级的 `NAME` 按 `DbOption.toml` 的 `spec_value_rules`
  分类（首个命中生效、关键字大小写不敏感；缺省即 legacy 后端 `spec_info.rs::site_name_to_spec_value` 那张：PIPE→1 管道、
  ELEC/DIANQI/电气→2 电气、INST/INSTR→3 仪表、HVAC→4 暖通、CIVI/CIVIL/ARCH→5 土建、STRU/STRUCT→6 结构），找不到 SITE / 都不中为 0「其他」。
  实现 `fast_model::spatial_discipline`：沿 OWNER 逐级读记录、逐级记忆（键含 `DirectTreeService` 的会话指纹，换代整体清空），
  每个元素整个进程生命期最多读一次；首个大半径查询付一次账（5 万候选 ≈ 5 万次记录读，与 `name_of` 同代价）。因为这一账要对
  **全部**候选付，锁外的后半程（过滤 / 派生专业 / 排序 / 切页 / 补 `name`）整段在 `spawn_blocking` 里跑、不占 tokio worker；
  共享记忆的锁只罩查表与写回、不罩记录读，并发查询不在 I/O 上互相串行（2026-09-20 复审后改）。
- **房间归属（`rooms=`，`fast_model::spatial_rooms`）**：成员集的取法与 `e3d.room.lookup` 同一条判据分两路——
  读透形态（`data_face = read-through`）库上不落 `room_relate` 边，用常驻房间模型 + 候选的内存投影记录现算
  （`MemoryRoomCalculator::calculate_for_root`，只读投影快照、**不取空间串行锁**）；没有投影记录的候选（树从快照恢复而本进程没再
  ensure 过的根）判不出归属，计入 `room_status.unresolved`、从结果剔除（**不出 `warnings`**：构件没有房间归属是常态，
  场地、支架、跨房间管道本来就不在任何一间房里）。摄入 / 落盘形态直接读 `SUL_DB` 的
  `room_relate`（`in ∈ 所选面板`），并按候选所在库核 `dbnum_watermark.model_room_generation` 是否当前代（`room_status.library_alignment_current`），
  不是当前代**照常答**、`warnings` 加一句，不 409。
- **上限**：读锁内最多取 `candidate_cap = 200000` 条候选，超出置 `truncated_candidates: true`（`candidate_count` 是过滤前的
  候选数）。`groups`（按 dbnum 计数）与 `total_count` 都是**过滤后的全集**、不受分页影响；答不出库号的条目不进 `groups`。
  不做服务端扫描快照缓存，每页重扫（rstar 查询 ms 级，计划 §5-6 按 (a)）。

响应（200）：

```json
{ "results": [{ "refno": "24383_71586", "dbnum": 24383, "noun": "PIPE", "spec_value": 1, "name": "/P-1001",
                "aabb": { "min": [x, y, z], "max": [x, y, z] }, "distance": 123.4, "within_radius": true }],
  "center": { "x": 0, "y": 0, "z": 0, "source": "position | refno_aabb_center" },
  "radius": 5000, "shape": "sphere",
  "total_count": 0, "returned_count": 0, "page": 1, "per_page": 500, "has_more": false,
  "candidate_count": 0, "truncated_candidates": false, "candidate_cap": 200000,
  "groups": [{ "dbnum": 24383, "count": 0 }],
  "spec_groups": [{ "spec_value": 1, "count": 0 }],
  "filter_options": { "nouns": [{ "value": "PIPE", "count": 0, "is_negative": false }],
                      "spec_values": [{ "value": 1, "count": 0 }] },
  "room_status": { "rooms": [{ "refno": "17496_8516", "room_num": "A101" }], "source": "memory | durable",
                   "matched": 12, "unresolved": 0, "definition_version": "…", "library_alignment_current": null },
  "warnings": ["房间归属不是当前代：所在库的房间边还没对齐到当前房间模型，结果可能过期"],
  "spatial_state": "ready", "coverage": "global-tree" }
```

- `refno` 一律 `a_b`；`dbnum` 先取投影记录，缺则 `DirectTreeService::dbnum_of`，两处都答不出为 `null`（与 §4.10 同义：
  「答不出」，不是 0 号库）；`name` **只对本页补**（`DirectTreeService::name_of`，回元素记录读一次 `NAME`，≤ 1000 条），
  没有名字为 `null`；`aabb` 是 mm、Z-up 的世界坐标盒；`filter_options.nouns` 按 count 降序、同 count 按 noun 字典序。
- **`spec_value`（2026-09-20 起，ADR 0067）**：上文「所属专业」的派生值，每条结果都带（0 = 其他，不是「答不出」）。`spec_groups`
  是**过滤后全集**按专业的计数（与 `groups` 同口径、按专业值升序），`filter_options.spec_values` 是**过滤前**（`rooms` 之后）候选按专业的
  计数（按 count 降序、同 count 按值升序）。此前这里写的「没有专业维度、前端隐藏专业筛选」自本日作废：plant3d-web v1 源
  `capabilities.specValues` 翻为 true，专业筛选 / 排序 / 分组原样点亮。
- **`room_status`** 只在给了 `rooms=` 时出现（老客户端一字不变）：`rooms` 是请求点到的在册房间（refno `a_b` + 房间号）；`source`
  `memory`（读透现算）/ `durable`（读边）；`matched` 是所选房间在本次候选里命中的成员数（过滤前口径）；`unresolved` 见上文；
  `definition_version` 是常驻房间模型这一代的代号；`library_alignment_current` 落盘形态下候选所在库是否都对齐到当前代，读透 `null`。

`GET /spatial/nearby/refnos`：同参、忽略 `page` / `per_page` / `sort`，按距离序给完整命中集、不补 `name`，上限
`result_cap = 100000`（超出置 `truncated_results: true`，`total_count` 仍是全集数；`by_dbnum` 只收答得出库号的条目；
`by_spec_value` 与它同形、键是专业值的十进制字串、0「其他」也进桶；`rooms=` 给了同样带 `room_status` / `warnings`）：

```json
{ "refnos": ["24383_71586"], "by_dbnum": { "24383": ["24383_71586"] }, "by_spec_value": { "1": ["24383_71586"] },
  "total_count": 1, "truncated_results": false, "result_cap": 100000,
  "center": { "x": 0, "y": 0, "z": 0, "source": "position" }, "radius": 5000, "shape": "sphere",
  "spatial_state": "ready", "coverage": "global-tree" }
```

`GET /spatial/negative-nouns` → `{ "nouns": ["NBOX", "NCYL", …] }`：`TOTAL_NEG_NOUN_NAMES` 去重、保持原序；只过身份门，
不看空间树状态。

#### 4.13.1 `source_mode=bran_centerline`（`nearby` / `nearby/refnos`）— 沿 BRAN 真实中心线走廊取候选（2026-09-16）

出处：`docs/plans/2026-09-16-bran-centerline-nearest-clearance-v1-dev-plan.md` §3.1；实现 `fast_model::spatial_centerline`
（走廊几何，纯函数）+ `spatial_query::{resolve_center, collect_corridor_candidates}` + `handlers::prepare_centerline`。
消费方：plant3d-web 抽屉「距离查询」的「沿 BRAN 中心线」一档（`GEN_MODEL_V1_SPATIAL_CAPABILITIES.branCenterline = true`，
`genModelV1/spatialSource.ts` 把 `source_mode` 原样转进 v1 参数）。

- **中心线从哪来**：本仓没有 SurrealDB / `tubi_relate`。走廊来自 `mbd::branch_query(set, refno)`——MBD 管道尺寸
  （`/api/mbd/v2/pipe/{refno}`）用的同一份成员序：每个成员的到达 / 离开点（世界 mm）成一段 `start → end`，含按 E3D 规则合成的
  隐式管身 `TUBI`（refno 写作 `a_b~c_d`）；穿过件（`start == end`，只有 `pos`）不成段。handler 在拿树的**读锁之前**
  `spawn_blocking` 预取走廊（读 E3D 库不能压在树锁下），再走 `/nearby` 原有的读锁内取候选 / 锁外过滤分页流水线。
- **候选**：读锁内对每一段用「段盒外扩 `radius`」当探针 `locate_intersecting_bounds`，按 refno 去重；距离是**整条走廊到候选盒的
  精确最小距离**（线段↔AABB 最近点对，从 legacy `sqlite_spatial_api` 移植、有单测），不是到段盒的。`shape=sphere` 再按 `≤ radius`
  过滤；`cube` 保留探针命中的全部（角落上的 `within_radius` 可为 `false`）。`candidate_cap` 仍是 200000。
  候选覆盖面不变（仍只有 `GLOBAL_AABB_TREE` 里的盒）；隐式管身自己没有 refno、也不在树里，不会成为候选。
- **自身**：`include_self=false`（默认）剔除的集合 = §4.13 的投影子树 **∪** `branch_query` 给出的全部成员 refno——BRAN 的隐含管子与
  成员构件都不算「周边」。`include_self=true` 时两者都放行。
- **中心与响应**：`center` 是走廊盒的中心、`center.source = "bran_centerline"`；响应多一块 `source`，`warnings` 只在非空时出现，
  其余字段与默认模式逐字相同（非中心线模式的响应一字不变）：

```json
{ "center": { "x": 0, "y": 0, "z": 0, "source": "bran_centerline" },
  "source": { "kind": "bran_centerline", "refno": "24381_145018", "segment_count": 12,
              "centerline_bbox": { "min": [x, y, z], "max": [x, y, z] }, "outside_diameter_mm": 219.1 },
  "warnings": ["2 个成员没有长度（穿过件），不参与走廊"],
  "results": [ … ], "radius": 1500, "shape": "sphere", … }
```

  `outside_diameter_mm` 是首个给出外径的成员的外径，取不到为 `null`（这里只透传，§4.13.2 的 `surface=1` 扣的就是它的一半）。
  `nearby/refnos` 同参同实现，只是不分页。
- **错误**（在 §4.13 那一览之上追加，均在树的读锁之前判定）：`source_mode=bran_centerline` 配 `x,y,z` → 400；`branch_query`
  找不到这条 refno → **404 `not_found`**；不是派生隐式管身的路由容器（不是 BRAN）或整条 BRAN 一段都拼不出 → **422 `precondition`**
  （消息直说，与 `/api/mbd/v2/pipe` 同一套映射）。

#### 4.13.2 `GET /api/v1/spatial/nearest-clearance` — BRAN 最近净距：每组最近目标 + 可直接画尺寸的两个端点（2026-09-16）

出处：同上计划 §3.2；实现 `fast_model::spatial_clearance`（参数、量距、分桶全在这一个文件，纯函数 + 本地树夹具单测），
handler `spatial_nearest_clearance` 只做身份 / 取服务 / 状态码。消费方：plant3d-web `genModelV1Api.genModelV1SpatialNearestClearance`
→ `useSpatialCompute`「BRAN 中心线最近清距」（按数据源分流：legacy 源仍打旧后端同名路由），结果经 `branExternalDimensions`
以 `bran-clearance` external source 画进尺寸系统。

**与 legacy `/api/sqlite-spatial/nearest-clearance` 的关系**：入参名、分桶语义、`noun_counts` / `excluded_self_members` /
`resolved_filters` 的形状同形，前端 `BranNearestClearanceRequest/Response` 一字不改就能吃。两点不同，都是本仓既有约定：
① 失败走 HTTP 状态码 + §3 信封（legacy 是 200 + `success:false`），成功体里仍带 `success: true`；② 多一个 `surface=1`
（legacy 没有外径这一列）。

query 参数（全部按字串收；布尔格都认 `1/true/yes/on` 与 `0/false/no/off`；错误 400 `bad_request`，`message` 直说哪一格）：

| 参数 | 说明 |
|---|---|
| `source_refno` | **必填**，`a/b` 或 `a_b`。中心线模式必须是 BRAN；`aabb` 模式任意有盒的构件 |
| `source_mode` | `bran_centerline`（**默认**——与 `/nearby` 相反，这条路由就是为中心线做的）\| `aabb`（别名 `default`：按源含子树的并集盒量距） |
| `target_groups` | 逗号分隔的预置组，大小写不敏感：`wall` = WALL / PANE / GWALL / STWALL，`column` = COLU / SCTN / GENSEC（与 legacy 逐字相同）；未知组名 400 |
| `target_nouns` | 直接点名的 NOUN 白名单，合成一桶 `target_nouns`；可与 `target_groups` 并用 |
| `group_by` | `target_groups`（默认；别名 `group` / `groups`）：一组一桶 \| `noun`（别名 `nouns`）：半径内出现的每个 NOUN 自成一桶。**`target_groups` 下两种目标都不给 → 400**（服务端不补 `wall,column`，legacy 也是 400，前端 `queryBranCenterlineNearestClearance` 自己补）；`noun` 下不给目标 = 半径内全部类型，负几何（`TOTAL_NEG_NOUN_NAMES`）默认剔、显式点名放行 |
| `exclude_nouns` | 目标过滤**之后**再剔掉的噪声类型（如 `WELD,ATTA`），两种分桶都生效 |
| `radius` | mm，默认 **5000**，`0 < r ≤ 100000`（同 `/nearby`） |
| `scope` / `dbnums` | `all_loaded`（默认）\| `same_dbnum`（只看与源同库；答不出源库号 → 不限定 + warning）\| `explicit_dbnums`（必须同时给 `dbnums`）。**给了 `dbnums` 一律按显式限定，`scope` 写什么都不管**（与 legacy 同：dbnums 说了算）；限定下答不出库号的候选剔除 |
| `max_per_group` | 每桶最多几条，默认 **1**，钳到 `1..=100` |
| `include_self` | 默认 **false**（净距场景没人要自己）：剔除 投影子树 ∪ BRAN 成员（§4.13.1 同一口径） |
| `surface` | 默认 `false`。`1` = 距离扣掉 `outside_diameter / 2`（不小于 0），`source_point` 沿连线推到管外表面；**只在中心线模式下生效**——BRAN 没有可用外径 → warning、照中心线口径答；`aabb` 模式下给了 → warning、忽略。`resolved_filters.surface` 回的是**实际生效值** |
| `debug` | 默认 `false`；`1` 多回 `debug{}` 计数块 |

- **流水线**：借 `/nearby` 同一条 `scan_global_tree`——树的读锁内只解中心 + 取候选（源、模式、半径生效，`shape` 恒 sphere）；
  NOUN / 库号 / 自身过滤**全部在锁外、本模块里做**，因为每一步都要计数（`excluded_self_members`、`debug`）。锁外顺序固定：
  `include_self` → NOUN 白名单（或不限 NOUN 时的负几何）→ `exclude_nouns` → 库号 → `distance ≤ radius` → 量距 → 分桶。
  走廊预取与 §4.13.1 完全相同（读锁之前、`spawn_blocking`）。
- **量距**：中心线模式 = 走廊到候选盒的精确最近点对——`nearest.source_point` 在中心线上、`target_point` 在候选盒面上，
  `source_segment_refno` / `source_segment_order` 是命中的那一段（隐式管身 `a_b~c_d`）；`aabb` 模式 = 源盒↔候选盒逐轴取朝向对方的面
  （某轴重叠取重叠区间中点，标注落在两盒真正贴近处而不是角上），`source_segment_refno` = 源自己、`order` 为 `null`。
  `intersects = distance_mm ≤ 0`。`annotation{start_point, end_point, label_mm}` 就是同一对端点 + 距离，前端不再算、直接画。
  `distance_method`：`centerline_aabb_clearance_mm` / `centerline_surface_aabb_clearance_mm`（`surface` 实际生效）/ `aabb_clearance_mm`。
- **分桶**（与 legacy 同语义）：`target_groups` 一组一桶、桶序照请求里的组序、**空桶保留**并记一条 warning「组 `x` 在半径内没有目标」
  （「查了但没有」与「压根没查」对前端是两回事）；`noun` 每 NOUN 一桶、桶序按各桶最近距离再按 NOUN 名、没有空桶。桶内距离升序、
  同距按库号再 refno（与 `/nearby` 同一把尺子）；`max_per_group` 截断。`noun_counts` 是**截断前**、过完全部过滤的按 NOUN 计数，
  两种分桶都带，前端直接当类型 facet。

响应（200；`nearest_by_group` 是数组形态，一桶一项）：

```json
{ "success": true,
  "source": { "kind": "bran_centerline", "refno": "24381_145018", "dbnum": 24381, "aabb": null,
              "segment_count": 12, "centerline_bbox": { "min": {"x":0,"y":0,"z":0}, "max": {"x":0,"y":0,"z":0} },
              "outside_diameter_mm": 219.1 },
  "distance_method": "centerline_aabb_clearance_mm", "unit": "mm",
  "query_bbox": { "min": {"x":0,"y":0,"z":0}, "max": {"x":0,"y":0,"z":0} },
  "resolved_filters": { "target_nouns": ["COLU", "GENSEC", "GWALL", "PANE", "SCTN", "STWALL", "WALL"],
                        "target_groups": [{ "name": "wall", "nouns": ["WALL","PANE","GWALL","STWALL"] },
                                          { "name": "column", "nouns": ["COLU","SCTN","GENSEC"] }],
                        "group_by": "target_groups", "exclude_nouns": [], "scope": "all_loaded", "dbnums": null,
                        "radius": 5000, "max_per_group": 1, "include_self": false, "surface": false },
  "nearest_by_group": [
    { "group": "wall", "nouns": ["WALL","PANE","GWALL","STWALL"],
      "candidates": [{ "refno": "24381_8821", "noun": "WALL", "dbnum": 24381, "distance_mm": 1250.0, "intersects": false,
                       "aabb": { "min": {"x":0,"y":0,"z":0}, "max": {"x":0,"y":0,"z":0} },
                       "nearest": { "source_segment_refno": "24381_145123~24381_145124", "source_segment_order": 3,
                                    "source_point": {"x":0,"y":0,"z":0}, "target_point": {"x":0,"y":0,"z":0},
                                    "vector": {"dx":0,"dy":0,"dz":0} },
                       "annotation": { "start_point": {"x":0,"y":0,"z":0}, "end_point": {"x":0,"y":0,"z":0}, "label_mm": 1250.0 } }] },
    { "group": "column", "nouns": ["COLU","SCTN","GENSEC"], "candidates": [] } ],
  "noun_counts": { "WALL": 3, "SCTN": 7 },
  "excluded_self_members": 37,
  "warnings": ["组 `column` 在半径内没有目标"],
  "spatial_state": "ready", "coverage": "global-tree",
  "debug": { "candidate_ids": 0, "rows_examined": 0, "scope_filtered": 0, "noun_filtered": 0, "distance_filtered": 0,
             "self_filtered": 0, "groups_with_hits": 0, "returned_candidates": 0, "truncated_candidates": false } }
```

- 这条路由的盒一律是 `{x,y,z}` 对象（前端尺寸系统直接吃），与 `/nearby` 的 `[x,y,z]` 三元组**不同**。`refno` 一律 `a_b`；
  `dbnum` 答不出为 `null`（本仓没有 `spec_value` 这一列，前端按可选处理）；`source.aabb` 只在 `aabb` 模式下有值，
  `segment_count` / `centerline_bbox` / `outside_diameter_mm` 只在中心线模式下有值，其余为 `null`；`query_bbox` 是源盒 / 走廊盒外扩
  `radius`；`debug` 仅 `debug=1` 时出现。`spatial_state` / `coverage` 与 §4.13 同义。
- **只读**：GET、不取空间串行锁、不写树、不新增表——`spatial_clearance.rs` 里有一道「不碰 `GLOBAL_AABB_TREE`」的源码钉，
  `aabb_tree.rs` 的写点白名单扫描也不认它。
- **未做**（计划 §3.4）：目标侧仍是 AABB，精算到目标网格留给前端；SCTN / GENSEC 不按姿态区分「竖直才算柱」（D6：GENSEC 目前算 `column`）；
  `surface` 缺省是否该为 `1`（D4）未拍板，当前缺省 `false`。

#### 4.13.3 `GET /api/v1/spatial/centerline` — 一条 BRAN 的中心线线段表：成员到达点→离开点 + 隐式管身，原样给前端（2026-09-16）

出处：同上计划 §3.3 ④（管-管间距纠偏：「两个排管的距离测量是指两条 BRAN 的直段之间，有平行的部分就标注它们的间距」）。
实现 `fast_model::spatial_centerline::{CenterlineSegmentJson, CenterlineResponse, centerline_response}`（纯函数 + 单测），
handler `spatial_centerline` 只做身份 / 参数 / 状态码，走廊取法与 §4.13.1 的 `prepare_centerline` **同一个** `query_branch`
（`mbd::branch_query`，`spawn_blocking` 里读盘）。消费方：plant3d-web `genModelV1Api.genModelV1SpatialCenterline` →
`useDtxTools.measure_pipe_to_pipe`（点两根管 → 各自所属 BRAN → 两条中心线 → 在前端把连续共线的段合成直段、配平行对、算中心距，
写进 `useSpatialCompute`「BRAN 中心线最近清距」同一份结果画尺寸）。

**为什么是「原样给线段表」而不是服务端算平行**：前端已经有整套「结果 → 尺寸」的链路与三维里的点选上下文（点在哪一段、
两根管各是谁），几何只是几十条线段的配对；服务端只负责它独有的事——把 E3D 库里的成员序与隐式管身拼成真实中心线。
前端从网格猜轴线的老路（`computeApproxNearestBetweenObjects` 网格采样）在管-管场景下作废：它给的是任意两个网格的最近点对，
不是两条直段之间的间距。

query 参数（`?project=&mdb=&namespace=` 身份门同 §4.10）：

| 参数 | 说明 |
|---|---|
| `refno` | **必填**，`a/b` 或 `a_b`，必须是 BRAN（不是 → 422 `precondition`，与 §4.13.1 同映射）。空 / 格式非法 → 400 |

响应（200）：

```json
{ "refno": "24381_145018", "dbnum": 24381, "segment_count": 21, "outside_diameter_mm": 114.3,
  "centerline_bbox": { "min": {"x":0,"y":0,"z":0}, "max": {"x":0,"y":0,"z":0} },
  "segments": [
    { "refno": "24381_145019", "order": 0, "noun": "ELBO", "implicit": false,
      "start": {"x":0,"y":0,"z":0}, "end": {"x":0,"y":0,"z":0}, "length_mm": 152.4, "outside_diameter_mm": 114.3 },
    { "refno": "24381_145019~24381_145020", "order": 1, "noun": "TUBI", "implicit": true,
      "start": {"x":0,"y":0,"z":0}, "end": {"x":0,"y":0,"z":0}, "length_mm": 2380.0, "outside_diameter_mm": null } ],
  "warnings": ["7 个成员没有长度（穿过件），不参与走廊"] }
```

- `segments` **按成员序**排好，一段 = 一个成员的到达点→离开点（E3D 世界 mm，与 §4.13.2 `annotation` 端点同一坐标系）；
  穿过件（`start == end`）不出现，所以 `segment_count` ≤ 成员数。`implicit = true` 是按 E3D 规则合成的隐式管身
  （refno `a_b~c_d`，不是构件），`noun` 给 `TUBI`；其余段的 `noun` 是成员自身类型（大写；成员没给 → `UNKNOWN`，不猜）。
  **前端挑「直段」就靠这两格**：隐式管身一定是直的；ELBO / BEND 的到达→离开是弦不是轴，不能当直段用。
- `outside_diameter_mm`：段上的是成员自己的外径（隐式管身没有成员，为 `null`，用顶层那格——首个给出外径的成员的外径，
  §4.13.2 `surface=1` 扣的也是它）。`centerline_bbox` / `warnings` 与走廊一致（§4.13.1）。`refno` 一律 `a_b`。
- **只读库、不碰空间树**：这条不需要 `GLOBAL_AABB_TREE`，所以**没有** 503 `spatial_not_ready` 一档，也不带 `spatial_state` / `coverage`；
  库没 ensure 过也答得出（中心线来自 E3D 库的成员序，不依赖生成过模型）。

#### 4.13.4 `GET /api/v1/spatial/rooms` — 在册房间清单 + 房间体制此刻的状态（2026-09-20）

出处：plant3d-web ADR 0067 / `docs/plans/2026-09-20-spatial-query-room-and-discipline-filter-plan.md` §4.1（Q4 / Q5）；
实现 `fast_model::spatial_rooms::list_rooms` + `handlers::spatial_rooms`。给抽屉「按房间过滤」画可搜索多选下拉：房间号不保证全库唯一，
所以线上一律用房间 refno，房间号在客户端对着这份清单解析。只过身份门（`?project=&mdb=&namespace=`），只读常驻房间模型，
不看空间树状态、不碰 `GLOBAL_AABB_TREE`。

```json
{ "status": "ready | degraded | initializing | disabled | unsupported | failed",
  "reason": "本进程算不了房间（编译时没有 project_hd / project_hh 特性，常驻房间模型不建）：服务端算不出房间归属",
  "definition_version": "…",
  "rooms": [{ "refno": "17496_8516", "room_num": "A101", "name": "/A101-RM", "dbnum": 17496, "panel_count": 6,
              "panel_refnos": ["17496_8520", "…"] }] }
```

- `status` 由「本进程算不算得了房间」（编译期 `project_hd`·`project_hh` 特性；`room_membership` 2026-10-23 起不再是开关，`AIOS_SPATIAL_COMPUTE` 已退役恒开）与常驻房间模型的生命周期折出：算不了 → `disabled`；`Loading` →
  `initializing`；`Unsupported` → `unsupported`；`Blocked` → `failed`；`Ready` → `ready`；`Degraded` → `degraded`（仍给清单，`reason`
  是 problems 首句——Degraded 的模型照常算房间，ADR-073 D10）。非 `ready` / `degraded` 时 `rooms` 为空、`definition_version` 为 `null`；
  `reason` 没有就不出现。客户端据此整块收起房间过滤并写原因。
- `rooms` 只列**在册**房间（名字含 `room_key_word` 且房间号过项目命名校验的 FRMW / SBFR），按 `room_num`、refno 排；`name` 是房间元素
  的 `NAME`（`DirectTreeService::name_of`，百级），`dbnum` 答不出为 `null`，`panel_count` 是它名下在册面板数，`panel_refnos` 是这些
  面板的 `a_b` 列表（前端房间视图用它构建房间体、截断直管；这一格代码里一直有，2026-11-19 补进本文的示例）。
- 与 `nearby?rooms=` 的关系：那里的 422 `rooms_unavailable` 的 `detail.status` 就是这里的 `status`；那里的 400「不是在册房间」指的就是不在这份清单里。

**`member_counts=1`——随清单给出每间房的归属构件数（2026-11-19；Spec 038，ADR-102；实现 `fast_model::spatial_room_counts` +
`spatial_rooms::list_rooms_with_model`）**

部署监控面板的「房间」页要逐间核对房间计算的结果。`member_counts=1`（`true/yes/on` 亦可；非法值 400，与 `tubes` 同一个解析）打开后，
服务端按这份清单所依据的那一代房间模型的面板，从库里的归属关系（`room_relate`，面板 → 构件）现数每间房的构件数。要读库：
样例工程（215 间、63,634 条关系）数一遍 4 – 5 秒，所以要了才数；不落库、不缓存（ADR-102 D1）。

- **缺省关**：不带 `member_counts=` 的响应与不认识这个参数的旧版**逐字节相同**（下面两处新键都不出现），不读库，1 – 2 毫秒。
  前端画下拉框不要带。
- **响应**（只在带了开关、且有清单可给时出现）：`rooms[]` 每项多一格 `member_count`，顶层多一个 `member_counts`：

  ```json
  { "status": "ready",
    "definition_version": "…",
    "member_counts": { "status": "ready | unknown | failed", "reason": "…", "elapsed_ms": 4480,
                       "excluded": { "tube_units": 1520, "negative": 0, "own_panels": 0, "missing": 0 },
                       "owed_dbnums": [7997, 8000] },
    "rooms": [{ "refno": "17496_8516", "room_num": "A101", "name": "/A101-RM", "dbnum": 17496, "panel_count": 6,
                "panel_refnos": ["17496_8520", "…"], "member_count": 123 }] }
  ```

- **口径**（与 §4.13.6 房间树上那间房的 `count` 同一个）：一间房名下各面板的成员按 refno 去重后的个数，**不含管道分支（BRAN）本身，
  直管段也不算**；负实体、这间房自己的面板不计。同一个成员挂在同一间房的两块面板上只算一次，挂在两间房上两间各算一次。
  所以它**不等于** `room_relate` 的条数（样例：逐间去重后的成员合计 63,472，构件数合计 61,952，差的 1,520 全是 BRAN）。
  没有面板的房间是确定的 0（§4.13.6 对这类房间回 404）。样例工程上树能打开的 205 间逐间相等。
- **`excluded`**（只在 `member_counts.status = ready` 时出现）：没计入的四类各有多少（逐房去重后的合计）——`tube_units` 管道分支容器
  （`spatial_tree_view::TUBE_UNIT_NOUNS`，与房间树同一个常量）、`negative` 负实体（`spatial_query::is_negative_noun`）、`own_panels`
  这间房自己的面板、`missing` 关系还在而成员记录已读不出 noun 的。一个成员在一间房里只落进一类，所以
  「`rooms[].member_count` 之和 + 四项之和」= 逐房去重后的成员总数，可以对账。
- **数不出时不给 0**：`member_counts.status` 为 `unknown`（读透形态，归属关系不落库）或 `failed`（读库出错、超过 15 秒、或关系里有
  解析不了的记录号——宁可整次不给也不少算）时，清单照给，每间房的 `member_count` 是 `null`，`reason` 是一句固定的话（库的报错
  原文只进日志），`excluded` 不出现。`reason` 只在 `status` 不是 `ready` 时出现。清单里有、这次计数没覆盖到的房间同样是 `null`。
- **`owed_dbnums`**：期望集内还欠着整库房间重算的库（升序去重），与 `/health` 点名欠账是同一份判法
  （`room_recompute::owed_dbnums_in_scope`）；这些库的归属关系不是当前这一代，构件数可能不全。**恒出现**；评估不出来是 `null`，
  不是 `[]`——调用方不要把 `null` 当成没有欠账。
- **用时与封顶**：先读欠账的库，剩下的时间数构件数，两步合计不超过 15 秒；`elapsed_ms` 是两步合计的实际用时。
- **只读**：不拿房间串行权、不拿库任务的独占权、不动任何水位；生成模型期间可以读，数的是读取那一刻的关系。
- **没有清单时**（`status` 不是 `ready` / `degraded`）不数，`member_counts` 这个键不出现。
- **调用方怎么认旧后端**：旧版忽略不认识的参数，回的是没有 `member_counts` 键的 200——据此判定「这个后端不给构件数」，不要比版本号。

#### 4.13.5 `GET /api/v1/spatial/nearby/tree` — 同参的一次查询折成房间层级树（2026-09-20）

出处：plant3d-web ADR 0068 / `docs/plans/2026-09-20-spatial-room-hierarchy-tree-plan.md` §4.1 / §4.2；实现
`fast_model::spatial_tree_view::assemble_tree` + `spatial_query::nearby_tree` + `handlers::spatial_nearby_tree`。查看范围和查看周边物项默认展示这棵树；模型树 ROOM 标签页浏览一间房走 §4.13.6 的同一棵。

构件查询参数与 `nearby` 一致（`refno | x,y,z`、`radius`、`shape`、`source_mode`、`nouns`、`keyword`、`include_self`、`include_negative`、
`dbnums`、`rooms`、`spec_values`），过滤链也相同（`include_self → 负实体 → dbnums → rooms → nouns → spec_values → keyword`）。树路由另有以下规则。

- **`rooms=` 可选**。省略时，按范围内构件的房间归属自动分组，默认只返回命中的房间。没有归属的构件保留在
  `refno = "unassigned"` 的「未归属房间」分组，不计入房间数。默认根据构件距离和归属列出房间。
  如果房间服务不可用，全部命中仍可从未归属分组查看，`room_status.source = "unavailable"`，`warnings` 提示原因。
  显式传入房间时，只保留属于任一所选房间的构件，所选房间即使没有命中也返回空节点。
- **`include_intersecting_rooms=1` 可选**。补充与查询范围相交的在册房间，即使没有命中构件或直管也可列出。只在两条树路由生效，详见下文。
- **不分页、按 refno 去重**：`sort` / `page` / `per_page` 收下不生效；空间树里同一 refno 的多条条目在这里只算一条（距离取最近）。
- 另两个可选参数只在叶子超上限后用：`unit=<单元 refno>`（`a/b` / `a_b`）/ `other_noun=<NOUN>`——只把这一组的叶子内联进来，树骨架照常给；
  这两项以及 §4.13.5 下述明细批次参数互斥，同时指定返回 400。
- 场景过滤需要全树明细时可指定 `leaf_page=1`。首批从 1 开始，非法值返回 400。小树仍一次返回全部明细。
  超过上限时，每批保留完整树结构和相同计数，返回 `leaf_pages`（总批数） 和 `inlined = "leaf_page:N"`。按单元 Refno 或其他构件类型整组分批，
  同一组的所有房间、专业、构件及直管只在同一批带明细。单组超过上限时独占一批。超出总批数的请求只返回结构和计数。
- **树版本**。两条树路由均返回顶层字符串 `tree_revision`。它基于 `match_revision`，还覆盖房间定义版本、完整的房间归属、专业分组、
  交付单元类型、单元编号与名称、其他构件分组以及各组的全部构件，包括本批省略的明细。
  `tubes=1` 时还包括直管截断状态，以及每个已归组直管的身份、两端类型、距离、长度、包围盒、有效性和跨房放置。
  开启相交查询后，`tree_revision` 还包括相交检测的完整性及每间房的相交标记。构件 `match_revision` 保持不变。
  相同数据下，改变 `unit`、`other_noun` 或 `leaf_page` 不改变两个版本。补读每组或每批明细时沿用首次请求的相交选项。
  合并明细前，客户端应核对树版本。将树与构件列表或编号集合一起使用前，应核对命中版本。版本变化时丢弃待合并的结果并重新查询。
  旧版服务可能省略版本字段，缺失值无法证明两份结果一致。

```json
{ "center": { "x": 1.0, "y": 2.0, "z": 3.0, "source": "refno_aabb_center" }, "radius": 3000, "shape": "sphere",
  "match_revision": "…", "tree_revision": "…",
  "total_count": 1055,
  "candidate_count": 3940, "truncated_candidates": false, "candidate_cap": 200000,
  "leaves_inline": true, "leaf_cap": 5000, "leaf_count": 1061,
  "delivery_unit_types": ["BRAN", "HANG", "SUPPO", "EQUI"],
  "rooms": [
    { "refno": "24381_35580", "room_num": "R432", "name": "/1RX-RM04-R432", "count": 1055,
      "specs": [
        { "spec_value": 0, "count": 8, "unit_types": [],
          "others": { "count": 8, "by_noun": [ { "noun": "GWALL", "count": 5, "min_distance": 0.0,
                                                  "elements": [ { "refno": "24381_4090", "noun": "GWALL", "distance": 0.0 } ] } ] } },
        { "spec_value": 3, "count": 1047,
          "unit_types": [
            { "noun": "BRAN", "count": 900, "units": [
                { "refno": "24381_1200", "noun": "BRAN", "name": "/C-IY-1R330-B", "count": 80, "min_distance": 12.3,
                  "elements": [ { "refno": "24381_1240", "noun": "TUBI", "distance": 12.3, "shared_rooms": 2 } ] } ] },
            { "noun": "EQUI", "count": 100, "units": [] } ],
          "others": { "count": 47, "by_noun": [] } } ] } ],
  "room_status": { "rooms": [{ "refno": "24381_35580", "room_num": "R432" }], "source": "memory", "matched": 1298, "unresolved": 0,
                   "definition_version": "…", "library_alignment_current": null },
  "warnings": ["…"],
  "spatial_state": "ready", "coverage": "global-tree" }
```

- **层级**：`rooms[]`（按 `room_num`、refno 排）→ `specs[]`（`spec_value` 升序，0「其他」在前，同 `sort=spec_distance`）→
  `unit_types[]`（按本项目 `delivery_unit_types` 配置表顺序，即 `/health.delivery_unit_types`）→ `units[]`（按最近成员距离、refno）→
  `elements[]`（按距离、refno）；专业下另有 `others`——不属于任何最小交付单元的构件（面板 / 框架 / 楼板 / 型面……）按 noun 分组
  （`by_noun[]` 按计数降序、同计数按 noun），它是「没有单元」的兜底，不是一种专业也不是一种单元类型。
- **单元**：候选属主链上（含自身）首个 noun 在 `delivery_unit_types` 里的元素（`generation_root::is_delivery_unit_noun`），到
  SITE / ZONE / WORL 仍没遇到 → 其他构件。派生沿 OWNER 逐级读记录、逐级记忆（同专业派生：链上每个走过的元素都记下答案，
  换代整体清空，锁只罩查表 / 写回不罩记录读）。`units[].name` 是单元的 `NAME`（爬链时顺手拿到，不另读），没有为 `null`；叶子**不带名字**。
- **计数**：所有 `count` 都是该节点下按 refno 去重的构件数；`total_count` 是全树去重数。**横跨多间所选房间的构件在每间房下都出现**
  （任一归属，ADR 0067 Q2 的同一口径），只在 `total_count` 里算一次，叶子上带 `shared_rooms`（所属的所选房间数，≥ 2 才出现），
  所以 `Σ rooms[].count ≥ total_count`。构件属于哪几间房来自本次查询的 `面板 → 构件` 边（读透形态现算；落盘形态读
  `room_relate` 的 `in`）——`RoomScope::member_rooms`，`nearby` 的响应一字不变。
- **叶子**：`leaf_count` 是叶子放置数（跨房构件每间房各算一次）；≤ `leaf_cap`（5000）时全部 `elements` 内联、`leaves_inline = true`；
  超过就整体省略（所有 `elements` 键不出现）、`leaves_inline = false`，客户端按 `unit=` / `other_noun=` 再取一组——那一次响应里只有
  被点到的单元 / noun 组带 `elements`，`inlined` 字段说明是哪一组（`unit:24381_1200` / `other_noun:PANE`），`leaves_inline` 仍为 `false`。
- 同参数且命中版本相同时，树的 `total_count` 等于 `nearby/refnos?dedup_refno=true` 的 `total_count`，即使编号列表被截断也成立。
  自动归房时，`room_status.rooms` 列出结果中的真实房间（含开启相交检测后补充的房间），`matched` 为去重构件总数，含未归属构件。树响应不重复给 `filter_options` / `spec_groups` / `groups`。
- 错误：显式选房时，不在册房间 400，房间体制不可用 422 `rooms_unavailable`（`detail.status` 同 §4.13.4）；其余同 `nearby`
  （404 / 503 / 422 `identity_mismatch`）。

**可选的房间相交查询**

`include_intersecting_rooms` 默认关闭，关闭时省略下述两个新字段，保留原有树版本和节点选择规则。参数与 `tubes` 使用同一套布尔值解析，非法值返回 400。
开启后，树保留原有归属路径，再按房间 Refno 合并相交结果。命中构件的房间即使自身未与范围相交也保留。指定 `rooms` 时只检测所选房间。
类型、专业、库、关键词、负实体过滤及前端的加载、可见性条件只筛选构件和相关明细，不排除已确认相交的房间。

服务端复用本次归属查询拿到的同一代常驻房间模型。先用面板世界包围盒筛选，再用已预热的闭合三角网判断是否接触或包含。相交检测不会触发模型生成或按需读取网格文件。
多个房间共用面板时分别记入，房间由多个面板构成时任一实体相交即确认。测距以世界毫米为单位，边界相切也算相交。

| 起点 | `shape=sphere` | `shape=cube` |
| --- | --- | --- |
| 坐标 | 点到房间实体的距离 ≤ 半径 | 以该点为中心、半边长为半径的盒与实体相交 |
| 构件编号 | 构件及其子树的并集盒到实体的距离 ≤ 半径 | 并集盒各面外扩半径后与实体相交 |
| 管道中心线 | 任一段到实体的距离 ≤ 半径 | 各段独立取包围盒并向外扩展半径，任一扩展盒与实体相交 |

顶层 `room_intersections` 表示本次房间检测的完整性，与构件截断标志互相独立。

| 值 | 含义 |
| --- | --- |
| `complete` | 在查询的房间范围内可以确定相交结果，包括确认没有相交房间。 |
| `partial` | 缺少来源库、面板或可用网格等原因导致部分房间无法判断。仍返回已确认的房间，并在 `warnings` 中说明。 |
| `unavailable` | 自动归房时房间模型不可用，仍返回构件并提示原因。显式指定不可用的房间仍按原规则返回 422。 |
| 省略 | 未开启检测，或服务端版本不支持。不能据此断定无相交房间。 |

只在确认与范围相交的房间上返回 `intersects_range: true`。下例为开启 `tubes=1` 时的响应片段。无构件、无直管、无专业的房间仍是有效结果。
它不会增加构件数、直管数、明细放置数或编号集合。显式选房的零计数占位节点没有相交标记时，客户端不应将其计入相交房间。

```json
{
  "room_intersections": "complete",
  "total_count": 0, "total_tube_count": 0, "leaf_count": 0,
  "rooms": [
    { "refno": "7997_320", "room_num": "R320", "name": "/1RX-RM03-R320",
      "intersects_range": true, "count": 0, "tube_count": 0, "specs": [] }
  ]
}
```

**`tubes=1`——BRAN 单元下列出直段（2026-09-22；plant3d-web 方案 B，ADR 0068 追记 ②；计划
`docs/plans/2026-09-22-room-tree-tube-segments-backend-dev-plan.md`；实现 `spatial_tree_view::TreeDraft` + `spatial_tree_tubes`）**

隐式管身（TUBI 直段）没有自己的 refno、不进空间树（ADR-072 D4 保持），所以缺省的树**列不出、也数不到**直段。`tubes=1`（`true/yes/on`
亦可；非法值 400）打开后，服务端折完管件、再按树里出现的每个 **BRAN 单元**读它根名下的管身记录（投影里有回执的根取投影——与 `/model/records`
同一谓词；其余冷读 `tubi_relate`，只按 `in` 一路各走索引、一次往返），把落在范围内的直段挂到该单元下：

- **缺省关**：不带 `tubes=` 的响应与不认识这个参数的旧版**逐字节相同**（下面所有新键都不出现）；两条树路由都认它。
- **响应**（只在 `tubes=1` 时出现）：`units[].tubes[]` 每段 `{ ordinal, from, to, from_noun, to_noun, distance, length, aabb: {min, max},
  invalid, shared_rooms? }`；`units[]` / `unit_types[]` / `specs[]` / `rooms[]` 各多一格 `tube_count`；顶层多 `total_tube_count`（按身份去重，
  跨房直段只算一次）与 `tubes_truncated`。`from` / `to` 是两端管件的 `a_b`（容器头 / 尾那一段的一端是 BRAN 自己，`*_noun` 为 `BRAN`）；
  两端 noun 命中里有就用命中的，没有回记录读一次，读不出为空串；`length` 是直管长度（mm，存下的世界变换 z 轴列的模）；`aabb` 给前端定位飞行。
- **身份**是 `(单元 refno, from, to, ordinal)` 四元组：`ordinal` 是同 `(from, to)` 内的序号（e3d-model `route_ordinal`），无关两段常为 0。
  落盘行在 T2 落 `route_ordinal` 之前没有这一格，冷读路按同 `(from, to)` 内的出现序（分支槽位序）补号——同 `(from, to)` 多段的 BRAN
  在冷读路上序号可能与投影不一致，是已知窗口。
- **计数**：`count` / `total_count` **不变**，直段不是构件、不算进去；`tube_count` 是该节点下落在范围内、属于该房间的直段**放置**数。
  直段放置数**计入 `leaf_count`、共用 `leaf_cap`**：超上限时 `tubes` 与 `elements` 一起省略，`unit=` 点到的单元连直段一起内联；
  `other_noun=` 组没有直段。`tubes[]` 按距离、再 `(from, to, ordinal)` 排；`min_distance` 仍只看管件。
- **过滤链**与管件同一把尺、走它能走的几格：范围按 `collect_candidates` 逐分支同判据对单个盒复算（`spatial_query::measure_box_in_range`：
  点 + sphere 盒到点 ≤ r；点 + cube 与 `center ± r` 相交；refno 目标与 `target ± r` 相交、sphere 再盒到盒 ≤ r；中心线走廊逐段探针 +
  走廊到盒距离）；`include_self=false` 时目标子树里的 BRAN 是「自己」，它的直段不列；`nouns=` 点名了类型却没点 `TUBI` → 直段不出；
  `keyword=` 用容器 BRAN 的 refno + `TUBI` 走同一个谓词；`dbnums` / `spec_values` / `rooms` 由「它挂在哪个单元下」隐含（直段与它的 BRAN 同库、
  同专业；单元能出现说明成员过了这几格）。
- **归属哪间房**（D4）：`member_rooms[from] ∪ member_rooms[to]`——两端管件任一属该房就挂到该房下的这个单元；只往**已有的单元节点**下挂
  （成员都被过滤掉的房间没有节点可挂）。两端都不是任一所选房间的成员时分两档：任一端**在范围里**（是候选）却不是成员 = 已经判过、属于别处
  ——它旁边的管件正是这样被 `rooms=` 滤掉的，直段跟着不列（R432 整房真机 176 段里 8 段是这一档：穿过房间盒、两端却在邻房）；两端都**不在
  范围里** = 解不出，按该单元出现的每一间房兜底。放到 ≥ 2 间房的带 `shared_rooms`。
- **预算**：一次响应最多为最近的 **500** 个 BRAN 单元（按最近成员距离）补直段；超出 `tubes_truncated=true`、`warnings` 加一句、没读的单元
  `tube_count = 0`。
- **已知漏洞**（接受，D1 取 (b)）：**孤直段**——一条 BRAN 的管件全在范围外、只有直段穿过范围，这根不在树上，直段补不出来；要全就得给
  管身另建一棵树，真被踩到再升。
- 与 `/model/records` 的关系：范围 = 整房时，一条 BRAN 在房间树里的 `tube_count` ≤ 它 `model/records` 里 `is_tubi` 的条数（相等或更少；
  多了就是 bug）。

#### 4.13.6 `GET /api/v1/spatial/rooms/{refno}/tree` — 一间在册房间的房间层级树（2026-09-20）

出处同 §4.13.5（计划 §4.5，给模型树 ROOM 标签页在 gen-model-v1 源下浏览一间房）；实现 `spatial_tree_view::room_tree_params` +
`handlers::spatial_room_tree`，之后与 §4.13.5 同一条流水线。

- **范围就是这间房**。路径指定房间（`a_b`），按 §4.13 的规则取面板并集盒，固定使用 `shape=cube`、`rooms=<房间 Refno>` 和
  `include_self=false`，房间自己的面板不算成员。
  `radius` 在这里是**盒的外扩量**，缺省 0 = 只要与房间盒相交、上限同 `nearby`（100 000 mm）。
- **不接受** `refno` / `x,y,z` / `source_mode` / `rooms`（都 400，范围与房间已由路径定死）；其余过滤（`nouns` / `keyword` /
  `include_negative` / `dbnums` / `spec_values`）与叶子选择器（`unit` / `other_noun` / `leaf_page`）、`tubes=1` 和 `include_intersecting_rooms=1`（§4.13.5）透传。相交检测只针对路径指定的这一间房。
- 响应同 §4.13.5，含 `match_revision` 和 `tree_revision`。`rooms[]` 恒一条、`center.source = refno_aabb_center`。房间从没生成过面板模型（投影与树里都没有它的盒）→ 404
  `not_found`；不在册（名字不含房间关键词或房间号不合规）→ 400；房间体制不可用 → 422 `rooms_unavailable`。

#### 4.13.7 `GET /api/v1/spatial/nearby/branches` — 一条 BRAN 周边的 BRAN 根：候选折成所属管道 + 当前投影的隐式管身（2026-10-22）

出处：本节是对已合入代码的**补记**（`fix/nearby-branches`，2026-10-22 快进到 `refactor` `d3145d26a`，当时没有同步 spec / changelog）；
实现 `fast_model::spatial_branches::{nearby, assemble}` + `handlers::spatial_nearby_branches`，候选取法借 §4.13 同一条 `scan_global_tree`；
`examples/pipe_clearance_probe.rs` 的 `check_candidates` 用内存投影夹具钉 `assemble` 的折算。消费方待补（本仓内没有引用方；模块文档写的意图是
「周边已加载的 BRAN 根，含隐式管身」——`/nearby` 的构件级结果拼不出「哪些管道」这一层，而且隐式管身 `tube` 按 ADR-072 不进空间树）。

- **只接受** `refno`（必须是 BRAN）、`radius`、`page` / `per_page` 与身份三格。`x,y,z` → 400「周边管道查询必须指定 BRAN refno」；源的
  noun 不是 BRAN → 400「周边管道查询源必须为 BRAN」；给了 `source_mode` / `nouns` / `rooms` / `dbnums` / `spec_values` / `keyword` / `shape` /
  `sort` / `include_self` / `include_negative` 任一格 → 400（这条路由只有一种固定覆盖口径，不静默忽略过滤）。
- **候选与折算**：树的读锁内按 §4.13 的 refno 模式取候选（源 = 目标含子树的并集盒，`shape` 恒 sphere，`candidate_cap` 同 200000），
  锁外整段在 `spawn_blocking` 里折算：剔除源子树；剔除负实体；候选本身是 BRAN 的直接记一只；否则沿祖先链找第一个 BRAN
  （`ElementAttributes::branch_root_of`，`DirectTreeService` 实现为 `ancestors()` 逐级看 noun），同一根的盒逐个并成一只并集盒。
  找不到 noun 的候选，或 noun 是 TUBI / ELBO / VALV / TEE / REDU / WELD / FLAN / GASK 却找不到所属 BRAN 的候选，计入 `unresolved`。
- **隐式管身补进来**：再遍历 `ModelMemoryStore` **当前**投影（`ProjectionScope::Current`）里所有 noun 为 BRAN 的根（源除外），把每条记录
  （`mesh_id` 非空、非负实体、`tube` 没标 `invalid`、世界盒有限且 min ≤ max）的盒并进该根；盒不合法的根计入 `unresolved`。这一步
  是 O(当前投影里全部 BRAN 记录)、与半径无关——大项目上每次查询都付一遍，先记在这里。
- **距离与排序**：每只 BRAN 根的并集盒到源并集盒的最小表面距离（§4.13 同一条 `aabb_min_distance`），`≤ radius` 的才进结果，
  距离升序、同距按 refno 字串；再按 `page` / `per_page` 切页（§4.13 同一条 `paginate`）。
- **覆盖面**：`coverage: "global-tree-and-current-bran-projection"`——树里的盒 ∪ 当前投影里的 BRAN 记录；没进过树也不在当前投影的 BRAN
  不在结果里。`truncated_candidates = 读锁内候选被截断 ∨ unresolved 非空`；`unresolved` 非空时 `warnings` 加一句
  「N 个空间候选无法确认管道归属或模型边界，周边管道覆盖不完整」。

响应（200；没有 `page` / `per_page` / `shape` / `groups` / `spatial_state` 这些格，每条结果 `noun` 恒 `BRAN`、`within_radius` 恒 `true`）：

```json
{ "results": [{ "refno": "24381_145018", "dbnum": 24381, "noun": "BRAN", "spec_value": 1, "name": "/P-1001/B1",
                "aabb": { "min": [x, y, z], "max": [x, y, z] }, "distance": 123.4, "within_radius": true }],
  "center": { "x": 0, "y": 0, "z": 0, "source": "refno_aabb_center" },
  "radius": 5000, "total_count": 0, "returned_count": 0, "has_more": false,
  "truncated_candidates": false, "coverage": "global-tree-and-current-bran-projection",
  "warnings": [] }
```

- `dbnum` / `spec_value` / `name` 对本页每一根都补（`ElementAttributes` 的 `dbnum_of` / `spec_value_of` / `name_of`）；`warnings` 恒出现（可为空数组）。
- 门禁同 §4.13：树不在 `Ready` / `ReadyEmpty` → 503 `spatial_not_ready`；源在投影与树里都没有盒 → 404 `not_found`；身份不一致 → 422 `identity_mismatch`。
- **欠账**：`spatial_branches.rs` 与 handler 的注释是英文、没有日期；模块内没有单测，只有 `examples/pipe_clearance_probe.rs` 的夹具；
  模块文档把「隐式管身不进空间树」的出处写成 ADR-072（那条 ADR 讲的是发布阶段退役与写入标记），应指向本节 §4.13「覆盖面」（计划 2026-09-13 §5-5）；
  `mod.rs` 的只读 GET 钉 2026-10-22 补上这条。

错误一览（十条路由）：400 `bad_request`（参数；`nearby/branches` 还包括源不是 BRAN、或带了它不接受的过滤格）、404 `not_found`（refno 模式中心在投影、空间树、在册面板及可读模型记录中均无有效盒；中心线模式 `branch_query`
找不到这条 refno）、422 `precondition`（中心线模式源不是 BRAN / 路由容器，或一段都拼不出）、422 `identity_mismatch`（§3）、
503 `spatial_not_ready`（上文，唯一带 `Retry-After` 与非空 `detail` 的一档；`centerline` 不碰树、没有这一档）；其余暂时故障
（`DirectTreeService` 取不到、MBD 服务不可用等）按 §3 统一信封 500。
> 三维校审域（`/api/review/*`、`/api/users/*`、`/api/auth/*`、`/files/review_attachments/*`；plant3d-web 写死的契约路径，不在 `/api/v1` 下，响应沿用旧端 `{success,…}` 信封而非 §3 的 `ApiError`）另见 `docs/specs/review-api.md`（自 plant-model-gen `:3100` 移植，`docs/plans/2026-09-12-review-backend-port-plan.md` Q10）。

#### 4.13.8 `GET /api/v1/element/rooms` — 一个构件的房间归属：自身 ∪ 全部后代，带房间体制状态与完备性（2026-11-20）

出处：spec 045（`specs/045-element-room-membership/`）；实现 `web_service::room_membership_api::element_rooms` + `handlers::element_rooms`。
plant-ui「房间」页签与「查看所属房间」在服务供数下只问这一条，不再自己拼 `room_relate` 图查询（那套写法依赖 `pe` / `pe_owner`，
平表化库里恒为空）。路径不在 `/spatial/` 下，但状态词表、`source` 取值与 §4.13.4 同一份，所以放在这里。只过身份门，只读。

请求：`?refno=24384/23934`（`a/b` 或 `a_b`）+ 身份三格。

```json
{ "refno": "24384_23934",
  "caliber": "self_and_descendants",
  "source": "durable | memory",
  "status": "ready | degraded | initializing | disabled | unsupported | failed",
  "reason": "…",
  "settled": true,
  "settled_reason": "…",
  "memberships": [
    { "room": "24381_34978", "room_num": "R321", "room_code": "1RX-R321", "panel": "24381_34980",
      "inside_count": 8, "center_dist": 2586.29, "via_member": true } ] }
```

- **口径 `caliber`**：构件自身 ∪ 它的全部后代（落盘形态按 `inst_relate.anc CONTAINS`，读透形态按投影记录的祖先链 `ancestors`，
  后代分属几个生成根时逐根算），每间房保留最强一条边（`inside_count` 降序 → `center_dist` 升序，平局保自身边），
  按强度排序，首条即主归属。按房间 refno 归并：同房号的两间房各占一行。恒出现，目前只有这一个取值。
  口径为什么是全部后代：房间边挂在有几何的叶子件上，BRAN 自己没有 `inst_relate` 行，只算直接子层时 PIPE 一件都
  找不到（AMS 上 4 个 PIPE 全答空，它们的管件在 2–9 间房里）。
- **`status` / `reason`**：与 §4.13.4 同一处折出（`spatial_rooms::rooms_availability`）。非 `ready` / `degraded` 时不读边：
  `memberships` 为 `[]`、`settled` 为 `null`。这不是错误，照样 200。`reason` 只在 `status` 不是 `ready` 时出现。
- **`settled`**：这份归属算完没有，**恒出现**。`true`：算完，空列表就是「不在任何房间」；`false`：还没算完——所在生成单元
  还没按最新数据生成（或生成失败待重试）、所在库欠整库房间重算（与 §4.13.4 `owed_dbnums` 同一份判法），读透形态下房间模型正在按
  新数据更新、或房间作业（整库重算、快照落盘）占着空间串行锁 3 秒内等不到（点查不陪长作业排队，答 `false`
  让调用方重试）；`null`：判不了——构件不在任何生成单元里、生成凭证或欠账读不到。后代分属几个生成根时（PIPE 下的几条
  BRAN）每一根都算完才是 `true`，有一根没算完就是 `false`、否则有一根判不了就是 `null`，`settled_reason` 点名是哪一根。
  房间参照待核对时，`settled=false`、`settled_reason=room_reference_pending`，`memberships=[]`。共享参照未核对前所有库停止提供旧归属，参照恢复后仍待补算的库继续隐藏旧值。跨库计数不可用，空间筛选不会将待核对的构件归为未分配。
  几何已经完成的任务带 `result.geometry_completed=true`、`room_pending=true`、`room_pending_reason` 和 `partial` 状态。后台补算进度见 `/health.room_build.pending`，以当前查询为准，历史回执保留当时的状态。

房间待核对期间，PBS 树读取及重建返回 503 和 room_reference_pending，材料表取数函数同样拒绝返回旧房间号。启动时若仍有待补库，本次材料表生成会跳过，待补算完成后需重新触发材料表生成。已部署的材料脚本需同步更新公共函数和各专业脚本。
  `settled_reason` 只在 `settled` 不是 `true` 时出现。调用方只有在 `settled = true` 时才能把空列表说成「不在任何房间」。
  `settled = true` 时 `memberships` 不早于判定所依据的那次生成：服务端先判 `settled` 再读边（spec 045 FR-013），生成恰好落在
  一次请求中途时，答复只会偏保守（`false`，或生成后的边），不会是生成前的边配 `true`。
  `settled` 不是 `true` 时，落盘形态的 `memberships` 照样是读取那一刻的边——可能不全（有的根还没生成），也可能已过时
  （待重新生成的根上挂的还是上一次生成的边）；读透形态这时是 `[]`。调用方可以先画出来，但要标明不是结论、不标
  主归属（spec 045 FR-110）。
- **每一格**：`room` 是房间 FRMW 的 `a_b`，面板不在册、或共用墙按房号也挑不出唯一一间时为 `null`；`room_code` 是
  `{房间名首段}-{归一化房号}`（与 `fn::room_code` 同构，房间名与 §4.13.4 的 `name` 同源），算不出为 `null`；`inside_count`（0–8）/
  `center_dist` 是那条边上的值，老边没有时为 `null`，**不补 0**；`via_member` 表示这条来自某个后代而不是构件自己。
- **错误**（§3 信封）：400 `bad_request`（缺 `refno` 或解析不了）；404 `not_found`（构件在本 MDB 里不存在）；422 `container`
  （构件是 WORL / SITE / ZONE 这类层级容器：全部后代太多，不在这里答，`message` 告诉用户去房间页签按房间看；与生成接口
  拒绝容器同一个码）；500 `internal`（读出来的边或登记行有一格解析不了——整次失败并点名那条记录，不返回缺行的
  列表；读库出错）。
- **性能目标**：落盘形态 BRAN / PIPE 级构件一次查询在 AMS 上 p95 ≤ 50 ms（spec 045 FR-011；后代查询走 `idx_inst_relate_anc`）。
- **调用方怎么认旧后端**（不要比版本号）：没有这条路由（0.1.49 及以前的正式版）→ 404 / 405 且包体**不是**错误信封；
  只在测试站点上跑过的草稿构建 → 200 但**没有 `caliber`**（那一版不摊平边数组、按房号归并，会漏房间，不该照画）；
  `caliber` 是 `self_and_direct_members` → 只到直接子层的旧口径（PIPE 这一层会漏房间），同样不该照画；带信封的
  404 `not_found` 是「构件不存在」，不是没有路由。

#### 4.13.9 支吊架空间计算

五个只读 GET 接口共用项目身份参数 `project`、`mdb`、`namespace`。下表给出可直接拼到服务根地址后的请求路径。返回坐标按世界系 `[X, Y, Z]` 排列，长度单位为毫米。请求的 `refno` 支持 `a/b` 和 `a_b`，响应统一用 `a_b`。

| 请求示例 | 用途 |
|---|---|
| `/api/v1/spatial/support-position?refno=24383_90540&suppo_type=S1` | 最高托臂圆板中心 |
| `/api/v1/spatial/support-position?refno=24383_86739&suppo_type=S2&radius=5000` | 方钢起端及各轴距墙、距楼板 |
| `/api/v1/spatial/support-panel?refno=24383_89904&tolerance=1` | 与支架型钢接触的土建预埋板 |
| `/api/v1/spatial/support-panel-offset?refno=24383_88342` | 板中心相对安装节点的有向偏移 |
| `/api/v1/spatial/pcla-component?refno=24383_69029` | 夹点所在的管件、管段与 BRAN |
| `/api/v1/spatial/support-span?refno=24383_86525` | 每条受支撑 BRAN 上的前后邻架及直线跨度 |

**通用响应。** `source_refno` 为输入对象，`unit` 为 `mm`，`source_version` 记录源库号、会话及本次打开的库版本。`results` 为空数组表示没有匹配项。先检查 `partial` 和 `warnings`，如果 `partial=true`，结果可能缺项，例如部分设计库没有可用的 SPAMAP、实体未建出或开孔数据不完整。单纯使用替代定位点会在 `anchor_kind` 和提示中标识。只读查询会从同一份 MDB 视图解析对象和实体，空间树或直管索引未就绪时仍可使用设计库 SPAMAP。接口不会回退到旧会话寻找已删除的埋板。

**定位。** 支架输入支持 SUPPO、:SUPP 及支架区的 STRU、REST。调用方必须指定 `suppo_type=S1` 或 `S2`。每项含 `suppo_type`、`anchor_refno`、`anchor_point`、`anchor_kind` 和 `distances`。

- S1 取最高圆板中心（`disc.center`）。没有可识别圆板的 STRU 用最高托臂自由端（`beam.free_end`）。`distances` 为 `null`。
- S2 每根 BOX 方钢单独返回起端（`box.start`）。按世界 X、Y、Z 轴分别取正负方向较近的实体表面交点。X、Y 查墙，Z 额外查上下楼板。`radius` 默认 5000，允许大于 0 且不超过 100000。附加定位块可传 `target_nouns=BOX,CYLI`。每个轴的 `x`、`y`、`z` 项未命中为 `null`，命中时含目标 `refno`、`noun`、单位方向向量 `direction`、非负 `distance_mm` 和 `hit_point`。
- 议题的两个手测值在本地 AMS 分别对应 90540 和 86739。对同一输入切换类型只在该支架内部选点。

**接触和偏移。** 除定位外的四个接口可传非负 `tolerance`，默认 1 mm。板件按土建埋件属性或 AB、AK、AT 框架识别，再对实际型钢和板体进行表面精算。板件查询每块板保留最近的接触，字段为 `panel_refno`、`name`、`panel_center`、`section_refno`、`contact_distance_mm`、`intersects` 和 `match_method`。偏移查询保留每个有效型钢与板的组合，额外给出 `anchor_point`、`anchor_refno`、`anchor_kind`、`vector`。板中心是按 SJUS 确定的基面外轮廓面积中心。靠板端优先沿 JOIS 或 JOIE 找到 PJOI 的属主 PNOD，使用世界系 NPOS。连接缺失时，使用对应的型钢起端或末端。即使型钢穿过整块板，仍从安装节点量偏移。

以 AMS 的 `24383/88342` 为例，偏移查询的一个结果项如下。坐标仅在此处四舍五入到三位小数。

```json
{
  "panel_refno": "17496_120366",
  "name": "1RS02TT2037P",
  "panel_center": [-16643, -14612, -3200],
  "section_refno": "24383_88345",
  "contact_distance_mm": 0,
  "intersects": true,
  "match_method": "section-panel-mesh",
  "anchor_point": [-17144.061, -14437.271, -3322],
  "anchor_refno": "24383_88351",
  "anchor_kind": "PNOD.NPOS",
  "vector": [501.061, -174.729, 122]
}
```

**管夹。** 输入为 PCLA。按世界 P0 到有限管段轴线的距离与夹向筛选，优先 HANG 引用对应的 BRAN。每项带 `bran_refno`、`component_refno`、`segment_refno`、`implicit`、`match_method`、`clamp_point`、`axis_point` 和轴线距离 `distance_mm`。FTUB 等显式构件返回自身。隐式直管返回起始构件并保留完整段标识，起始端为 Head 时构件号为空。例如 `24383_69029` 所夹直段为 `24383_68357~24383_68359`，兼容返回的 `24383_68357` 是起始弯头，所属 BRAN 是 `24383_68351`。

**跨度。** 优先按附件关系取支撑点，合并同架同位置的 DATUM 和 SREF，缺少附件时补查型钢与 FTUB 的实体接触。按每条 BRAN 从 Head 到 Tail 的成员序和段内投影位置排列。每项含 `bran_refno`、`support_point`、`match_method`、`left` 和 `right`。左右分别表示前一架和后一架，端部缺邻架的一侧为 `null`。邻架包含 `support_refno`、`point`、`match_method` 和支撑点间三维直线距离 `distance_mm`。样例 86525 在 BRAN 101003 上的左右邻架为 86510、86540，距离约 1100、1600 mm。

**错误与复核。** 无效参数返回 400，源对象不存在返回 404，来源在读取中变化返回 409（`detail.reason=source_changed`），项目身份不匹配、类型不支持或缺少必要的源几何返回 422。读取中变化时请重试整个请求。

实库测试使用 `MBD_AMS_ROOT` 指定含 AvevaMarineSample、AvevaCatalogue、ZDJ 的项目根目录，`AIOS_E3D_TEMPLATE_DIR` 指定模板目录。执行 `forge test --locked -p aios-database --test spatial_support -- --ignored --test-threads=1`。固定 AMS 7999 会话 88 与 1112 会话 721，按 0.1 mm 误差检查示例。此版本中 `1RS02TT0265P` 的参考号是 `17496/120666`，与议题所用库版本的 `25688/47628` 不同。另用 1112 会话 722 验证旧板已删除。生产接口仅用当前视图。

#### 4.13.10 支吊架复核模式

支架定位、对应埋板、埋板偏移、管夹管件及托盘跨度五个 GET 接口均接受 `result_mode=review`。原有调用方省略该参数时保留原字段与匹配范围。两个模式都严格检查参数名、重复参数和适用场景。拼错的 `search_radius`、`tolerance_mm`、`sesno` 等字段返回 400。公共身份字段仍为 `project`、`mdb`、`namespace`。

复核模式额外返回以下字段。

| 字段 | 含义 |
|---|---|
| `source` | 输入构件的类型和存名 |
| `applied` | 生效的定位类型、搜索半径或容差，以及附加目标类型 |
| `results` / `candidates` | 已确认和待复核的独立列表。完整性另看 partial 和 warnings |
| `confidence` / `reason_codes` / `basis` | 逐项可信程度（confirmed 或 review）、待复核原因和方法。轴向命中、左右邻架也独立给出 |

- 定位时显式指定 S1 或 S2。S1 横臂替代返回 arm_fallback。S2 的开孔缺失按方向及命中范围判断，保留未受影响的轴向读数。缺少候选索引时标记 index_incomplete。
- 板件实际相交或表面距离为数值零时确认几何关系。查板按板号去重，优先保留已确认接触，不读取安装节点。仅偏移查询按板与型钢的配对读取节点，节点缺失时提供待复核参考值，读取发生错误时返回错误。有间隙的候选标记 positive_gap。contact_point 是可求出的板面测点，缺失时不画接触点。偏移方向固定为板基面外轮廓中心减生根点。安装端不唯一或回退型钢端点时分别标记 ambiguous_end 或 endpoint_fallback。
- 管夹保留隐式直段起始构件兼容口径。fit 提供目录外径、夹点处相对射线的开口估计、轴向覆盖和管段端点。缺少直接管径、夹具内壁或夹向证据时进入待复核列表。直径复核采用独立的 1 mm 误差，不随搜索容差放大。它是几何筛查，不能替代材料或安装规范验收。
- 跨度按 BRAN 和支撑站位归并。同一支架在同段上相距不超过 0.1 mm 的站位合并，跨段只合并能证明相接的公共端点。显式托盘上被附件分出的同向重叠隐式段按托盘投影。先选已确认的证据，同等可信时优先附件，两者均待复核时保留原因。正间隙仅提示近邻，同架其他站位单独判断。可能更近的待核邻架只影响该侧。沿 Head 到 Tail 排序，读数取两支撑点的三维直线距离。
- 待复核数据仅允许参考定位。客户端须处理 `partial=true`、`null` 和空列表，并在来源切换时撤销旧标注。核对示例可使用 `GET /api/v1/spatial/support-panel?refno=24383_89904&tolerance=1000&result_mode=review`，AMS 的 7999@88 和 1112@721 组合应得到一项已确认与三项待复核。

### 4.14 `GET /api/v1/datacenter/deletes` — 交付删除记录（`datacenter_delete`）只读分页（2026-09-23，plant-ui #1）

- 读的是 **交付删除事件**（CONTEXT 词条）：交付单元自身被删 / 改位号时，增量随窗语句记录「这个 refno 曾发生过删除或改名」。
  表 `datacenter_delete` 的主键只取 refno 值 `datacenter_delete:⟨ref0_ref1⟩`，不含 `pe` 或 `name`；写入使用 `INSERT IGNORE`，同一
  refno 只保留首次事件。增量写入前会按同一 refno ID 批量点查 `datacenter_version`，仅已发布过的单元落事件。写者只有增量，
  `docs/plans/2026-09-22-datacenter-delete-records-dev-plan.md`）。给外部提资 / 中台侧拉「该删什么」用。
- **只读**：本服务对这张表只写不删（计划 D7），这条路由一个 `DELETE` 都没有——删行归 rs-server 在中台 `remove-apply`
  成功之后。**不带 `instance_code`**：那是 rs-server `change_name_into_illegal(name)`（去首 `/`、非法字符换 `_`）的编码规则，
  本服务不复制（计划 D3），调用方拿 `name` 原文自己编。鉴权 / 身份与本组其余 `/api/v1` 路由同门（`project` / `mdb` / `namespace`
  照 §3 校验）。
- 查询串（列表按本服务惯例**逗号分隔**）：

  | 参数 | 类型 | 含义 |
  |---|---|---|
  | `zone_refno` | `a/b[,a/b…]` | 只要 `zone_refno` 在其中的行（走 `idx_datacenter_delete_zone`）。`a_b` 也收。缺省不按 ZONE 筛 |
  | `unassigned` | bool | `true` = 只要 `zone_refno` 为 `null`（owner 链上找不到 ZONE）的行，即 §4.14.1 的「未归属区域」。**不能与 `zone_refno` 同用**（→ 400）。缺省 `false` |
  | `dbnum` | int | 只要这个库的行 |
  | `reason` | `deleted` \| `renamed` | 大小写不敏感；缺省两种都要 |
  | `since_sesno` | int | 只要 `sesno >= since_sesno`（发生在这一版及之后）的行。**须同时给 `dbnum`**：sesno 是各库自己的会话号，跨库比大小没有意义，缺 `dbnum` → 400 |
  | `from` | RFC3339 \| `YYYY-MM-DD` | 只要 `sesno_time >= from` 的行（含）。RFC3339 须带时区；纯日期按**北京时间零点**。不要求 `dbnum`（时刻跨库可比） |
  | `to` | RFC3339 \| `YYYY-MM-DD` | 只要 `sesno_time < to` 的行（**不含**），写法同 `from`。`to=2026-09-28` = 到 9/28 北京时间零点为止，即含 9/27 全天 |
  | `limit` | int | 一页几条：缺省（或 `0`）500、上限 5000（超过夹到上限、不报错） |
  | `start` | int | 跳过前几条 |
  | `superseded` | bool | `true` 只要已被接替的行、`false` 只要没被接替的（见下「已被接替」）；缺省不筛 |

- **按时间范围查**（`from` / `to`，2026-09-24）：半开区间 `[from, to)`，按天 / 按周连着查不重不漏；两个都可只给一个。按真实时刻比、不按文本比，
  存的文本带什么时区都对。带了任一个，`sesno_time` 为 `null` 的行就不出。查询串里时区的 `+` 必须写成 `%2B`（否则被解成空格、回 400），或者直接用 `Z`：

```text
GET /api/v1/datacenter/deletes?from=2026-09-21&to=2026-09-28                                    # 北京时间 9/21–9/27，所有库
GET /api/v1/datacenter/deletes?zone_refno=7997/5&reason=renamed&from=2026-09-23T00:00:00%2B08:00&to=2026-09-24
GET /api/v1/datacenter/deletes?dbnum=7997&from=2026-09-22T16:00:00Z
```

  这个时刻的边界：它是变化所在那一版（与 `sesno` 同一版）在 E3D 会话页上的写入时刻；来自写会话那台 E3D 的时钟，gen-model 按本机时区
  解释后存 UTC；同一 `[refno, 老位号]` 在更晚一窗再落一次，时刻跟着挪到后面那次。**别拿它做增量游标**：watcher 停过、整窗重放时，晚落库的行
  时刻反而更早，按「上次拉到的时刻之后」轮询会漏行——增量消费用 `dbnum + since_sesno`。

- 响应（`DeleteRecordsPage` 原样透传；行序 `dbnum, sesno, name, id` 是全序，表不动时翻页不漂）：

```json
{ "items": [
    { "refno": "7997/3", "name": "/A-OLD", "type": "BRAN", "zone_refno": "7997/5",
      "dbnum": 7997, "sesno": 12, "sesno_time": "2026-09-22T02:00:00+00:00",
      "reason": "renamed", "published": true, "published_status": "Insert" },
    { "refno": "7997/21", "name": "/E-101", "type": "EQUI", "zone_refno": null,
      "dbnum": 7997, "sesno": 30, "sesno_time": null,
      "reason": "deleted", "published": true, "published_status": "Delete" } ],
  "total": 2, "start": 0, "limit": 500, "has_more": false }
```

  | 字段 | 含义 |
  |---|---|
  | `refno` | 交付单元参考号 `a/b` |
  | `name` | **要在中台删掉的那个位号**（E3D `NAME` 原文，含首位 `/`）：被删 → 删前的位号；改名 → 改前的位号 |
  | `type` | 交付单元 noun（`BRAN` / `SUPPO` / `EQUI` / `HANG` …，按项目 `delivery_unit_types` 配置） |
  | `zone_refno` | 沿 owner 链最近的 ZONE `a/b`；链断 `null`（按 ZONE 筛时自然漏掉，调用方要兜底就按 `dbnum` 拉） |
  | `dbnum` / `sesno` / `sesno_time` | 发生在哪个库、哪一版（这次改名 / 删除所在的会话，不是窗口末端）、同一版在 E3D 里被写入的时刻（RFC3339，增量落的是 UTC 文本 `…+00:00`，要本地时间自己换；读不到 `null`） |
  | `reason` | `deleted` \| `renamed` |
  | `published` | `datacenter_version:{refno}` 有行 = 这个单元提资过。新写事件在写前已过存在性门，正常恒为 `true`；`false` 只用于兼容旧行或异常诊断 |
  | `published_status` | 那行的 `status`（`Insert` / `Modify` / `Delete`）；旧行或异常情况下 `published = false` 时 `null` |
  | `superseded` / `superseded_by` | 名称口径的「已被接替」与接替它的新单元 `a/b`（没被接替为 `false` / `null`），见下 |
  | `total` / `start` / `limit` / `has_more` | 过滤后总数（不分页）/ 起点 / 实际生效的页大小 / `start + items.len() < total` |

- **已被接替**（名称口径，2026-11-25，gen-model #138）：记录所在的库里，现在（`pe` 里没有软删的行，即应用水位上的状态）有一个叫这个旧位号、
  类型相同、有真实名字（§4.17 的规则，自动命名的不算）的单元，而且它的参考号与记录上的不同，这条记录就标 `superseded: true`，`superseded_by`
  给出那个单元；原因是删除还是改名都算；多个候选取参考号最小的。改回原名（还是同一个参考号）不算；别的库里同名不算。读的时候现算，不落库。
  rs-server 提资时不为已被接替的记录推送删除，plant-ui 的待删除列表与删除确认里缺省不勾它们（#113）。带了 `superseded` 入参时整张表
  （按其它条件）读出、现算、筛过再分页，`total` 是筛过之后的数；不带时分页语句与原来相同，只多一次 `pe` 点查（按库号、类型走 `pe_dbnum_noun`）。

- **边处理边删的调用方别推进 `start`**：删掉的行会让后面的行整体前移，按「已读条数」翻下一页会整页跳过；这种用法始终 `start=0`
  反复拉，直到 `items` 为空。同一 refno 后续事件由 `INSERT IGNORE` 忽略，已有行不会改字段或挪位。
- 与 `datacenter_version` 的 `status = 'Delete'` 行**并存**（计划 D9）：被删单元两边都有，消费端按位号去重；改位号只有这里有。
  改回原名这条路由不判——调用方自己比对再跳过，判据是**待删位号推出的 `instance_code` == 该单元当前 `NAME` 推出的 `instance_code`**
  （即本次要发布的那个）。**别拿 `datacenter_version` 行上的 `instance_code` 比**：那是上次提资的值，普通改名（以 X 提资后改成 Y、还没再提资）
  时它仍是 X，会把该删的 X 误判成改回原名跳过。
- 错误：400 `bad_request`（`zone_refno` 解不出 refno、`unassigned=true` 又带了 `zone_refno`、`reason` 不是两个枚举之一、带 `since_sesno`
  没带 `dbnum`、`from` / `to` 解不出或 `from >= to`、数字 / 布尔参数写不对）、422 `identity_mismatch`（§3）；
  库读不到按 §3 统一信封。

### 4.14.1 `GET /api/v1/datacenter/deletes/tree` — 交付删除记录按 SITE → ZONE 计数（2026-11-07，gen-model #94）

- 模型中心「待删除节点」页签（plant3d-web 模型树第三个页签、plant-ui「待删除」面板）的第一、二层：每个 SITE、它下面每个 ZONE 还有多少条
  交付删除记录没被消费（rs-server 在中台 `remove-apply` 成功后删行，§4.14）。**只读**，读的是 §4.14 同一张表；鉴权 / 身份同 §4.14。
- 单元一级**不在这里**：展开 ZONE 调 §4.14 `?zone_refno={zone_refno}`，展开「未归属区域」调 §4.14 `?unassigned=true`，并带上本次的
  `dbnum` / `reason`——同一个 WHERE，各级计数与展开出来的行数一致。
- 查询串：`dbnum`（int，只要这个库的行）、`reason`（`deleted` | `renamed`，大小写不敏感，缺省两种都要）。时间范围 / `since_sesno` 不进聚合。
- 做法：一条 `SELECT zone_refno, count() AS n FROM datacenter_delete … GROUP BY zone_refno`，再按 200 个一块点查这些 ZONE 的 `pe` 行
  （`name`、`deleted`，以及沿 `owner` 链接带出的 `noun` / `name` / `deleted`）。名字只能从 `pe` 读：整块删掉的 ZONE 在当前文件里已经没有了，
  `pe` 的墓碑行还留着删前的 `NAME` 与 owner。owner 的 noun 是 `SITE` 才认作所属 SITE。
- 响应（`DeleteRecordTree`）：

```json
{ "total": 9, "unassigned": 2,
  "sites": [
    { "site_refno": "24381/2", "site_name": "/1PTU-PIPE", "site_deleted": false, "count": 5,
      "zones": [
        { "zone_refno": "24381/5", "zone_name": "/1PTU-PIPE-Z1", "zone_deleted": false, "count": 3 },
        { "zone_refno": "24381/6", "zone_name": "/1PTU-PIPE-Z2", "zone_deleted": true, "count": 2 } ] },
    { "site_refno": null, "site_name": null, "site_deleted": false, "count": 2,
      "zones": [ { "zone_refno": "24381/99", "zone_name": null, "zone_deleted": false, "count": 2 } ] } ] }
```

  | 字段 | 含义 |
  |---|---|
  | `total` | 过滤后的总行数。恒等于 `Σ sites[].count + unassigned`：一行都不漏 |
  | `unassigned` | `zone_refno` 为 `null`（owner 链上找不到 ZONE）的行数——「未归属区域」，展开用 §4.14 `?unassigned=true` |
  | `sites[].site_refno` / `site_name` | ZONE 的 owner（`noun = SITE`）`a/b` 与 `NAME`。`site_refno = null` 的那一组是**认不出所属 SITE 的 ZONE**（`pe` 里没有这个 ZONE 的行，或它的 owner 不是 SITE），排在最后 |
  | `sites[].site_deleted` / `zones[].zone_deleted` | 那一行在 `pe` 里已软删（墓碑）：名字是删前的，模型树里已经看不到它 |
  | `sites[].count` | 名下 ZONE 计数之和 |
  | `zones[].zone_refno` / `zone_name` / `count` | 记录上的 `zone_refno`（`a/b`，原样拿去调 §4.14）、ZONE 的 `NAME`（`pe` 里没有为 `null`）、这个 ZONE 的行数 |
  | `superseded` / `unassigned_superseded` / `sites[].superseded_count` / `zones[].superseded_count` | 其中已被接替的行数（§4.14「已被接替」，#138）：全部、「未归属区域」、每个 SITE、每个 ZONE。各级都是 `count` 的一部分，不另算进 `total` |

  排序：SITE 与 ZONE 都按名字排（有名字的在前），同名或都没名字按 refno 数值；没有任何行时 `sites` 为空数组（表还不存在的新库同样）。
- 错误：400 `bad_request`（`reason` 不是两个枚举之一、`dbnum` 非数字）、422 `identity_mismatch`（§3）；库读不到按 §3 统一信封。

### 4.15 版本视图与历史投影（ADR-081）

路由在 `src/web_service/mod.rs:565-602`。4.15.1–4.15.6 是从 dabacon 会话链**按需算**的只读派生量（e3d-io 索引差分 × 单元子树归属 ×
元素级模型影响，`handlers.rs:2395-2428` 注释）：只进进程内缓存、不落库、不碰生产模型。要看 A / B 两个会话的几何走 4.15.7 的
`model/history/*`（`mod.rs:578`、`:1174`）。

公共约定：

- 方法 `GET`、参数走查询串（ADR-081：版本表只许 GET，`mod.rs:1174`）；4.15.4 / 4.15.6 的方法未逐条核。身份字段同 §3。
- 缓存：4.15.1 / 4.15.2 / 4.15.3 / 4.15.5 各自进程内最多 64 张表（`CACHE_CAPACITY`：`unit_versions.rs:41`、`element_versions.rs:42`、
  `attribute_history.rs:36`、`node_versions.rs:43`），满了整体清空，重启即失，命中时 `cached: true`；4.15.4 / 4.15.6 不缓存。
- 冷算上限 300 秒（`COMPUTE_BUDGET`，`unit_versions.rs:39`），超时回 `504 COMPUTATION_TIMEOUT`（检查点：`unit_versions.rs:500-508`、
  `element_versions.rs:447-454`、`attribute_history.rs:423-429`、`node_versions.rs:387-393`、`node_diff_summary.rs:334-340`）；4.15.4 没有预算。
  计算线程 join 失败回 `500 internal`。
- 分页：`limit` 缺省 500、上限 5000（`unit_versions.rs:35-37`）；`since_sesno` 只取比它新的会话；超出 `limit` 时 `truncated: true`。
  版本按会话**由旧到新**排。
- 影响五态（`impact_kind` / `impact` / `*_impact`，沿用 legacy 词表，`unit_versions.rs:45-54`）：`mesh`（要重出网格）/ `placement`（只动方位）/
  `delivery` / `noop`（无影响）/ `tombstone`；`delivery` 与 `tombstone` 的精确判据未核。
- `session_time`：RFC3339 本地时间，读不出为 `null`。`warnings` 至多 20 条（`MAX_WARNINGS`，`unit_versions.rs:43`），空时不序列化。

错误（`unit_versions_error`，`handlers.rs:2379-2393`；信封同 §3）：

| HTTP | `code` | 何时 |
|---|---|---|
| 400 | `INVALID_REFNO` / `INVALID_VERSION_PAIR` | `refno` 解不出 / `a`、`b` 不合法（须 `a < b`） |
| 404 | `REFNO_NOT_FOUND` / `SESSION_NOT_FOUND` | 元素不在 / 会话号不在链上 |
| 422 | `NOT_A_DELIVERY_UNIT_ROOT` | 4.15.1 的 `refno` 不是交付单元根；`detail = {noun, delivery_unit_types}`（`unit_versions.rs:709-719`） |
| 503 | `SOURCE_NOT_FOUND` / `SESSION_TIME_UNAVAILABLE` | 源库文件不在 / 会话时间读不出 |
| 504 | `COMPUTATION_TIMEOUT` | 超 300 秒 |
| 500 | 其余 | |

「何时」一列部分按错误码名推断；4.15.2–4.15.6 是否全走这张映射未逐条核。

### 4.15.1 `GET /api/v1/model/versions` — 交付单元的版本表

路由 `mod.rs:577-579`（`ModelVersionSource.listVersions` 吃它，`:578`），handler `model_versions`（`handlers.rs:2395-2428`），算法
`src/fast_model/unit_versions.rs`。单元根合法性由服务端按项目 `delivery_unit_types` 判。

| 参数（`ModelVersionsReq`，`handlers.rs:2364-2377`） | 类型 | 说明 |
|---|---|---|
| 身份字段 | string | 同 §3 |
| `dbnum` | number | 库号 |
| `refno` | string | 交付单元根 |
| `since_sesno` | number，可选 | 只取比它新的会话 |
| `limit` | number，可选 | 缺省 500，上限 5000 |

| 响应字段（`UnitVersionsReport`，`unit_versions.rs:102-118`） | 类型 | 说明 |
|---|---|---|
| `dbnum` / `unit_refno` / `unit_noun` | number / string / string | 单元根 |
| `file_latest_sesno` | number | 源文件最新会话号 |
| `truncated` | bool | 超出 `limit` |
| `versions[]` | array | `{sesno, session_time, impact_kind}`，由旧到新 |
| `cached` | bool | 命中进程内缓存（键 `(dbnum, unit_refno, 指纹)`） |
| `elapsed_ms` | number | 本次耗时 |
| `stats` | object | `{sessions, windows_with_changes, candidates, membership_checks, members_hit, sets_built, index_diff_ms, set_build_ms, membership_ms}` |
| `warnings` | array，可缺席 | 见公共约定 |

```json
{ "dbnum": 7997, "unit_refno": "24381/100677", "unit_noun": "PIPE", "file_latest_sesno": 92, "truncated": false,
  "versions": [ { "sesno": 81, "session_time": "2026-10-20T09:12:03+08:00", "impact_kind": "mesh" },
                { "sesno": 88, "session_time": "2026-10-24T15:40:11+08:00", "impact_kind": "placement" } ],
  "cached": false, "elapsed_ms": 412,
  "stats": { "sessions": 92, "windows_with_changes": 14, "candidates": 37, "membership_checks": 37, "members_hit": 2,
             "sets_built": 14, "index_diff_ms": 120, "set_build_ms": 230, "membership_ms": 18 } }
```

### 4.15.2 `GET /api/v1/element/versions` — 任意元素的版本表（自身列 + 所属单元列）

路由 `mod.rs:580-582`，handler `element_versions`（`handlers.rs:2430-2463`），算法 `src/fast_model/element_versions.rs`。参数同 4.15.1，
`refno` 可以是任意元素（请求类型未逐字段核）。向上最多找 64 层所属交付单元根（`MAX_OWNER_DEPTH`）；找不到时只出自身列。

| 响应字段 | 类型 | 说明 |
|---|---|---|
| `dbnum` / `refno` / `noun` | number / string / string | 元素 |
| `unit_root` / `unit_noun` | string \| null | 所属交付单元根；找不到为 `null` |
| `file_latest_sesno` / `truncated` / `cached` / `elapsed_ms` / `warnings` | | 同 4.15.1 |
| `versions[]` | array | `{sesno, session_time, element_impact, unit_impact}`；两列影响各自可为 `null`，无单元根时 `unit_impact` 恒 `null` |
| `stats` | object | `{sessions, windows_with_changes, candidates, self_hits, sets_built, index_diff_ms, set_build_ms, unit_table_ms, unit_versions}` |

```json
{ "dbnum": 7997, "refno": "24381/100690", "noun": "ELBO", "unit_root": "24381/100677", "unit_noun": "PIPE",
  "file_latest_sesno": 92, "truncated": false,
  "versions": [ { "sesno": 88, "session_time": "2026-10-24T15:40:11+08:00", "element_impact": "placement", "unit_impact": "placement" },
                { "sesno": 90, "session_time": null, "element_impact": null, "unit_impact": "mesh" } ],
  "cached": true, "elapsed_ms": 3,
  "stats": { "sessions": 92, "windows_with_changes": 14, "candidates": 21, "self_hits": 1, "sets_built": 14,
             "index_diff_ms": 0, "set_build_ms": 0, "unit_table_ms": 0, "unit_versions": 2 } }
```

### 4.15.3 `GET /api/v1/element/attribute-history` — 元素的属性变更史

路由 `mod.rs:583-589`，handler `element_attribute_history`（`handlers.rs:2465-2509`，属性取自 `state.element_attributes`），算法
`src/fast_model/attribute_history.rs`。参数同 4.15.2（未逐字段核）。

| 响应字段 | 类型 | 说明 |
|---|---|---|
| `dbnum` / `refno` / `noun` / `unit_root` / `unit_noun` / `file_latest_sesno` / `truncated` / `cached` / `elapsed_ms` / `warnings` | | 同 4.15.2 |
| `entries[]` | array | 每个改到它的会话一条，见下表 |
| `stats` | object | `{sessions, windows_with_changes, candidates, self_hits, sets_built, index_diff_ms, set_build_ms, render_ms}` |

| `entries[]` 字段 | 类型 | 说明 |
|---|---|---|
| `sesno` / `session_time` | number / string \| null | |
| `user` / `comment` | string | 该会话的保存人 / 注释（可空性未核） |
| `kind` | string | `created` / `modified` / `deleted` |
| `impact` | string | 影响五态 |
| `changed_count` | number | 改了几个属性 |
| `changes[]` | array | `{name, value_type, before, after, stamp}` |
| `members` | object，可缺席 | `{added, removed, reordered}` |
| `owner` | array，可缺席 | `[before, after]`：换了父 |
| `attributes_unavailable` | 可缺席 | 属性读不出时出现（类型未核） |

```json
{ "dbnum": 7997, "refno": "24381/100690", "noun": "ELBO", "unit_root": "24381/100677", "unit_noun": "PIPE",
  "file_latest_sesno": 92, "truncated": false,
  "entries": [ { "sesno": 88, "session_time": "2026-10-24T15:40:11+08:00", "user": "SYSTEM", "comment": "",
                 "kind": "modified", "impact": "placement", "changed_count": 1,
                 "changes": [ { "name": "POS", "value_type": "...", "before": "...", "after": "...", "stamp": "..." } ] } ],
  "cached": false, "elapsed_ms": 95,
  "stats": { "sessions": 92, "windows_with_changes": 14, "candidates": 21, "self_hits": 1, "sets_built": 14,
             "index_diff_ms": 40, "set_build_ms": 50, "render_ms": 5 } }
```

### 4.15.4 `GET /api/v1/element/attribute-diff` — 元素在两个会话间的属性差

路由 `mod.rs:590-595`，handler `element_attribute_diff`（`handlers.rs:2525-2561`）。不缓存、没有 300 秒预算。

| 参数（`ElementAttributeDiffReq`，`handlers.rs:2511-2523`） | 类型 | 说明 |
|---|---|---|
| 身份字段 / `dbnum` / `refno` | | 同 4.15.2 |
| `a` / `b` | number，必填 | 两个会话号，须 `a < b` |

A 时不存在 → `kind: "created"`；B 时不存在 → `"deleted"`；两头都不存在 → `404`。

| 响应字段 | 类型 | 说明 |
|---|---|---|
| `dbnum` / `refno` / `noun` / `unit_root` / `unit_noun` / `file_latest_sesno` | | 同 4.15.2 |
| `a` / `b` | number | 回显 |
| `kind` | string | `created` / `modified` / `deleted` / `unchanged` |
| `impact` | string \| null | 影响五态；`unchanged` 时为 `null` |
| `changed_count` / `changes[]` / `members` / `attributes_unavailable` | | 同 4.15.3 `entries[]`（后两个可缺席） |
| `owner` | array，可缺席 | `[A 时, B 时]` |
| `elapsed_ms` / `warnings` | | |
| `stats` | object | `{sets_built, set_build_ms, render_ms, impact_ms}` |

```json
{ "dbnum": 7997, "refno": "24381/100690", "noun": "ELBO", "unit_root": "24381/100677", "unit_noun": "PIPE",
  "file_latest_sesno": 92, "a": 81, "b": 88, "kind": "modified", "impact": "placement", "changed_count": 1,
  "changes": [ { "name": "POS", "value_type": "...", "before": "...", "after": "...", "stamp": "..." } ],
  "elapsed_ms": 61, "stats": { "sets_built": 2, "set_build_ms": 40, "render_ms": 4, "impact_ms": 9 } }
```

### 4.15.5 `GET /api/v1/node/versions` — 任意节点（含容器）的版本表

路由 `mod.rs:600-602`，handler `node_versions`（`handlers.rs:2633-2670`，参数 `NodeVersionsReq` `:2614-2631`），算法
`src/fast_model/node_versions.rs`。参数：身份字段、`dbnum`、`refno`、`scope`（同 4.15.6）、`since_sesno`、`limit`（逐字段未核）。
缓存键 `(dbnum, refno, scope, 指纹)`。

| 响应字段 | 类型 | 说明 |
|---|---|---|
| `dbnum` / `refno` / `noun` / `scope` | | |
| `unit_root` / `unit_noun` | string \| null | 容器节点为 `null` |
| `file_latest_sesno` / `truncated` / `cached` / `elapsed_ms` / `warnings` | | 同 4.15.1 |
| `versions[]` | array | `{sesno, session_time, impact, self_impact, units_changed, units_touched}`；`self_impact` 可为 `null` |
| `stats` | object | `{sessions, windows_with_changes, candidates, in_scope, sets_built, index_diff_ms, set_build_ms, scope_ms, classify_ms, head_subtree_elements}` |

```json
{ "dbnum": 7997, "refno": "24381/2", "noun": "SITE", "scope": "subtree", "unit_root": null, "unit_noun": null,
  "file_latest_sesno": 92, "truncated": false,
  "versions": [ { "sesno": 88, "session_time": "2026-10-24T15:40:11+08:00", "impact": "mesh", "self_impact": null,
                  "units_changed": 3, "units_touched": 5 } ],
  "cached": false, "elapsed_ms": 1840,
  "stats": { "sessions": 92, "windows_with_changes": 14, "candidates": 420, "in_scope": 61, "sets_built": 14,
             "index_diff_ms": 300, "set_build_ms": 900, "scope_ms": 120, "classify_ms": 80, "head_subtree_elements": 15230 } }
```

### 4.15.6 `GET /api/v1/node/diff-summary` — 节点在两个会话间的差异摘要

路由 `mod.rs:596-599`，handler `node_diff_summary`（`handlers.rs:2579-2612`，参数 `NodeDiffSummaryReq` `:2563-2577`），算法
`src/fast_model/node_diff_summary.rs`。不缓存。

| 参数 | 类型 | 说明 |
|---|---|---|
| 身份字段 / `dbnum` / `refno` | | 同 4.15.5 |
| `a` / `b` | number，必填 | 两个会话号，须 `a < b` |
| `scope` | string，可选 | `subtree`（缺省）/ `self`（别名 `self_only`）（`node_diff_summary.rs:41-51`） |

- 上限：子树最多走 200 000 个元素（`MAX_SUBTREE_WALK`），每组最多 500 行（`MAX_ROWS_PER_GROUP`），超出 `rows_truncated: true`（`:32-39`）。
- 行状态（`status_of`，`:179-185`）：要重出网格 → `modified` / `mesh`；只动方位 → `modified` / `placement`；跳过 → `noop` / `noop`；另有 `added` / `deleted`。
- 重算确认：`needs_confirm = 阈值 > 0 且 units.changed > 阈值`；阈值取环境变量 `MODEL_HISTORY_CONFIRM_UNITS`（缺省 20，0 = 永不要求确认，
  `:165-177`），回显在 `confirm_threshold_units`；`estimated_projections = units.changed × 2`。

| 响应字段 | 类型 | 说明 |
|---|---|---|
| `dbnum` / `refno` / `noun` / `scope` / `a` / `b` | | `noun` 可缺席 |
| `units` | object | `{changed, unchanged, total, complete}` |
| `elements` | object | 元素计数（形状未核） |
| `groups[]` | array | `{unit_root?, unit_noun?, unit_name?, counts{added, deleted, modified, noop}, geometry_changed, rows[], rows_truncated}` |
| `groups[].rows[]` | array | `{refno, noun?, status, impact, is_node}` |
| `needs_confirm` / `estimated_projections` / `confirm_threshold_units` | bool / number / number | 见上 |
| `elapsed_ms` / `warnings` | | |
| `stats` | object | `{candidates, in_scope, sets_built, index_diff_ms, scope_ms, classify_ms, subtree_walk_ms, subtree_elements}` |

```json
{ "dbnum": 7997, "refno": "24381/2", "noun": "SITE", "scope": "subtree", "a": 81, "b": 88,
  "units": { "changed": 3, "unchanged": 58, "total": 61, "complete": true }, "elements": { "...": "..." },
  "groups": [ { "unit_root": "24381/100677", "unit_noun": "PIPE", "unit_name": "/P-100",
                "counts": { "added": 0, "deleted": 0, "modified": 2, "noop": 1 }, "geometry_changed": true,
                "rows": [ { "refno": "24381/100690", "noun": "ELBO", "status": "modified", "impact": "placement", "is_node": false } ],
                "rows_truncated": false } ],
  "needs_confirm": false, "estimated_projections": 6, "confirm_threshold_units": 20, "elapsed_ms": 930,
  "stats": { "candidates": 420, "in_scope": 61, "sets_built": 2, "index_diff_ms": 300, "scope_ms": 120, "classify_ms": 80,
             "subtree_walk_ms": 210, "subtree_elements": 15230 } }
```

### 4.15.7 `model/history/*` — 历史投影（A / B 几何）

路由 `mod.rs:565-576`：`POST /api/v1/model/history/generate`、`POST /api/v1/model/history/query`、`GET` / `DELETE /api/v1/model/history/{snapshot_key}`。
实现 `src/fast_model/historical_model.rs`：把某个历史会话的一棵子树重建进**专用历史 kv-mem 命名空间**，永不进生产模型、永不落库（`:1-6`）。

**生成** `POST /model/history/generate`（`model_history_generate`，`handlers.rs:2308-2362`）：

| 参数（`HistoricalGenerateReq`，`handlers.rs:2269-2279`） | 类型 | 说明 |
|---|---|---|
| 身份字段 | string | 同 §3 |
| `dbnum` / `refno` | number / string | 子树根；`refno` 解不出 → `400 bad_request` |
| `sesno` | number，可选 | 指定会话 |
| `time` | string，可选 | RFC3339；取不晚于它的最近会话，比最老会话还早 → `TIME_BEFORE_OLDEST_SESSION`（`historical_model.rs:740-751`） |

- `sesno` 与 `time` 互斥（都给 → `400 INVALID_SELECTOR`），都不给 = 最新会话（`historical_model.rs:813-828`）。
- 回 `202 {"task_id": "model-history-…"}`，后台跑一条 `kind = model_history` 任务（`running -> succeeded | failed`，`task_registry.rs:728-746`），
  经 §4.4 `GET /tasks/{id}` 取结果：成功时 `result` 为下表报告；失败时 `result = {code, message}`；300 秒没做完（`handlers.rs:2336`）记失败，
  `{"code":"GENERATION_CANCELLED","message":"historical generation exceeded 300 seconds"}`。子树超过 100 000 个元素（`MAX_HISTORY_ELEMENTS`，
  `historical_model.rs:32`）→ `GENERATION_LIMIT_EXCEEDED`。
- 容量：最多留 `model_historical_snapshots_max` 份（`options.rs:1160`，缺省 16，0 = 不限），超出按最近一次生成时间淘汰最老的
  （`historical_model.rs:110-123`）；`/health.model_cache.historical = {snapshots, max_snapshots, evicted_total}`（`:125-134`）。

| 报告字段（`historical_model.rs:56-77`） | 类型 | 说明 |
|---|---|---|
| `snapshot_key` | string | `{refno 第一段}_{第二段}@{sesno}`（`:569-572`）；只许 ASCII 数字、`_`、`@`（`:802-811`） |
| `dbnum` / `refno` | number / string | |
| `resolved_session` | object | `{requested, sesno, session_time}`；`requested` 的形状未核 |
| `source_file` / `source_fingerprint` | string | 源库文件与指纹 |
| `visited` / `generated` / `failed` / `skipped` / `upserted` | number | 遍历 / 生成 / 失败 / 跳过 / 写入的元素数 |
| `shared_instances` / `baked_instances` | number | 共享实例 / 烘焙实例数 |
| `mesh_written` / `mesh_reused` / `mesh_repaired` / `unique_meshes` | number | 网格计数 |
| `elapsed_ms` | number | |

**取报告** `GET /model/history/{snapshot_key}`（`handlers.rs:2672-2683`）：回上表报告；不存在 → `404 not_found`「snapshot 不存在: {key}」。不校验身份。

**查询** `POST /model/history/query`（`handlers.rs:2685-2726`；`HistoricalQueryReq` `:2281-2287`）：请求 `{snapshot_key, tool, arguments}`
（`arguments` 缺省为空），不校验身份，原样回：

| `tool` | 回什么（`historical_model.rs`） |
|---|---|
| `snapshot` | 报告，或 `null` |
| `instances` | 数组：`{id, snapshot_key, dbnum, generic, solid, anc, source_refno, mesh_id, world_bounds{mins, maxs}, world_transform, direct_model{source:"e3d-model", format, sesno, geometry_id, mesh_id}}`；`format = "canonical-primitive-v1"` 的行另带 `booled:false, primitive_key, local_transform, local_bounds`，`"baked-v2"` 的行另带 `booled:true, booled_id`（`:460-508`） |
| `tubes` | 数组：`{id, snapshot_key, dbnum, container_refno, source_refno, leave_refno, arrive_refno, route_ordinal, bore_size:0, invalid:false, anc, mesh_id, world_bounds, world_transform, direct_model}`（`:510-529`） |
| `geometry` | 数组：`{id, mesh:"<id>.mesh", meshed, visible, bad, direct_model{source, format}}`（`:531-543`） |
| `attributes` | 须带 `arguments.refno`，缺 → `400 INVALID_REFNO`「tool=attributes 需要 arguments.refno（a/b）」；回 `{snapshot_key, dbnum, sesno, refno, exists, noun, complete, attributes, diagnostics, elapsed_ms}`，该会话里不存在的元素 `exists:false, noun:null, attributes:[]`；`refno` 不在快照子树内 → `422 REFNO_OUTSIDE_SNAPSHOT`（`:229-373`） |

其余 `tool` → `500`（"expected snapshot/instances/tubes/geometry/attributes"，`:194-227`）。

**删除** `DELETE /model/history/{snapshot_key}`（`handlers.rs:2728-2742`）→ `{"snapshot_key": "…", "status": "deleted"}`；键不存在不算错；
共享网格留给 GC（`historical_model.rs:152-166`）。

错误（`historical_error`，`handlers.rs:2289-2306`）：

| HTTP | `code` |
|---|---|
| 400 | `INVALID_SELECTOR` / `INVALID_REFNO` |
| 404 | `SESSION_NOT_FOUND` / `REFNO_NOT_FOUND_AT_SESSION` / `SNAPSHOT_NOT_FOUND` |
| 408 | `GENERATION_CANCELLED` |
| 413 | `GENERATION_LIMIT_EXCEEDED` |
| 422 | `TIME_BEFORE_OLDEST_SESSION` / `REFNO_OUTSIDE_SNAPSHOT` |
| 503 | `SESSION_TIME_UNAVAILABLE` / `SOURCE_NOT_FOUND` / `SOURCE_CHANGED` |
| 500 | 其余（含 `SNAPSHOT_COMMIT_FAILED`） |

生成是 202 + 任务：选择器解析错误同步回（上表状态），生成期的错误码落在任务 `result.code` 里。

```json
{ "task_id": "model-history-20261027-101530-000044" }
```

```json
{ "snapshot_key": "24381_100677@81", "dbnum": 7997, "refno": "24381/100677",
  "resolved_session": { "requested": "...", "sesno": 81, "session_time": "2026-10-20T09:12:03+08:00" },
  "source_file": "...", "source_fingerprint": "...", "visited": 412, "generated": 380, "failed": 0, "skipped": 32,
  "upserted": 380, "shared_instances": 120, "baked_instances": 6, "mesh_written": 40, "mesh_reused": 300,
  "mesh_repaired": 0, "unique_meshes": 52, "elapsed_ms": 8120 }
```

### 4.16 模型版本时间轴三条只读路由（2026-10-29，spec `model-version-timeline-scrub`）

三条路由共同的前提：**只读、同步、不建任务**。`model/history/geometry` 与 `element/attributes-at` 都在请求内按会话链现算，
既不写 `HistoricalModelStore`（快照回执表），也不写投影存储；`node/versions/resolve` 只读 `node_versions` 那张版本表。
三者都照 §3 校验 `project` / `mdb` / `namespace`。

#### 4.16.1 `GET /api/v1/model/history/geometry` — 单元在某一版下的实时几何

| 参数 | 类型 | 含义 |
|---|---|---|
| `dbnum` | int | 必填。缺 → 400 `INVALID_FIELD`（`detail.field`） |
| `unit_refno` | `a/b` \| `a_b` | 必填。解不出或 `dbno != dbnum` → 400 `INVALID_REFNO` |
| `sesno` | int | 与 `time` **恰好给一个**，`∈ [1, 2³¹−1]` |
| `time` | 时间点 | 语法 `YYYY-MM-DD[T\| ]HH:mm[:ss[.f{1,3}]][Z\|±HH:MM]`；不带偏移按链序第一条带时间行的偏移解释 |

- 选择器不合格（两个都给 / 都不给 / `sesno` 越界 / `time` 语法错）→ 400 `INVALID_SELECTOR`，`detail.params` 列出无效参数名。
  优先级按 §3 统一顺序：缺字段或 refno 无效 → 选择器无效。
- 响应 200：

```json
{ "dbnum": 7997, "unit_refno": "24384_23257", "sesno": 12,
  "session_time": "2026-09-22T02:00:00+00:00",
  "geometryKey": "g:0123456789abcdef0123456789abcdef",
  "instances": [ … ], "tubes": [ … ],
  "stats": { "visited": 41, "generated": 3, "failed": 0, "elapsed_ms": 812 } }
```

  | 头 | 值 |
  |---|---|
  | `ETag` | `"<geometryKey>"`（带引号） |
  | `X-Sesno` | 解析出的会话号 |
  | `X-Session-Time` | 该会话的 `Session_Time`；会话无时间时为空串 |
  | `Cache-Control` | `no-cache` |

  `geometryKey` 是**几何内容**摘要：每行去掉 `snapshot_key` 与 `direct_model.sesno`，按 `(kind, source_refno, id)` 排序后
  规范化 JSON 喂 SHA-256，取前 16 字节 hex 加 `g:` 前缀。所以「只改了属性」的会话与前一版摘要相同。`instances` / `tubes`
  已按 `(source_refno, id)` 排序、按 `id` 去重留最后、不含 `snapshot_key`。
- 304：`If-None-Match` 含当前 `geometryKey`（可带 `W/`、可带引号、可逗号分隔、可为 `*`）→ 304，体为空，四个头同 200。
- 503 `HISTORY_BUSY`：并发闸满。带 `Retry-After: 1..5` 秒与 JSON 体
  `{ "code": "HISTORY_BUSY", "message": …, "detail": { "in_flight", "limit", "retry_after_secs" } }`。不排队、不计命中 / 未命中。
- 504 `HISTORY_QUERY_TIMEOUT`：超过 `model_history_query_timeout_secs`，取消标志已置位，阻塞线程在下一个检查点退出。
  客户端断开同样归这个码（`CancelOnDrop` 置位）。
- 413 `GENERATION_LIMIT_EXCEEDED`：元素数超 `MAX_HISTORY_ELEMENTS`，不带任何几何。
- 404 `SESSION_NOT_FOUND`（`sesno` 不在该单元的版本表上）/ `REFNO_NOT_IN_CHAIN`（该 refno 在整条会话链上没有记录）/
  `UNIT_NOT_PRESENT`（带 `detail.reason` = `not-yet` 或 `deleted`）。
- 422 `NOT_A_DELIVERY_UNIT_ROOT`（`unit_refno` 不是配置的最小交付单元名词）/ `NO_RESOLVABLE_SESSION`（表里一行带时间的都没有）/
  `TIME_BEFORE_OLDEST_SESSION`（时间点早于全部带时间行）。
- 500 `GEOMETRY_GENERATION_FAILED`：版本表说单元还在、索引里却没有根，数据不一致。
- 缓存：键 `(dbnum, unit, sesno, 源文件集指纹)`，容量 `model_history_realtime_cache`（0–1024，缺省 32，0 = 停用）；
  只写 200；指纹一变整表清空。命中回放的体字节与头与首次计算逐字节相同。

#### 4.16.2 `GET /api/v1/node/versions/resolve` — 把时间点解析成节点版本表上的一个会话

| 参数 | 类型 | 含义 |
|---|---|---|
| `dbnum` | int | 必填 |
| `refno` | `a/b` \| `a_b` | 必填，任意节点（构件 / 单元根 / SITE、ZONE 容器） |
| `scope` | `self` \| `subtree` | 缺省 `self`。其它值 → 400 `INVALID_SELECTOR`（`detail.params = ["scope"]`） |
| `at` | 时间点 | 必填，语法同 §4.16.1 的 `time` |

- 响应 200：`{ "sesno": 12, "session_time": "2026-09-22T02:00:00+00:00" }`
- 解析规则与 §4.16.1 的 `time` **同一把尺子**（`resolve_at_rows`）：在带 `Session_Time` 且秒级时间 ≤ `at` 的行里取 `sesno` 最大者。
  所以「按时刻取到哪一版」与 `node/versions` 时间轴上看到的那一行永远一致。
- 错误：400 `INVALID_SELECTOR`（`at` 语法错或 `scope` 不认）、404 `NODE_NOT_FOUND`、422 `NO_RESOLVABLE_SESSION` /
  `TIME_BEFORE_OLDEST_SESSION`。状态与错误码与 §4.16.1 对同一时间点完全相同。

#### 4.16.3 `GET /api/v1/element/attributes-at` — 构件在某一版下的属性

| 参数 | 类型 | 含义 |
|---|---|---|
| `dbnum` | int | 必填 |
| `refno` | `a/b` \| `a_b` | 必填 |
| `sesno` | int | 必填 |

- 与 `POST /api/v1/model/history/query`（`tool=attributes`）**同一个渲染器**，区别是不经过快照回执：调用方只要
  `(dbnum, refno, sesno)`，不需要先 `generate`。响应体与 `tool=attributes` 同形，去掉 `snapshot_key`。
- 构件在该会话不存在 → `exists: false`（**不是错误**；这条路由不报 `REFNO_NOT_FOUND_AT_SESSION`）。
- 错误：400 `INVALID_REFNO`（格式错或 `dbno != dbnum`）、404 `SESSION_NOT_FOUND`、503 `SOURCE_NOT_FOUND`。

#### 4.16.4 `/health.model_cache.realtime_history`

```json
"realtime_history": {
  "cache_entries": 3, "cache_capacity": 32,
  "hits_total": 118, "misses_total": 27,
  "in_flight": 1, "concurrency_limit": 4,
  "input_cache": { "entries": 2, "capacity": 8 },
  "timeout_secs": 20
}
```

- `cache_entries` 只数当前指纹下的条目；`in_flight` = `limit − available_permits()`，反映真正还在占 CPU 的计算数
  （名额随计算闭包进阻塞线程，计算停下才归还）。`input_cache` 是只给历史用的生成输入缓存。
- 与 `historical` 分项**互不影响**：实时路径不碰 `HistoricalModelStore`，`historical.snapshots` 不因它变动。
- 只报读数，不参与任何 health gate。

### 4.17 `GET /api/v1/name-diff` — 名称口径：同一个库里按名称配对构件（2026-11-25，ADR-098，gen-model #133）

- **名称口径**（CONTEXT 词条）：同一个库里 E3D 存的 `NAME` 原文整串相同（带前导 `/`、只去首尾空白、区分大小写）就认作同一个构件，
  不看参考号。给每个**有名构件**（有真实名字的元素）一行，类别只有 `added` / `deleted` / `modified` / `unchanged` 四种，另标是否**换号**
  （同一个名称前后参考号不同）；给每个有真实名字的最小交付单元一条汇总。方案 `docs/plans/2026-11-10-name-keyed-increment-dev-plan.md` §5、§6。
- **只读、按需算、不落库**（ADR-081 同一条纪律）：两侧各钉一个会话读库文件，名称表（一次 Named 档全库扫描）进进程内缓存，键
  `(库号, 会话号, 文件指纹)`。现有的增量处理、任务回执、模型落库与 §4.14 两张台账都不动；这条路由不写任何表。鉴权 / 身份同本组其余路由。
- **没有真实名字的不出行**：没有 `NAME` 的元素、以自动命名前缀开头的元素（配置项 `name_keyed_auto_name_prefixes`，缺省
  `["/Copy-of-", "/Copy-({n})-of-"]`，`{n}` 匹配一个或多个数字，其余逐字、区分大小写）只计数。它们是所属有名构件的**内容**：
  增、删、改、换顺序让所属的有名构件判修改；只换参考号不算。没有真实名字的交付单元**整个不在结果里**（没有汇总，它下面没有真实名字的
  成员怎么变都不影响任何一行，在上级的成员表里也不占位置）；**不在 `units[]` 里的单元 = 名称口径不管，调用方走老路径**。
- **库自带的元数据元素不出行**（2026-11-27，真机实测后加）：类型 `DBMETA` 的元素（每个库 WORL 下的 `/*METABLOB HASH`）有名字，但不是模型里的构件——
  E3D 每次存盘都改写它名下 `DBMDAT` 的 `DBMVAL`（整库的校验块）。它不配对、不出行、不进 `counts`；在上级的成员表里照常占一个位置。
  不排除的话，8000、7998 两个库上任意两个会话之间都会多出一行 `modified`（不属于任何单元，不影响 `units[]`）。
- 查询串：

  | 参数 | 必填 | 含义 |
  |---|---|---|
  | `dbnum` | 是 | 库号 |
  | `refno` | 否 | 范围节点 `a/b`（`a_b` 也收），**可重复、也可逗号分隔**。给上级节点，不逐个列单元；一个名称只要有一侧落在某个节点的子树里就算在范围内。缺省整个库 |
  | `a`、`b` | 否 | 基准会话号、目标会话号。**两个都给 = 显式两会话入口**；只给一个 → 400。两个都不给 = 缺省入口（以上一次提资为基准，见下文 §4.17.1） |
  | `from` | 否 | **批次窗口入口**（2026-11-27）：与 `b` 同给、不与 `a` 同给。`from..=b` 是一批增量入库的会话区间（任务的 `start_sesno → end_sesno`），基准取会话链上 `from` 之前最近的那个会话（`from` 自己不必在链上），其余同显式两会话入口，应答的 `a` 是解出来的基准。窗口从会话链的第一个会话开始（首次导入）时没有基准，回 400 `INVALID_VERSION_PAIR`。部署面板「增量任务」页的「按名称」一档用它 |
  | `category` | 否 | 只要某几类，逗号分隔：`added` / `deleted` / `modified` / `unchanged`（大小写不敏感）。筛 `rows[]` 与 `units[]`；`counts` 不受影响 |
  | `unchanged` | 否 | 未修改的**行**出不出：`renumbered`（缺省，只出换了号的）/ `all` / `none`。不影响 `units[]` |
  | `rows` | 否 | `1`（缺省）出元素行；`0` 只出单元汇总（rs-server 提资时用），`rows` 为空数组 |
  | `limit`、`cursor` | 否 | 分页**只切 `rows[]`**：`limit` 缺省 500、上限 5000；`cursor` 是上一页回的 `next_cursor`（不透明串）。`units[]` 总是完整的 |

- 怎么判（方案 §5.1、§5.2）：
  - 两侧各建「真实名字 → 参考号」表，逐个名称配对。只在一侧有：`added` / `deleted`；两侧都有且类型相同：比内容，相同 `unchanged`、不同
    `modified`；两侧参考号不同标 `renumbered`。
  - **改名**（同一个参考号、名称变了，而且旧名称在目标一侧已经没有了）：旧名一行 `deleted` 带 `renamed_to`、新名一行 `added` 带
    `renamed_from`，两行的参考号相同。旧名称被别的新构件占用时不算改名，旧名称按「两侧都有」比内容。
  - **重名**（同一侧一个名称对到多个元素）：不配对、不出行，进 `duplicates[]`；它们所在的单元判修改。**同名不同类型**：不配对，旧的
    `deleted`、新的 `added`，都标 `noun_changed: true`（结果里有两行同名）。
  - **内容** = 自己的类型与存着的属性（模板默认值、推导值不算；显式流里名字表之外的条目按 `#%08X` 伪名带上；去掉 `NAME`、`OWNER` 和纯元数据，
    纯元数据由 `src/data_interface/datacenter_read_set.json` 接入的三票判据确定：`CACHID`/`SPAMAP` 两个戳直接算，其余须同时满足字典 `DCHC == 0`、生成器不读、提资读取清单不读；`NAME`、`DESC`、全部 UDA 与字典无票属性一律算实质）+ 名下没有真实名字的成员**按成员顺序**递归（类型与属性，不带它们的参考号，自动命名成员的名称不参与）
    + 下面的有名成员只占一个位置（类型 + 名称，它的内容在它自己那一行里比）+ 没有真实名字的交付单元不占位置。所以往 ZONE 下新增一台有名设备，
    ZONE 自己那一行也判 `modified`（成员表里多了一个位置）。读不出来、判不了的一律判 `modified`。
  - **引用类属性换成目标的描述再比**（#134，方案 D23、P8），不比参考号，引用数组逐项：目标有真实名字用它的名称；没有就用「最近的有名祖先的名称
    + 往下逐级的 `类型[同类序号]`」（如 `/BRAN-S/TEE[2]`，序号从 1 数、只数同类型的兄弟）；一直到库顶都没有有名祖先的退回参考号；别的库里的目标
    两侧都用它**现在**的名称（打开那个库最新会话读 `NAME`；读不到退回 `外库 a/b`）；空引用记 `<空引用>`、目标在这一侧不存在记 `<目标不存在>`。
    所以目标删后同名重建（参考号变、名称不变）引用方不变；换到另一个名称的对象（如规格 `/YBS2` → `/YBS3`）判修改，摘要 `kind: "ref"` 给出属性名与
    新旧目标的描述。
  - **同库里被引用的对象改了名**：引用方自己的记录没动，也要比。做法：对每个动过的元素、它的成员、改了名或换了属主的元素子树里的元素，
    在两侧会话上点查库文件自带的反向引用表（只认引用者全是本库的表，与「联动查询」同一判据）找引用方，上卷到所属的有名构件再比内容。
    这一步做不完时（某一侧的反向表打不开、点查失败、一次对比要查的元素超过 20,000 个）**不再只比动过的**：范围里每个名称都逐个比内容，
    并记一条 `warnings`（2026-11-27；此前只记告警，没找到的引用方会留在 `unchanged`）。别的库里的目标改名看不出来（已知）。
  - **上级位置**（方案 D21 前一半）：单元自己那一行另带从单元往上各级的 `POS`、`ORI`，**逐级比原文、不用容差**（没有折成世界矩阵：上级之间
    互相抵消的移动也判修改，偏保守）。上级 ZONE 移动，它下面每个有真实名字的单元判 `modified`，摘要 `kind: "parent_moved"`，如
    「上级第 1 级 ZONE /Z 的 POS 从 … 改成 …」；单元里其它有名构件的行不因此变成修改。层级数变了也记一条。
  - **挪动**：两侧最近的有名祖先或所属单元不是「同一个」（名称相同，或者就是同一个元素自己改了名，都算同一个），判 `modified`，带
    `moved_from` 与一条 `kind: "moved"` 的摘要；新旧两个单元都判修改。上级只是改名不算挪动。
  - **只比动过的**：两侧之间的索引差分候选（`collect_window`）上卷到所属的有名构件（走到所在单元的根为止）才逐个比内容；候选的属主一侧也上卷一次，
    候选换了属主时它子树里的有名构件也比；单元之上的候选位置或方向变了，它下面有真实名字的单元也比；引用方见上。其余名称直接记 `unchanged`。
    构造数据的测试逐条对拍过它与「每个名称都比内容」结论相同；8000 库 issue-019 夹具（会话 24、25、26）上三对会话也逐行、逐单元对拍一致
    （`tests/name_diff_db8000.rs`）。
- 响应（`NameDiffReport`）：

```json
{ "dbnum": 8000, "baseline": "sessions", "a": 787, "target_sesno": 788,
  "rules": { "auto_name_prefixes": ["/Copy-of-", "/Copy-({n})-of-"], "pure_metadata": "stamps_only", "read_manifest": null },
  "counts": { "added": 0, "deleted": 0, "modified": 0, "unchanged": 14, "renumbered": 13, "never_published": 0 },
  "units": [
    { "refno": "24384/26616", "noun": "BRAN", "name": "/AIOS-SUITE-BRAN-S", "category": "unchanged",
      "old_refno": "24384/26603", "new_refno": "24384/26616", "renumbered": true, "never_published": false,
      "renamed_from": null, "renamed_to": null, "baseline_sesno": null, "baseline_source": null, "baseline_problem": null,
      "superseded_refno": null, "changes": [], "row_counts": { "added": 0, "deleted": 0, "modified": 0, "unchanged": 4 } } ],
  "rows": [
    { "name": "/AIOS-SUITE-BRAN-S", "noun": "BRAN", "category": "unchanged",
      "old_refno": "24384/26603", "new_refno": "24384/26616", "renumbered": true, "never_published": false,
      "unit": { "refno": "24384/26616", "noun": "BRAN", "name": "/AIOS-SUITE-BRAN-S" },
      "changes": [], "changes_truncated": false, "noun_changed": false } ],
  "duplicates": [], "same_name_elsewhere": [],
  "skipped": { "unnamed": 1203, "auto_named": 35, "unnamed_units": 120 },
  "truncated": false, "next_cursor": null, "elapsed_ms": 812,
  "stats": { "base_elements": 26601, "target_elements": 26614, "candidates": 26, "compared": 15,
             "index_diff_ms": 40, "scan_ms": 610, "compare_ms": 150 } }
```

  | 字段 | 含义 |
  |---|---|
  | `baseline` | `sessions`（显式两会话）\| `published`（缺省入口） |
  | `a` / `target_sesno` | 基准会话号（缺省入口为 `null`）/ 目标会话号 |
  | `rules` | 本次用的规则：自动命名前缀清单、纯元数据用的是哪一份（`stamps_only` = 只认两个戳；`manifest` = 按提资读取清单三条判定）、清单来源（`{repo, commit, path}` 或 `null`）。两边联调时用来确认是同一份 |
  | `counts` | 各类**行**数（筛选、分页之前），另有换号行数、从未提资行数 |
  | `units[]` | 范围内每个有真实名字的单元一条，名称序。`category`：单元自己那一行是 `added` / `deleted` 就取它；否则属于它的行里有一行不是 `unchanged`（或它下面有重名构件、有构件挪进挪出）就是 `modified`。`refno` 取新参考号（删除的取旧的）；`changes` 合并单元自身属性、引用和位置变化、改名或类型变化、成员增删改及移入移出、重名原因。最多 5 条字符串，超出时末条为“另有变化未展开”；`row_counts` 是属于它的各类行数。`baseline_*`、`superseded_refno` 只在缺省入口有值 |
  | `rows[]` | 每个有名构件一行，名称序（同名不同类型时删除在前）。`unit` 是所属的最小交付单元（`delete` 行取基准一侧的）；`unit` 为空时 `unit_scope` 说明原因：`no_unit`（不在任何单元里：SITE、ZONE、PIPE 等容器）或 `unit_unnamed`（所在单元没有真实名字）。`renamed_from` / `renamed_to` / `moved_from{owner, unit}` 只在有值时出现 |
  | `rows[].changes[]` | 变化摘要，最多 20 条，超出 `changes_truncated: true`。元素 `{ kind, attr?, member_index?, from?, to?, text }`：`kind` 是 `attr`（属性）/ `ref`（引用类属性）/ `member`（第几个成员增、删、换了）/ `order`（成员顺序变了）/ `moved`（换了有名祖先或单元）/ `parent_moved`（上级位置变了，§4.17 后续节）；`member_index` 从 0 数；`text` 是给人看的一句中文。属性值超过 160 个字符时 `from` / `to` / `text` 里都截断并注明总长（如 `…89-OLD（共 1004 个字符）`）；新旧两个长值开头相同的，从第一处不同之前 24 个字符起截（2026-11-27；实测一个 `DBMVAL` 近两万个字符） |
  | `duplicates[]` | 重名：`{ name, side: "base" \| "target", refnos }` |
  | `same_name_elsewhere[]` | 新增、删除两类的名称在**别的库**里现在也有的元素（读 `pe`，没有软删的）：`{ name, dbnum, refno }`。**别的库里同名不等于同一个构件**，只提示、不配对；查不了时为空并记一条 `warnings`。2026-11-27 实测（#133 V9，增量套件私有副本，命令行 E3D）：同一个 MDB 里 E3D 拒绝跨库重名（在另一个库里起已有的名字报 `(41,12) Name … already used.`），所以这一栏只会出在不同 MDB 的库之间，按普通提示看待 |
  | `skipped` | 范围内、目标一侧：没有名字的元素数、自动命名的元素数、没有真实名字的单元数 |
  | `truncated` / `next_cursor` | `rows[]` 还有下一页 / 下一页的 `cursor` |
  | `stats` | 两侧名称表的元素数、索引差分候选数、逐个比过内容的名称数、各段耗时 |

- 错误（与 §4.15 同族）：400 `bad_request`（缺 `dbnum`、`a` / `b` 只给一个、`a` 与 `from` 同给、`from` 没带 `b`、`category` / `unchanged` / `rows` / `cursor` 写错）、
  400 `INVALID_REFNO`（`refno` 解不出或不属于 `dbnum`）、400 `INVALID_VERSION_PAIR`（`a` 不在 `b` 之前，按链序）、
  404 `SESSION_NOT_FOUND`（会话不在链上）、404 `REFNO_NOT_FOUND`（范围节点两侧都不存在）、503 `SOURCE_NOT_FOUND` / `SOURCE_CHANGED`、
  504 `COMPUTATION_TIMEOUT`（超过 300 秒）、422 `identity_mismatch`（§3）。

#### 4.17.1 缺省入口：以上一次提资为基准（2026-11-25，gen-model #137）

- 不给 `a`、`b` 就是缺省入口：rs-server 提资（#99，`rows=0`）与提资预览（#100）用它。应答 `baseline: "published"`、`a: null`。
- **目标一侧**取这个库的**应用水位**（`dbnum_watermark` 的 `applied_sesno`，rs-server 提资读的就是数据库里这个会话的状态），写在 `target_sesno` 上；
  库还没有入库（应用水位为 0）回 409 `DB_NOT_INGESTED`。范围节点要在应用水位上存在，否则 404 `REFNO_NOT_FOUND`。
- **列单元**：范围里当前有真实名字的最小交付单元。没有真实名字的单元不处理，只计 `skipped.unnamed_units`；同名的单元进 `duplicates[]`、不出汇总。
  `skipped` 的三个数与显式入口同一个数法（应用水位上、请求的范围内）；`duplicates[]` 另带各组对比里发现的成员级重名（2026-11-27）。
- **逐个单元找基准**（读 `datacenter_version` 与本库的 `datacenter_delete`，都只读）：

  | 情形 | 基准 | `baseline_source` / `baseline_problem` |
  |---|---|---|
  | 版本记录上有「提资时的会话号」`published_sesno`（rs-server #99 写入） | 它 | `published_sesno` |
  | 没有 `published_sesno`，指纹里有 `published_fingerprint.max_sesno` | 它 | `fingerprint_sesno` |
  | 两个都没有 | 无，单元按 `modified` 处理、不出元素行 | `no_baseline` |
  | 基准会话不在会话链上（会话被合并），或晚于应用水位 | 无，同上 | `baseline_not_on_chain`（另记一条 `warnings`） |
  | 自己没有版本记录，但本库交付删除记录里有一条旧位号等于它的名称、类型相同、旧参考号有版本记录（**接替**；原因是删除还是改名都算；这样的记录有多条时取**最近一次提资**的那条：比各自版本记录的基准会话在链上的先后，一样时取参考号大的，2026-11-27） | 旧参考号版本记录上的基准（同上两档） | `superseded_record`；`superseded_refno` / `old_refno` 是旧参考号，`renumbered` 按新旧参考号是否不同 |
  | 都没有 | 不比：单元与属于它的行都是 `added`，`never_published: true` | — |

- 把单元按基准会话分组，每组做一次两会话对比（与显式入口同一套算法，范围是这一组单元的新参考号与被接替的旧参考号）。
- **删除与改名**：已提资（有版本记录）、**还在本库的交付删除记录里**（待删除列表，§4.14）、在应用水位上已经不是有真实名字的单元、
  也没有被谁接替的，在它的基准会话上确认它当时是范围里的、
  有真实名字的单元，旧名称出一行 `deleted`。元素还在、只是改了名的，新名称那一行 `added` 并与旧名称互相指明（`renamed_from` / `renamed_to`），
  它有自己的版本记录，**不标** `never_published`。读不回基准的这类记录记一条 `warnings`，调用方对它们走现有路径。
  版本记录只写不删：**删除已经推过、交付删除记录清掉了的旧单元不再出行**（2026-11-27；此前每次都会再出一行 `deleted`）。
  核对这一步要到各条记录的基准会话取名称表，逐条看 300 秒的时间预算，超了剩下的不核对、不出行，记一条 `warnings`。
- **跨单元对账**：各组结果合并时，同一个名称、类型只留一行，同一个单元只留一条汇总，类别都取更重的（`added` / `deleted` 优先于 `modified`，`modified`
  优先于 `unchanged`）。有名构件从一个单元挪到另一个单元：一行 `modified`，两个单元都判 `modified`。改名后旧名称被别的新构件占用的，以接替为准。
- **不出这些行**：不属于任何单元的容器（SITE、ZONE、PIPE 等）、所在单元没有真实名字的有名构件。
- `stats` 多两格：`baseline_groups`（不同基准会话的组数，每组一次对比，冷算开销主要在这里，#137 V6）、`non_unit_version_records`
  （版本记录对到的元素在应用水位上存在、但类型不属于最小交付单元的条数——工艺、仪控支吊架的 `:SUPP` ZONE、电气接地 STRU 等；它们不在结果里，
  调用方走现有路径，#137 V10）。
- **只读**：这条路由对 `datacenter_version`、`datacenter_delete` 一条写语句都不发。
- **过时的同名删除记录**（2026-12-16）。当前范围内的单元已有版本记录或已经选定接替基准时，本库同名同类型、有版本且已不再使用的其他旧参考号不再单列为已消失单元。返回顶层可选字段 `stale_predecessors: string[]`（旧参考号列表，空时省略）和一条提示。当前仍在用的参考号和已选中的接替基准不会被排除。同名异类型、重名无法唯一配对的单元不能据此消除。此操作仅影响对比结果，待删除台账保持原状。

### 4.18 `/api/v1/rule-check/*` — 三维模型规范校验（#174）

面向五专业（布置 / 水工 / 仪控 / 通风 / 电气）共 **143 条**内置规则的四引擎只读校验接口。所有端点接受可选身份参数（`project` / `mdb` / `namespace`），refno 入参兼容 `a/b` 与 `a_b` 两种写法，违规明细默认按严重度（最差裕量 / 最小实测距）升序排列，单条规则默认最多返回前 `MAX_VIOLATIONS_PER_RULE = 500` 条（超出置 `truncated: true`，`violation_total` 恒为未截断真实总数）。

#### 4.18.1 空间净距引擎（82 条）

- `GET /api/v1/rule-check/rules`：返回 `RuleCatalogRow[]`（`id, issue, discipline, title, requirement, threshold_mm, unit, precise_refinable, relation?`）。其中 `relation: { kind: "exact" | "related", peer_id, is_secondary, note }` 标识跨条目完全等价对（如 `layout-022` ↔ `layout-023`）或相近互补对（如 `layout-001` ↔ `hyd-001-2`）。
- `GET /api/v1/rule-check/run`：
  - 查询参数：
    - `rules`（可选，逗号分隔规则 id）：缺省跑全部 82 条；未知 id 记入 `warnings`。
    - `scope`（可选，逗号分隔 `SITE` / `ZONE` refno）：只将源物项集收窄到指定 `SITE` / `ZONE` 子树内，**目标物项集保持全项目全量**，确保跨区紧邻物项不漏检。
    - `precise=1`（可选，默认关闭）：对 `precise_refinable = true` 的最小净距类规则先以 AABB 粗筛候选对，再按无序规范对归并、加载 `.mesh` 三角网格求取精确外表面距（扣除两侧 `INSU` / `ISPE` 保温层外扩厚度）。
  - 精确复核上限与统计闭合契约：
    - 单次请求最多精算 `MAX_PRECISE_PAIRS = 300,000` 个无序规范候选对（按最小 AABB 实测距紧邻优先排序）。
    - 顶层返回 `precise: bool`、`precise_status?: "full" | "partial" | "failed"`、`precise_pairs_total`、`precise_pairs_capped`、`scope_applied?: string[]`。
    - 每条可精算规则的 `precise` 统计块恒满足零误差闭合恒等式：**`aabb_findings === cleared + dedup_merged + kept`**（其中 `dedup_merged` 为互检规则双向对折算合并数，`capped` 为超上限保留估算的候选数，`unavailable` 为缺网格保留估算的候选数）。

#### 4.18.2 BRAN 拓扑引擎（19 条）

- `GET /api/v1/rule-check/bran/rules`：返回 `BranRuleCatalogRow[]`。
- `GET /api/v1/rule-check/bran/run?refno=<bran>[&rules=...][&respect_scope=1]`：对单根管道或风管 `BRAN` 建链并校验直管段、焊缝间距、坡度、支架跨距与风管接口/末端封堵。点名 `rules` 时默认跳过仪表管适用范围门控以便单测/定向排查；前端按专业筛选目录触发时传 `respect_scope=1` 保留仪表管范围判定。
- `GET /api/v1/rule-check/bran/run-all[?rules=...][&scope=...][&respect_scope=1]`：遍历全项目（或 `scope` 指定 `SITE` / `ZONE` 下）全部 `BRAN`，汇总返回 `brans_total`、`brans_checked`、`brans_skipped`、`brans_missing_db`（跨库缺失外部依赖库，不计入 `brans_failed`）、`brans_failed`，各规则违规按最差 `margin_mm` 升序排列后再按 500 条截断。

#### 4.18.3 房间语义引擎（21 条）与属性/通道/火灾分区引擎（21 条）

- `GET /api/v1/rule-check/rooms/rules`、`GET /api/v1/rule-check/rooms/run[?rules=...]`：基于 `GLOBAL_AABB_TREE` 与已加载房间面板语义校验配电室/蓄电池室通道宽度、出口数量与无关管线/跨序列设备互斥，并随响应附带 `diagnostics`（房间总数、有边界房间数、盘柜/蓄电池/变压器/电气房间命中数及房间内设备名称后缀 Top 10 统计）。
- `GET /api/v1/rule-check/attrs/rules`、`GET /api/v1/rule-check/attrs/run[?rules=...][&refno=a,b,c]`：校验命名规范、人员通道净空、预埋件边距、空洞与风口、支架约束及 `:Firezone` 扩散性（红）/局部性（黄）火灾分区与桥架安全列一致性；支持 `refno` 传入有序交互选集（如 `hvac-006` 相邻支架间距）。

#### 4.18.4 按项目热加载配置文件 `rule_check.toml`

按 `RULE_CHECK_CONFIG` 环境变量 → `dirname($DB_OPTION_FILE)/rule_check.toml`（若 `DB_OPTION_FILE` 含非空父目录且该文件存在）→ `./rule_check.toml` → `./resource/rule_check.toml` 顺序查找，按文件 `mtime` 自动热加载（无需重启服务）；参考模板见 `scripts/templates/rule_check.example.toml`：
- `[rooms]`：覆盖电气房间号白名单、房间关键字、机柜/蓄电池/变压器后缀与门洞搜索余量。
- `[scope_naming]`：覆盖仪控/电气 `SITE` 与仪表管/仪控设备/转接盒 `ZONE` 命名关键字。

### 4.19 `GET /api/v1/increment-view` — 按 DB、SITE、保存时间和最小交付单元查看净变化

按需读取一个库的两个 E3D 历史会话，按首尾状态计算净变化。只读，不触发入库、生成、提资或台账修改。目标会话以该库的 `applied_sesno` 为上限。项目身份校验沿用 §3。

| 参数 | 约束和含义 |
|---|---|
| `dbnum` | 必填的正整数，一次只查一个库。参考号的第一段按已有路由规则解析成 DB 号。 |
| `site` | 选填。SITE 的完整名称（保留前导斜杠，去首尾空白，区分大小写）或参考号，支持 `a/b`、`a_b`。基准或目标任一侧属于所选子树即命中，能查到已删除、移出和移入。两端各有一个同名 SITE 且参考号不同时，按名称查询两端参考号的并集，指定参考号则只查该节点。任一侧有多个同名 SITE 时改用参考号。留空查全库。 |
| `since`、`until` | 选填。带时区的 RFC 3339 时间，使用 E3D 保存时刻，含开始、不含结束，允许只传一端。传两端时开始必须早于结束。查询串里的正号须编码为 `%2B`。 |
| `from`、`b` | 批次窗口。取 `from` 之前最近的会话作为基准，目标是 `b`。与 §4.17 的批次入口相同。 |
| `a`、`b` | 固定会话对。二者都在已应用的会话链上，且 `a` 在 `b` 之前。不能同时传 `a` 和 `from`，也不能把会话参数和时间参数混用。 |
| `by_name`、`by_unit` | 各自独立，传 `true` 或 `false`，缺省均为 `false`。 |
| `ignore_coordinate_roundoff` | 可选，默认 `false`。只在 `by_name=true` 时允许开启，否则返回 400。名称明细和交付单元均支持。 |
| `cursor`、`limit` | 非负整数偏移，缺省 0。每页缺省 100 条，`limit` 限在 1 至 5000。对全量结果先筛选、汇总和计数，再分页。 |
| `project`、`mdb`、`namespace` | 可选身份参数，规则见 §3。 |

**界面默认行为。** 部署面板、三维网页和 Plant UI 勾选“按名称”后，同时发送 `by_name=true` 和 `by_unit=true`，只列发生净变化的有名最小交付单元。取消后恢复原来的参考号查看粒度。没有手选范围时，界面跟随同库最近已入库的增量批次，用 `from`、`b` 发起查询。只接受批次与任务范围一致的已应用回执，包括数据已入库的部分完成任务。新批次到达后保留 SITE，重新解析会话并回到第一页。没有可用批次时先查最近一次已应用保存。手选批次、最近一次保存或时间范围优先。详见[本机验收与操作](../plans/2026-12-17-increment-view-local-acceptance.md)。

**忽略坐标尾差。** 勾选“按名称”后可选，默认关闭。只检查自身和无名成员的 `POS`、`HPOS`、`TPOS`。新旧值须各含三个有限数，每个分量相等或仅相差一个相邻的双精度浮点步长，且绝对差不超过 10⁻⁹ 个原坐标单位。读取不完整或差异被截断的构件保留。过滤后重算单元摘要，保留其他属性、上级、引用、移入移出、增删和重名等原因。只剩尾差的行隐藏。此项仅影响增量查看，名称对比和提资仍使用精确结果。见[本机尾差验收](../plans/2026-12-17-increment-view-coordinate-roundoff.md)。

**时间与会话。** 时间和会话参数都省略时，只比较最近一次已应用保存及其前一会话。给定时间时取首次命中保存之前的会话为基准，末次命中为目标。按链序找前驱，可跨会话号空档。链首仅能用作基准。没有可比较的保存时 `a`、`b` 为 `null`，计数为零。如果已解析出会话但两端没有净变化，保留实际会话号。部分会话没有时间会给出提示，命中区间不连续时拒绝合并。

| `by_name` | `by_unit` | 结果中一行代表的内容 |
|---|---|---|
| false | false | 一个增删改的参考号，包含无名成员。 |
| true | false | 一个有真实名称的变化构件。按 §4.17 配对，同库同名同类型只换号则隐藏，换号且内容变化只列一次修改。 |
| false | true | 一个受影响的最小交付单元，按所属单元的参考号合并，按项目配置找最近的单元根，包含无名单元。 |
| true | true | 一个有真实名称的变化单元。按名称判定构件变化后汇总，纯换号单元不出行。 |

同名异类型保留旧类型删除和新类型新增。真实名称改变且旧名未被接替时保留旧名删除和新名新增。同一侧重名无法唯一配对时不猜测，给出告警。按名称时，无名和自动命名成员的变化可体现在所属有名构件上。成员改挂时在各自命中 SITE 范围的单元上说明移入或移出。

**调用示例**

```http
GET /api/v1/increment-view?dbnum=8000&site=%2FSITE-A&since=2026-12-01T00:00:00Z&until=2026-12-02T00:00:00Z&by_name=true&by_unit=true
```

| 返回字段 | 含义 |
|---|---|
| `dbnum`、`by_name`、`by_unit` | 本次实际库号和查看方式。 |
| `a`、`b`、`first_save`、`last_save` | 实际基准与目标会话、窗口内第一和最后一次保存时刻。无可用时间的字段为 `null`。 |
| `sites[]` | 两端 SITE 按参考号合并的候选，元素含 `name`、`refno`。同一参考号改名时带 `previous_name`。同名 SITE 在两端各唯一且换号时，目标候选带 `paired_refno`（旧参考号），可用该候选的 `name` 查“同名两端”。可先不传 `site` 查询，再用所选名称或参考号查询。 |
| `total`、`added`、`deleted`、`modified` | 当前查看方式下过滤后的全部记录数及分类数，后三项之和等于 `total`。 |
| `hidden_renumbered`、`unassigned` | 当前粒度下隐藏的纯换号数量、汇总时未归属到单元的变化条数，均不另计入总数。 |
| `hidden_coordinate_roundoff` | 仅开启筛选时返回，表示该粒度下因坐标尾差额外隐藏的行数，和纯换号分开计算。无匹配或无保存时返回 0。开启时若缺失此字段，客户端提示检查服务版本。 |
| `items[]` | 本页的 `category`（`added`、`deleted` 或 `modified`）、`name`、`noun`、可空的 `old_refno` 和 `new_refno`、`reasons: string[]`。 |
| `next_cursor`、`warnings[]` | 下一页偏移，末页为 `null`。提示包括重名、无名交付单元、保存时间缺失等。 |

**翻页与复查。** 首次查询按时间或批次确定会话。翻页或在同一范围内切换查看方式时，带回相同的 DB、SITE 和已返回的 `a`、`b`，去掉 `since`、`until` 和 `from`。切换查看方式从第 1 页开始。再次点击查询时，按当前条件重新确定会话。每次请求均校验项目身份、已应用水位和会话链。水位前进时仍可复查有效的旧会话对，水位回退后禁止读取越界的历史结果。首次保存和缺少保存时刻的时间提示只属于原时间查询，不带入固定会话分页。

**查看缓存。** 服务在进程内短时复用未分页的结果，按 DB、会话对、SITE、查看选项和源文件指纹隔离。指纹使用文件路径、长度和修改时间，按名称查看还包含 MDB 中关联库的文件状态。读取前后复核指纹，发生变化时拒绝返回结果。名称对比一次产生明细和单元两张表，分别统计、分别分页。检测到名称表或构件内容读取不完整时不缓存本次查看结果。当前缓存有效期 120 秒，最多 8 张表，按分配容量估算总计 96 MiB。过期、超限或未命中时按请求重新比较。此缓存仅供增量查看，提资基准与版本台账不从中读取。

- 400 表示参数无效、`INVALID_REFNO` 或 `INVALID_VERSION_PAIR`。404 包括 `REFNO_NOT_FOUND`、`SESSION_NOT_FOUND`。
- 没有已应用水位时返回 409 `DB_NOT_INGESTED`。项目身份不符时返回 422 `identity_mismatch`。
- 503 包括 `SOURCE_NOT_FOUND`、`SESSION_TIME_UNAVAILABLE` 和 `SOURCE_CHANGED`。读取期间文件变化时丢弃本次结果并重查。超过 300 秒计算预算返回 504 `COMPUTATION_TIMEOUT`。
- 部署面板经 `GET /v1/increment-view` 代理请求，按 `state`、`reason`、`code` 判断成功与否，正常数据在 `report` 中。模型服务直连返回报告本身。

## 5. WebSocket 协议（`GET /api/v1/ws`）

### 5.1 信封
服务端到客户端统一信封（`type` 判别）：

```json
{ "type": "task_progress", "seq": 17, "ts": "2026-07-29T10:03:05+08:00", "task_id": "db-...", "payload": {} }
```

`seq` 为连接内单调递增序号，仅用于客户端探测丢包（broadcast 慢消费者被跳过时 seq 出现空洞，客户端应走 5.4 节补偿）。

### 5.2 客户端到服务端

| 消息 | 说明 |
| --- | --- |
| `{ "type": "subscribe", "topics": ["tasks"] }` | 订阅主题；默认订阅 `tasks`（`increments` 已删，见顶部修订注记）|
| `{ "type": "unsubscribe", "topics": [...] }` | 退订 |
| `{ "type": "ping" }` | 心跳，服务端回 `pong` |

### 5.3 服务端到客户端事件

| type | 主题 | payload |
| --- | --- | --- |
| `task_started` | tasks | `{ task_id, kind, project }`；`kind = "model_drain"`（已退役，ADR-072 D5，不再产生；原义：一页模型消化被认领）时另带 `total_units`（本页根数）与 `detail`（认领时的 `epoch_id / queue_total / roots[] / root_samples_truncated`，`roots[].target_refno` 为 `a/b`；`roots` 最多 10 条样本，与 `GET /tasks/{id}` 里的同一份） |
| `task_progress` | tasks | `ManualUpdateEvent` 原样（`kind: data_batch_started / data_batch_finished / model_unit_started / model_unit_finished`，两阶段、无百分比，与规格一致）|
| `task_finished` | tasks | `{ task_id, state, result: ManualUpdateResult }`；`model_drain` 页（已退役，ADR-072 D5）收口时另带 `kind: "model_drain"`、`project` 与收口时刻的 `detail`（同上），`result` 为 `{ completed, failed, unstarted, claimed_epoch, current_epoch, yield_reason, failures }`。**客户端据此重载**：`detail.roots[].target_refno` ∩ 自己已加载的生成根 → 重载那几根；`root_samples_truncated > 0` 时样本不全，按 `roots[].dbnum` 整库对齐或退回 REST 轮询。2026-09-08 起发（此前 drain 页在 WS 上一声不响，浏览器端只能 15 s 轮询 `GET /tasks?kind=model_drain`）；发送点在 `task_registry` 的 `insert_running_model_drain` / `finish`，不在 `model_update_pending` 的调用点——drain 的认领与收口只经这两个口。（plant3d-web：2026-09-09 起不再被动重载场景（收口计划 §12）；2026-10-26 起改为「轻量联动」——订阅全部任务的 `task_finished`，落在已装入库 / 已装入生成根上的 DESI 数据批次（`result.batch` + `result.units[].root_refno`）只在状态栏提示「有更新，点此重载」，人点了才按最新记录替换那几根，并刷新按库水位表；仍不自动换场景。见 plant3d-web `docs/verification/incremental-linkage-2026-10-26`） |
| `model_source_changed` | tasks | `{ dbnum, model_source }`（`memory` / `database`，§4.12）；`task_id` 为空。初始化发布 run 收口 → `database`，回退重建清库 → `memory`。客户端只刷 `/dbnums` 那一行的来源格，不重载场景；字面值认不出当没收到，下一拍 `/dbnums` 带回真值 |
| ~~`incr_applied`~~ | ~~increments~~ | **已删（ADR-011 合流）**：自动路径的批次与手动同走 tasks 主题的 `task_started / task_progress / task_finished` |
| `pong` | 无 | `{}` |

### 5.4 心跳与重连语义
- 客户端每 30s `ping`；服务端 90s 无任何入站消息主动断开。
- **事件不重放**：重连后客户端先 `GET /tasks?state=running` + `GET /dbnums` 对齐状态，再订阅增量事件。运行中任务的既往进度以任务详情里的累计计数为准（`events_seen` 及 result 内已完成批次/单元），不追发历史事件。

## 6. 任务模型与并发（ADR-011 合流后）

- 注册表住在 feature 无关层（`data_interface::task_registry`，进程级单例）；`web_service`
  只是它的 HTTP 视图。`TaskEntry { task_id, kind, state, project, created_at, started_at?,
  finished_at?, dbnum?, db_type?, start_sesno?, end_sesno?, units_done?, total_units?,
  events_seen, detail?, result? }`——`created_at` 是**入队时刻**，`started_at` 是开跑时刻，
  「已排」与「已用」是两个起点。
- 状态机：数据任务为 `queued -> running -> succeeded | partial | failed`；模型消费页为
  `running -> succeeded | partial | failed | yielded`（随 `model_drain` 已退役）。kind 三种（原文；现行 kind 见本条末）：
  `data_batch`（一行 = 一个数据批次；同一 dbnum 至多两行——运行中一行 + 排队中一行）、
  `model_drain`（持久模型工作的一页进程内观察；已退役，ADR-072 D5，`task_registry.rs:20-21`，不再产生新行）、`manual_update`（已退役，
  不再产生新行）。`room_recalc`（曾是队列跑空时收的一轮房间收敛）随房间流程退役
  （§4.7.2，ADR-073 D1，`task_registry.rs:32-34`）：不再产生新行，`GET /tasks?kind=room_recalc` 恒回空列表。
  **现行 kind**（`src/data_interface/task_registry.rs:19-31`）：`data_batch`、`model_rebuild`（人工触发的指定 dbnum 全量模型重建，§4.5.1A）、
  `dbnum_model_ensure`（读透 / memory-routed 库的整库即时生成，以进程内投影为准、不进数据批次队列，§4.5.1B）、
  `model_history`（只读源会话重建进专用历史 kv-mem，§4.15.7）、`room_rebuild`（「重新生成房间」，§4.4 / §4.7.3；
  它不是退役的 `room_recalc`）；各自的状态见所在节。
- TaskId 由 `new_task_id(prefix)` 生成，格式 `{prefix}-{yyyyMMdd-HHmmss}-{6位进程内序号}`（`task_registry.rs:394-401`；原文写的
  `db-{yyyyMMdd-HHmmss}-{4位随机hex}` 与实现不符）：`db-…`（数据批次，`batch_scheduler.rs:593`）/
  `dbnum-model-ensure-{dbnum}-…`（`model_dbnum_ensure.rs:448`）/ `model-history-…`（`handlers.rs:2319`）/
  `room-…`（`room_recompute.rs:1573` 仍在用，归哪种 kind 未核）。`model-…`（模型消费页）随 `model_drain` 一并退役，不再产生；
  原文「`room-…`（房间轮）随 `room_recalc` 一并退役，不再产生」与上一条实现对不上，以实现为准。
- 保留策略（ADR-011 §11）：内存上限 1000；queued / running 永不剔除；每个 dbnum 保留
  最近一条终态；其余按全局最老终态先剔。重启即清空，队列由 `init_watcher` 重扫水位重建
  （界面须说明「这是重建的队列」）。
- 并发约束汇总：数据批次由**一个派发器**统一出队（默认单 worker 串行；ADR-011
  2026-08-09 修订允许至多 `data_batch_workers` 个在飞批次、上限 8，同 dbnum 恒串行、
  非 DESI 与基线批次独占；互斥是调度器的性质，HTTP 层不再有 409 预检）；所有生成入口
  共享生成执行器和 per-生成根锁（原文的「durable pending」已随 pending 表退役，ADR-072 D5），同一根不会由按需与批次路径并发生成。

## 7. 配置与依赖

- `DbOption` 新增（`DbOption.toml`）：

```toml
# Web 服务监听地址；缺失/留空时兼容 server_release_ip，两者都空则回环监听 127.0.0.1:9099
http_api_addr = "0.0.0.0:8020"     # 评审决议：局域网可访问；8009/8010/1883/8000 已被占用，避开
# 对外展示地址；只用于日志、自动打开和分享链接，不参与 socket 绑定
http_public_addr = "192.168.1.9:8020"
http_api_cors = ["*"]              # 开发期放开，上线前收敛为前端 origin
```

- 有效监听地址按 `http_api_addr` → 旧配置键 `server_release_ip` → `127.0.0.1:9099`
  选择。最后一档只绑定回环，不因缺配置意外开放局域网；地址存在但无法绑定时必须明确报错，
  不得把 Web task 当作正常完成。read-through 主流程依赖该 task 常驻，不能因新键缺失而
  无错误退出。
- `/health.http` 返回 `{ bind_addr, public_addr }`。客户端不得把 `0.0.0.0` 当作可导航链接；
  配置向导和 restart 轮询固定使用回环地址，不消费 `http_public_addr`。
- 静态前端资源是可选能力。资源目录存在时挂载 `/assets` 与 SPA fallback；目录缺失时只记录
  一次告警，静态路径返回 404，REST/WS 仍正常启动。无需为此增加配置开关，也不得因
  `PLANT_ASSET_ROOT` 缺失或无效终止服务。

- 依赖（仅 `http_api` feature 引入）：

```toml
axum = { version = "0.8.9", features = ["ws"], optional = true }
tower-http = { version = "0.6", features = ["cors", "trace"], optional = true }
http_api = ["dep:axum", "dep:tower-http"]
```

tokio/serde/serde_json 均已存在，无其他新增。

## 8. 实施里程碑（评审通过后）

| 阶段 | 内容 | 验收 |
| --- | --- | --- |
| M1 | 脚手架：`web_service` 模块、AppState、`/health`、`/update/preview`、`/dbnums` | curl 全通，`http_api` 关闭时零影响 |
| M2 | `/update/execute` + TaskRegistry + WS（subscribe/进度/finished） | 前端可见两阶段进度直至 `ManualUpdateResult` |
| M3 | `/model/ensure`（现名 `/model/generate`，§4.5）、`/update/pending-units` 查询/单项重试（已退役，ADR-072 D5，§4.6）、统一 worker 事件桥接 | 按需生成幂等；watch 与手动提交产生相同 tasks 事件 |
| M4 | CORS/超时/日志（tower-http trace 接入现有 tracing）、联调收尾 | 前端跨域可用，异常路径错误码符合第 3 节 |

## 9. 评审决议（2026-07-26）

1. **监听地址与端口**：`0.0.0.0:8020`，供局域网前端访问（已写入 `DbOption.toml`）。
2. **鉴权**：本期不做；前端部署到共享环境前可追加最简 token 头校验。
3. **`incr_applied` 已退役**：自动与手动批次统一发布 tasks 主题事件。
4. **任务历史持久化**：仅内存分层保留最多 1000 条（durable 语义由水位 + pending 表承担；pending 表已退役（ADR-072 D5），
   现由应用 / 模型水位与写入状态承担，`task_registry.rs:7-8`），不做持久化（2026-10-24 起终态行另落盘，见 §4.4）。

## 10. 给 plant-ui 的一句话（ADR-072，2026-09-10）

**`DbnumStatus` 多一格可选的 `write_state`，此外全是减法：文件轮次 / pending / drain / publish
那一族格不再出现，消失的格就别画。**

展开成三句：

1. `write_state` 是**可选**的（`DbnumStatus.write_state?: WriteState`）：整格缺失 = 这个库
   从没被任务写过，或上一次回退刚把标记删掉、下一次任务还没开工。缺失时那一栏留空，
   别退回 `finished` 再据此画绿灯。字段清单见 §4.7。
2. 画法：`finished` 是常态（安静，不必出声）；`writing` 且该库在 `/queue` 的运行行里 =
   正在写库；`writing` 而队列里没有它 = 上一次死在写库中途，下一次启动或该库下一次任务
   开工会回退到 `start_sesno` 再从 `start_sesno → end_sesno` 重跑——这一档值得在库那一行
   出声，它是「为什么这个库的水位会往回走」的唯一出处。
3. 回退进行中那几秒，`write_state` 整格会短暂消失、两枚水位往回走、`state_revision` 前进。
   **水位回退不是异常**，别按数据丢失报警；跨仓同步一句即可，不阻本仓落地。

## 11. 给前端的一句话（房间流程退役，2026-09-11 修订）

独立房间水位与任务已退役；房间结果随模型根事务发布。对外保留
`e3d.room.lookup`，并用 `calculation_status` 区分“已算空”与“尚未计算/正在初始化/失败”。

分两头说，因为两个仓的处境不一样：

1. **plant3d-web：不必改。** 你那八条 `/api/room/*` 与 `/api/room-tree/*` 打的本来就是
   另一套旧后端，本服务从没实现过它们——退役前后都是 404，行为一个字不变。
2. **plant-ui：**
   - 任务面板的**房间泳道**（`task_queue.rs` 的 `KIND_ROOM_RECALC`）：`room_recalc` 任务（已退役，ADR-073 D1）
     不再产生，泳道会恒空。请把它摘掉，而不是留一条永远「距上一轮 ∞」的空泳道。
   - `q room` / `q e3d.room.lookup` 命令继续可用；必须消费 `calculation_status`，只有
     `ready_empty` 才能把空 `memberships` 显示成“不属于任何房间”。2026-09-16 起
     `ready_empty` / `ready_nonempty` 在落盘形态下也回得出来（此前服务重启过就一律
     `not_computed`，见 §4.7.2 的两层判据）——取值集合与含义一个字没变，只是不再恒假。
     同日 `/dbnums` 每行多一格可选的 `room_alignment`（§4.7）：`current: false` 就是
     「这个库此刻只能回 `not_computed`」的解释，别把它画成告警。
   - 你**直连 SurrealDB** 读的 `room_relate` / `room_panel_relate` / `fn::room_code`
     （房间浏览器、材料表 surql）不随本节退役，写者是模型根的 process-store/durable
     发布事务；kv-mem 启动屏障完成前不得把空结果当最终值。

`DbnumStatus` 上少的那一枚是 `room_sesno`（连同 `room_sesno_time` 等五列）：
水位从三枚回到两枚，`applied_sesno` / `model_sesno` 语义不变。**少的格别退回默认值再画**
——`room_sesno` 缺席不等于 `0`，`0` 读起来是「房间一次都没算过」，那是另一句话。
