//! 模型域：影响判定、窗口选根、级联、二级分组与交付只读口（自 `runtime_exec` 迁出，plan 2026-12-07 dissolve-data-interface Wave 3）。

/// CATA 依赖闭包按需入库：每一批 DESI 写回都把它依赖的目录元素一起写进库（plan 2026-09-06 §3 D5–D7）。
pub mod cata_dependency;
/// 模型增量类型限定（`model_incremental_types`）：只圈模型消费，数据增量不受影响。
pub mod model_type_scope;
pub mod model_impact;
pub mod datacenter_read_set;
/// 每库模型取数源的唯一判据：rocksdb 还是进程内投影（plan 2026-09-06 §8 R1，共识 d-29）。
pub mod model_read_route;
/// 交付删除记录（`datacenter_delete`）的只读读者：`GET /api/v1/datacenter/deletes{,/tree}` 的数据面
/// （spec §4.14 / §4.14.1）。
pub mod datacenter_delete_reader;
pub mod name_keyed_ledger;
/// 模型覆盖的只读取数（模型门 / 目录落款核对与反向级联排工；原 `model_update_pending`，
/// ADR-071 S7 搬出）。`gen_root` 表退役后（ADR-079）它只读水位行与进程内账本。
pub mod model_coverage;
/// 进程内的生成根账本（ADR-079）：逐根成败只活在内存，库里模型面唯一的持久事实是
/// `dbnum_watermark.model_sesno`；进程终止账本消失，重启由两枚水位与写入标记决定欠什么。
pub mod model_root_ledger;
pub mod generation_flight;
pub mod generation_root;
pub mod group_exec;
/// GPWL / GPSET 分组的二级成员解析（GPITEM.GPREF → 设计元素），只供解析视图用，存储视图口径不变。
pub mod group_membership;
pub mod group_write;
/// 分组写侧的任务体：校验 → 拆阶段 → 执行，交回可序列化的报告（`POST /api/v1/group/write` 的活儿）。
pub mod group_write_task;
pub mod model_update_plan;
/// 稳态增量窗口 S→T 的模型面选根：`roots_S ∪ roots_T` 与 `touches_roots`（ADR-056 P2-1 / D9 / N7）。
pub mod window_root_plan;
/// 刚体前移（ADR-066）的纯函数层：只动 `POS / ORI` 的锚点名下、已安定的根不整根重算，投影记录
pub mod rigid_motion;
/// 房间触发的纯判据（窗口规划器用）。
pub mod room_trigger;
/// 结构连接正向级联（core `ADSTCH` 同形，联动对齐计划 C2）：窗口里的 `SJOI` / `FIXING` / `SCTN` …
/// 正向读 `CREF` / `JOIS` / `JOIE` / `CFRA`、核对回指，把对端的生成根并进 `touched`。开关默认关。
pub mod structural_connection;
/// 电缆端点 / 路由反向级联（core 规则 F `ELCXRF` / E `CLIST` 同形，联动对齐计划 C8）：窗口里的
pub mod cable_endpoint;
/// 跨库交接（GitHub #34 前置 2 / #35）：级联命中、却落在别的设计库里的元素，窗口落地之后在那个库的文件最新会话上
pub mod cross_db_handoff;
/// 反向引用查询（「联动查询」）：目录件变了 → 谁引用它 → 上卷到生成根。照 core
pub mod reverse_reference;
/// 交付单元开工前 / 收尾后的房间归属快照（单元回执的 `rooms_before` / `rooms_after`，计划 2026-10-24 W1）。
pub mod unit_room_snapshot;
/// 一批的元素级变化清单（`GET /tasks/{id}/changes`，计划 2026-10-24 W3）。
pub mod task_change_list;
/// 交付单元开工前 / 收尾后的几何快照（单元回执的 `geometry_before` / `geometry_after` / `geometry_diff`，计划 2026-10-24 W4）。
pub mod unit_geometry_snapshot;
pub mod cata_closure;
pub(crate) mod cata_closure_cache;
pub(crate) mod on_demand_db;
pub mod direct_tree;
pub mod model_concurrency;
