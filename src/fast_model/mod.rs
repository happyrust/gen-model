/// 一个节点两版之间的属性净差：A / B 各钉一个会话、同一个渲染器两端各出一次字，不折时间线、不要快照。
pub mod attribute_diff;
/// 一个节点的属性变化时间线：谁在哪一版改了什么（会话 user / comment + 逐属性 before / after）。
pub mod attribute_history;
/// 实时历史计算的取消标志（`CancelToken` / `CancelOnDrop`）与 DFS 停止钩子。
pub mod cancel;
/// 持久库里一根的投影按需装回内存（刚体前移 / 单元增量的冷根）。不把整片作用域装进内存。
pub(crate) mod durable_root_hydrate;
pub mod e3d_mesh_store;
pub mod e3d_model_service;
/// 单个构件的模型版本表：同一条链、只认它自己，并排给所属单元那一列。
pub mod element_versions;
/// 生成器身份（GitHub #73）：逐根回执的 `generator_fingerprint` 与水位行库级落款 `model_generator` 共用的那一串。
pub mod generator_identity;
/// 只给历史用的生成输入缓存：键 `(dbnum, sesno, identity)`，不挤掉当前模型那份输入。
pub mod historical_input;
pub mod historical_model;
/// `model_line` 分表：3D 线框按 `(root, kind, line_id)` 聚合落库的独立持久层（绝不进入 `inst_relate` / `tubi_relate`）。
pub mod line_rows;
/// 显示用粗精度网格（`lod1-v1/`，ADR-096）：按 L0 键命名的显示增强副本，标准图元按键预生成。
pub mod mesh_lod1;
/// `.mesh` 写出前的共面/重合面对消、同向去重与离群碎楔清理（GitHub #369）。
pub use aios_mesh_tessellate::mesh_coplanar_clean;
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
/// 节点两版之间的差异摘要：索引差分 + 模型影响，按最小交付单元分组，不生成几何。
pub mod name_diff;
pub mod name_diff_published;
pub mod name_diff_source;
pub mod node_diff_summary;
/// 任意节点按对比范围（自身 / 整棵子树）折叠的模型版本表：容器节点的时间线靠它，每版附动了几个单元。
pub mod node_versions;
/// `pe_ptset` 分表：管件目录 P 点随根发布的行形状与渲染（ptset 分表计划 W2）。
pub(crate) mod ptset_rows;
/// 实时历史几何查询（`GET model/history/geometry`）：同步计算、不建任务、不写投影存储。
pub mod realtime_history;
/// 按 `(dbnum, file, session)` 缓存全库交付单元根集（内存环形 + 盘上文件）。
pub(crate) mod root_set_cache;
/// 生成源：目录/MDB 文件发现、索引扫描与输入缓存（无状态生成服务之下）。
pub mod source_inputs;
/// 时间点解析：时间点语法与「链序上第一条时刻 ≤ t」规则，会话链与版本表共用。
pub mod time_resolve;
/// 最小交付单元的模型版本表：从会话链按需算、不落库（ADR-081）。
pub mod unit_versions;


pub mod cata_model;

pub mod prim_model;

pub mod loop_model;

pub mod shared;

pub mod aabb_refresh;

pub use aios_mesh_tessellate::libgm_discretise;

pub use aios_mesh_tessellate::mesh_primitives;

pub use aios_mesh_tessellate::sweep_mesh;

#[cfg(test)]
pub use aios_mesh_tessellate::mesh_assert;

pub mod manifold_bool;
pub(crate) mod manifold_types;

pub use aios_mesh_tessellate::manifold_csg;

pub use aios_mesh_tessellate::manifold_tessellate;

pub mod room_predicate;

pub mod room_model;

pub mod room_topology;

pub mod room_load;

pub mod room_resident;

pub mod room_anchor_sync;

pub mod room_reinit;
pub mod room_sync;

pub mod pbs_rebuild;

pub mod cal_model;

pub mod pdms_inst;

pub(crate) mod shape_save;

pub mod resolve;

pub mod query;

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

pub use aios_surface_clearance as surface_clearance;

/// 两条 BRAN 直管身之间的解析外表面净距（plant3d-web #61）。
pub mod pipe_clearance;
/// 三维模型规则校验引擎骨架与原语（GitHub #175/#176/#177）：表驱动规则 + BRAN 拓扑链 + 房间语义。
pub mod rule_check;

pub mod coverage_audit;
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

use aios_core::RefU64;
use dashmap::{DashMap, DashSet};
use once_cell::sync::Lazy;
use parry3d::bounding_volume::Aabb;
pub use query::*;
pub use resolve::*;

pub const SEND_INST_SIZE: usize = 500;
pub static EXIST_MESH_GEO_HASHES: Lazy<DashMap<String, Aabb>> = Lazy::new(DashMap::new);
