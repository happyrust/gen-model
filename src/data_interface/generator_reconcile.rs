//! 生成器身份核对（GitHub #73）：水位行的库级落款 `dbnum_watermark.model_generator` ↔ 本进程的生成器指纹。
//! 库级水位 `model_sesno` 追平的库在启动 / `update/execute` 时一根都不碰（ADR-079：两枚水位就是全部的持久证据），
//! 逐根回执里的 `generator_fingerprint` 再准也拦不住它——换了 e3d-model（几何修复）之后旧行照用，直到有人手打
//! `model/rebuild`（#73 的 1112 / 7997 / 7999 / 7329 就是这样留下的）。这里给水位行补上「这个库的几何是哪一版生成器
//! 算的」，不一致就整库排 `ModelOnly` 起点 0（与 `model_rebuild::start` 同一条任务形状，由 worker 照常跑；收尾盖
//! `model_sesno` 时把新指纹一并盖上，`task_end::render_watermark_update`）。
//! 两个入口：启动复核（`startup_reconcile`，与模型水位核对同一个循环，判决与本入口共用 [`generator_stale_libraries`]）；
//! `update/execute`（[`reconcile_generator_now`]，与目录版本核对对称地另起任务跑一次）。旧行没有这一列（`None`）
//! 也算不一致——那正是换过 vendor 却从没按新口径整库算过的库。开关 `model_rebuild_on_generator_change`（默认开）
//! 关着时只点名不排工。落款读不到（库抖动）这一轮不按生成器排——不许一次读失败把每个库都排一遍。

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use serde::Serialize;

use crate::data_interface::dbnum_state::{self, DbnumState};
use aios_increment::reconcile::{
    StartupModelRecoveryPlan, generator_stale_libraries, model_only_batch,
};

/// 本进程的生成器指纹（`fast_model::generator_identity`）。
pub fn current_generator() -> &'static str {
    crate::fast_model::generator_identity::generator_fingerprint()
}

/// 水位行上的库级生成器落款：`dbnum → model_generator`。只选两列、不经水位镜像（镜像行没有这一格，读一次表就够）；
/// 盖过模型水位的库才有意义，没盖过的不收。
pub(crate) async fn stamped_generators() -> anyhow::Result<BTreeMap<u32, Option<String>>> {
    aios_increment::dbnum_state::stamped_generators_on(&aios_core::SUL_DB).await
}

/// 一次运行期核对的回执（`/health.generator_reconcile`，与 `catalogue_reconcile` 同款）。
#[derive(Debug, Clone, Serialize, Default)]
pub struct GeneratorReconcile {
    /// 谁触发的：`update-execute`。
    pub origin: &'static str,
    /// 本进程的生成器指纹。
    pub current: String,
    /// 开关 `model_rebuild_on_generator_change`。
    pub enabled: bool,
    /// 核对过的 DESI 库数（当前 MDB 里、监听域内、盖过模型水位的）。
    pub examined: usize,
    /// 落款与本进程指纹不一致的库（升序），含旧行没有落款的。
    pub stale: Vec<u32>,
    /// 本次为之新排了 `ModelOnly` 起点 0 的库。
    pub enqueued: Vec<u32>,
    /// 已有排队行覆盖（并进去了）的库。
    pub already_covered: Vec<u32>,
    /// 取不到文件最新 / 排队失败，这次没排的库；原因在日志里。
    pub skipped: Vec<u32>,
    /// 落款读不到 / 登记表读不到时的原因；那一轮一库都不排。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub elapsed_ms: u64,
    pub finished_at: String,
}

static LAST: LazyLock<Mutex<Option<GeneratorReconcile>>> = LazyLock::new(|| Mutex::new(None));

/// 最近一次运行期核对的回执；没跑过是 `null`。
pub fn snapshot() -> serde_json::Value {
    LAST.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|receipt| serde_json::to_value(receipt).ok())
        .unwrap_or(serde_json::Value::Null)
}

fn finish(mut receipt: GeneratorReconcile, started: std::time::Instant) -> GeneratorReconcile {
    receipt.elapsed_ms = started.elapsed().as_millis() as u64;
    receipt.finished_at = chrono::Utc::now().to_rfc3339();
    *LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(receipt.clone());
    receipt
}

async fn execute_generator_reconcile<F, Fut>(
    increment: &crate::data_interface::increment_host::IncrementHost,
    origin: &'static str,
    current: &str,
    enabled: bool,
    design: &std::collections::BTreeSet<u32>,
    registered: &BTreeMap<u32, DbnumState>,
    stamped: &BTreeMap<u32, Option<String>>,
    mut lookup_source: F,
) -> GeneratorReconcile
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<
        Output = anyhow::Result<crate::data_interface::model_source::SourceVersion>,
    >,
{
    let mut receipt = GeneratorReconcile {
        origin,
        current: current.to_string(),
        enabled,
        ..Default::default()
    };
    let (examined, stale) = generator_stale_libraries(
        design,
        registered,
        |dbnum| increment.watch_admits(dbnum),
        current,
        stamped,
    );
    receipt.examined = examined;
    for dbnum in stale {
        receipt.stale.push(dbnum);
        if !enabled {
            continue;
        }
        let state = &registered[&dbnum];
        let source = match lookup_source(dbnum).await {
            Ok(source) => source,
            Err(error) => {
                println!(
                    "生成器核对（{origin}）跳过 dbnum={dbnum}（这次没排，下次执行再核）: {error:#}"
                );
                receipt.skipped.push(dbnum);
                continue;
            }
        };
        let outcome = increment.enqueue(
            &model_only_batch(state, StartupModelRecoveryPlan::GENERATOR_CHANGED, source.file),
            false,
        );
        println!(
            "生成器核对已排整库重排 dbnum={dbnum} model=0→{} intent={} outcome={:?} task={}",
            state.applied_sesno, outcome.info.intent, outcome.outcome, outcome.info.task_id
        );
        match outcome.outcome {
            crate::data_interface::increment_host::Enqueued::New => receipt.enqueued.push(dbnum),
            _ => receipt.already_covered.push(dbnum),
        }
    }
    receipt
}

/// 运行期入口（`update/execute`）：读登记表与落款，对当前 MDB 里、监听域内、盖过模型水位的 DESI 库逐个判，
/// 不一致的排 `ModelOnly` 起点 0。回执存进 [`snapshot`]。
pub async fn reconcile_generator_now(
    increment: &crate::data_interface::increment_host::IncrementHost,
    origin: &'static str,
) -> GeneratorReconcile {
    let started = std::time::Instant::now();
    let current = current_generator();
    let enabled = crate::options::model_rebuild_on_generator_change();
    let mut receipt = GeneratorReconcile {
        origin,
        current: current.to_string(),
        enabled,
        ..Default::default()
    };
    let registered = match dbnum_state::list_registered().await {
        Ok(rows) => rows
            .into_iter()
            .map(|state| (state.dbnum, state))
            .collect::<BTreeMap<_, _>>(),
        Err(error) => {
            println!("生成器核对（{origin}）：读不到 DBNUM 注册表，本次一库都不排: {error:#}");
            receipt.error = Some(format!("registry: {error:#}"));
            return finish(receipt, started);
        }
    };
    let stamped = match stamped_generators().await {
        Ok(map) => map,
        Err(error) => {
            println!("生成器核对（{origin}）：读不到水位行的生成器落款，本次一库都不排: {error:#}");
            receipt.error = Some(format!("stamps: {error:#}"));
            return finish(receipt, started);
        }
    };
    let design = match crate::data_interface::startup_reconcile::current_mdb_design_dbnums().await {
        Ok(set) => set,
        Err(error) => {
            println!(
                "生成器核对（{origin}）：读不到当前 MDB 的 DESI 成员名单，本次一库都不排: {error:#}"
            );
            receipt.error = Some(format!("mdb members: {error:#}"));
            return finish(receipt, started);
        }
    };
    let receipt = execute_generator_reconcile(
        increment,
        origin,
        current,
        enabled,
        &design,
        &registered,
        &stamped,
        |dbnum| async move {
            tokio::task::spawn_blocking(move || {
                crate::data_interface::model_source::latest_source_version(dbnum)
            })
            .await
            .map_err(|error| anyhow::anyhow!("读文件最新会话的阻塞任务异常: {error}"))?
        },
    )
    .await;
    if receipt.stale.is_empty() {
        println!(
            "[{origin}] 生成器核对：{} 个库的库级生成器落款都与本进程一致（{}）",
            receipt.examined,
            crate::build_info::vendor_build_ids()
        );
    } else {
        println!(
            "[{origin}] 生成器核对：{} 个库的库级生成器落款与本进程不一致 dbnum={:?}（{}）；{}：新排 {:?}、并进已排队行 {:?}、没排 {:?}",
            receipt.stale.len(),
            receipt.stale,
            crate::build_info::vendor_build_ids(),
            if enabled {
                "已按整库重排处理"
            } else {
                "开关 model_rebuild_on_generator_change 关着，只点名"
            },
            receipt.enqueued,
            receipt.already_covered,
            receipt.skipped
        );
    }
    finish(receipt, started)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 排工只排任务，不自己动库：不改水位、不清库、不删模型——与 `model_rebuild::start` 同一条纪律。
    #[test]
    fn the_reconcile_only_enqueues_model_only_tasks_and_never_mutates_the_database() {
        let source = include_str!("generator_reconcile.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        assert!(production.contains("model_only_batch("));
        assert!(production.contains("increment.enqueue("));
        for forbidden in ["UPDATE dbnum_watermark", "DELETE", "wipe_dbnum", "REMOVE"] {
            assert!(!production.contains(forbidden), "{forbidden}");
        }
        assert!(
            production.contains("stamped_generators_on("),
            "落款读取委派给 dbnum_state"
        );
    }

    #[tokio::test]
    async fn generator_reconcile_execution_enqueues_stale_libraries_and_tracks_covered_and_skipped() {
        use std::collections::BTreeSet;
        let increment = crate::data_interface::increment_host::IncrementHost::for_tests();
        let make = |dbnum: u32, model: i32| DbnumState {
            dbnum,
            owner_project: "AMS".to_owned(),
            db_type: "DESI".to_owned(),
            file_name: format!("ams{dbnum}_0001"),
            applied_sesno: 26,
            file_latest_sesno: 26,
            model_sesno: model,
            ..Default::default()
        };
        let registered: BTreeMap<u32, DbnumState> = [
            make(8000, 26), // 旧落款：应入队
            make(8001, 26), // 缺落款：应入队
            make(8002, 26), // 查源报错：应 skipped
            make(8003, 26), // 一致：不动
            make(8004, 0),  // 未盖模型水位：不归生成器核对
        ]
        .into_iter()
        .map(|state| (state.dbnum, state))
        .collect();
        let design: BTreeSet<u32> = [8000, 8001, 8002, 8003, 8004].into_iter().collect();
        let stamped: BTreeMap<u32, Option<String>> = [
            (8000, Some("gen-v1".to_owned())),
            (8002, Some("gen-v1".to_owned())),
            (8003, Some("gen-v2".to_owned())),
        ]
        .into_iter()
        .collect();
        let lookup = |dbnum: u32| async move {
            if dbnum == 8002 {
                anyhow::bail!("missing source");
            }
            Ok(crate::data_interface::model_source::SourceVersion {
                dbnum,
                db_type: "DESI".to_owned(),
                file: std::path::PathBuf::from(format!("/ams/ams{dbnum}_0001")),
                sesno: 26,
                session_time: None,
            })
        };

        let first = execute_generator_reconcile(
            &increment,
            "update-execute",
            "gen-v2",
            true,
            &design,
            &registered,
            &stamped,
            lookup,
        )
        .await;
        assert_eq!(first.examined, 4);
        assert_eq!(first.stale, vec![8000, 8001, 8002]);
        assert_eq!(first.enqueued, vec![8000, 8001]);
        assert!(first.already_covered.is_empty());
        assert_eq!(first.skipped, vec![8002]);

        let rows: BTreeMap<u32, _> = increment.snapshot().into_iter().map(|row| (row.dbnum, row)).collect();
        assert_eq!(rows[&8000].model_start_sesno, Some(0));
        assert_eq!(rows[&8001].model_start_sesno, Some(0));

        let second = execute_generator_reconcile(
            &increment,
            "update-execute",
            "gen-v2",
            true,
            &design,
            &registered,
            &stamped,
            lookup,
        )
        .await;
        assert!(second.enqueued.is_empty());
        assert_eq!(second.already_covered, vec![8000, 8001]);
        assert_eq!(second.skipped, vec![8002]);

        let fresh = crate::data_interface::increment_host::IncrementHost::for_tests();
        let disabled = execute_generator_reconcile(
            &fresh,
            "update-execute",
            "gen-v2",
            false,
            &design,
            &registered,
            &stamped,
            lookup,
        )
        .await;
        assert_eq!(disabled.stale, vec![8000, 8001, 8002]);
        assert!(disabled.enqueued.is_empty() && disabled.skipped.is_empty());
        assert!(fresh.snapshot().is_empty());
    }
}
