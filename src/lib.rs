#![feature(let_chains)]
#![feature(async_closure)]
#![feature(exact_size_is_empty)]
#![feature(slice_take)]
#![feature(const_async_blocks)]
#![feature(type_alias_impl_trait)]
// 内存分配失败时先记一行崩溃留痕再 abort（`process_diagnostics::install_crash_handlers`，GitHub #78）。
#![feature(alloc_error_hook)]
// `FrozenSource` 的稳定文件身份（Windows 卷序列号 + 文件索引）要它，见 `frozen_source.rs`。
#![cfg_attr(windows, feature(windows_by_handle))]
// 暂时屏蔽warnings
#![allow(warnings)]
// 上一行把 warn 级全放行，`clippy.toml` 的 `disallowed-methods`（网格目录只许经 `options::meshes_dir*`，
// ADR-068 D7）在 lib 里就成了空挡——这里单独抬到 deny，`cargo clippy` 才真的会拦。
#![deny(clippy::disallowed_methods)]
#![recursion_limit = "256"]

pub mod admin;
/// 基准用的计时探针（`AIOS_BENCH_TIMING=1` 才出声）。
pub mod bench_probe;
pub mod bootstrap;
pub mod build_info;
pub mod consts;
pub mod history;
pub mod model;
pub mod runtime_exec;
pub mod e3d_direct;
pub mod model_domain;
pub mod spatial;
pub mod store_ops;
pub mod defines;
pub mod events;
mod increment_diagnostics;
/// MBD 管道尺寸标注宿主侧：e3d-model Route → plant-mbd 成员结点视图 → V2 契约
/// （`.planning/2026-09-06-plant-mbd-pipe-dimension`）。
pub mod mbd;
pub mod native_runtime;
pub mod options;
pub mod process_diagnostics;
mod memory_accounting;
pub use memory_accounting::DbnumResourceScope;
pub mod query_service;
pub mod room;
pub mod runtime_lag;
// RVM 基准对拍。注意与同名但无关的 `src/rvm/`（PDMS 元素遍历）区分。
#[cfg(feature = "rvm_verify")]
pub mod rvm_baseline;
pub mod rvm_check;
pub mod increment_verification;
pub mod sul_db_link;
pub mod surreal_retry;
#[cfg(test)]
mod test;
pub mod tracing_telemetry;
/// 测试侧一次性初始化入口（幂等的 `init_test_surreal`）。见模块文档。
#[cfg(test)]
pub mod test_support;
pub mod versioned_db;

/// 异地协同中继（Spec 046）。特性 `collab_relay` 打开才编译。
#[cfg(feature = "collab_relay")]
pub use aios_relay as relay;
/// dabacon noun 字典快照（分类 flag + 能力矩阵），原 `parse_pdms_db::dict` 的消费面。
pub use aios_e3d_record::{attr_types, noun_dict, noun_layout};
pub use aios_rvm_check::e3d_query;
pub use bootstrap::{
    acquire_process_instance_lock, attach_room_resident_prepared, attach_store_connected,
    ensure_store_connected, init_host_bridges, load_pending_scope_regen_markers_readonly,
    prepare_store_for_mutations, run_app, run_cli, validate_and_report_startup_options,
};
pub(crate) use bench_probe::fmt_elapsed;
pub use options::{DbOptionExt, get_db_option_ext};
