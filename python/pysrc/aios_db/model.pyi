from typing import Any

def ensure(refno: str, force: bool = False) -> dict[str, Any]:
    """按需生成单个构件的模型（向后兼容入口；幂等，force 才重生成）。

    等价 generate([refno], force)["results"][0]，与 HTTP /model/ensure（/model/generate 的别名）同一条路：
    e3d-io 骨架解根、按 model_read_route 分派；容器节点与分组按整片范围生成，force=True 先删后生成。
    失败时抛 RuntimeError。"""

def generate(refnos: list[str], force: bool = False) -> dict[str, Any]:
    """范围按需生成模型（与 HTTP POST /api/v1/model/generate 同源；支持容器节点及分组，force=True 先删后生成）。

    传入多个 refno 时，顶层计数、generation_roots 与 failed_roots 按生成根去重聚合。
    某个 refno 的范围报错不中止其余范围：requested_refnos 按请求顺序列出全部 refno，
    results 与顶层计数只含跑完的范围，失败的记进 failed_scopes
    （[{requested_refno, error, retryable}]，个数见 failed_scope_count）。force=True 时失败的范围
    可能已被先删掉，retryable 为 True 的按 failed_scopes 以 force=False 重发即可补齐。
    全部失败才抛 RuntimeError（只传一个 refno 时抛的就是它自己的错误）。"""

def gen(refnos: list[str]) -> None:
    """对指定 refno 集重建深层网格数据。"""

def gen_dbnum(dbnum: int, timeout_secs: int = 600) -> None:
    """整库模型生成并等待模型行落盘（持久介质等待 write-behind，非持久介质补刷 persist_dbnum）。"""

def ensure_dbnum(
    dbnum: int,
    force: bool = False,
    wait: bool = True,
    timeout_secs: int = 600,
) -> dict[str, Any]:
    """按 model_read_route 触发整库即时生成（memory 路由）或持久全库重建（database 路由 + force=True）。

    返回统一包含 {task_id, dbnum, expected_roots, state, route, model_source,
    model_source_reason, durable}（state 恒为 TaskState；database 分支另附 admission_state）。
    timeout_secs 只约束 memory 路由的等待。database + wait=True 在当前线程排空共享队列直到重建任务
    结束，耗时随整库规模、不受 timeout_secs 约束；队列里有运行中的任务或别的 dbnum 的排队任务时直接报错
    （先 incr.queue_status() 查看、incr.execute_manual() 消化），同库已排队的数据窗口会并进这次重建
    （admission_state="merged"）；若 data_incremental=false 导致队列未被消费也将直接报错。"""

def dbnum_roots(
    dbnum: int,
    task_id: str | None = None,
    only_ready: bool = False,
) -> dict[str, Any]:
    """查询整库生成根清单与就绪状态（与 GET /api/v1/dbnums/{dbnum}/model/roots 同源，连接层只读）。"""

def apply_window(
    dbnum: int,
    base_sesno: int,
    target_sesno: int,
    wait_durable: bool = False,
    timeout_secs: int = 300,
) -> dict[str, Any]:
    """增量窗口模型生成（E3dModelService::apply_window）。"""

def backfill_lod1(dbnums: list[int]) -> dict[str, Any]:
    """补全指定 dbnum 列表的显示用粗网格（写 meshes_dir()/lod1-v1/，不写库）。

    注意：本调试入口直接执行粗网格生成与补全，不检查 AIOS_MESH_LOD1 开关。"""

def wait_durable(dbnum: int, timeout_secs: float = 300.0) -> dict[str, Any]:
    """等待指定 dbnum 的待落盘模型行真正写入持久库（非持久介质下补刷一次 persist_dbnum）。"""

def node_status(refno: str) -> dict[str, Any]:
    """查询任意节点的模型状态与生成预检（与 GET /api/v1/node/model-status 同源，连接层只读）。"""

def records(
    refno: str | list[str],
    cursor: int = 0,
    limit: int = 1000,
) -> dict[str, Any]:
    """按生成根分页查询模型实例与隐式管身记录（与 POST /api/v1/model/records 同源，连接层只读）。

    批量传 list[str] 时上限为 64 个根（与 MAX_MODEL_RECORDS_ROOTS=64 对齐），返回含 snapshot_epoch 与 session_vector。"""

def gen_history(
    dbnum: int,
    refno: str,
    *,
    sesno: int | None = None,
    time: str | None = None,
) -> dict[str, Any]:
    """按精确 sesno 或 RFC3339 时间实时重建到进程内历史快照库（连接层只读）。"""

def query_history(
    snapshot_key: str,
    tool: str,
    arguments: dict[str, Any] | None = None,
) -> Any:
    """查询历史快照（连接层只读）；tool 支持 snapshot/instances/tubes/geometry/attributes（attributes 须传 arguments={'refno': 'a/b'}）。"""

def drop_history(snapshot_key: str) -> None:
    """删除 kv-mem 快照；共享 meshes 文件保持不变（连接层只读）。"""

def update_aabbs(
    refnos: list[str], replace: bool = False, durable: bool = False
) -> list[dict[str, Any]]:
    """刷新 inst_relate aabb，返回真变化的元素列表 [{refno, noun}, ...]。

    durable=True 走定向增量入口：直写时 AABB 指针与 spatial epoch 同事务
    （房间归属随该库任务的房间段整库算，不再逐目标排待办行，ADR-072 D4 / D5）。
    """

def delete_subtree(
    refnos: list[str], chunk_size: int = 100, purge_meshes: bool = False
) -> dict[str, Any]:
    """删除元素含 pe 子树的全部模型数据（对齐 HTTP DELETE /api/v1/model/subtree 与 clear_model_scope）。

    需已 full_init，且入口过 model_generation 初始化门——这是有意比 HTTP 严（HTTP 该接口入口不查
    这道门）。refnos 不能为空（与 generate 一致）。

    两段式：先对全部 refno 解析、按服务端同口径拒绝 GPWL/GPSET 分组（提示对成员或主链节点清理）、
    经 DirectTreeService 解出生成根（兼容普通节点、容器节点）、按 model_read_route 定路由并检查同库
    整库模型任务冲突；全部通过才开始删，任何一个被拒则一个都不删。取树或解根失败（树不可用、元素
    不存在、OWNER 环、IO 失败）直接报错，与 HTTP 同口径，不回退空根集；子树里本来没有生成根时照常
    按请求节点清理。删除段逐个走 memory-only 或 durable 清理路径，每个清理后撤掉被覆盖的
    model_scope_regen 留痕；删除段中途失败时异常信息列出此前已删除的 refno（失败的那个可能已部分清理）。

    留痕撤销范围：full_init 会把库里上一进程留下的留痕装进本进程登记表（不续跑），因此服务进程留下、
    被本次清理覆盖的留痕也会一并撤掉；正在本进程内运行的那一轮重生成不动，由它自己收口。

    chunk_size 仅校验 > 0 作兼容保留；purge_meshes=True 时一并清理范围内引用的孤儿 .mesh 与
    inst_geo 行（保留共享单位几何与别处仍在引用的行/文件），删失败的网格逐条打印告警。
    返回 {requested_refnos, scope, status, purge_meshes, results, dbnum?, model_source?,
    model_source_reason?, ...}；purge_meshes=True 时顶层与 results 每项另有 mesh_files_removed、
    mesh_files_absent、mesh_files_failed（计数）、mesh_files_failed_detail（[{mesh_id, reason}]，
    删失败网格的键与原因）、inst_geo_removed、shared_unit_skipped、in_use_kept、lod1_removed。"""

def delete_dbnum(
    dbnum: int, purge_meshes: bool = False
) -> dict[str, Any]:
    """整库清理指定 dbnum 的模型面（对齐 HTTP DELETE /api/v1/dbnums/{dbnum}/model 与 wipe_dbnum_model_face）。

    需已 full_init 且通过 model_generation 门（有意比 HTTP 严：HTTP 该接口入口不查这道门）；校验
    watch_scope 准入及同库无在飞批次/整库重建/ensure 任务。
    purge_meshes=True 时先在生成锁内收键、删库面产物后再清理该库引用的孤儿 .mesh 与 inst_geo 行。
    生成锁 / 任务 / 写后台批次占着这个库时一行不删、抛 RuntimeError，信息以
    "model_face_generation_busy:" 开头，属可重试冲突，调用方可据此前缀区分后稍后重试。

    返回 {dbnum, scope, status, database, ref0s, range_statements, elapsed_ms, model_source_after,
    purge_meshes, ...}。database 说明库上那一侧做了什么（与 HTTP 同口径）：
    - "model_face"：database 路由，库是权威面，按本库 pe 圈到的 Ref0 清了库上模型面；
    - "residue"：基线还没落的库（读路由是内存），清了库里残留的模型行（按需生成经写后台落的、
      初始化中途留下的）；
    - "untouched"：库上一行没动（读透，或内存路由的其余几档），只作废了进程内投影；此时 ref0s 为空、
      range_statements 为 0，已落盘的旧行不擦，因此随后 dbnum_roots(dbnum)（不带 task_id）返回的
      durable_ready_total 可能仍非零——与 HTTP 行为一致，不是清理失败。
    purge_meshes=True 时另有 mesh_files_removed、mesh_files_absent、mesh_files_failed（计数）、
    mesh_files_failed_detail（[{mesh_id, reason}]）、inst_geo_removed、shared_unit_skipped、
    in_use_kept、lod1_removed，删失败的网格逐条打印告警。"""

def export_obj(refno: str, dir: str) -> dict[str, Any]:
    """把元素（含子树）的已生成网格导出为世界坐标 OBJ（连接层即可用）。"""

def export_glb(
    geo_hash: str, out_path: str | None = None, lod: int = 0
) -> bytes:
    """把内容寻址 .mesh（L0 或 lod=1 粗网格）转为 GLB（glTF 2.0 二进制）字节串（连接层即可用）。"""
