use anyhow::Context;
use serde::{Deserialize, Serialize};
use surrealdb::{Surreal, engine::any::Any};

use crate::batch_queue::BatchIntent;
use crate::tree_idx_sql::{render_base_for_marker, render_no_base_for_marker, render_retire_state};

pub const WRITE_STATE_TABLE: &str = "dbnum_write_state";

pub const STATUS_WRITING: &str = "writing";
pub const STATUS_FINISHED: &str = "finished";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteIntent {
    Initialize,
    ApplyWindow,
    ModelOnly,
    RoomOnly,
    Reinitialize,
}

impl WriteIntent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::ApplyWindow => "apply_window",
            Self::ModelOnly => "model_only",
            Self::RoomOnly => "room_only",
            Self::Reinitialize => "reinitialize",
        }
    }

    pub fn from_str_or_apply_window(value: &str) -> Self {
        match value {
            "initialize" => Self::Initialize,
            "model_only" => Self::ModelOnly,
            "room_only" => Self::RoomOnly,
            "reinitialize" => Self::Reinitialize,
            _ => Self::ApplyWindow,
        }
    }

    pub const fn wipes_whole_dbnum(self) -> bool {
        matches!(self, Self::Initialize | Self::Reinitialize)
    }

    pub const fn writes_data_face(self) -> bool {
        matches!(
            self,
            Self::Initialize | Self::ApplyWindow | Self::Reinitialize
        )
    }

    pub const fn batch_intent(self) -> BatchIntent {
        match self {
            Self::Initialize | Self::Reinitialize => BatchIntent::Reinitialize,
            Self::ModelOnly => BatchIntent::ModelOnly,
            Self::ApplyWindow | Self::RoomOnly => BatchIntent::ApplyWindow,
        }
    }
}

pub const fn recovery_batch_intent(_interrupted: WriteIntent) -> BatchIntent {
    BatchIntent::Reinitialize
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteState {
    pub dbnum: u32,
    pub status: String,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub intent: WriteIntent,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl WriteState {
    pub fn is_writing(&self) -> bool {
        self.status == STATUS_WRITING
    }
}

#[derive(Debug, Deserialize)]
struct WriteStateRow {
    dbnum: u32,
    #[serde(default)]
    status: String,
    #[serde(default)]
    start_sesno: i32,
    #[serde(default)]
    end_sesno: i32,
    #[serde(default)]
    intent: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
}

impl From<WriteStateRow> for WriteState {
    fn from(row: WriteStateRow) -> Self {
        Self {
            dbnum: row.dbnum,
            status: row.status,
            start_sesno: row.start_sesno,
            end_sesno: row.end_sesno,
            intent: row
                .intent
                .as_deref()
                .map(WriteIntent::from_str_or_apply_window)
                .unwrap_or(WriteIntent::ApplyWindow),
            started_at: row.started_at,
            finished_at: row.finished_at,
        }
    }
}

pub fn render_mark_writing(
    dbnum: u32,
    start_sesno: i32,
    end_sesno: i32,
    intent: WriteIntent,
) -> String {
    let index_base = if intent == WriteIntent::ApplyWindow {
        render_base_for_marker(dbnum)
    } else {
        render_no_base_for_marker()
    };
    let retire_index = if intent.writes_data_face() {
        format!("\n{}", render_retire_state(dbnum))
    } else {
        String::new()
    };
    format!(
        "UPSERT {WRITE_STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, status = '{STATUS_WRITING}', \
         start_sesno = {start_sesno}, end_sesno = {end_sesno}, intent = '{}', {index_base}, \
         started_at = time::now(), finished_at = NONE, updated_at = time::now(), window_owner = NONE, prior_marker = NONE, prior_tree = NONE;{retire_index}",
        intent.as_str()
    )
}

pub fn render_mark_finished(dbnum: u32) -> String {
    format!(
        "UPDATE {WRITE_STATE_TABLE}:{dbnum} SET status = '{STATUS_FINISHED}', \
         finished_at = time::now(), updated_at = time::now(), window_owner = NONE, prior_marker = NONE, prior_tree = NONE;"
    )
}

pub fn render_clear(dbnum: u32) -> String {
    format!("DELETE {WRITE_STATE_TABLE}:{dbnum};")
}

/// Save the exact previous rows in the same transaction that retires the index.
/// Only an untouched, pre-business-write window may restore this checkpoint.
pub async fn begin_window_on(
    db: &Surreal<Any>, dbnum: u32, start: i32, end: i32, owner: &str,
) -> anyhow::Result<()> {
    let statement = render_mark_writing(dbnum, start, end, WriteIntent::ApplyWindow);
    db.query(format!(
        "BEGIN TRANSACTION;
         LET $prior = SELECT * FROM ONLY dbnum_write_state:{dbnum};
         IF $prior.status = 'writing' {{ THROW 'unresolved prior write' }};
         LET $tree = SELECT * FROM ONLY tree_idx_state:{dbnum};
         {statement}
         UPDATE dbnum_write_state:{dbnum} SET window_owner = $owner,
             prior_marker = $prior, prior_tree = $tree;
         COMMIT TRANSACTION;"
    )).bind(("owner",owner.to_owned())).await?.check()?;
    Ok(())
}

/// No change if the marker, data watermark or retired index has changed.
pub async fn restore_window_on(
    db: &Surreal<Any>, dbnum: u32, applied: i32, owner: &str,
) -> anyhow::Result<()> {
    db.query(format!(
        "BEGIN TRANSACTION;
         LET $m = SELECT * FROM ONLY dbnum_write_state:{dbnum};
         IF $m.status != 'writing' OR $m.intent != 'apply_window' OR $m.window_owner != $owner
            OR dbnum_watermark:{dbnum}.applied_sesno != {applied}
            OR record::exists(tree_idx_state:{dbnum}) {{ THROW 'unsafe window restore' }};
         IF $m.prior_tree != NONE {{ CREATE tree_idx_state:{dbnum} CONTENT $m.prior_tree }};
         IF $m.prior_marker = NONE {{ DELETE dbnum_write_state:{dbnum} }}
            ELSE {{ UPDATE dbnum_write_state:{dbnum} CONTENT $m.prior_marker }};
         COMMIT TRANSACTION;"
    )).bind(("owner",owner.to_owned())).await?.check()?;
    Ok(())
}

pub async fn mark_writing_on(
    db: &Surreal<Any>,
    dbnum: u32,
    start_sesno: i32,
    end_sesno: i32,
    intent: WriteIntent,
) -> anyhow::Result<()> {
    db.query(render_mark_writing(dbnum, start_sesno, end_sesno, intent))
        .await
        .with_context(|| format!("mark dbnum {dbnum} writing"))?
        .check()
        .with_context(|| format!("mark dbnum {dbnum} writing statement"))?;
    Ok(())
}

// Required because type::string(NONE) errors on SurrealKV when finished_at is unset on writing rows.
const TIME_COLUMNS: &str = "IF started_at = NONE THEN NONE ELSE type::string(started_at) END \
     AS started_at, \
     IF finished_at = NONE THEN NONE ELSE type::string(finished_at) END AS finished_at";

pub async fn clear_marker_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<()> {
    db.query(render_clear(dbnum))
        .await
        .with_context(|| format!("clear write state of dbnum {dbnum}"))?
        .check()
        .with_context(|| format!("clear write state of dbnum {dbnum} statement"))?;
    Ok(())
}

pub async fn load_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<WriteState>> {
    let mut response = db
        .query(format!(
            "SELECT dbnum, status, start_sesno, end_sesno, intent, {TIME_COLUMNS} \
             FROM {WRITE_STATE_TABLE}:{dbnum};"
        ))
        .await
        .with_context(|| format!("load write state of dbnum {dbnum}"))?
        .check()
        .with_context(|| format!("load write state of dbnum {dbnum} statement"))?;
    let rows: Vec<WriteStateRow> = response
        .take(0)
        .with_context(|| format!("decode write state of dbnum {dbnum}"))?;
    Ok(rows.into_iter().next().map(WriteState::from))
}

pub async fn writing_states_on(db: &Surreal<Any>) -> anyhow::Result<Vec<WriteState>> {
    let mut response = db
        .query(format!(
            "SELECT dbnum, status, start_sesno, end_sesno, intent, {TIME_COLUMNS} \
             FROM {WRITE_STATE_TABLE} WHERE status = '{STATUS_WRITING}' ORDER BY dbnum;"
        ))
        .await
        .context("scan writing dbnums")?
        .check()
        .context("scan writing dbnums statement")?;
    let rows: Vec<WriteStateRow> = response.take(0).context("decode writing dbnums")?;
    Ok(rows.into_iter().map(WriteState::from).collect())
}

pub async fn load_all_on(db: &Surreal<Any>) -> anyhow::Result<Vec<WriteState>> {
    let mut response = db
        .query(format!(
            "SELECT dbnum, status, start_sesno, end_sesno, intent, {TIME_COLUMNS} \
             FROM {WRITE_STATE_TABLE} ORDER BY dbnum;"
        ))
        .await
        .context("load write states")?
        .check()
        .context("load write states statement")?;
    let rows: Vec<WriteStateRow> = response.take(0).context("decode write states")?;
    Ok(rows.into_iter().map(WriteState::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database(label: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("write_state").use_db(label).await.unwrap();
        db
    }

    #[test]
    fn the_opening_statement_names_the_window_and_clears_the_previous_finish() {
        let sql = render_mark_writing(7997, 41, 43, WriteIntent::ApplyWindow);
        assert!(sql.contains("UPSERT dbnum_write_state:7997"), "{sql}");
        assert!(sql.contains("status = 'writing'"), "{sql}");
        assert!(sql.contains("start_sesno = 41"), "{sql}");
        assert!(sql.contains("end_sesno = 43"), "{sql}");
        assert!(sql.contains("intent = 'apply_window'"), "{sql}");
        assert!(
            sql.contains("finished_at = NONE"),
            "上一次的收尾时刻不许跟着这一次走: {sql}"
        );
    }

    #[test]
    fn the_opening_statement_notes_where_the_tree_index_stood_before_retiring_it() {
        let copy = "tree_idx_sesno = (SELECT VALUE sesno FROM ONLY tree_idx_state:7997 \
                    WHERE layout = 2 AND dangling = 0), tree_idx_rows = (SELECT VALUE rows FROM ONLY tree_idx_state:7997 \
                    WHERE layout = 2 AND dangling = 0)";
        let retire = "DELETE tree_idx_state:7997;";

        let window = render_mark_writing(7997, 41, 43, WriteIntent::ApplyWindow);
        let copied = window.find(copy).unwrap_or_else(|| panic!("{window}"));
        let retired = window.find(retire).unwrap_or_else(|| panic!("{window}"));
        assert!(copied < retired, "先抄后作废: {window}");

        for intent in [WriteIntent::Initialize, WriteIntent::Reinitialize] {
            let sql = render_mark_writing(7997, 0, 43, intent);
            assert!(
                sql.contains("tree_idx_sesno = NONE, tree_idx_rows = NONE"),
                "{sql}"
            );
            assert!(sql.contains(retire), "{sql}");
        }
        for intent in [WriteIntent::ModelOnly, WriteIntent::RoomOnly] {
            let sql = render_mark_writing(7997, 41, 41, intent);
            assert!(
                sql.contains("tree_idx_sesno = NONE, tree_idx_rows = NONE"),
                "{sql}"
            );
            assert!(!sql.contains("tree_idx_state"), "{sql}");
        }
    }

    #[test]
    fn only_one_statement_writes_finished_and_it_never_creates_the_row() {
        let sql = render_mark_finished(7997);
        assert_eq!(sql.matches("status = 'finished'").count(), 1, "{sql}");
        assert!(
            sql.starts_with("UPDATE dbnum_write_state:7997 SET"),
            "{sql}"
        );
        assert!(!sql.contains("UPSERT"), "{sql}");

        let production = include_str!("write_state.rs")
            .split_once("#[cfg(test)]")
            .expect("tests follow")
            .0;
        assert_eq!(
            production.matches("STATUS_FINISHED}'").count(),
            1,
            "本模块里只有 render_mark_finished 写得出 finished"
        );
    }

    #[test]
    fn a_writing_marker_of_any_intent_recovers_as_a_whole_dbnum_reinitialize() {
        for intent in [
            WriteIntent::Initialize,
            WriteIntent::Reinitialize,
            WriteIntent::ApplyWindow,
            WriteIntent::ModelOnly,
            WriteIntent::RoomOnly,
        ] {
            assert_eq!(
                recovery_batch_intent(intent),
                BatchIntent::Reinitialize,
                "{intent:?} 必须折成整库重建"
            );
        }
    }

    #[test]
    fn the_intent_decides_whether_the_rollback_wipes_and_which_batch_it_requeues() {
        assert!(WriteIntent::Initialize.wipes_whole_dbnum());
        assert!(WriteIntent::Reinitialize.wipes_whole_dbnum());
        for intent in [
            WriteIntent::ApplyWindow,
            WriteIntent::ModelOnly,
            WriteIntent::RoomOnly,
        ] {
            assert!(!intent.wipes_whole_dbnum(), "{intent:?}");
        }
        assert_eq!(
            WriteIntent::ModelOnly.batch_intent(),
            BatchIntent::ModelOnly
        );
        assert_eq!(
            WriteIntent::Initialize.batch_intent(),
            BatchIntent::Reinitialize
        );
        assert_eq!(
            WriteIntent::ApplyWindow.batch_intent(),
            BatchIntent::ApplyWindow
        );
        assert_eq!(
            WriteIntent::from_str_or_apply_window("who-knows"),
            WriteIntent::ApplyWindow
        );
        for intent in [
            WriteIntent::Initialize,
            WriteIntent::ApplyWindow,
            WriteIntent::ModelOnly,
            WriteIntent::RoomOnly,
            WriteIntent::Reinitialize,
        ] {
            assert_eq!(WriteIntent::from_str_or_apply_window(intent.as_str()), intent);
        }
    }

    #[tokio::test]
    async fn the_marker_round_trips_and_only_writing_rows_show_up_in_the_startup_scan() {
        let db = database("round_trip").await;
        mark_writing_on(&db, 7997, 41, 43, WriteIntent::ApplyWindow)
            .await
            .unwrap();
        mark_writing_on(&db, 8000, 0, 26, WriteIntent::Initialize)
            .await
            .unwrap();

        let state = load_on(&db, 7997).await.unwrap().expect("marker row");
        assert!(state.is_writing());
        assert_eq!((state.start_sesno, state.end_sesno), (41, 43));
        assert_eq!(state.intent, WriteIntent::ApplyWindow);
        assert!(state.started_at.is_some());
        assert_eq!(state.finished_at, None);

        assert_eq!(
            writing_states_on(&db)
                .await
                .unwrap()
                .iter()
                .map(|state| (state.dbnum, state.intent))
                .collect::<Vec<_>>(),
            vec![
                (7997, WriteIntent::ApplyWindow),
                (8000, WriteIntent::Initialize)
            ]
        );

        db.query(render_mark_finished(7997))
            .await
            .unwrap()
            .check()
            .unwrap();
        let closed = load_on(&db, 7997).await.unwrap().expect("marker row");
        assert!(!closed.is_writing());
        assert_eq!(closed.status, STATUS_FINISHED);
        assert!(closed.finished_at.is_some(), "收尾时刻必须留下");
        assert_eq!(
            writing_states_on(&db)
                .await
                .unwrap()
                .iter()
                .map(|state| state.dbnum)
                .collect::<Vec<_>>(),
            vec![8000],
            "盖成 finished 的库不再进启动扫描"
        );
        let all = load_all_on(&db).await.unwrap();
        assert_eq!(
            all.iter()
                .map(|state| (state.dbnum, state.status.as_str()))
                .collect::<Vec<_>>(),
            vec![(7997, STATUS_FINISHED), (8000, STATUS_WRITING)]
        );
        assert_eq!(all[0], closed);
    }

    #[tokio::test]
    async fn finishing_a_dbnum_that_never_started_writes_nothing() {
        let db = database("no_row").await;
        db.query(render_mark_finished(7997))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(load_on(&db, 7997).await.unwrap(), None);
    }

    #[tokio::test]
    async fn clearing_the_marker_only_touches_the_database_it_was_given() {
        let wiped = database("clear_wiped").await;
        let kept = database("clear_kept").await;
        mark_writing_on(&wiped, 7997, 41, 43, WriteIntent::ApplyWindow)
            .await
            .unwrap();
        mark_writing_on(&kept, 7997, 41, 43, WriteIntent::ApplyWindow)
            .await
            .unwrap();

        clear_marker_on(&wiped, 7997).await.unwrap();

        assert_eq!(load_on(&wiped, 7997).await.unwrap(), None);
        let survivor = load_on(&kept, 7997).await.unwrap().expect("另一个库的行");
        assert!(survivor.is_writing());
        assert_eq!((survivor.start_sesno, survivor.end_sesno), (41, 43));
    }
    #[tokio::test]
    async fn yield_restores_only_its_own_marker_and_exact_tree() {
        let db = database("window_restore").await;
        db.query("CREATE dbnum_watermark:8000 SET applied_sesno=726;
            CREATE tree_idx_state:8000 SET sesno=726, layout=2, rows=17, dangling=0, extra=9;")
            .await.unwrap().check().unwrap();
        for existing in [false,true] {
            if existing {
                mark_writing_on(&db,8000,0,726,WriteIntent::ModelOnly).await.unwrap();
                db.query(render_mark_finished(8000)).await.unwrap().check().unwrap();
            }
            let prior = load_on(&db,8000).await.unwrap();
            begin_window_on(&db,8000,726,727,"mine").await.unwrap();
            assert!(restore_window_on(&db,8000,726,"other").await.is_err());
            assert!(restore_window_on(&db,8000,725,"mine").await.is_err());
            assert!(begin_window_on(&db,8000,726,727,"other").await.is_err());
            assert!(load_on(&db,8000).await.unwrap().unwrap().is_writing());
            restore_window_on(&db,8000,726,"mine").await.unwrap();
            assert_eq!(load_on(&db,8000).await.unwrap(),prior);
            let mut row=db.query("SELECT VALUE extra FROM ONLY tree_idx_state:8000").await.unwrap().check().unwrap();
            assert_eq!(row.take::<Option<i32>>(0).unwrap(),Some(9));
        }
    }

}
