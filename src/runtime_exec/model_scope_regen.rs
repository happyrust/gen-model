//! 强制范围重生成的未完成留痕续跑驱动（issue #59 根因 2）。
//! 账本与进程内登记表位于 [`super::scope_regen_ledger`] 并原样重导出。

use std::sync::Arc;
use std::time::Duration;

use aios_core::{RefnoEnum, SUL_DB};

use crate::e3d_direct::direct_store::DirectStoreError;
use crate::model_domain::direct_tree::DirectTreeProvider;
use crate::model_domain::generation_root::GenerationRoot;
use crate::runtime_exec::db_manager_host::AiosDBManager;
use crate::runtime_exec::increment_host::root_failure_is_retryable;

pub use super::scope_regen_ledger::*;

/// 启动续跑：一轮没了结、等一等可能就好的范围（根锁被占、库还没回到 rocksdb……）隔多久再试、最多
/// 试几轮。试满还没了结的行留着，下一次同范围请求或下一次启动接着收。
const RESUME_RETRY_INTERVAL: Duration = Duration::from_secs(120);
const RESUME_PASSES: usize = 30;
const READINESS_POLL: Duration = Duration::from_secs(5);

/// 启动续跑上一进程没补齐的范围：读回全部留痕 → 等就绪 → 逐个以 `force = false` 跑同一范围（凭证当前的
pub async fn resume_pending(mgr: Arc<AiosDBManager>, tree: DirectTreeProvider) {
    if crate::options::data_face().is_read_through() {
        return;
    }
    set_resume_state("loading");
    let rows = match load_all_on(&SUL_DB).await {
        Ok(rows) => rows,
        Err(error) => {
            set_resume_state("load_failed");
            eprintln!("[范围重生成续跑] 读不出未完成留痕，本次启动不续跑: {error:#}");
            return;
        }
    };
    let mut queue = rows.iter().map(|row| row.refno.clone()).collect::<Vec<_>>();
    install_loaded(rows);
    if !queue.is_empty() {
        println!(
            "[范围重生成续跑] 上一进程留下 {} 个没补齐的范围，就绪后以 force=false 续跑",
            queue.len()
        );
    }
    for pass in 1..=RESUME_PASSES {
        if queue.is_empty() {
            break;
        }
        if pass > 1 {
            tokio::time::sleep(RESUME_RETRY_INTERVAL).await;
        }
        set_resume_state("waiting_for_readiness");
        wait_until_ready(&mgr.increment).await;
        set_resume_state("running");
        let mut later = Vec::new();
        for refno in queue {
            if resume_one(&mgr, &tree, &refno).await == Resume::Later {
                later.push(refno);
            }
        }
        queue = later;
    }
    if !queue.is_empty() {
        println!(
            "[范围重生成续跑] 试满 {RESUME_PASSES} 轮仍有 {} 个范围没了结，留痕保留（见 /health.model_scope_regen）",
            queue.len()
        );
    }
    set_resume_state("finished");
}

#[derive(Debug, PartialEq, Eq)]
enum Resume {
    /// 了结了：补齐（删行在后台等落盘）、已被别人收口、或失败已记进留痕、再试也一样。
    Done,
    /// 等一等再试。
    Later,
}

async fn resume_one(mgr: &AiosDBManager, tree: &DirectTreeProvider, refno: &str) -> Resume {
    let Some(scope) = registry()
        .get(refno)
        .filter(|scope| !scope.in_flight)
        .cloned()
    else {
        return Resume::Done;
    };
    let Some(requested) = crate::model_domain::model_root_ledger::parse_root(refno) else {
        eprintln!("[范围重生成续跑] 留痕里的 `{refno}` 不是 a/b refno，跳过");
        return Resume::Done;
    };
    match crate::model_domain::model_read_route::route_for(scope.dbnum).await {
        Ok(route) if route.is_database() => {}
        // 这个库此刻不在 rocksdb 上（在重建 / 刚被清过）：它回来之前没有持久面可补。
        Ok(_) => return Resume::Later,
        Err(error) => {
            eprintln!(
                "[范围重生成续跑] {refno} 所属库 {} 解不出模型路由: {error:#}",
                scope.dbnum
            );
            return Resume::Later;
        }
    }
    let roots = match scope_roots(tree, requested).await {
        Ok(roots) => roots,
        Err(error) if scope_element_is_gone(&error) => {
            println!("[范围重生成续跑] {refno} 已不在当前文件里，名下没有可补的模型，留痕撤掉");
            let run = ScopeRun {
                refno: scope.refno,
                dbnum: scope.dbnum,
                run_id: scope.run_id,
            };
            match execute_on(&SUL_DB, render_finish(&run)).await {
                Ok(()) => forget_run(&run),
                Err(error) => eprintln!("[范围重生成续跑] {refno} 留痕删不掉: {error:#}"),
            }
            return Resume::Done;
        }
        Err(error) => {
            eprintln!("[范围重生成续跑] {refno} 解不出生成根，稍后再试: {error:#}");
            return Resume::Later;
        }
    };
    match crate::runtime_exec::on_demand_model::OnDemandModelService::new(mgr)
        .ensure_model_scope_generated_from_roots(requested, roots, false)
        .await
    {
        Ok(result) if result.failed_roots.is_empty() => {
            println!(
                "[范围重生成续跑] {refno} 补齐：{} 根中重新生成 {}、命中 {}",
                result.generation_root_count, result.generated_root_count, result.cached_root_count
            );
            Resume::Done
        }
        Ok(result) if result.failed_roots.iter().all(|failure| failure.retryable) => Resume::Later,
        Ok(result) => {
            println!(
                "[范围重生成续跑] {refno} 仍有 {} 根生成不出来，留痕保留（见 /health.model_scope_regen）",
                result.failed_root_count
            );
            Resume::Done
        }
        Err(error) if root_failure_is_retryable(&mgr.increment, &error) => Resume::Later,
        Err(error) => {
            eprintln!("[范围重生成续跑] {refno} 整片失败，留痕保留: {error:#}");
            Resume::Done
        }
    }
}

async fn scope_roots(
    tree: &DirectTreeProvider,
    requested: RefnoEnum,
) -> anyhow::Result<Vec<GenerationRoot>> {
    let service = tree.get().await?;
    let root = requested.refno();
    let unit_types = crate::model_domain::generation_root::configured_delivery_unit_types();
    tokio::task::spawn_blocking(move || service.generation_roots_in_subtree(root, &unit_types))
        .await
        .map_err(|error| anyhow::anyhow!("direct generation-root task failed: {error}"))?
}

fn scope_element_is_gone(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<DirectStoreError>(),
            Some(
                DirectStoreError::NoSuchElement { .. }
                    | DirectStoreError::DbNotInMdb { .. }
                    | DirectStoreError::InvalidRefNo { .. }
            )
        )
    })
}

/// 与 `/model/generate` 同一组门：初始化门放行生成、房间参照模型在位（房间归属开着时）；另等启动凭证
async fn wait_until_ready(increment: &crate::runtime_exec::increment_host::IncrementHost) {
    loop {
        let rooms_ready = !crate::options::room_membership()
            || crate::fast_model::room_resident::current_for_calculation().is_ok();
        if !increment.startup_reconcile_pending()
            && increment.require_model_generation().is_ok()
            && rooms_ready
        {
            return;
        }
        tokio::time::sleep(READINESS_POLL).await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_startup_resume_waits_for_readiness_and_never_forces() {
        let source = include_str!("model_scope_regen.rs");
        let production = source.split_once("#[cfg(test)]").expect("tests follow").0;
        let resume = production
            .split_once("pub async fn resume_pending(")
            .expect("resume exists").1;
        let ready = resume.find("wait_until_ready(").expect("等就绪");
        let run = resume
            .find("resume_one(&mgr, &tree, &refno)")
            .expect("逐范围续跑");
        assert!(ready < run, "{resume}");
        assert!(
            production
                .contains("OnDemandModelService::new(mgr)")
                && production.contains(".ensure_model_scope_generated_from_roots(requested, roots, false)"),
            "续跑只用 force = false"
        );
        assert!(!production.contains("clear_model_scope("), "续跑不删");
        let gate = production
            .split_once("async fn wait_until_ready(")
            .expect("gate").1;
        for required in [
            "startup_reconcile_pending()",
            "require_model_generation()",
            "room_membership()",
        ] {
            assert!(gate.contains(required), "{required}: {gate}");
        }
    }
}
