/// 持久库里一根的投影按需装回内存（刚体前移 / 单元增量的冷根）。不把整片作用域装进内存。
pub(crate) mod durable_root_hydrate;
pub mod e3d_mesh_store;
pub mod e3d_model_service;
/// 生成器身份（GitHub #73）：逐根回执的 `generator_fingerprint` 与水位行库级落款 `model_generator` 共用的那一串。
pub mod generator_identity;
/// 只给历史用的生成输入缓存：键 `(dbnum, sesno, identity)`，不挤掉当前模型那份输入。
pub mod historical_input;
/// `model_line` 分表：3D 线框按 `(root, kind, line_id)` 聚合落库的独立持久层（绝不进入 `inst_relate` / `tubi_relate`）。
pub mod line_rows;
/// 显示用粗精度网格（`lod1-v1/`，ADR-096）：按 L0 键命名的显示增强副本，标准图元按键预生成。
pub mod mesh_lod1;
pub(crate) mod model_artifact;
pub mod model_db_adapter;
pub mod room_edge_recompute;
/// 算完就释放：生成闲下来之后放掉生成输入缓存、让分配器退页（方案 2026-12-01 的 D2 / D3）。
pub mod model_idle_release;
/// 初始化直写的模型侧渲染（ADR-077 D4 / D5）：切片 → 逐根 SQL（Initial + 房间边 + UPSERT 回执）→ 按 8 MiB 装笔。
pub(crate) mod model_initial_persist;
pub mod model_memory_store;
pub mod model_types;
pub mod model_read_pool;
pub mod model_record_reader;
/// 冷读翻页的回归与基准夹具：造行数过页的根，把整根与按窗口两种翻法对着不分页的读法逐条比。
#[cfg(test)]
mod model_record_reader_bench;
pub mod model_write_behind;
/// `pe_ptset` 分表：管件目录 P 点随根发布的行形状与渲染（ptset 分表计划 W2）。
pub(crate) mod ptset_rows;
/// 按 `(dbnum, file, session)` 缓存全库交付单元根集（内存环形 + 盘上文件）。
pub(crate) mod root_set_cache;
/// 生成源：目录/MDB 文件发现、索引扫描与输入缓存（无状态生成服务之下）。
pub mod source_inputs;





pub mod shared;

pub mod aabb_refresh;


pub mod room_predicate;

pub mod room_model;

pub mod room_topology;

pub mod room_load;

pub mod room_resident;

pub mod room_anchor_sync;

pub mod room_reinit;
pub mod room_read_through;
/// 面板自身的变化 → 本库整库房间归属重算（`RoomOnly`，d-819 / ADR-073 D13）：变更集里的房间定义族
/// 与开工前对齐换代两条触发，任务在本批根刷盘之后、收尾之前用现有几何重写两张边。
pub mod room_recompute;
/// 反向传播（ADR-073 D13 反查）：面板变了 → 拿新盒查全局树 / 管身（谁进来）+ 库上名下的成员边（谁离开）→ 折成本库受影响的根，整库重算降为兜底。
pub mod room_reverse;

pub mod pbs_rebuild;

pub mod cal_model;

pub mod pdms_inst;




pub mod utils;

pub mod aabb_tree;

pub mod spatial_state;

pub mod spatial_branches;
pub mod spatial_query;
/// 每根 BRAN 的直管段并集盒（`nearby/branches` 补没加载过的邻管）。
pub mod spatial_tube_index;

pub mod spatial_discipline;

pub mod spatial_rooms;
/// `spatial/rooms?member_counts=1`：每间在册房间的归属构件数（Spec 038）。
pub mod spatial_room_counts;
/// 房间层级树 `tubes=1` 的直段来源（方案 B）：按 BRAN 单元从投影 / `tubi_relate` 取隐式管身记录。
pub mod spatial_tree_tubes;
/// 房间层级树（plant3d-web ADR 0068）：`nearby/tree` 与 `rooms/{refno}/tree` 的聚合。
pub mod spatial_tree_view;

pub mod spatial_centerline;

pub mod spatial_clearance;

/// 两条 BRAN 直管身之间的解析外表面净距（plant3d-web #61）。
pub mod pipe_clearance;
/// 三维模型规则校验引擎骨架与原语（GitHub #175/#176/#177）：表驱动规则 + BRAN 拓扑链 + 房间语义。
pub mod rule_check;

/// 稳态增量窗口 S→T 的模型面选根：`roots_S ∪ roots_T` 与 `touches_roots`（ADR-056 P2-1 / D9 / N7）。
pub mod window_root_plan;
/// 模型覆盖的只读取数（模型门 / 目录落款核对与反向级联排工；原 `model_update_pending`，
/// ADR-071 S7 搬出）。`gen_root` 表退役后（ADR-079）它只读水位行与进程内账本。
pub mod model_coverage;
/// 跨库交接（GitHub #34 前置 2 / #35）：级联命中、却落在别的设计库里的元素，窗口落地之后在那个库的文件最新会话上
pub mod batch_queue;
pub mod cross_db_handoff;
pub mod name_keyed_ledger;
pub mod model_source;
/// 刚体前移的记录半边：投影记录按锚点左乘 `Δ`（判据与线格式在 `model_domain::rigid_motion`）。
pub mod rigid_republish;
/// 一批的元素级变化清单（`GET /tasks/{id}/changes`，计划 2026-10-24 W3）。
pub mod task_change_list;
/// 交付单元开工前 / 收尾后的几何快照（单元回执的 `geometry_before` / `geometry_after` / `geometry_diff`，计划 2026-10-24 W4）。
pub mod unit_geometry_snapshot;
/// 交付删除记录（`datacenter_delete`）的只读读者：`GET /api/v1/datacenter/deletes{,/tree}` 的数据面
/// （spec §4.14 / §4.14.1）。
pub mod datacenter_delete_reader;


