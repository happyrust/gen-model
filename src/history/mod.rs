//! 历史版本与差异。

/// 一个节点两版之间的属性净差：A / B 各钉一个会话、同一个渲染器两端各出一次字，不折时间线、不要快照。
pub mod attribute_diff;
pub mod archive_capture;
/// 一个节点的属性变化时间线：谁在哪一版改了什么（会话 user / comment + 逐属性 before / after）。
pub mod attribute_history;
/// 实时历史计算的取消标志（`CancelToken` / `CancelOnDrop`）与 DFS 停止钩子。
pub mod cancel;
/// 单个构件的模型版本表：同一条链、只认它自己，并排给所属单元那一列。
pub mod element_versions;
pub mod historical_model;
pub mod history_level;
pub mod history_manifest;
pub mod history_tree;
pub mod history_sessions;
mod comparison_inputs;
pub mod increment_view;
/// 节点两版之间的差异摘要：索引差分 + 模型影响，按最小交付单元分组，不生成几何。
pub mod name_diff;
pub mod name_diff_published;
pub mod name_diff_source;
pub mod node_diff_summary;
/// 任意节点按对比范围（自身 / 整棵子树）折叠的模型版本表：容器节点的时间线靠它，每版附动了几个单元。
pub mod node_versions;
/// 实时历史几何查询（`GET model/history/geometry`）：同步计算、不建任务、不写投影存储。
pub mod realtime;
/// 时间点解析：时间点语法与「链序上第一条时刻 ≤ t」规则，会话链与版本表共用。
pub mod time_resolve;
/// 最小交付单元的模型版本表：从会话链按需算、不落库（ADR-081）。
pub mod unit_versions;
