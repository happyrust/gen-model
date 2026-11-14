from typing import Any

def apply_file(
    path: str, start: int | None = None, end: int | None = None
) -> dict[str, Any]:
    """对单个库文件执行一个增量窗口（默认 = 水位+1..=文件最新）。"""

def execute_manual(
    project: str | None = None,
    mdb: str | None = None,
    dbnums: list[int] | None = None,
) -> dict[str, Any]:
    """扫描 + 入队 + 当场消费到空（等价一次手动更新执行）。"""

def resolve_window(path: str, skip_cata: bool = False) -> dict[str, Any]:
    """只读预览下一增量窗口（不执行、不动水位；连接层即可用）。"""

def queue_pause() -> bool:
    """暂停队列出队（持久化）。"""

def queue_resume() -> bool:
    """解除队列的持久化暂停。"""

def queue_status() -> dict[str, Any]:
    """队列状态快照（连接层只读）：{paused, epoch_id, blocked_by_phase, shadowed, rows}；row 含 phase/epoch_id/intent。"""

def release_source_handles() -> dict[str, int]:
    """释放进程内读缓存与模型生成输入持有的源文件句柄（连接层即可用，不拿锁）。

    依次清 DirectTree、ElementAttribute、MdbRead 与模型 DbSet 缓存，返回
    `{tree, attr, read_view, model_input, total}`。Windows 上替换仍被打开的库文件前调用，
    避免 PermissionError [WinError 5]。
    """
