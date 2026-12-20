//! REST handlers：按路由域拆分为子模块，领域结构体 JSON 原样透传（spec §3）。

mod branch_structure;
pub(crate) use branch_structure::spatial_branch_structure;
mod clearance_recheck;
pub(crate) use clearance_recheck::watch_clearance;
mod clearance_preview;
pub(crate) use clearance_preview::clearance_preview;
mod dbnums;
mod element;
mod envelope;
mod health;
mod health_gate;
mod history;
mod model_gen;
mod rooms;
mod rule_check;
mod spatial;
mod support;
mod update_tasks;

pub(crate) use dbnums::*;
pub(crate) use element::*;
pub(crate) use envelope::{clearance_capabilities,spatial_envelope};
pub(crate) use health::*;
pub(crate) use health_gate::*;
pub(crate) use history::*;
pub(crate) use model_gen::*;
pub(crate) use rooms::*;
pub(crate) use rule_check::*;
pub(crate) use spatial::*;
pub(crate) use support::*;
pub(crate) use update_tasks::*;

#[cfg(test)]
pub(crate) fn handlers_source() -> &'static str {
    concat!(
        include_str!("element.rs"),
        "\n",
        include_str!("envelope.rs"),
        "\n",
        include_str!("health_gate.rs"),
        "\n",
        include_str!("rooms.rs"),
        "\n",
        include_str!("health.rs"),
        "\n",
        include_str!("spatial.rs"),
        "\n",
        include_str!("support.rs"),
        "\n",
        include_str!("rule_check.rs"),
        "\n",
        include_str!("update_tasks.rs"),
        "\n",
        include_str!("history.rs"),
        "\n",
        include_str!("model_gen.rs"),
        "\n",
        include_str!("dbnums.rs"),
        "\nmod tests {\n",
    )
}

#[cfg(test)]
#[path = "../room_rebuild_regression_tests.rs"]
mod room_rebuild_regression_tests;

#[cfg(test)]
mod tests;
