//! 模型生成写路由：task-local 上下文在场时写活动窗口，否则沿用持久层路径。

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use tokio::sync::Mutex;

use super::executor::{ExecMode, StagedExecutor};

tokio::task_local! {
    static STAGING_WRITES: StagingWriteContext;
}

#[derive(Clone)]
pub(crate) struct StagingWriteContext {
    executor: Arc<Mutex<StagedExecutor>>,
    spatial: Arc<Mutex<DeferredSpatialMutations>>,
    finalize: Arc<Mutex<Option<StagedFinalize>>>,
    regen_settlements: Arc<Mutex<Vec<(String, u64)>>>,
    mysql_changes:
        Arc<Mutex<Option<BTreeMap<u32, Vec<crate::data_interface::ele_ops::EleOperationData>>>>>,
    root_locks: Arc<Mutex<HeldRootLocks>>,
}

/// 本窗口寄存的空间树变更。房间那一格（`room_changes`：位姿变了要排房间重算的目标）随
/// 房间轮退役（ADR-073 D1）——房间归属在生成根落库时就地算完，不再有「窗口提交后收一轮」。
#[derive(Clone, Default)]
pub(crate) struct DeferredSpatialMutations {
    pub refresh: HashSet<aios_core::RefnoEnum>,
    pub remove: HashSet<aios_core::RefnoEnum>,
}

#[derive(Clone, Debug)]
pub(crate) struct StagedFinalize {
    pub dbnum: u32,
    pub start_sesno: i32,
    pub end_sesno: i32,
    /// 右端那条保存的写入时刻（RFC3339），随水位一起落库（plant-ui ADR-0019 Q6）。
    /// 在解析窗口时读一次带过来——收口发生在写回时刻，那时再开文件已是另一件事了。
    pub end_sesno_time: Option<String>,
    pub plan: crate::data_interface::model_update_plan::ModelUpdatePlan,
    pub window_statements: Vec<String>,
    pub cache_refnos: Vec<aios_core::RefnoEnum>,
}

#[derive(Default)]
pub(crate) struct HeldRootLocks { roots: HashSet<String>, guards: Vec<tokio::sync::OwnedMutexGuard<()>>, }

impl StagingWriteContext {
    pub(super) fn new(
        executor: Arc<Mutex<StagedExecutor>>,
        spatial: Arc<Mutex<DeferredSpatialMutations>>,
        finalize: Arc<Mutex<Option<StagedFinalize>>>,
        regen_settlements: Arc<Mutex<Vec<(String, u64)>>>,
        mysql_changes: Arc<
            Mutex<Option<BTreeMap<u32, Vec<crate::data_interface::ele_ops::EleOperationData>>>>,
        >,
        root_locks: Arc<Mutex<HeldRootLocks>>,
    ) -> Self {
        Self { executor, spatial, finalize, regen_settlements, mysql_changes, root_locks, }
    }

    pub async fn execute(&self, sql: impl Into<String>, mode: ExecMode) -> anyhow::Result<()> {
        self.executor.lock().await.execute(sql, mode).await
    }

    pub async fn execute_scoped_delete(&self, sql: impl Into<String>) -> anyhow::Result<()> {
        self.executor.lock().await.execute_scoped_delete(sql).await
    }

    pub async fn defer_spatial_refresh(&self, refnos: &[aios_core::RefnoEnum]) {
        let mut spatial = self.spatial.lock().await;
        for refno in refnos {
            spatial.remove.remove(refno);
            spatial.refresh.insert(*refno);
        }
    }

    pub async fn defer_spatial_remove(&self, refnos: &[aios_core::RefnoEnum]) {
        let mut spatial = self.spatial.lock().await;
        for refno in refnos {
            spatial.refresh.remove(refno);
            spatial.remove.insert(*refno);
        }
    }

    /// 本窗口已经决定要从空间树上摘掉、但要等提交后才真摘的那些 refno。
    pub async fn deferred_spatial_removals(&self) -> HashSet<aios_core::RefnoEnum> {
        self.spatial.lock().await.remove.clone()
    }

    pub async fn register_finalize(&self, finalize: StagedFinalize) -> anyhow::Result<()> {
        let mut slot = self.finalize.lock().await;
        if let Some(existing) = slot.as_ref()
            && existing.dbnum != finalize.dbnum
        {
            anyhow::bail!(
                "staging window already belongs to dbnum={}, cannot finalize dbnum={}",
                existing.dbnum,
                finalize.dbnum
            );
        }
        *slot = Some(finalize);
        Ok(())
    }

    async fn finalize_plan(&self) -> Option<crate::data_interface::model_update_plan::ModelUpdatePlan> {
        self.finalize
            .lock()
            .await
            .as_ref()
            .map(|state| state.plan.clone())
    }

    async fn settle_plan_items(
        &self,
        succeeded: &std::collections::BTreeSet<(crate::data_interface::model_update_plan::ModelWorkAction, String)>,
    ) {
        if let Some(finalize) = self.finalize.lock().await.as_mut() {
            finalize
                .plan
                .work_items
                .retain(|item| !succeeded.contains(&(item.action, item.target_refno.clone())));
        }
    }

    pub async fn defer_regen_settlement(&self, root_refno: String, revision: u64) {
        self.regen_settlements.lock().await.push((root_refno, revision));
    }

    pub async fn defer_mysql_changes(
        &self,
        changes: BTreeMap<u32, Vec<crate::data_interface::ele_ops::EleOperationData>>,
    ) {
        *self.mysql_changes.lock().await = Some(changes);
    }

    /// 持有这个生成根的锁直到窗口析构；同一个根重复调用是无操作（ADR-017 I8）。
    /// 整段在 `root_locks` 里做完——**登记与到手必须是同一步**。拆成「先登记、放开、
    /// 跨 await 攥着 `root_locks` 不会自锁：它只有这一个使用者，而第二个调用者在这里
    pub async fn hold_generation_root(&self, root_refno: &str) {
        let mut held = self.root_locks.lock().await;
        if held.roots.contains(root_refno) {
            return;
        }
        let guard = crate::data_interface::manual_update::generation_root_lock(root_refno).lock_owned().await;
        held.roots.insert(root_refno.to_string());
        held.guards.push(guard);
    }
}

pub(crate) async fn with_staging_writes<F>(ctx: StagingWriteContext, future: F) -> F::Output
where
    F: Future,
{
    STAGING_WRITES.scope(ctx, future).await
}

pub(crate) fn active_staging_writes() -> Option<StagingWriteContext> {
    STAGING_WRITES.try_with(Clone::clone).ok()
}

pub(crate) async fn register_staged_finalize(finalize: StagedFinalize) -> anyhow::Result<bool> {
    let Some(context) = active_staging_writes() else {
        return Ok(false);
    };
    context.register_finalize(finalize).await?;
    Ok(true)
}

pub(crate) async fn active_staged_finalize_plan()
-> Option<crate::data_interface::model_update_plan::ModelUpdatePlan> {
    active_staging_writes()?.finalize_plan().await
}

/// Return the source watermark identity registered for the active staged window.
/// Dependency-cache publication must use this authority instead of inferring it
pub(crate) async fn active_staged_finalize_context() -> Option<(u32, i32)> {
    let context = active_staging_writes()?;
    let finalize = context.finalize.lock().await;
    finalize
        .as_ref()
        .map(|finalize| (finalize.dbnum, finalize.end_sesno))
}

pub(crate) async fn settle_staged_plan_items(
    succeeded: &std::collections::BTreeSet<(crate::data_interface::model_update_plan::ModelWorkAction, String)>,
) -> bool {
    let Some(context) = active_staging_writes() else {
        return false;
    };
    context.settle_plan_items(succeeded).await;
    true
}

/// 当前窗口里已被删除、但空间树上还留着旧包围盒的构件（窗口外为空集）。
/// 摘树推迟到提交之后（[`StagingWriteContext::defer_spatial_remove`]），所以窗口内
pub(crate) async fn staged_spatial_removals() -> HashSet<aios_core::RefnoEnum> {
    match active_staging_writes() {
        Some(context) => context.deferred_spatial_removals().await,
        None => HashSet::new(),
    }
}

pub(crate) async fn defer_staged_mysql_changes(
    changes: BTreeMap<u32, Vec<crate::data_interface::ele_ops::EleOperationData>>,
) -> bool {
    let Some(context) = active_staging_writes() else {
        return false;
    };
    context.defer_mysql_changes(changes).await;
    true
}

pub(crate) async fn hold_staged_generation_root(root_refno: &str) -> bool {
    let Some(context) = active_staging_writes() else {
        return false;
    };
    context.hold_generation_root(root_refno).await;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::staging::ResourceThresholds;
    use crate::data_interface::staging::lifecycle::create_window_on;
    use surrealdb::engine::any::connect;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_hold_waits_instead_of_assuming_the_lock_is_already_ours() {
        use crate::data_interface::manual_update::generation_root_lock;
        use std::time::Duration;
        let instance = connect("mem://").await.expect("mem boots");
        let window = create_window_on(&instance, 7993, 1, 1, ResourceThresholds::default()).await.expect("create window");
        let context = window.write_context();
        let root = "16777216/97531";
        let outsider = generation_root_lock(root).lock_owned().await;
        let racer = context.clone();
        let first = tokio::spawn(async move { racer.hold_generation_root(root).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let second = tokio::time::timeout(Duration::from_millis(200), context.hold_generation_root(root)).await;
        assert!(second.is_err(), "锁还在窗口外的持有者手里，第二个调用者不许提前返回");
        drop(outsider);
        first.await.expect("join first hold");
        assert!(generation_root_lock(root).try_lock().is_err(), "第一个调用者返回之后，这个根必须确实被窗口持有");
        drop(context);
        window.drop_database().await.expect("cleanup");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finalize_state_is_registered_without_entering_the_journal() {
        let instance = connect("mem://").await.expect("mem boots");
        let window = create_window_on(&instance, 7994, 4, 9, ResourceThresholds::default()).await.expect("create window");
        window
            .scope(async {
                let plan = crate::data_interface::model_update_plan::ModelUpdatePlan {
                    work_items: vec![
                        crate::data_interface::model_update_plan::ModelWorkItem {
                            dbnum: 7994,
                            db_type: "DESI".into(),
                            source_end_sesno: 9,
                            action: crate::data_interface::model_update_plan::ModelWorkAction::Transform,
                            target_refno: "4000000001/1".into(),
                            noun: "EQUI".into(),
                        },
                        crate::data_interface::model_update_plan::ModelWorkItem {
                            dbnum: 7994,
                            db_type: "DESI".into(),
                            source_end_sesno: 9,
                            action: crate::data_interface::model_update_plan::ModelWorkAction::CascadeExpand,
                            target_refno: "4000000001/2".into(),
                            noun: "SCOM".into(),
                        },
                    ],
                    ..Default::default()
                };
                register_staged_finalize(StagedFinalize {
                dbnum: 7994,
                start_sesno: 4,
                end_sesno: 9,
                end_sesno_time: Some("2026-08-07T14:10:00+08:00".into()),
                plan,
                window_statements: vec!["UPSERT datacenter_version:x SET ok = true;".into()],
                cache_refnos: Vec::new(),
                })
                .await.expect("register finalize");
                assert_eq!(active_staged_finalize_context().await, Some((7994, 9)));
                assert_eq!(active_staged_finalize_plan().await.unwrap().work_items.len(), 2);
                settle_staged_plan_items(&std::collections::BTreeSet::from([(
                    crate::data_interface::model_update_plan::ModelWorkAction::Transform,
                    "4000000001/1".into(),
                )]))
                .await
            })
            .await.then_some(()).expect("inside staged context");
        assert!(window.journal().await.is_empty());
        let finalize = window.staged_finalize().await.expect("finalize remains");
        assert_eq!(finalize.plan.work_items.len(), 1);
        assert_eq!(
            finalize.plan.work_items[0].action,
            crate::data_interface::model_update_plan::ModelWorkAction::CascadeExpand
        );
        let render = window.render_finalize_tail().await.expect("render tail");
        assert_eq!(render.window_batches.len(), 1, "{:?}", render.window_batches);
        assert!(render.window_batches[0].contains("datacenter_version:x"), "{}", render.window_batches[0]);
        let tail = render.tail;
        assert!(!tail.contains("datacenter_version:x"), "{tail}");
        assert!(tail.contains("dbnum_watermark:7994"), "{tail}");
        // 登记时带的右端时刻必须一路走到收口语句里（plant-ui ADR-0019 Q6）：
        assert!(tail.contains("applied_sesno_time = IF 9 >= (applied_sesno ?: 0)"), "{tail}");
        assert!(tail.contains("2026-08-07T14:10:00+08:00"), "{tail}");
        window.drop_database().await.expect("cleanup");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn staged_generation_lock_lives_until_the_window_ends() {
        let instance = connect("mem://").await.expect("mem boots");
        let window = create_window_on(&instance, 7991, 2, 3, ResourceThresholds::default()).await.expect("window");
        let root = "4000000001/8";
        let lock = crate::data_interface::manual_update::generation_root_lock(root);
        window.scope(hold_staged_generation_root(root)).await;
        assert!(lock.try_lock().is_err(), "commit boundary still owns the root");
        window.drop_database().await.expect("cleanup");
        assert!(lock.try_lock().is_ok(), "window end releases the root");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mysql_changes_wait_for_window_commit_boundary() {
        let instance = connect("mem://").await.expect("mem boots");
        let window = create_window_on(&instance, 7990, 2, 3, ResourceThresholds::default()).await.expect("window");
        assert!(window.scope(defer_staged_mysql_changes(BTreeMap::new())).await);
        assert!(window.take_deferred_mysql_changes().await.is_some());
        window.drop_database().await.expect("cleanup");
    }
}
