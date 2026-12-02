//! ADR-017 暂存与写回的应用侧基础设施。
//!
//! - [`executor`]：StagedExecutor——暂存执行 + 语句日志 + TX_CHUNK 分块写回（T0.2）；
//! - [`lifecycle`]：staging database 命名 / 建库初始化 / 登记表 / 终态清扫（T0.3）；
//! - [`resources`]：资源三级状态机（告警 / 拒绝吸收 / 废弃暂存）（T0.3）。
//!
//! 词汇见 `CONTEXT.md`「暂存与写回」章节；决策见 `docs/adr/ADR-017`。
//!
//! **状态（ADR-056，2026-09-02）**：稳态增量窗口已不再开暂存库（P1，`batch_worker` /
//! `increment_pipeline::apply_one` 只走直写），[`active_data_db`] 恒返持久层；本目录
//! 除 [`attempts`]（持久层控制面，搬家保留）外在 P3 整体拆除，剩余调用点只有
//! ADR-036 维护纠正 `window_repair` 与几条借 `mem://` 窗口当载体的测试。
//!
//! **P3 第一步（2026-10-31）**：删掉两块零生产引用的死代码——
//! `ancestor_preload.rs`（`resolve_ancestor_closure` / `apply_ancestor_preload` /
//! `validate_ancestor_preload` 全无生产调用点）与 `parity.rs`（整文件
//! `#![cfg(test)]`，且只测前者）。它们连带的那批 `#[ignore]` 测试测的是「窗口内写
//! 路由到暂存库」这个**已退役**的行为，在暂存库不再开之后必然失败，留着只会让每次
//! 审计重新判断一遍。原文件见 git 历史 `abe387b6`。

pub mod executor;
pub mod lifecycle;
pub mod preload;
pub mod resources;
pub mod write_context;

pub use executor::{ExecMode, JournalEntry, TX_CHUNK};
pub use lifecycle::{ActiveStagedWindow, StagingWindowMeta};
pub use resources::{ResourceBand, ResourceGauge, ResourceThresholds};
pub(crate) use write_context::defer_staged_mysql_changes;
pub(crate) use write_context::defer_staged_regen_settlement;
pub(crate) use write_context::hold_staged_generation_root;
pub(crate) use write_context::staged_spatial_removals;
pub(crate) use write_context::{StagedFinalize, register_staged_finalize};
pub(crate) use write_context::{
    active_staged_finalize_context, active_staged_finalize_plan, settle_staged_plan_items,
};
pub(crate) use write_context::{active_staging_writes, with_staging_writes};

/// 模型数据面的当前读库：持久层 `SUL_DB`。
///
/// ADR-056 P1 之前它按 `aios_core::staging::active_staging_reads()` 分流到暂存库；
/// 暂存窗口不再开之后那条路恒为 `None`，这里直接钉死持久层，模型面的读与写从此
/// 只有一个世界。名字与调用点（`fast_model/*`、`cata_closure`、`helper` 等）P3 搬家
/// 时一起收口（spec 035 T302）。
pub(crate) fn active_data_db() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
    aios_core::SUL_DB.clone()
}

/// ADR-056 P1 之前这里有一条读路由 seam 的验收（`staging_context_routes_reads_and_never_touches_sul_db`）：
/// 暂存窗口退役、`active_data_db` 钉死持久层之后它没有对象了，随之删除。`query_valid_insts` 的
/// 口径验收随函数搬到了 `helper.rs`。
#[cfg(test)]
mod routing_tests {
    /// ADR-056 P1：模型面的读只有持久层一个世界——`active_data_db` 不得再按任何
    /// 暂存上下文分流。
    #[test]
    fn active_data_db_is_pinned_to_the_persistent_layer() {
        let source = include_str!("mod.rs");
        let body = source
            .split_once("pub(crate) fn active_data_db()")
            .expect("active_data_db must exist")
            .1
            .split_once("\n}")
            .expect("function body must close")
            .0;
        assert!(
            body.contains("aios_core::SUL_DB.clone()") && !body.contains("active_staging_reads"),
            "active_data_db 必须直接返回 SUL_DB：{body}"
        );
    }
}
