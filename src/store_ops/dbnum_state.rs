//! DbnumState 进程内宿主适配层（纯模型、状态裁决与显式句柄 SQL 原语已迁至 `aios_increment::dbnum_state`）。

use aios_core::SUL_DB;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

pub use aios_increment::dbnum_state::{
    CURRENT_DATABASE_WATERMARKS, CatalogueStampRow, DbnumState, FileAnomaly, FileObservation,
    INCREMENT_STATE_SCHEMA, LEGACY_MODEL_WATERMARK_CANDIDATES, LegacyModelWatermarkSeed,
    MODEL_WATERMARK_COLUMNS, RecoveryStage, SEED_MARKER, ScanVerdict, StateRow, WATERMARK_TABLE,
    check_file_against_state, legacy_model_watermark_seed_lines, normalize_stored_file_path,
    projection_presence_expr, resolve_migrated_applied_sesno,
};
pub use aios_increment::surql::escape_surql_str;

/// Serializes scan-observation writes against an in-process fast DBNUM delete.
pub(crate) static DBNUM_STATE_WRITE_GATE: tokio::sync::RwLock<()> =
    tokio::sync::RwLock::const_new(());

/// 进程内水位镜像（d-227）：镜像只描述 `SUL_DB`。
mod mirror {
    use super::StateRow;
    use std::collections::BTreeMap;
    use std::sync::{Arc, LazyLock, Mutex};
    use tokio::sync::watch;

    #[derive(Debug, Clone, Default)]
    pub(super) struct Facts {
        pub row: Option<StateRow>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub(super) struct Identity {
        pub endpoint: String,
        pub namespace: String,
        pub database: String,
        pub project: String,
    }

    #[derive(Debug)]
    struct Entry {
        facts: Option<Facts>,
        revision: u64,
        loading: bool,
        changed: Arc<watch::Sender<u64>>,
    }

    #[derive(Debug, Default)]
    struct State {
        enabled: bool,
        identity: Option<Identity>,
        entries: BTreeMap<(Identity, u32), Entry>,
    }

    static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

    pub(super) enum Acquire {
        Disabled,
        Hit(Facts),
        Wait(watch::Receiver<u64>),
        Load(Ticket),
    }

    pub(super) struct Ticket {
        key: (Identity, u32),
        revision: u64,
        changed: Arc<watch::Sender<u64>>,
        settled: bool,
    }

    impl Drop for Ticket {
        fn drop(&mut self) {
            if self.settled {
                return;
            }
            let returned = {
                let mut state = state();
                state.entries.get_mut(&self.key).is_some_and(|entry| {
                    if entry.revision == self.revision && entry.loading {
                        entry.loading = false;
                        true
                    } else {
                        false
                    }
                })
            };
            if returned {
                self.changed.send_modify(|version| *version += 1);
            }
        }
    }

    fn state() -> std::sync::MutexGuard<'static, State> {
        STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn enabled() -> bool {
        state().enabled
    }

    pub(super) fn enable(identity: Identity) {
        let mut state = state();
        if state.identity.as_ref() != Some(&identity) {
            state.entries.clear();
        }
        state.identity = Some(identity);
        state.enabled = true;
    }

    #[cfg(test)]
    pub(super) fn disable() {
        let mut state = state();
        state.enabled = false;
        state.identity = None;
        state.entries.clear();
    }

    pub(super) fn acquire(dbnum: u32) -> Acquire {
        let mut state = state();
        if !state.enabled {
            return Acquire::Disabled;
        }
        let Some(identity) = state.identity.clone() else {
            return Acquire::Disabled;
        };
        let key = (identity, dbnum);
        let entry = state.entries.entry(key.clone()).or_insert_with(|| {
            let (changed, _) = watch::channel(0);
            Entry {
                facts: None,
                revision: 0,
                loading: false,
                changed: Arc::new(changed),
            }
        });
        if let Some(facts) = &entry.facts {
            return Acquire::Hit(facts.clone());
        }
        if entry.loading {
            return Acquire::Wait(entry.changed.subscribe());
        }
        entry.loading = true;
        Acquire::Load(Ticket {
            key,
            revision: entry.revision,
            changed: Arc::clone(&entry.changed),
            settled: false,
        })
    }

    pub(super) fn publish(mut ticket: Ticket, facts: Facts) -> bool {
        ticket.settled = true;
        let mut state = state();
        let published = state.entries.get_mut(&ticket.key).is_some_and(|entry| {
            if entry.revision != ticket.revision || !entry.loading {
                return false;
            }
            entry.facts = Some(facts);
            entry.loading = false;
            true
        });
        drop(state);
        ticket.changed.send_modify(|version| *version += 1);
        published
    }

    pub(super) fn abort(mut ticket: Ticket) {
        ticket.settled = true;
        let mut state = state();
        if let Some(entry) = state.entries.get_mut(&ticket.key) {
            if entry.revision == ticket.revision {
                entry.loading = false;
            }
        }
        drop(state);
        ticket.changed.send_modify(|version| *version += 1);
    }

    pub(super) fn forget(dbnum: u32) {
        let mut state = state();
        let Some(identity) = state.identity.clone() else {
            return;
        };
        if let Some(entry) = state.entries.get_mut(&(identity, dbnum)) {
            entry.revision = entry.revision.wrapping_add(1);
            entry.facts = None;
            entry.loading = false;
            let changed = Arc::clone(&entry.changed);
            drop(state);
            changed.send_modify(|version| *version += 1);
        }
    }

    pub(super) fn clear() {
        let mut state = state();
        let changed = state
            .entries
            .values_mut()
            .map(|entry| {
                entry.revision = entry.revision.wrapping_add(1);
                entry.facts = None;
                entry.loading = false;
                Arc::clone(&entry.changed)
            })
            .collect::<Vec<_>>();
        drop(state);
        for sender in changed {
            sender.send_modify(|version| *version += 1);
        }
    }

    pub(super) fn replace(facts: impl IntoIterator<Item = (u32, Facts)>) {
        let mut state = state();
        let Some(identity) = state.identity.clone() else {
            return;
        };
        let mut replacement = BTreeMap::new();
        for (dbnum, facts) in facts {
            let (changed, _) = watch::channel(0);
            replacement.insert(
                (identity.clone(), dbnum),
                Entry {
                    facts: Some(facts),
                    revision: 0,
                    loading: false,
                    changed: Arc::new(changed),
                },
            );
        }
        state.entries = replacement;
    }

    pub(super) fn len() -> usize {
        state()
            .entries
            .values()
            .filter(|entry| entry.facts.is_some())
            .count()
    }
}

fn is_dbnum_in_flight(dbnum: u32) -> bool {
    super::task_registry::TaskRegistry::global().has_running_data_batch_for(dbnum)
}

pub(crate) fn effective_applied_sesno(
    dbnum: u32,
    applied_sesno: Option<i32>,
    sesno: Option<i32>,
) -> i32 {
    aios_increment::dbnum_state::effective_applied_sesno_with(
        is_dbnum_in_flight(dbnum),
        applied_sesno,
        sesno,
    )
}

pub async fn seed_legacy_model_watermarks(
    protected: &[u32],
) -> anyhow::Result<Vec<LegacyModelWatermarkSeed>> {
    let outcomes =
        aios_increment::dbnum_state::seed_legacy_model_watermarks_on(&SUL_DB, protected).await?;
    for outcome in &outcomes {
        let dbnum = match outcome {
            LegacyModelWatermarkSeed::Adopted { dbnum, .. }
            | LegacyModelWatermarkSeed::DataOnly { dbnum } => *dbnum,
        };
        invalidate_mirrored(dbnum);
    }
    Ok(outcomes)
}

pub async fn ensure_increment_state_storage(protected: &[u32]) -> anyhow::Result<usize> {
    let count =
        aios_increment::dbnum_state::ensure_increment_state_storage_on(&SUL_DB, protected).await?;
    invalidate_mirror();
    Ok(count)
}

pub async fn list_registered() -> anyhow::Result<Vec<DbnumState>> {
    list_registered_on(&SUL_DB).await
}

pub(crate) async fn list_registered_on(db: &Surreal<Any>) -> anyhow::Result<Vec<DbnumState>> {
    aios_increment::dbnum_state::list_registered_on(db, is_dbnum_in_flight).await
}

pub async fn hydrate_watermark_mirror() -> anyhow::Result<Vec<DbnumState>> {
    hydrate_watermark_mirror_on(&SUL_DB).await
}

pub(crate) async fn hydrate_watermark_mirror_on(
    db: &Surreal<Any>,
) -> anyhow::Result<Vec<DbnumState>> {
    let rows = aios_increment::dbnum_state::registered_rows_on(db).await?;
    if mirror::enabled() {
        mirror::replace(rows.iter().filter_map(|row| {
            row.dbnum.map(|dbnum| {
                (
                    dbnum,
                    mirror::Facts {
                        row: Some(row.clone()),
                    },
                )
            })
        }));
    }
    Ok(aios_increment::dbnum_state::states_from_rows(
        rows,
        is_dbnum_in_flight,
    ))
}

async fn facts_for(dbnum: u32) -> anyhow::Result<Option<StateRow>> {
    loop {
        match mirror::acquire(dbnum) {
            mirror::Acquire::Disabled => {
                return aios_increment::dbnum_state::read_row_on(&SUL_DB, dbnum).await;
            }
            mirror::Acquire::Hit(facts) => return Ok(facts.row),
            mirror::Acquire::Wait(mut changed) => {
                changed
                    .changed()
                    .await
                    .map_err(|_| anyhow::anyhow!("水位镜像 singleflight 通知通道关闭"))?;
            }
            mirror::Acquire::Load(ticket) => {
                match aios_increment::dbnum_state::read_row_on(&SUL_DB, dbnum).await {
                    Ok(row) => {
                        let facts = mirror::Facts { row: row.clone() };
                        if mirror::publish(ticket, facts) {
                            return Ok(row);
                        }
                    }
                    Err(error) => {
                        mirror::abort(ticket);
                        return Err(error);
                    }
                }
            }
        }
    }
}

pub fn enable_watermark_mirror() {
    let option = crate::options::get_db_option_ext().inner;
    let store_mode = crate::options::store_mode();
    mirror::enable(mirror::Identity {
        endpoint: if matches!(store_mode, crate::options::StoreMode::Mem) {
            "embedded:mem".to_owned()
        } else {
            format!("{}:{}", option.v_ip.trim(), option.v_port)
        },
        namespace: option.surreal_ns.clone(),
        database: option.project_name.clone(),
        project: option.project_name,
    });
}

#[cfg(test)]
pub(crate) fn disable_watermark_mirror_for_test() {
    mirror::disable();
}

pub fn watermark_mirror_enabled() -> bool {
    mirror::enabled()
}

pub fn mirrored_dbnums() -> usize {
    mirror::len()
}

static WATERMARK_WRITTEN_HOOK: std::sync::OnceLock<fn(u32)> = std::sync::OnceLock::new();

pub(super) fn register_watermark_written_hook(hook: fn(u32)) {
    let _ = WATERMARK_WRITTEN_HOOK.set(hook);
}

pub fn invalidate_mirrored(dbnum: u32) {
    mirror::forget(dbnum);
    if let Some(hook) = WATERMARK_WRITTEN_HOOK.get() {
        hook(dbnum);
    }
}

pub(crate) fn invalidate_mirrored_on(db: &Surreal<Any>, dbnum: u32) {
    if std::ptr::eq(db, &*SUL_DB) {
        invalidate_mirrored(dbnum);
    }
}

/// 只有全局库的入库或模型水位提交才改变版本。缓存失效、文件观察和旁路库不计入。
static WATERMARK_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn watermark_revision() -> u64 {
    WATERMARK_REVISION.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn watermark_committed_on(db: &Surreal<Any>, dbnum: u32) {
    if std::ptr::eq(db, &*SUL_DB) {
        invalidate_mirrored(dbnum);
        WATERMARK_REVISION.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

pub fn invalidate_mirror() {
    mirror::clear();
}

/// A publication fence needs the committed row, not the process-local read mirror.
pub async fn read_committed(dbnum: u32) -> anyhow::Result<Option<DbnumState>> {
    aios_increment::dbnum_state::read_on(&SUL_DB, dbnum, is_dbnum_in_flight).await
}

pub async fn read(dbnum: u32) -> anyhow::Result<Option<DbnumState>> {
    Ok(facts_for(dbnum)
        .await?
        .map(|row| aios_increment::dbnum_state::state_of(dbnum, row, is_dbnum_in_flight(dbnum))))
}

pub(crate) async fn read_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Option<DbnumState>> {
    if std::ptr::eq(db, &*SUL_DB) {
        return read(dbnum).await;
    }
    aios_increment::dbnum_state::read_on(db, dbnum, is_dbnum_in_flight).await
}

pub async fn applied_sesno(dbnum: u32) -> anyhow::Result<i32> {
    let row = facts_for(dbnum).await?;
    Ok(aios_increment::dbnum_state::resolve_dbnum_applied_with(
        is_dbnum_in_flight(dbnum),
        row.map(|r| (r.applied_sesno, r.sesno)),
    )
    .unwrap_or(0))
}

pub async fn applied_sesno_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<i32> {
    if std::ptr::eq(db, &*SUL_DB) {
        return applied_sesno(dbnum).await;
    }
    aios_increment::dbnum_state::applied_sesno_on(db, dbnum, is_dbnum_in_flight).await
}

pub async fn classify_scan(obs: &FileObservation) -> anyhow::Result<ScanVerdict> {
    classify_scan_on(&SUL_DB, obs).await
}

pub(crate) async fn classify_scan_on(
    db: &Surreal<Any>,
    obs: &FileObservation,
) -> anyhow::Result<ScanVerdict> {
    let prior = read_on(db, obs.dbnum).await?;
    Ok(aios_increment::dbnum_state::classify_scan_against_prior(
        prior,
        obs,
        crate::e3d_direct::primitives::session_time_rfc3339,
    ))
}

pub async fn record_observation(
    obs: &FileObservation,
    verdict: &ScanVerdict,
) -> anyhow::Result<()> {
    record_observation_on(&SUL_DB, obs, verdict).await
}

pub(crate) async fn record_observation_on(
    db: &Surreal<Any>,
    obs: &FileObservation,
    verdict: &ScanVerdict,
) -> anyhow::Result<()> {
    let _write_guard = DBNUM_STATE_WRITE_GATE.read().await;
    if aios_increment::dbnum_state::record_observation_on(db, obs, verdict).await? {
        invalidate_mirrored_on(db, obs.dbnum);
    }
    Ok(())
}

pub(crate) async fn block_duplicate_file_identity(
    dbnum: u32,
    project: &str,
) -> anyhow::Result<()> {
    let _write_guard = DBNUM_STATE_WRITE_GATE.read().await;
    let Some(state) = read(dbnum).await? else {
        return Ok(());
    };
    let owner = state.owner_project.trim();
    if !owner.is_empty() && !owner.eq_ignore_ascii_case(project.trim()) {
        anyhow::bail!(
            "dbnum={dbnum} 的登记行属于项目 {}，拒绝由项目 {project} 清除重复身份",
            state.owner_project
        );
    }
    let sql = aios_increment::dbnum_state::render_duplicate_identity_block(dbnum);
    SUL_DB
        .query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("阻断重复文件身份失败 dbnum={dbnum}: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("阻断重复文件身份语句失败 dbnum={dbnum}: {e}"))?;
    invalidate_mirrored(dbnum);
    Ok(())
}

#[cfg(test)]
pub(crate) async fn force_scan_identity_for_test(obs: &FileObservation) -> anyhow::Result<()> {
    aios_increment::dbnum_state::record_scan_on(&SUL_DB, obs).await?;
    invalidate_mirrored(obs.dbnum);
    Ok(())
}

pub async fn advance_applied(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
) -> anyhow::Result<()> {
    let token = crate::e3d_direct::primitives::active_source_token(dbnum, end_sesno);
    aios_increment::dbnum_state::advance_applied_on(
        &SUL_DB,
        dbnum,
        end_sesno,
        end_sesno_time,
        token.as_deref(),
    )
    .await?;
    watermark_committed_on(&SUL_DB, dbnum);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    static MIRROR_TEST_GUARD: Mutex<()> = Mutex::new(());

    fn mirror_identity(database: &str) -> super::mirror::Identity {
        super::mirror::Identity {
            endpoint: "127.0.0.1:8000".into(),
            namespace: "test".into(),
            database: database.into(),
            project: database.into(),
        }
    }

    fn mirrored_facts(sesno: i32) -> super::mirror::Facts {
        super::mirror::Facts {
            row: Some(super::StateRow {
                applied_sesno: Some(sesno),
                ..Default::default()
            }),
        }
    }

    fn fact_sesno(facts: super::mirror::Facts) -> i32 {
        facts.row.and_then(|row| row.applied_sesno).unwrap_or(0)
    }

    #[test]
    fn mirror_identity_and_inflight_invalidation_never_publish_stale_facts() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("db-a"));

        let first = match super::mirror::acquire(8190) {
            super::mirror::Acquire::Load(ticket) => ticket,
            _ => panic!("first miss must load"),
        };
        super::mirror::forget(8190);
        assert!(
            !super::mirror::publish(first, mirrored_facts(10)),
            "a read invalidated in flight must not publish"
        );
        let second = match super::mirror::acquire(8190) {
            super::mirror::Acquire::Load(ticket) => ticket,
            _ => panic!("invalidation must make the next caller reload"),
        };
        assert!(super::mirror::publish(second, mirrored_facts(11)));
        match super::mirror::acquire(8190) {
            super::mirror::Acquire::Hit(facts) => assert_eq!(fact_sesno(facts), 11),
            _ => panic!("fresh facts must be cached"),
        }

        super::mirror::enable(mirror_identity("db-b"));
        assert!(matches!(
            super::mirror::acquire(8190),
            super::mirror::Acquire::Load(_)
        ));
        super::mirror::disable();
    }

    async fn singleflight_value(dbnum: u32, loads: Arc<AtomicUsize>) -> i32 {
        loop {
            match super::mirror::acquire(dbnum) {
                super::mirror::Acquire::Disabled => panic!("mirror unexpectedly disabled"),
                super::mirror::Acquire::Hit(facts) => return fact_sesno(facts),
                super::mirror::Acquire::Wait(mut changed) => {
                    changed.changed().await.expect("loader remains alive");
                }
                super::mirror::Acquire::Load(ticket) => {
                    loads.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    if super::mirror::publish(ticket, mirrored_facts(77)) {
                        return 77;
                    }
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn one_hundred_same_database_misses_share_one_load() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("singleflight"));
        let loads = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..100 {
            tasks.push(tokio::spawn(singleflight_value(7997, Arc::clone(&loads))));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), 77);
        }
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        super::mirror::disable();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_ticket_dropped_mid_load_returns_the_slot() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("drop-ticket"));

        let ticket = match super::mirror::acquire(7022) {
            super::mirror::Acquire::Load(ticket) => ticket,
            _ => panic!("first miss must load"),
        };
        drop(ticket);

        let ticket = match super::mirror::acquire(7022) {
            super::mirror::Acquire::Load(ticket) => ticket,
            _ => panic!("a dropped ticket must return the slot for the next loader"),
        };
        assert!(super::mirror::publish(ticket, mirrored_facts(9)));
        match super::mirror::acquire(7022) {
            super::mirror::Acquire::Hit(facts) => assert_eq!(fact_sesno(facts), 9),
            _ => panic!("published facts must be cached"),
        }
        super::mirror::disable();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_waiter_takes_over_after_the_loader_ticket_is_dropped() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("drop-wakes"));

        let ticket = match super::mirror::acquire(7352) {
            super::mirror::Acquire::Load(ticket) => ticket,
            _ => panic!("first miss must load"),
        };
        let waiter = tokio::spawn(singleflight_value(7352, Arc::new(AtomicUsize::new(0))));
        tokio::task::yield_now().await;
        drop(ticket);

        let value = tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("waiter must wake when the loader ticket is dropped")
            .unwrap();
        assert_eq!(value, 77);
        super::mirror::disable();
    }

    #[tokio::test]
    async fn startup_hydration_mirrors_every_registered_row_field_by_field() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("hydrate").await.unwrap();
        db.query(
            "CREATE dbnum_watermark:7997 SET dbnum=7997, db_type='DESI', file_name='ams7997', \
             owner_project='AMS', state_revision=9, applied_sesno=26, model_sesno=26;\
             CREATE dbnum_watermark:8000 SET dbnum=8000, db_type='DESI', applied_sesno=12;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("hydrate"));

        let mut states = super::hydrate_watermark_mirror_on(&db).await.unwrap();
        states.sort_by_key(|state| state.dbnum);
        assert_eq!(
            states.iter().map(|state| state.dbnum).collect::<Vec<_>>(),
            vec![7997, 8000],
            "解析结果与 list_registered 同一份"
        );
        assert_eq!(super::mirror::len(), 2, "登记表有几行镜像就有几格");

        let facts = match super::mirror::acquire(7997) {
            super::mirror::Acquire::Hit(facts) => facts,
            _ => panic!("水化之后第一次读就该命中"),
        };
        let row = facts.row.expect("库里那一行原样在镜像里");
        assert_eq!(row.dbnum, Some(7997));
        assert_eq!(row.db_type.as_deref(), Some("DESI"));
        assert_eq!(row.file_name.as_deref(), Some("ams7997"));
        assert_eq!(row.owner_project.as_deref(), Some("AMS"));
        assert_eq!(row.state_revision, Some(9));
        assert_eq!(row.applied_sesno, Some(26));
        assert_eq!(row.model_sesno, Some(26));

        let facts = match super::mirror::acquire(8000) {
            super::mirror::Acquire::Hit(facts) => facts,
            _ => panic!("水化之后第一次读就该命中"),
        };
        let row = facts.row.expect("库里那一行原样在镜像里");
        assert_eq!(row.applied_sesno, Some(12));
        assert_eq!(row.model_sesno, None, "库里没写过的列是「未观察」，不是 0");

        db.query("UPDATE dbnum_watermark:7997 SET applied_sesno=27;")
            .await
            .unwrap()
            .check()
            .unwrap();
        match super::mirror::acquire(7997) {
            super::mirror::Acquire::Hit(facts) => assert_eq!(fact_sesno(facts), 26),
            _ => panic!("没人作废，那一格还在"),
        }
        super::mirror::forget(7997);
        assert!(matches!(
            super::mirror::acquire(7997),
            super::mirror::Acquire::Load(_)
        ));
        super::mirror::disable();
    }

    #[tokio::test]
    async fn reads_on_another_connection_use_that_library_and_leave_the_mirror_alone() {
        let _guard = MIRROR_TEST_GUARD.lock().unwrap();
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("read_on").await.unwrap();
        db.query(
            "CREATE dbnum_watermark:7997 SET dbnum=7997, db_type='DESI', file_name='ams7997', \
             owner_project='AMS', state_revision=3, applied_sesno=26, model_sesno=20;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        super::mirror::disable();
        super::mirror::enable(mirror_identity("read-on"));
        match super::mirror::acquire(7997) {
            super::mirror::Acquire::Load(ticket) => {
                assert!(super::mirror::publish(ticket, mirrored_facts(77)))
            }
            _ => panic!("first miss must load"),
        }

        let state = super::read_on(&db, 7997)
            .await
            .unwrap()
            .expect("那个库里有这一行");
        assert_eq!(state.applied_sesno, 26, "读的是库，不是镜像里的 77");
        assert_eq!(state.model_sesno, 20);
        assert_eq!(state.owner_project, "AMS");
        assert!(state.initialized);
        assert_eq!(super::applied_sesno_on(&db, 7997).await.unwrap(), 26);
        assert!(super::read_on(&db, 8001).await.unwrap().is_none());
        assert_eq!(super::applied_sesno_on(&db, 8001).await.unwrap(), 0);

        match super::mirror::acquire(7997) {
            super::mirror::Acquire::Hit(facts) => assert_eq!(fact_sesno(facts), 77),
            _ => panic!("别的连接上的读不碰本进程镜像"),
        }
        super::mirror::disable();
    }
}
