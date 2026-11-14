from . import db as db
from . import incr as incr
from . import model as model
from . import parse as parse
from . import room as room
from . import spatial as spatial
from . import sync as sync

def set_config(path: str) -> None:
    """指定 DbOption 配置文件路径（须先于一切触碰配置的调用）。"""

def connect(config: str | None = None, cwd: str | None = None) -> None:
    """连接层初始化：连 SUL_DB，不拿单实例锁；可与在跑服务共存。"""

def full_init(
    config: str | None = None, cwd: str | None = None, force: bool = False
) -> None:
    """执行层初始化：拿单实例锁 + 机器级写者锁 + run_cli 前置段；须先停服务。

    前置段与 run_cli 同序：函数自检与增量状态表检查、inst_relate 索引回填、恢复队列暂停标志、
    把库里上一进程未补齐的范围重生成留痕装进本进程登记表（只装载、不续跑；失败只告警）、
    初始化 manager，最后装载空间树并预建常驻房间参照模型。后一步可能按库内记录触发房间边重算
    （写库、可能耗时较长）。

    单实例锁（.gen-model.instance.lock）按运行目录（CWD）隔离；store_mode = "mem"
    不拿单实例锁也不拿写者锁（进程内 kv-mem 互不共享）。非 mem 模式下还会拿按
    SurrealDB (endpoint, namespace, database) 隔离的机器级写者锁，并探本机
    http_api_addr / 8022 / 9099 的 /api/v1/health 防跨部署互踩：project 相同且
    sul_db.endpoint + namespace 都对上才判冲突；老版本服务端不报端点时按最坏情况拦。
    force=True 仅跳过 /health 探测，不跳过进程锁与写者锁。
    """
