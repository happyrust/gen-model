//! Room reference failures are independent of the geometry watermark.
//! The current store is project-scoped. Keep a durable obligation until a
//! successful recompute of this revision, including across process restarts.
use super::resident::RoomReferenceRefresh;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};
use surrealdb::{Surreal, engine::any::Any};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Debt {
    dbnum: u32,
    target: i32,
    revision: String,
    reason: String,
    since: i64,
    retry_at: i64,
    #[serde(skip)]
    unsaved: bool,
}
#[derive(Default)]
struct State {
    epoch: u64,
    shared_unverified: bool,
    rows: BTreeMap<u32, Debt>,
}
static STATE: LazyLock<RwLock<State>> = LazyLock::new(Default::default);
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Check before and after async reads. A failure followed by recovery while a
/// response is in flight must invalidate that response as well.
pub struct Visibility {
    dbnum: Option<u32>,
    epoch: u64,
}

impl Visibility {
    pub fn current(&self) -> bool {
        let s = STATE.read().unwrap_or_else(|e| e.into_inner());
        self.epoch == s.epoch
            && !s.shared_unverified
            && self
                .dbnum
                .map_or_else(|| s.rows.is_empty(), |n| !s.rows.contains_key(&n))
    }
}
pub fn global_visibility() -> Visibility {
    Visibility {
        dbnum: None,
        epoch: STATE.read().unwrap_or_else(|e| e.into_inner()).epoch,
    }
}
pub fn visibility(n: u32) -> Visibility {
    Visibility {
        dbnum: Some(n),
        ..global_visibility()
    }
}
pub(crate) fn reason(dbnum: u32) -> Option<String> {
    let s = STATE.read().unwrap_or_else(|e| e.into_inner());
    s.rows
        .get(&dbnum)
        .map(|row| row.reason.clone())
        .or_else(|| {
            s.shared_unverified
                .then(|| "共享房间参照待核对".to_string())
        })
}
pub fn pending(dbnum: u32) -> bool {
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.shared_unverified || state.rows.contains_key(&dbnum)
}
pub fn any_pending() -> bool {
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    state.shared_unverified || !state.rows.is_empty()
}
pub(crate) fn unverified() -> bool {
    STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .shared_unverified
}
pub(crate) fn targets() -> Vec<u32> {
    STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .keys()
        .copied()
        .collect()
}
pub(crate) fn revision(dbnum: u32) -> Option<String> {
    STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .get(&dbnum)
        .map(|row| row.revision.clone())
}
pub(crate) fn health() -> serde_json::Value {
    let s = STATE.read().unwrap_or_else(|e| e.into_inner());
    serde_json::json!({
        "shared_unverified":s.shared_unverified, "count":s.rows.len(),
        "not_persisted":s.rows.values().filter(|d|d.unsaved).count(),
        "dbnums":s.rows.keys().collect::<Vec<_>>(),
        "oldest_ms":s.rows.values().map(|v|v.since).min(),
        "retry_at_ms":s.rows.values().map(|v|v.retry_at).min(),
        "last_reason":s.rows.values().max_by_key(|v|v.retry_at).map(|v|&v.reason)
    })
}
async fn persist(db: &Surreal<Any>, row: &Debt) -> anyhow::Result<()> {
    let n = row.dbnum;
    db.query(format!(
        "BEGIN TRANSACTION;
        UPSERT room_refresh_debt:{n} CONTENT $debt;
        UPDATE dbnum_watermark:{n} SET model_room_generation = NONE;
        COMMIT TRANSACTION;"
    ))
    .bind(("debt", row.clone()))
    .await?
    .check()?;
    Ok(())
}
async fn read_all(db: &Surreal<Any>) -> anyhow::Result<Vec<Debt>> {
    Ok(db
        .query("SELECT * FROM room_refresh_debt")
        .await?
        .check()?
        .take(0)?)
}
pub(crate) async fn restore() -> anyhow::Result<()> {
    if !crate::options::store_mode().is_durable() || !crate::options::room_membership() {
        return Ok(());
    }
    let _guard = SERIAL.lock().await;
    let rows = read_all(&aios_core::SUL_DB).await?;
    let mut s = STATE.write().unwrap_or_else(|e| e.into_inner());
    for row in rows {
        s.rows.insert(row.dbnum, row);
    }
    s.shared_unverified = !s.rows.is_empty();
    Ok(())
}
// Serialize the observation and its publication, not just the database write.
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(crate) async fn refresh(dbnum: u32, target: i32) -> RoomReferenceRefresh {
    let _turn = REFRESH.lock().await;
    let injected = crate::e3d_direct::primitives::test_hook_var("AIOS_TEST_ROOM_REFERENCE_HOLD")
        .is_some_and(|value| value == dbnum.to_string());
    let result = if injected {
        RoomReferenceRefresh::Failed {
            error: "测试钩：房间参照暂不可核对".into(),
            kept_previous: true,
        }
    } else {
        super::resident::refresh_before_task().await
    };
    note_refresh(dbnum, target, &result).await;
    if target > 0 && pending(dbnum) {
        super::recompute::trigger_immediate_debt_sweep();
    }
    result
}
async fn note_refresh(dbnum: u32, target: i32, result: &RoomReferenceRefresh) {
    use RoomReferenceRefresh::*;
    if !crate::options::room_membership() {
        return;
    }
    let _guard = SERIAL.lock().await;
    let (error, delay) = match result {
        Failed { error, .. } => (error, 1000),
        Deferred {
            error, retry_in_ms, ..
        } => (error, (*retry_in_ms).min(600_000) as i64),
        Rebuilt { .. } | Unchanged { .. } => {
            let mut s = STATE.write().unwrap_or_else(|e| e.into_inner());
            s.shared_unverified = false;
            if !crate::options::store_mode().is_durable() {
                // Read-through memberships are recomputed on demand.
                s.rows.clear();
            }
            return;
        }
        NotApplicable => return,
    };
    let now = chrono::Utc::now().timestamp_millis();
    let row = {
        let mut s = STATE.write().unwrap_or_else(|e| e.into_inner());
        s.shared_unverified = true;
        s.epoch = s.epoch.wrapping_add(1);
        let previous = s.rows.get(&dbnum);
        let row = Debt {
            dbnum,
            target: target.max(previous.map_or(0, |d| d.target)),
            revision: format!(
                "{}-{}-{}",
                crate::store_ops::task_registry::TaskRegistry::new_task_id("room"),
                std::process::id(),
                now
            ),
            reason: error.chars().take(400).collect(),
            since: previous.map_or(now, |d| d.since),
            retry_at: now + delay,
            unsaved: crate::options::store_mode().is_durable(),
        };
        s.rows.insert(dbnum, row.clone());
        row
    };
    if crate::options::store_mode().is_durable() {
        if let Err(e) = flush_row(&aios_core::SUL_DB, &row).await {
            log::error!("dbnum={dbnum} 房间欠账持久化失败，保持未核对: {e:#}");
        }
        crate::store_ops::dbnum_state::invalidate_mirrored(dbnum);
    }
}
async fn flush_row(db: &Surreal<Any>, row: &Debt) -> anyhow::Result<()> {
    persist(db, row).await?;
    if let Some(saved) = STATE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .get_mut(&row.dbnum)
        && saved.revision == row.revision
    {
        saved.unsaved = false;
    }
    Ok(())
}

/// Called by both the primary tail and its marker-only fallback. If the
/// initial write failed, a crash must leave the writing marker recoverable.
pub(crate) async fn ensure_recorded(db: &Surreal<Any>, n: u32) -> anyhow::Result<()> {
    if !pending(n) {
        return Ok(());
    }
    let _guard = SERIAL.lock().await;
    let row = STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .get(&n)
        .filter(|d| d.unsaved)
        .cloned();
    if let Some(row) = row {
        flush_row(db, &row).await?;
    }
    Ok(())
}

pub(crate) fn next_retry() -> Option<std::time::Duration> {
    let state = STATE.read().unwrap_or_else(|e| e.into_inner());
    if !state.shared_unverified {
        return None;
    }
    let due = state.rows.values().map(|d| d.retry_at).min()?;
    let now = chrono::Utc::now().timestamp_millis();
    Some(std::time::Duration::from_millis(
        due.saturating_sub(now).max(1000) as u64,
    ))
}

pub(crate) async fn retry_reference() -> bool {
    if !unverified() {
        return true;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let first = STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .rows
        .values()
        .filter(|row| row.retry_at <= now)
        .min_by_key(|row| row.retry_at)
        .map(|row| row.dbnum);
    if let Some(n) = first {
        refresh(n, 0).await;
    }
    !unverified()
}

async fn clear_on(db: &Surreal<Any>, n: u32, rev: &str, generation: &str) -> anyhow::Result<bool> {
    let mut result=db.query(format!(
        "BEGIN TRANSACTION;
         LET $debt = (SELECT * FROM ONLY room_refresh_debt:{n});
         IF $debt.revision = $rev AND (dbnum_watermark:{n}.model_sesno ?? 0) >= $debt.target
            AND (dbnum_watermark:{n}.applied_sesno ?? 0) >= $debt.target {{
             UPDATE dbnum_watermark:{n} SET model_room_generation=$generation, model_room_stray_generations=[];
             DELETE room_refresh_debt:{n} WHERE revision=$rev;
             RETURN true;
         }} ELSE {{ RETURN false; }};
         COMMIT TRANSACTION;"
    )).bind(("rev",rev.to_owned())).bind(("generation",generation.to_owned())).await?.check()?;
    let idx = result.num_statements().saturating_sub(1);
    Ok(result.take::<Option<bool>>(idx)?.unwrap_or(false))
}
pub(crate) async fn settle(n: u32, rev: &str, generation: &str) -> bool {
    let _guard = SERIAL.lock().await;
    if unverified()
        || revision(n).as_deref() != Some(rev)
        || super::resident::resident_room_generation().as_deref() != Some(generation)
    {
        return false;
    }
    if crate::options::store_mode().is_durable() {
        let dirty = STATE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .rows
            .get(&n)
            .filter(|d| d.unsaved)
            .cloned();
        if let Some(row) = dirty
            && flush_row(&aios_core::SUL_DB, &row).await.is_err()
        {
            return false;
        }
        match clear_on(&aios_core::SUL_DB, n, rev, generation).await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                log::warn!("dbnum={n} 房间核对未提交: {e:#}");
                return false;
            }
        }
        crate::store_ops::dbnum_state::invalidate_mirrored(n);
        crate::model::memory_store::ModelMemoryStore::global()
            .note_room_generation_stamped(n, Some(generation));
    }
    let mut s = STATE.write().unwrap_or_else(|e| e.into_inner());
    s.rows.remove(&n);
    s.epoch = s.epoch.wrapping_add(1);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn material_room_queries_check_the_reference_before_selecting_members() {
        fn visit(root: &std::path::Path) -> usize {
            let mut count = 0;
            for entry in std::fs::read_dir(root).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    count += visit(&path);
                } else if path.extension().is_some_and(|ext| ext == "surql") {
                    let sql = std::fs::read_to_string(&path).unwrap().to_lowercase();
                    for body in sql.split("define function ").skip(1) {
                        let code: String = body
                            .lines()
                            .filter(|line| {
                                !line.trim_start().starts_with("--")
                                    && !line.trim_start().starts_with("//")
                            })
                            .collect();
                        if let Some(index) = code
                            .find("fn::room_code(")
                            .or_else(|| code.find("fn::room_num_of("))
                        {
                            assert!(
                                code[..index].contains("fn::require_room_reference();"),
                                "{path:?}"
                            );
                            count += 1;
                        }
                    }
                }
            }
            count
        }
        assert!(
            visit(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rs_surreal/material_list")
            ) > 0
        );
    }

    #[tokio::test]
    async fn material_room_functions_reject_unsettled_assignments() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("room").use_db("materials").await.unwrap();
        let script = include_str!("../../rs_surreal/material_list/common.surql");
        let guard = script
            .split("DEFINE FUNCTION fn::require_room_reference()")
            .nth(1)
            .expect("材料表必须先核对当前房间参照")
            .split("\n};")
            .next()
            .unwrap();
        db.query(format!(
            "DEFINE FUNCTION fn::require_room_reference(){guard}\n}};"
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        let material = include_str!("../../rs_surreal/material_list/eq/eq_dz.surql");
        let body = material
            .split_once("DEFINE FUNCTION fn::eq_dz")
            .unwrap()
            .1
            .split_once("\n};")
            .unwrap()
            .0;
        db.query(format!("DEFINE FUNCTION fn::eq_dz{body}\n}};"))
            .await
            .unwrap()
            .check()
            .unwrap();
        db.query("RETURN fn::eq_dz([]);")
            .await
            .unwrap()
            .check()
            .unwrap();
        db.query("CREATE room_refresh_debt:8000 SET target = 727;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let err = db
            .query("RETURN fn::eq_dz([]);")
            .await
            .unwrap()
            .check()
            .unwrap_err();
        assert!(err.to_string().contains("room_reference_pending"), "{err}");
        db.query("DELETE room_refresh_debt:8000; RETURN fn::eq_dz([]);")
            .await
            .unwrap()
            .check()
            .unwrap();
    }

    #[tokio::test]
    async fn stale_recompute_cannot_hide_newer_debt_on_restart() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("room").use_db("pending").await.unwrap();
        let mut row = Debt {
            dbnum: 8000,
            target: 727,
            revision: "a".into(),
            reason: "probe".into(),
            since: 1,
            retry_at: 2,
            unsaved: false,
        };
        db.query("CREATE dbnum_watermark:8000 SET model_sesno=725, applied_sesno=727, model_room_generation='old'").await.unwrap().check().unwrap();
        persist(&db, &row).await.unwrap();
        row.revision = "b".into();
        persist(&db, &row).await.unwrap();
        assert_eq!(read_all(&db).await.unwrap()[0].revision, "b");
        assert!(!clear_on(&db, 8000, "b", "old").await.unwrap());
        db.query("UPDATE dbnum_watermark:8000 SET model_sesno=727")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(!clear_on(&db, 8000, "a", "valid").await.unwrap());
        assert!(clear_on(&db, 8000, "b", "valid").await.unwrap());
        assert!(read_all(&db).await.unwrap().is_empty());
    }
}
