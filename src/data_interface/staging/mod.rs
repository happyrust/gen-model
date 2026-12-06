//! ADR-017 暂存与写回的应用侧基础设施。
//! - [`executor`]：StagedExecutor——暂存执行 + 语句日志 + TX_CHUNK 分块写回（T0.2）；
//! - [`resources`]：资源三级状态机（告警 / 拒绝吸收 / 废弃暂存）（T0.3）。
//! ADR-036 维护纠正 `window_repair` 与几条借 `mem://` 窗口当载体的测试。
//! `#![cfg(test)]`，且只测前者）。它们连带的那批 `#[ignore]` 测试测的是「窗口内写
//! 路由到暂存库」这个**已退役**的行为，在暂存库不再开之后必然失败，留着只会让每次

pub mod executor;
pub mod lifecycle;
pub mod resources;
pub mod write_context;

pub use executor::{ExecMode, JournalEntry, TX_CHUNK};
pub use lifecycle::{ActiveStagedWindow, StagingWindowMeta};
pub use resources::{ResourceBand, ResourceGauge, ResourceThresholds};
pub(crate) use write_context::defer_staged_mysql_changes;
pub(crate) use write_context::hold_staged_generation_root;
pub(crate) use write_context::staged_spatial_removals;
pub(crate) use write_context::{StagedFinalize, register_staged_finalize};
pub(crate) use write_context::{
    active_staged_finalize_context, active_staged_finalize_plan, settle_staged_plan_items,
};
pub(crate) use write_context::{active_staging_writes, with_staging_writes};

/// 模型数据面的当前读库：持久层 `SUL_DB`。
/// ADR-056 P1 之前它按 `aios_core::staging::active_staging_reads()` 分流到暂存库；
/// 暂存窗口不再开之后那条路恒为 `None`，这里直接钉死持久层，模型面的读与写从此
/// 只有一个世界。名字与调用点（`fast_model/*`、`cata_closure`、`helper` 等）P3 搬家
pub fn active_data_db() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
    aios_core::SUL_DB.clone()
}

/// ADR-056 P1 之前这里有一条读路由 seam 的验收（`staging_context_routes_reads_and_never_touches_sul_db`）：
/// 口径验收随函数搬到了 `helper.rs`。
#[cfg(test)]
mod routing_tests {
    #[test]
    fn active_data_db_is_pinned_to_the_persistent_layer() {
        let source = include_str!("mod.rs");
        let body = source
            .split_once("pub fn active_data_db()")
            .expect("active_data_db must exist")
            .1
            .split_once("\n}")
            .expect("function body must close").0;
        assert!(
            body.contains("aios_core::SUL_DB.clone()") && !body.contains("active_staging_reads"),
            "active_data_db 必须直接返回 SUL_DB：{body}"
        );
    }
}
