//! RVM 基准对拍：把 AVEVA E3D 导出的 RVM 当作几何基准，与本仓生成的模型
//! 数据做结构化对拍，给模型生成的正确性提供可复跑、带退出码的判据。

pub mod att;
pub mod compare;
pub mod identity;
pub mod import;
pub mod mesh_compare;
pub mod resolve;
pub mod snapshot;

pub use compare::{CompareOptions, CompareSummary, default_report_path};
pub use import::{ImportOptions, default_snapshot_path, import_and_save, import_rvm};
pub use snapshot::{ExportScope, RvmGeometry, RvmMember, RvmSnapshot, SnapshotMeta};
