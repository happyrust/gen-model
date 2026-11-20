//! 入库进度的数字（spec 041 FR-060 – FR-065）：整库解析保存那一趟「数据已存多少 / 共多少、
//! 模型完成多少 / 失败多少 / 共多少」。
//!
//! 计数挂在 task-local 上，与 `batch_worker::set_active_task_stage` 同一个做法：生产方只管往 [`current`]
//! 拿到的那一份上加，作用域之外（命令行、预览、单元测试）拿不到就是空操作。把数抄进任务行的是
//! [`Run`]：在数据任务里随初始化起一个每秒一次的采样器，结束时再抄最后一次。任务行上的数只增不减，
//! 总数只在头一次出现时写（FR-062）。
//!
//! 两段的分子都是写者数的（[`crate::data_interface::persist_writer::Lane::written_units`]）：数据段是属性 lane
//! **写成**的条数，不是解析出来、还在队里等的；模型段的「成」是模型 lane 写成的那些笔的根数，「完成」是成 + 败，
//! 失败另报一个数。交出去还没写的、库断了写不进去的都不算——失败时进度停在那一刻（FR-062）。
//!
//! 目录依赖那一段单列（spec 043 FR-041）：总笔数在依赖事务渲完、交给写者之前定，分子是属性 lane
//! 写成的目录依赖笔数（[`crate::data_interface::persist_writer::Lane::written_dependency`]）。数据段的口径不变。

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::data_interface::task_registry::TaskRegistry;

/// 采样间隔：面板每 2 秒读一次队列，抄得比它勤一倍。
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// 一次初始化的计数。各段的生产方跨线程往里加，采样器只读。
#[derive(Debug, Default)]
pub(crate) struct IngestProgress {
    data_claimed: AtomicBool,
    data_total: OnceLock<u64>,
    data_lane: OnceLock<Arc<AtomicU64>>,
    data_direct: AtomicU64,
    model_total: OnceLock<u64>,
    model_lane: OnceLock<Arc<AtomicU64>>,
    model_failed: AtomicU64,
    dependency_total: OnceLock<u64>,
    dependency_lane: OnceLock<Arc<AtomicU64>>,
}

/// 一次采样看到的数。`None` = 那个总数还没有（索引没读完 / 模型段没开工 / 依赖事务没渲完）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProgressSnapshot {
    pub data_done: u64,
    pub data_total: Option<u64>,
    pub model_total: Option<u64>,
    pub model_done: u64,
    pub model_failed: u64,
    pub dependency_done: u64,
    pub dependency_total: Option<u64>,
}

impl IngestProgress {
    /// 认领数据段。一次初始化里只有第一条基线流（叶子文件）计数：父层补缺那一条把母库整库再流一遍，
    /// 绝大部分是已有行（`Fresh` 已有行赢），算进去分子就会超过分母——那一段只显示步骤名（FR-064）。
    pub(crate) fn claim_data_stream(&self) -> bool {
        !self.data_claimed.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn set_data_total(&self, total: u64) {
        let _ = self.data_total.set(total);
    }

    pub(crate) fn track_data_lane(&self, written_units: Arc<AtomicU64>) {
        let _ = self.data_lane.set(written_units);
    }

    /// 不经写者就算数的条数：一块里一笔事务都没渲出来（整块都是被跳过的记录）。
    pub(crate) fn add_data_done(&self, units: u64) {
        self.data_direct.fetch_add(units, Ordering::Relaxed);
    }

    pub(crate) fn set_model_total(&self, roots: u64) {
        let _ = self.model_total.set(roots);
    }

    pub(crate) fn track_model_lane(&self, written_roots: Arc<AtomicU64>) {
        let _ = self.model_lane.set(written_roots);
    }

    /// 不会交给写者的根（房间算不出、渲染失败、死信、没回报）：算完成，也算失败。
    pub(crate) fn model_failed(&self, roots: u64) {
        self.model_failed.fetch_add(roots, Ordering::Relaxed);
    }

    /// 目录依赖的总笔数：依赖事务渲完、交给写者之前定。
    pub(crate) fn set_dependency_total(&self, transactions: u64) {
        let _ = self.dependency_total.set(transactions);
    }

    pub(crate) fn track_dependency_lane(&self, written: Arc<AtomicU64>) {
        let _ = self.dependency_lane.set(written);
    }

    /// 这一刻的数。分子封顶在分母：一个根大到拆成几笔事务时会被数不止一次，进度不许因此过 100%。
    pub(crate) fn snapshot(&self) -> ProgressSnapshot {
        let data_total = self.data_total.get().copied();
        let written = self
            .data_lane
            .get()
            .map_or(0, |lane| lane.load(Ordering::Relaxed));
        let model_total = self.model_total.get().copied();
        let model_written = self
            .model_lane
            .get()
            .map_or(0, |lane| lane.load(Ordering::Relaxed));
        let model_failed = self.model_failed.load(Ordering::Relaxed);
        let dependency_total = self.dependency_total.get().copied();
        let dependency_written = self
            .dependency_lane
            .get()
            .map_or(0, |lane| lane.load(Ordering::Relaxed));
        ProgressSnapshot {
            data_done: capped(
                written + self.data_direct.load(Ordering::Relaxed),
                data_total,
            ),
            data_total,
            model_total,
            model_done: capped(model_written + model_failed, model_total),
            model_failed: capped(model_failed, model_total),
            dependency_done: capped(dependency_written, dependency_total),
            dependency_total,
        }
    }
}

fn capped(value: u64, total: Option<u64>) -> u64 {
    total.map_or(value, |total| value.min(total))
}

tokio::task_local! {
    static ACTIVE: Arc<IngestProgress>;
}

/// 把一段 future 放进这份计数的作用域。`spawn` / `spawn_blocking` 出去的不继承 task-local：
/// 生产方要在作用域里先用 [`current`] 拿到，再带进去。
pub(crate) async fn scoped<T>(progress: Arc<IngestProgress>, future: impl Future<Output = T>) -> T {
    ACTIVE.scope(progress, future).await
}

pub(crate) fn current() -> Option<Arc<IngestProgress>> {
    ACTIVE.try_with(Arc::clone).ok()
}

/// 一次初始化的计数加采样器。只在数据任务里（`batch_worker` 的任务上下文）才有采样器；
/// drop 时停掉它、再同步抄最后一次。
pub(crate) struct Run {
    progress: Arc<IngestProgress>,
    sampler: Option<(Arc<Sampler>, tokio::task::JoinHandle<()>)>,
}

impl Run {
    /// `data_lane` / `dependency_lane` / `model_lane`：属性 lane 写成的条数与目录依赖笔数、模型 lane
    /// 写成的根数，各段的分子。
    pub(crate) fn start(
        data_lane: Arc<AtomicU64>,
        dependency_lane: Arc<AtomicU64>,
        model_lane: Arc<AtomicU64>,
    ) -> Self {
        Self::start_on(
            TaskRegistry::global(),
            crate::data_interface::batch_worker::active_task_id(),
            data_lane,
            dependency_lane,
            model_lane,
        )
    }

    fn start_on(
        registry: &'static TaskRegistry,
        task_id: Option<String>,
        data_lane: Arc<AtomicU64>,
        dependency_lane: Arc<AtomicU64>,
        model_lane: Arc<AtomicU64>,
    ) -> Self {
        let progress = Arc::new(IngestProgress::default());
        progress.track_data_lane(data_lane);
        progress.track_dependency_lane(dependency_lane);
        progress.track_model_lane(model_lane);
        let sampler = task_id.map(|task_id| {
            let sampler = Arc::new(Sampler {
                registry,
                task_id,
                progress: progress.clone(),
                copying: Mutex::new(()),
            });
            let ticking = sampler.clone();
            let handle = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(SAMPLE_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticker.tick().await;
                    ticking.copy_now();
                }
            });
            (sampler, handle)
        });
        Self { progress, sampler }
    }

    pub(crate) fn progress(&self) -> Arc<IngestProgress> {
        self.progress.clone()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some((sampler, handle)) = self.sampler.take() {
            handle.abort();
            sampler.copy_now();
        }
    }
}

struct Sampler {
    registry: &'static TaskRegistry,
    task_id: String,
    progress: Arc<IngestProgress>,
    /// 采样器和 drop 的最后一抄可能同时发生：读数与写行必须成对地串起来，否则旧的那一份后写会把数拉回去。
    copying: Mutex<()>,
}

impl Sampler {
    fn copy_now(&self) {
        let _copying = self
            .copying
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        copy(self.registry, &self.task_id, self.progress.snapshot());
    }
}

/// 把一次采样抄进任务行：只在变大时写，总数只在头一次出现时写（FR-062）。行已经不在（被挤掉）就什么都不做。
/// 目录依赖一段同一规矩，只是总数定下之前整格不写（spec 043 FR-041）。
fn copy(registry: &TaskRegistry, task_id: &str, now: ProgressSnapshot) {
    let Some(entry) = registry.get(task_id) else {
        return;
    };
    let kept = entry.data_progress;
    let data_total = kept.and_then(|kept| kept.total).or(now.data_total);
    let data_done = kept.map_or(now.data_done, |kept| kept.done.max(now.data_done));
    let data_grew = match kept {
        None => data_total.is_some() || data_done > 0,
        Some(kept) => data_done > kept.done || kept.total != data_total,
    };
    if data_grew {
        registry.set_data_progress(task_id, data_done, data_total);
    }
    if let Some(dependency_total) = now.dependency_total {
        let kept = entry.dependency_write_progress;
        let done = kept.map_or(now.dependency_done, |kept| {
            kept.done.max(now.dependency_done)
        });
        if kept.is_none_or(|kept| done > kept.done) {
            let total = kept
                .and_then(|kept| kept.total)
                .unwrap_or(dependency_total);
            registry.set_dependency_write_progress(task_id, done, total);
        }
    }
    let Some(model_total) = now.model_total else {
        return;
    };
    if entry.total_units.is_none() {
        registry.set_unit_totals(task_id, saturating_u32(model_total));
    }
    if now.model_done > u64::from(entry.units_done.unwrap_or(0)) {
        registry.set_units_done(task_id, saturating_u32(now.model_done));
    }
    if now.model_failed > u64::from(entry.units_failed.unwrap_or(0)) {
        registry.set_units_failed(task_id, saturating_u32(now.model_failed));
    }
}

fn saturating_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn registry_with_row(task_id: &str) -> &'static TaskRegistry {
        let registry: &'static TaskRegistry = Box::leak(Box::new(TaskRegistry::default()));
        registry.insert_queued_batch(task_id, "P", 7, "DESI", 1, None, 2, None);
        registry
    }

    /// 只增不减：后来一次采样比行上的小（不该发生，但采样与最后一抄交错时就是这个形状）不许把数拉回去；
    /// 分母后来才有时补上，模型总数只写一次。
    #[test]
    fn the_copy_only_moves_forward() {
        let registry = registry_with_row("db-1");
        copy(registry, "db-1", ProgressSnapshot::default());
        let row = registry.get("db-1").unwrap();
        assert_eq!(row.data_progress, None, "什么都没有时不写空格子");
        assert_eq!(row.total_units, None);

        copy(
            registry,
            "db-1",
            ProgressSnapshot {
                data_done: 40,
                ..ProgressSnapshot::default()
            },
        );
        copy(
            registry,
            "db-1",
            ProgressSnapshot {
                data_done: 30,
                data_total: Some(100),
                model_total: Some(12),
                model_done: 5,
                model_failed: 1,
                ..ProgressSnapshot::default()
            },
        );
        let row = registry.get("db-1").unwrap();
        let data = row.data_progress.unwrap();
        assert_eq!(
            (data.done, data.total),
            (40, Some(100)),
            "分子不许倒退，分母补上"
        );
        assert_eq!(
            (row.units_done, row.total_units, row.units_failed),
            (Some(5), Some(12), Some(1))
        );

        copy(
            registry,
            "db-1",
            ProgressSnapshot {
                data_done: 100,
                data_total: Some(100),
                model_total: Some(12),
                model_done: 3,
                model_failed: 0,
                ..ProgressSnapshot::default()
            },
        );
        let row = registry.get("db-1").unwrap();
        assert_eq!(row.data_progress.unwrap().done, 100);
        assert_eq!((row.units_done, row.units_failed), (Some(5), Some(1)));

        copy(registry, "gone", ProgressSnapshot::default());
    }

    /// 目录依赖一段（spec 043 FR-041）：总数定下之前整格不写；之后只增不减、封顶在总数、总数只认头一次，
    /// 数据那一格不跟着动。
    #[test]
    fn the_dependency_segment_is_copied_on_its_own() {
        let registry = registry_with_row("db-1");
        let lane = Arc::new(AtomicU64::new(3));
        let progress = IngestProgress::default();
        progress.track_dependency_lane(lane.clone());
        copy(registry, "db-1", progress.snapshot());
        assert_eq!(
            registry.get("db-1").unwrap().dependency_write_progress,
            None,
            "总数还没定时不写"
        );

        progress.set_dependency_total(68);
        progress.set_dependency_total(5);
        copy(registry, "db-1", progress.snapshot());
        let dependency = registry.get("db-1").unwrap().dependency_write_progress.unwrap();
        assert_eq!(
            (dependency.done, dependency.total, dependency.unit),
            (3, Some(68), "transactions")
        );

        copy(
            registry,
            "db-1",
            ProgressSnapshot {
                dependency_done: 1,
                dependency_total: Some(68),
                ..ProgressSnapshot::default()
            },
        );
        assert_eq!(
            registry.get("db-1").unwrap().dependency_write_progress.unwrap().done,
            3,
            "分子不许倒退"
        );

        lane.store(70, Ordering::Relaxed);
        copy(registry, "db-1", progress.snapshot());
        let row = registry.get("db-1").unwrap();
        assert_eq!(row.dependency_write_progress.unwrap().done, 68, "封顶在总数");
        assert_eq!(row.data_progress, None, "数据那一格不跟着动");
    }

    /// 一根被数两次、写者多报几条：分子都封顶在分母，面板上不会出现超过 100% 的条。
    #[test]
    fn the_snapshot_never_runs_past_the_total() {
        let lane = Arc::new(AtomicU64::new(0));
        let progress = IngestProgress::default();
        progress.track_data_lane(lane.clone());
        lane.store(90, Ordering::Relaxed);
        progress.add_data_done(20);
        assert_eq!(progress.snapshot().data_done, 110, "分母还没有时照实报");
        progress.set_data_total(100);
        progress.set_data_total(5);
        progress.set_model_total(3);
        progress.track_model_lane(Arc::new(AtomicU64::new(3)));
        progress.model_failed(1);
        let snapshot = progress.snapshot();
        assert_eq!(snapshot.data_total, Some(100), "总数只认头一次");
        assert_eq!(snapshot.data_done, 100);
        assert_eq!(
            (snapshot.model_done, snapshot.model_failed),
            (3, 1),
            "完成 = 成 + 败，封顶在总数"
        );
    }

    /// 叶子那条流认领到，父层补缺那条认领不到。
    #[test]
    fn only_the_first_stream_counts() {
        let progress = IngestProgress::default();
        assert!(progress.claim_data_stream());
        assert!(!progress.claim_data_stream());
    }

    /// 作用域之外拿不到计数（命令行 / 预览走到这里是空操作）；作用域里拿到的就是传进去的那一份。
    #[tokio::test]
    async fn the_counts_live_only_inside_the_scope() {
        assert!(current().is_none());
        let progress = Arc::new(IngestProgress::default());
        let seen = scoped(progress.clone(), async { current() }).await;
        assert!(seen.is_some_and(|seen| Arc::ptr_eq(&seen, &progress)));
        assert!(current().is_none());
    }

    /// 任务之外没有采样器：计数照数，任何任务行都不动。
    #[tokio::test]
    async fn outside_a_task_nothing_is_copied() {
        let registry = registry_with_row("db-2");
        let run = Run::start_on(
            registry,
            None,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(2)),
        );
        run.progress().set_model_total(4);
        drop(run);
        let row = registry.get("db-2").unwrap();
        assert_eq!((row.units_done, row.total_units), (None, None));
    }

    /// 任务里：采样器在跑的时候就把数抄进行（不等收尾），drop 时再抄最后一次。
    #[tokio::test(flavor = "multi_thread")]
    async fn the_sampler_copies_while_running_and_once_more_at_the_end() {
        let registry = registry_with_row("db-3");
        let lane = Arc::new(AtomicU64::new(0));
        let model_lane = Arc::new(AtomicU64::new(0));
        let run = Run::start_on(
            registry,
            Some("db-3".to_owned()),
            lane.clone(),
            Arc::new(AtomicU64::new(0)),
            model_lane.clone(),
        );
        let progress = run.progress();
        progress.set_data_total(1000);
        lane.store(250, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        while registry
            .get("db-3")
            .unwrap()
            .data_progress
            .is_none_or(|data| data.done < 250)
        {
            assert!(Instant::now() < deadline, "采样器 5 s 内没有抄进任务行");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        lane.store(1000, Ordering::Relaxed);
        progress.set_model_total(8);
        model_lane.store(7, Ordering::Relaxed);
        progress.model_failed(1);
        drop(run);
        let row = registry.get("db-3").unwrap();
        let data = row.data_progress.unwrap();
        assert_eq!(
            (data.done, data.total, data.unit),
            (1000, Some(1000), "elements")
        );
        assert_eq!(
            (row.units_done, row.total_units, row.units_failed),
            (Some(8), Some(8), Some(1))
        );
    }
}
