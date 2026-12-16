# aios_db — aios-database 的 Python 调试绑定

给解析 / 模型生成 / 增量计算三条链路提供与生产**完全同源**的 Python 接口，
消灭「在纯 Python 里手工复刻 dabacon 解析」的重复劳动。设计决策与全函数清单见
`docs/plans/2026-08-11-python-binding-api-plan.md`。

## 构建与安装

```powershell
cd python
uv venv .venv                          # 首次
uv pip install maturin --python .venv  # 首次
$env:VIRTUAL_ENV = (Resolve-Path .venv).Path
.venv\Scripts\maturin.exe develop            # 日常调试（debug，解析/查询够快）
.venv\Scripts\maturin.exe develop --release  # 跑生成类操作前（布尔运算 debug 慢）
```

- 绑定 crate 是仓内 workspace 成员，与主 crate 共享 `Cargo.lock` / `target/` /
  `[patch]` vendor 重定向（`Toggle-LocalDeps.ps1` 同样生效），原生依赖只编一次。
- abi3 wheel：一个 pyd 通吃 Python ≥ 3.10，升 Python 不用重编。
- 实测（2026-08-12，共享 `D:\Rust\target` 缓存已热）：`develop --release` 从改动
  绑定源到装好 1m59s，产物 ~76 MB；两档 pytest 在 release 与 debug 上结果一致、
  耗时也几乎一样（12.4s vs 12.9s）——这套用例是进程启动与建库主导的，布尔运算
  的 debug/release 差距要跑真实生成（`model.generate` / 整库 `ensure_dbnum`）才看得出来。
- 包装层（`pysrc/aios_db/__init__.py`）在导入扩展前把 PATH 上所有目录注册进 DLL
  搜索路径，让搜索面与主程序 exe 一致，正常情况无需手工干预。

## 三层初始化（与单实例锁的关系）

| 层 | 入口 | 能做什么 | 锁 | 与在跑服务共存 |
|---|---|---|---|---|
| 解析层 | `aios_db.parse.*` | 纯文件解析 | 无 | ✔ 完全共存 |
| 连接层 | `aios_db.connect()` | 只读查询 + 模型状态/记录/历史/导出（`model.node_status|records|dbnum_roots|gen_history|query_history|drop_history|export_obj|export_glb`）+ 窗口/队列/空间/房间观察（`incr.resolve_window` / `incr.queue_status` / `spatial.tree_status|tree_dump` / `room.code|nodes|names`）+ 丢掉缓存的源文件句柄（`incr.release_source_handles`，不写库） | 无 | ✔ 可边跑边查 |
| 执行层 | `aios_db.full_init()` | 增量 apply / 范围或整库模型生成与等待（`model.ensure|generate|ensure_dbnum|backfill_lod1|wait_durable`） / 基线（`sync.baseline`） / 空间树落盘（`spatial.persist|rebuild`），以及清理/测试支撑面（`model.delete_subtree|delete_dbnum`） | 按运行目录拿单实例锁 + 机器级写者锁（`mem` 不拿） | ✖ 非 `mem` 必须先停服务 |

- **`aios_db.set_config(path)` 必须最先调用**（解析层深处也读全局 DbOption，
  配置是进程级 OnceCell，第一次被读走后不可更换）。
- mutating 函数在未 `full_init` 时直接抛 `RuntimeError`（硬守护）；连接层只读函数在未 `connect`
  时抛 `RuntimeError`。
- **单实例锁与写者锁机制**：
  - 单实例锁（`.gen-model.instance.lock`）按**运行目录（进程 CWD）**隔离，而非项目根（支持多实例
    用各自运行目录并排运行）；在 `mem` 模式（`store_mode = "mem"` / `AIOS_STORE_MODE=mem`）下
    持久层位于进程内 `kv-mem`，不共享库，因此整个跳过单实例锁与写者锁。
  - 非 `mem` 模式下，拿运行目录锁后还会获取按 SurrealDB `(endpoint, namespace, database)` 隔离的
    **机器级写者锁**（`acquire_database_writer_lock`），防止两个运行目录并发写同一台库。
  - 此外，`full_init` 还会探本机 `http_api_addr` / `8022` / `9099` 的 `/api/v1/health`：
    `project` 相同且**同一个 SurrealDB**（`sul_db.endpoint` + `namespace` 都对上，
    本地回环地址统一识别）才拒绝。同名工程各写各的库（比如 pytest 的临时 SurrealKV 实例）
    会被放行；老版本服务端（≤0.1.18）不报端点时按最坏情况拦。`full_init(..., force=True)` 仅
    跳过 `/health` 探测，不跳过单实例锁与写者锁。
- **`full_init` 的前置段与 `run_cli` 同序**：函数自检与增量状态表 → `inst_relate` 索引回填 →
  恢复队列暂停标志 → 把库里上一进程没补齐的范围重生成留痕（`model_scope_regen`）装进本进程登记表
  （只装载、不续跑；失败只告警，读透形态跳过）→ 初始化 manager → 装载空间树并预建常驻房间参照模型。
  最后一步可能按库内记录触发房间边重算（**写库、可能耗时较长**），不是只读动作。
- refno 输出统一为业务键 `a_b`，输入兼容 `a/b`、`a_b`、`pe:a_b`、`=a/b`。
  在 SurrealQL 中用 `type::record` 绑定字符串键，避免 4.0.2 将数字中的下划线解释为分隔符。
  例如 `db.query("SELECT * FROM type::record('pe', $key);", {"key": refno})`。

## 快速上手

```python
from pathlib import Path
import aios_db

repo = Path(r"d:/work/plant-code/old/gen-model")
aios_db.set_config(str(repo / "DbOption"))     # ① 永远第一句

# ── 解析层：不连库 ────────────────────────────────────────────────
f = r"D:/AVEVA/Projects/E3D3.1/AvevaMarineSample/ams000/ams7997_0001"
aios_db.parse.header(f)                        # 6 键：{db_type, dbnum, latest_sesno,
                                               #   latest_ses_time, latest_ses_pageno, file_size}
aios_db.parse.sessions(f)                      # 会话页列表（含 sesno/pgno/end_pgno/index_root_pageno/
                                               #   claim_pageno(恒None)/user/comments/date）
aios_db.parse.net_window(f, 100, 102, detail=True)        # 唯一的窗口口径：语义净窗口（两端
                                               # 属性 diff，过滤原样重写；生产预览/
                                               # 执行同实现，e3d-io 底座）
aios_db.parse.element(f, "24381_100677")       # 单元素持久属性（e3d-io 直读，同收集器读法）
aios_db.parse.element(f, "24381_100677", sesno=97)        # 钉在会话 97 的历史版本
# old-pdms-io 底座的 collect_changes / net_changes / attmap / subtree / generate_* /
# noun_dict 2026-09-04 已随 old-pdms-io 一起删除。窗口对不对，判据是 E3D TTY 录下的会话
# （scripts/e3d/Test-TtyNetWindow.ps1、tests/fixtures/issues/issue-019-*），不是第二套解析器；
# 子树 / 合并视图走 web-service 的 direct 读 API（API 面见
# docs/plans/2026-08-30-core-dll-api-alignment.md；pdms-io-v2 版旧蓝图已清理，见 git 历史）。

# ── 连接层：只读（服务可以在跑）────────────────────────────────────
aios_db.connect(cwd=str(repo))                 # cwd=仓库根（resource/surreal 按 CWD 找）
aios_db.db.query("SELECT count() FROM pe WHERE dbnum=7997 GROUP ALL;")
aios_db.db.by_name("/-RX-CUP-001FA")           # → ["24381_100677"]
aios_db.db.watermark(7997)
aios_db.db.preview_manual_update()
aios_db.model.node_status("24381/100677")      # 节点模型状态与生成预检（同 /api/v1/node/model-status）
aios_db.model.records("24381/100677")          # 分页模型记录（同 POST /api/v1/model/records；批量上限 64 根）
aios_db.model.dbnum_roots(7997)                # 整库生成根诊断快照（同 GET /dbnums/7997/model/roots）
aios_db.model.export_obj("24381_100677", "out_obj")  # 导 OBJ 目视（连接层即可）
glb_bytes = aios_db.model.export_glb("1")      # .mesh -> GLB 二进制（可选 out_path / lod=0|1）
snap = aios_db.model.gen_history(8000, "24384/23257", sesno=573)
aios_db.model.query_history(snap["snapshot_key"], "attributes", {"refno": "24384/23262"})

# ── 执行层：mutating（先停服务）──────────────────────────────────
aios_db.full_init(cwd=str(repo))               # 拿单实例锁 + 写者锁 + run_cli 前置段（含常驻房间模型与空间树，可能重算房间边、写库）
aios_db.incr.apply_file(f)                     # 增量窗口（默认水位+1..=最新）
aios_db.incr.execute_manual(dbnums=[7997])     # 扫描 + 入队 + 排空（同 POST /update/execute，先核目录版本与生成器身份；reconcile=False 只动名单里的库）
aios_db.model.ensure("24381_100677", force=True)   # 单个 refno 生成（向后兼容入口，等价 generate([refno])["results"][0]）
aios_db.model.generate(["24381/100677"], force=True)  # 范围生成（同 POST /model/generate，支持容器/分组，多根按根去重；单个范围失败记进 failed_scopes）
aios_db.model.ensure_dbnum(7997, force=False)  # memory-routed 整库生成；database-routed 需 force=True 重建（排空共享队列，不受 timeout_secs 约束）
aios_db.model.backfill_lod1([7997])            # 补全 LOD1 粗网格（写 meshes_dir()/lod1-v1/，不检查 AIOS_MESH_LOD1 开关）
aios_db.model.wait_durable(7997)               # 等待模型行落盘（非持久介质下补刷 persist_dbnum）
aios_db.sync.baseline(7999)                    # 从未解析过的库补全量基线（with_model=True 同步双 lane 生模型）
# sync.baseline 返回 {dbnum, planned_roots, elements, ..., units_succeeded, model}：
# planned_roots 为向后兼容保留键名，值恒等于 elements（该 dbnum 的 pe 行数含 WORL，并非生成根数）；
# model 为 TaskModelOutcome 摘要（all_roots_ok/dead_roots/catalogue_sessions/room_generation 等）或 None。
# 文件被还原（F6 回退）不再需要手动动作（ADR-021）：扫描/手动入队会自动排一条
# 整库重建批次，worker 复核后清空该库并按首次导入重新解析（sync.realign 已移除）。

# 收工：模型 / 房间 / 空间树都在 dbnum 任务内就地算完落库（ADR-072），没有
# 「drain 队列 → 收尾三件套」这一步；只剩把内存空间树写盘。
aios_db.spatial.persist()                      # 树脏了就落盘（force=True 无条件写）

# 观察面（连接层即可，服务在跑也能用）：
aios_db.incr.resolve_window(f)                 # 预览下一增量窗口（不执行）
aios_db.incr.queue_status()                    # 本进程队列 {paused, epoch_id, blocked_by_phase, blockers, shadowed, rows}；row.intent=apply_window|reinitialize
aios_db.incr.release_source_handles()          # 丢掉缓存的源文件句柄 {tree, attr, read_view, model_input, total}
aios_db.spatial.tree_status()                  # 空间树 16 键指纹 {state, ready, entries, drift, startup_verdict, …}
aios_db.room.code("24381_100677")              # 房间编码（无归属 None）
aios_db.room.names("24381_100677")             # 穿越的房间号列表
```

在跑服务的任务/队列/进度要用 HTTP 客户端问（`aios_client.py`，零依赖）：

```python
from aios_client import AiosClient
c = AiosClient()                  # http://127.0.0.1:8022（其他部署传 base，如 AiosClient("http://127.0.0.1:9099")）
c.health(); c.dbnums(); c.queue()
c.model_delete_subtree("24381/100677")  # DELETE 精确子树；自动带同值 confirm
for ev in c.watch_tasks():        # WebSocket 任务事件（需 pip install websocket-client）
    print(ev)
```

`health()["initialization"]` 暴露当前 `meta/catalogue/design`、epoch、blockers、
`data_ready` 与 `model_ready`；`queue()` 行增加 `phase`、`epoch_id`、
`blocked_by_phase`，顶层增加 `shadowed`。初始化未就绪时需要实际生成的模型请求
报 `initialization_not_ready`，错误文本同时带当前 phase、epoch 和 blockers，且不创建 pending。

分工口径：**服务在跑 → `aios_client` 观察；服务停了 → `aios_db` 深入。**

## 脚本目录

| 脚本 | 用途 |
|---|---|
| `scripts/smoke_m1..m5.py` | **历史验收记录，不可复跑**——钉在 8009 正式库 + `D:/AVEVA/...` 真实工程上，那个数据目录已退役不修。等价物见各脚本头注（已被 `pytest` 两档覆盖）。2026-09-04 起窗口一律 `parse.net_window`，`parse.element` 为 e3d-io 底座；`demo_noun_caps.py`（`parse.noun_dict`，old-parse-pdms-db 字典）与 `testbed/net_changes_probe.py`（old-pdms-io 两口径对拍）已随 old-pdms-io 删除 |
| `scripts/demo_element_diff.py` | 示范：单元素「文件 vs 库」一致性 + 净窗口内的变化 |
| `scripts/demo_export_obj.py` | 示范：按名字定位构件并导出 OBJ 目视 |
| `scripts/baseline_with_cata.py` | 基线一个 DESI 库；CATA 默认按需读取，`--eager` 才整库预热 |
| `testbed/run_full_loop.py` | 沙箱全链路：解析 → 基线 → 生成 → 导出 → 空间树落盘（见 `testbed/README.md`） |

## 测试（`tests/`，两条轨）

| 轨 | 选择器 | 需要什么 | 盯什么 |
|---|---|---|---|
| 离线档 | `-m offline` | 只要装好的扩展 | 解析层（仓内 issue-019 会话快照）、三层硬守护、`.pyi` 与运行时一致性、HTTP 客户端路由 |
| 在线档 | `-m "not offline"` | 官方 4.0.2 + 工程用例所需的 testbed 项目副本 | 净窗口 A/B（`test_net_window_ab.py`）、回退重初始化（`test_rollback_reinit.py`）、RVM 真件（`test_rvm_ams1112.py`）等要真库的用例 |

```powershell
cd python
uv pip install pytest --python .venv     # 首次
.venv\Scripts\python.exe -m pytest -m offline -q        # 秒级，CI 跑的就是这档
.venv\Scripts\python.exe -m pytest -q                   # 两档全跑（要 surreal.exe）
```

离线档不连 SurrealDB、不碰 E3D 装机、不扫项目目录，数据全来自
`tests/fixtures/issues/issue-019-*` 的 db8000 快照——所以它进得了 CI
（`.github/workflows/windows-tests.yml` 的 `python-bindings` job：`maturin build`
→ 装 wheel → smoke-import → 跑这一档 → 传 wheel artifact）。

在线档通过 `AIOS_SURREAL_EXE` 指定官方 4.0.2，可执行文件默认取仓库的 `bin/surreal.exe`。
conftest 在临时目录自起独立 SurrealKV 实例，动态生成本地端口和凭据，用完即清理。
在 `python/` 下运行 `python -m pytest -q tests/test_surreal4_binding.py` 可单独验证绑定，
只使用合成数据，无需项目副本。

合成房间夹具（`aios_db.fixture.*` ↔ `room_fixture.rs`）
与房间对拍档（`test_room_incremental.py` / `test_connection_layer.py`）已随房间独立
流程整体删除（ADR-073 D1，S1）——房间归属随生成根在任务内算，绑定侧没有可单独
造夹具、单独重算的入口了。

DbOption 是进程级 OnceCell，一个进程只能有一份配置。选中 `binding` 工程用例时，
conftest 用 `DbOption-roomtest` 生成临时配置。其余用例默认使用 `DbOption-ci`。
合成数据测试另启子进程，独立加载配置。

专为测试补的导出（生产脚本一般用不到）：

- `model.delete_subtree(refnos, chunk_size=100, purge_meshes=False)`——对齐 HTTP `DELETE /api/v1/model/subtree` 与 `AiosDBManager::clear_model_scope`。入口过 `require_model_generation()` 初始化门，**有意比 HTTP 严**（HTTP 该接口入口不查）；`refnos` 不能为空（与 `generate` 一致）。两段式：先对全部 refno 做 `GPWL`/`GPSET` 分组拒绝、经 `DirectTreeService` 解生成根、按 `model_read_route` 定路由并查同库整库任务冲突，全部通过才开始删（任何一个被拒都一个不删）；取树 / 解根失败（树不可用、元素不存在、OWNER 环、IO 失败）直接报错，与 HTTP 同口径，不回退空根集。删除段逐个清理并撤掉被覆盖的 `model_scope_regen` 留痕（`full_init` 已把库里旧留痕装进登记表，服务进程留下的也撤得掉）；中途失败时异常信息列出此前已删除的 refno。`chunk_size` 仅校验 `> 0` 作兼容保留；`purge_meshes=True` 一并清理孤儿 `.mesh` 与 `inst_geo` 行，回执另有 `mesh_files_failed_detail`（`[{mesh_id, reason}]`），删失败的网格逐条打印告警；
- `model.delete_dbnum(dbnum, purge_meshes=False)`——对齐 HTTP `DELETE /api/v1/dbnums/{dbnum}/model` 与 `fast_delete::wipe_dbnum_model_face`，整库清理指定 dbnum 的模型面。同样有意比 HTTP 多过一道初始化门。回执 `database`：`model_face`（库是权威面，清了库上模型面）/ `residue`（基线未落，清了库里残留模型行）/ `untouched`（库上一行没动，只作废进程内投影；已落盘旧行不擦，`dbnum_roots` 的 `durable_ready_total` 可能仍非零，与 HTTP 一致）。生成占用冲突的报错以 `model_face_generation_busy:` 开头，可据此重试。`purge_meshes=True` 时同样带 `mesh_files_failed_detail` 并逐条告警；
- `model.update_aabbs(..., durable=True)`——生产直写事务路径（指针 + epoch 同事务；房间归属随该库任务的房间段整库算，ADR-072 D4 / D5）；
- `spatial.tree_status()`——空间树 16 键状态快照（`/health` `spatial_tree` 同源，含 `state` / `ready` / `entries` / `drift` / `snapshot_watermarks` / `db_watermarks` 等）；
- `spatial.tree_dump()`——内存树逐条导出（refno/noun/mins/maxs），值级校验
  「树 == 已提交指针」用（`testbed/spatial_tree_8000.py` 的每窗断言就是它）。

工程用例的连接参数由 conftest 在临时配置中覆盖。
`full_init` 拿的是 testbed 项目副本的锁，测试期间别并行跑
`testbed/run_full_loop.py`。

## 已知代价与坑

- 长任务（整库生成等）期间 Ctrl+C 不能立刻中断 Rust 侧，只能等当前调用返回。
- `model.ensure` 与 `model.generate([refno])` 走同一条路（e3d-io 骨架解根 + `model_read_route`）：
  容器节点会生成整片范围，`force=True` 先删整片范围（含网格）再生成。
- `model.generate` 传多个 refno 时，单个范围报错不中止其余范围，要看 `failed_scope_count` / `failed_scopes`；
  `force=True` 下失败的范围可能已被先删掉，`retryable` 为真的用 `force=False` 重发补齐。
- `model.ensure_dbnum` 的 database 路由（`force=True, wait=True`）在当前线程排空整个共享队列，
  `timeout_secs` 不约束它；队列里有运行中的任务或别的 dbnum 的排队任务时直接报错，先
  `incr.queue_status()` 查看、`incr.execute_manual()` 消化。
- `model.gen` / `model.gen_dbnum` / `model.apply_window` 已退役，三者都绕过生产生成路径：`gen` 只写进程内
  模型投影、不看 `model_read_route`；`gen_dbnum` 绕过调度器、不盖 `model_sesno` 水位；`apply_window` 是生产
  已不调用的整窗旧形态（ADR-080 改为单元级发布）。范围生成改用 `model.generate`，整库改用
  `model.ensure_dbnum`（database 路由要 `force=True`），增量窗口改用 `incr.apply_file` / `incr.execute_manual`
  （模型在 dbnum 任务内就地生成）。
- `incr.execute_manual` 对齐 `POST /api/v1/update/execute`：摄入形态扫描入队后在排空前同步跑目录版本核对与生成器
  身份核对（回执 `catalogue_reconcile` / `generator_reconcile`），它们排出的模型重算随同一次排空做完。两项核对的
  范围是整个 MDB、不受 `dbnums` 限制：生成器指纹变了（换过 vendor 几何库）的库在
  `model_rebuild_on_generator_change` 开着时会被整库重排并当场重算，只想动名单里的库传 `reconcile=False`。
  读透形态与 HTTP 同形：不扫描、不排数据批次、不推 `applied_sesno`，只做模型覆盖复核（回执 `coverage`）并
  刷新已打开的属性缓存（`attribute_cache`，没打开过为 `None`）。还差 HTTP 的一步：对
  `receipt.model_retry_released` 里那些库立即重排模型补算（`manual_update::requeue_released_model_catch_up`
  在 src 里是 crate 内可见），绑定只在 `receipt.warnings` 里点名；要马上补算请对在跑服务调
  `POST /api/v1/update/execute`，或用 `model.ensure_dbnum` 整库重建。绑定不起批次 worker，执行里的
  `arm_auto_work` 只让进程状态与服务一致，不放行挂起（`held`）的队列行。
- 零售组合（`apply_file` / `model.generate`）收工前只需 `spatial.persist()` 把内存树写盘；
  `incr.drain_data` / `incr.drain_side_effects` / `room.drain|enqueue` / `spatial.status|reconcile`
  与 `db.pending_model_units|window_blocks|root_attempts` 随第二条异步账退役（ADR-072 D5）。
- `db.query` 按语句返回 JSON。业务记录 ID 输出为 `pe:a_b` 等可读形式，普通字符串保持原值。
- `parse.element` 读的是文件里真存了的持久属性（e3d-io 直读，不补模板默认值）；`sesno` 字段是这次读取钉住的会话，`name` 以文件内记录为准，可能为空。
- `scripts/Start-Surreal8009.ps1` 仅启动官方 SurrealDB 4.0.2，请使用独立的 SurrealKV 数据目录。
