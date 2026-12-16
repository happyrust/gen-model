//! 每库双水位的一致性判决宿主层（纯模型、状态裁决与统计已迁至 `aios_increment::consistency`）。

use aios_surreal_compat::TakeSerde;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use serde::Deserialize;
use surrealdb::{Surreal, engine::any::Any};

pub use aios_increment::consistency::{
    ConsistencyObservation, ConsistencySummary, ConsistencyVerdict, NotJudgedReason, RootCensus,
    RootQuadrants, VerdictColumns, summarize, summarize_states, verdict,
};

use crate::store_ops::dbnum_state::DbnumState;
use crate::model_domain::model_root_ledger::LedgerCensus;
use crate::options::DataFace;

impl From<LedgerCensus> for RootCensus {
    fn from(census: LedgerCensus) -> Self {
        Self::new(census.settled, census.chasing, census.abandoned)
    }
}

/// 任务收尾那一刻的判决：结合单位执行状态与双水位裁决。
pub fn task_verdict(
    row: &DbnumState,
    units: &[crate::runtime_exec::batch_types::ModelUnitResult],
    data_face: DataFace,
) -> ConsistencyVerdict {
    use crate::runtime_exec::batch_types::UnitGenStatus;
    let generated = units
        .iter()
        .filter(|unit| unit.status == UnitGenStatus::Generated)
        .count() as u32;
    let chasing = units.len() as u32 - generated;
    let census = RootCensus::new(generated, chasing, 0);
    verdict(row, &census, data_face)
}

#[derive(Debug, Deserialize)]
struct WatermarkRow {
    dbnum: u32,
    #[serde(default)]
    db_type: Option<String>,
    #[serde(default)]
    applied_sesno: Option<i32>,
    #[serde(default)]
    model_sesno: Option<i32>,
    #[serde(default)]
    model_sesno_time: Option<String>,
    #[serde(default)]
    model_settled_at: Option<String>,
    #[serde(default)]
    model_lazy_roots: Option<u32>,
    #[serde(default)]
    model_dead_roots: Option<u32>,
    #[serde(default)]
    model_roots_observed_at: Option<i32>,
}

impl From<WatermarkRow> for DbnumState {
    fn from(row: WatermarkRow) -> Self {
        let applied_sesno = row.applied_sesno.unwrap_or_default();
        Self {
            dbnum: row.dbnum,
            db_type: row.db_type.unwrap_or_default(),
            applied_sesno,
            model_sesno: row.model_sesno.unwrap_or_default(),
            model_sesno_time: row.model_sesno_time,
            model_settled_at: row.model_settled_at,
            model_lazy_roots: row.model_lazy_roots,
            model_dead_roots: row.model_dead_roots,
            model_roots_observed_at: row.model_roots_observed_at,
            initialized: applied_sesno > 0,
            ..Default::default()
        }
    }
}

type CensusSnapshot = (BTreeMap<u32, DbnumState>, BTreeMap<u32, RootCensus>);

async fn watermark_states(db: &Surreal<Any>) -> anyhow::Result<BTreeMap<u32, DbnumState>> {
    let mut response = db
        .query(
            "SELECT dbnum, db_type, applied_sesno, model_sesno, model_sesno_time, \
             IF model_settled_at != NONE THEN type::string(model_settled_at) ELSE NONE END AS model_settled_at, \
             model_lazy_roots, model_dead_roots, model_roots_observed_at FROM dbnum_watermark;",
        )
        .await
        .context("read dbnum consistency watermarks")?
        .check()
        .context("check dbnum consistency watermark query")?;
    let rows: Vec<WatermarkRow> = response.take_serde(0).context("decode consistency watermarks")?;
    Ok(rows.into_iter().map(|row| (row.dbnum, row.into())).collect())
}

async fn states_and_census(db: &Surreal<Any>) -> anyhow::Result<CensusSnapshot> {
    let states = watermark_states(db).await?;
    let census = crate::model_domain::model_root_ledger::census_all()
        .into_iter()
        .map(|(dbnum, census)| (dbnum, RootCensus::from(census)))
        .collect();
    Ok((states, census))
}

pub async fn verdict_for(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<ConsistencyVerdict> {
    let (states, census) = states_and_census(db).await?;
    let row = states.get(&dbnum).cloned().unwrap_or_else(|| DbnumState {
        dbnum,
        ..Default::default()
    });
    Ok(verdict(
        &row,
        census.get(&dbnum).unwrap_or(&RootCensus::default()),
        crate::options::data_face(),
    ))
}

pub async fn verdicts_for_all(
    db: &Surreal<Any>,
    dbnums: &BTreeSet<u32>,
) -> anyhow::Result<BTreeMap<u32, ConsistencyVerdict>> {
    Ok(observations_for_all(db, dbnums)
        .await?
        .into_iter()
        .map(|(dbnum, observation)| (dbnum, observation.verdict))
        .collect())
}

pub async fn observations_for_all(
    db: &Surreal<Any>,
    dbnums: &BTreeSet<u32>,
) -> anyhow::Result<BTreeMap<u32, ConsistencyObservation>> {
    let (states, census) = states_and_census(db).await?;
    let face = crate::options::data_face();
    Ok(dbnums
        .iter()
        .copied()
        .map(|dbnum| {
            let row = states.get(&dbnum).cloned().unwrap_or_else(|| DbnumState {
                dbnum,
                ..Default::default()
            });
            let result = verdict(
                &row,
                census.get(&dbnum).unwrap_or(&RootCensus::default()),
                face,
            );
            (
                dbnum,
                ConsistencyObservation {
                    applied_sesno: row.applied_sesno,
                    initialized: row.initialized,
                    verdict: result,
                },
            )
        })
        .collect())
}

pub async fn health_summary(
    db: &Surreal<Any>,
    increment: &super::increment_host::IncrementHost,
) -> anyhow::Result<ConsistencySummary> {
    let (states, census) = states_and_census(db).await?;
    Ok(summarize_states(
        &states,
        &census,
        crate::options::data_face(),
        |dbnum| increment.watch_admits(dbnum),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bulk_census_separates_abandoned_roots_but_keeps_strict_verdict_lagging() {
        use crate::model_domain::model_root_ledger as ledger;
        use aios_core::RefU64;
        use surrealdb::engine::any::connect;
        const A: u32 = 993_000;
        const B: u32 = 993_001;
        const C: u32 = 993_002;
        let r = |id: u32| aios_core::RefnoEnum::from(RefU64::from_two_nums(993_000, id));
        ledger::forget_dbnum(A);
        ledger::forget_dbnum(B);
        ledger::forget_dbnum(C);
        ledger::record_generated(A, r(1), "BRAN", 26);
        ledger::record_failed(A, r(2), "BRAN", 26, "boom");
        ledger::record_refused(A, r(3), "PANE", 26, "no root");
        ledger::record_failed(B, r(4), "EQUI", 20, "boom");
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("dual_watermark_census")
            .await
            .unwrap();
        db.query(format!(
            "CREATE dbnum_watermark:{A} SET dbnum={A}, db_type='DESI', applied_sesno=26, model_sesno=26;\
             CREATE dbnum_watermark:{B} SET dbnum={B}, db_type='DESI', applied_sesno=20, model_sesno=10;\
             CREATE dbnum_watermark:{C} SET dbnum={C}, db_type='DESI', applied_sesno=0, model_sesno=0;"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        let (states, census) = states_and_census(&db).await.unwrap();
        assert_eq!(census[&A], RootCensus::new(1, 1, 1));
        assert_eq!(census[&B], RootCensus::new(0, 1, 0));
        assert!(!census.contains_key(&C), "账本没有这一页");
        let verdicts = states
            .iter()
            .map(|(&dbnum, row)| {
                (
                    dbnum,
                    verdict(
                        row,
                        census.get(&dbnum).unwrap_or(&RootCensus::default()),
                        DataFace::Ingest,
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert!(matches!(verdicts[&A], ConsistencyVerdict::Lagging { .. }));
        assert!(matches!(verdicts[&B], ConsistencyVerdict::Lagging { .. }));
        assert!(matches!(verdicts[&C], ConsistencyVerdict::NotJudged { .. }));
        ledger::record_generated(A, r(2), "BRAN", 26);
        let (_, census) = states_and_census(&db).await.unwrap();
        assert_eq!(census[&A], RootCensus::new(2, 0, 1));
        ledger::forget_dbnum(A);
        ledger::forget_dbnum(B);
        ledger::forget_dbnum(C);
    }

    #[tokio::test]
    async fn health_summary_ignores_non_model_databases() {
        use crate::model_domain::model_root_ledger as ledger;
        use surrealdb::engine::any::connect;
        const DESI: u32 = 993_010;
        const DICT: u32 = 993_011;
        ledger::forget_dbnum(DESI);
        ledger::record_generated(
            DESI,
            aios_core::RefnoEnum::from(aios_core::RefU64::from_two_nums(993_010, 1)),
            "BRAN",
            26,
        );
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("dual_watermark_health_scope")
            .await
            .unwrap();
        db.query(format!(
            "CREATE dbnum_watermark:{DESI} SET dbnum={DESI}, db_type='DESI', applied_sesno=26, model_sesno=26;\
             CREATE dbnum_watermark:{DICT} SET dbnum={DICT}, db_type='DICT', applied_sesno=12, model_sesno=0;"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        let (states, census) = states_and_census(&db).await.unwrap();
        let summary = summarize_states(&states, &census, DataFace::Ingest, |_| true);
        assert_eq!(summary.judged, 1);
        assert_eq!(summary.in_sync, 1);
        assert_eq!(summary.lagging, 0);
        ledger::forget_dbnum(DESI);
    }
}
