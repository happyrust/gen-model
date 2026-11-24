from typing import Any

def apply_file(
    path: str, start: int | None = None, end: int | None = None
) -> dict[str, Any]:
    """对单个库文件执行一个增量窗口（默认 = 水位+1..=文件最新）。"""

def execute_manual(
    project: str | None = None,
    mdb: str | None = None,
    dbnums: list[int] | None = None,
    reconcile: bool = True,
) -> dict[str, Any]:
    """扫描 + 入队 + 当场消费到空（等价一次 POST /api/v1/update/execute）。

    返回 `{receipt, drained, catalogue_reconcile, generator_reconcile}`。`reconcile=True` 在排空前同步跑
    目录版本核对与生成器身份核对（范围是整个 MDB，不受 `dbnums` 限制），`False` 时两项为 None。
    读透形态不扫描、不排数据批次，只做模型覆盖复核并刷新已打开的属性缓存，返回
    `{receipt, drained, coverage, attribute_cache}`。`receipt.model_retry_released` 里的库 HTTP 会立即重排
    模型补算，绑定不做，只在 `receipt.warnings` 里点名。
    """

def resolve_window(path: str, skip_cata: bool = False) -> dict[str, Any]:
    """只读预览下一增量窗口（不执行、不动水位；连接层即可用）。"""

def queue_pause() -> bool:
    """暂停队列出队（持久化）。"""

def queue_resume() -> bool:
    """解除队列的持久化暂停。"""

def queue_status() -> dict[str, Any]:
    """队列状态快照（连接层只读）：{paused, epoch_id, blocked_by_phase, blockers, shadowed, rows}；row 含 phase/epoch_id/intent；
    blockers 是挡住当前相的结构化阻断（与 GET /api/v1/queue 同源）。"""

def release_source_handles() -> dict[str, int]:
    """释放进程内读缓存与模型生成输入持有的源文件句柄（连接层即可用，不拿锁）。

    依次清 DirectTree、ElementAttribute、MdbRead 与模型 DbSet 缓存，返回
    `{tree, attr, read_view, model_input, total}`。Windows 上替换仍被打开的库文件前调用，
    避免 PermissionError [WinError 5]。
    """
