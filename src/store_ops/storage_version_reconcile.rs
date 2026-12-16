//! 数据库架构版本检验：库里的 `storage_version:current` ↔ 本进程的
//! `aios_core::model_storage::MODEL_STORAGE_VERSION`。
//! # 它回答什么
//! 库架构版本是整个数据库共用的一份约定，不是某张表、也不是某个 dbnum 的属性，所以版本只有
//! 一处来源：`storage_version:current`（定义在 `aios_core::model_storage`）。
//! 服务启动时只做版本兼容性检验：
//! - 全新空库（既无版本记录也无 `pe` 行）在启动阶段立即写入当前 `aios_core` 版本；
//! - 已有数据但缺记录或版本不一致时只报告 `MODEL_STORAGE_VERSION_MISMATCH`，不触发升级。
//! # 「没有 `pe_ptset` 行」不等于「老库」
//! 空库或本来就没有 P 点的元素没有 `pe_ptset` 行属于正常状态，不作为版本判断依据。

use aios_surreal_compat::TakeSerde;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

/// 进程启动探测为空库但立即写版本瞬态失败时置 `true`，供 worker 主循环重试补写 `storage_version:current`。
static FRESH_DATABASE: AtomicBool = AtomicBool::new(false);
/// 是否已在启动早期（`essential-data` 与模型/房间写库之前）做过一次空库探测。
static PRE_STARTUP_PROBED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupStorageVersionState {
    Matched { version: u32 },
    InitializedEmpty { version: u32 },
    EmptyWriteFailed { version: u32 },
    Mismatch { stored: Option<u32>, expected: u32 },
    ProbeFailed,
}

/// 版本核对结果，直接进 `/health.storage_version`（机器可读，不是散文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageVersionReport {
    /// 本进程期望的版本。
    pub expected: u32,
    /// 库里记录的版本；`None` = 没有 `storage_version:current` 这条记录。
    pub stored: Option<u32>,
    /// 库里那条记录写的行形状说明（人读，原样带出来）。
    pub shape: Option<String>,
    /// 库里那条记录写的兼容说明（人读，原样带出来）。
    pub rebuild: Option<String>,
}

impl StorageVersionReport {
    /// 这份库与当前 `aios_core` 版本是否兼容。
    pub fn is_caught_up(&self) -> bool {
        self.stored == Some(self.expected)
    }

    /// 纯函数：把库里读到的三格与期望版本拼成报告。
    pub(crate) fn from_stored(stored: Option<(u32, Option<String>, Option<String>)>) -> Self {
        let expected = aios_core::model_storage::MODEL_STORAGE_VERSION;
        match stored {
            None => Self {
                expected,
                stored: None,
                shape: None,
                rebuild: None,
            },
            Some((version, shape, rebuild)) => Self {
                expected,
                stored: Some(version),
                shape,
                rebuild,
            },
        }
    }
}

/// 库里那条记录的三格。读失败时返回 `Err`——调用方应当把这一轮当作「没核对成」。
pub(crate) async fn stored_version() -> anyhow::Result<Option<(u32, Option<String>, Option<String>)>>
{
    stored_version_on(&aios_core::SUL_DB).await
}

/// [`stored_version`] 的指定库版本，供内存库用例复用同一条 SQL。
pub(crate) async fn stored_version_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<Option<(u32, Option<String>, Option<String>)>> {
    #[derive(serde::Deserialize)]
    struct Row {
        #[serde(default)]
        version: Option<u32>,
        #[serde(default)]
        shape: Option<String>,
        #[serde(default)]
        rebuild: Option<String>,
    }
    let mut response = db
        // `SELECT *` 而不是 `SELECT a AS a, b AS b`：`rebuild` 在 SurrealDB 2.x 里是
        // 保留字（`REBUILD` 语句关键字），`rebuild AS rebuild` 会被解析器拒成
        // `Parse error: Unexpected token 'AS', expected a rebuild statement keyword`。
        // 写成 `SELECT *` 后三格原名返回，`Row` 的字段名与之逐字对应，不必起别名。
        .query(format!(
            "SELECT * FROM ONLY {};",
            aios_core::model_storage::STORAGE_VERSION_RECORD
        ))
        .await?;
    let row: Option<Row> = match response.take_serde(0) {
        Ok(row) => row,
        Err(error) if aios_surreal_compat::is_missing_table_error(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // 记录存在但 `version` 那格缺失 = 一份读不懂的记录，按「没有版本」处理。
    Ok(row.and_then(|row| row.version.map(|version| (version, row.shape, row.rebuild))))
}

/// 写 `storage_version:current` 的存储版本字段。整库一条，使用 `MERGE` 与 SurrealQL 架构字段共存。
pub async fn write_storage_version_record() -> anyhow::Result<()> {
    write_storage_version_record_on(&aios_core::SUL_DB).await
}

/// [`write_storage_version_record`] 的指定库版本，供内存库用例验证与 SurrealQL 架构字段互不覆盖。
pub(crate) async fn write_storage_version_record_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<()> {
    use aios_core::model_storage::{
        REBUILD_COLUMN, SHAPE_COLUMN, STORAGE_VERSION_RECORD, STORAGE_VERSION_TABLE,
        StorageVersionRecord, VERSION_COLUMN,
    };

    let record = StorageVersionRecord::current();
    let mut row = serde_json::Map::new();
    row.insert(VERSION_COLUMN.to_owned(), serde_json::json!(record.version));
    row.insert(SHAPE_COLUMN.to_owned(), serde_json::json!(record.shape));
    row.insert(REBUILD_COLUMN.to_owned(), serde_json::json!(record.rebuild));
    db.query(format!(
        "BEGIN TRANSACTION;\n\
         DEFINE TABLE IF NOT EXISTS {STORAGE_VERSION_TABLE} SCHEMALESS;\n\
         UPSERT {STORAGE_VERSION_RECORD} MERGE $record;\n\
         UPDATE {STORAGE_VERSION_RECORD} SET storage_updated_at = time::now();\n\
         COMMIT TRANSACTION;"
    ))
    .bind(("record", serde_json::Value::Object(row)))
    .await?
    .check()?;
    Ok(())
}

/// 本次启动探测为空库但立即写版本失败时置 `true`，供 worker 主循环重试补写 `storage_version:current`。
pub(crate) fn is_fresh_database() -> bool {
    FRESH_DATABASE.load(Ordering::SeqCst)
}

/// 启动阶段对指定库执行 `storage_version:current` 与 `aios_core::model_storage::MODEL_STORAGE_VERSION`
/// 的兼容性检验；仅当库里既无版本记录也无 `pe` 行时立即写入当前版本，已存在数据或版本不一致时只报不兼容、不触发升级。
pub(crate) async fn ensure_or_check_storage_version_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> StartupStorageVersionState {
    let expected = aios_core::model_storage::MODEL_STORAGE_VERSION;
    let stored = match stored_version_on(db).await {
        Ok(stored) => stored.map(|(version, _, _)| version),
        Err(error) => {
            log::warn!(
                "读取 {} 核对数据库版本失败，本次跳过: {error:#}",
                aios_core::model_storage::STORAGE_VERSION_RECORD
            );
            return StartupStorageVersionState::ProbeFailed;
        }
    };
    if let Some(version) = stored {
        return if version == expected {
            StartupStorageVersionState::Matched { version }
        } else {
            StartupStorageVersionState::Mismatch {
                stored: Some(version),
                expected,
            }
        };
    }

    let is_empty = match db.query("SELECT VALUE id FROM pe LIMIT 1;").await {
        Ok(mut response) => match response.take::<Vec<aios_surreal_compat::Thing>>(0) {
            Ok(rows) => rows.is_empty(),
            Err(error) if aios_surreal_compat::is_missing_table_error(&error) => true,
            Err(error) => {
                log::warn!("解码 pe 空库探测结果失败，本次跳过: {error:#}");
                return StartupStorageVersionState::ProbeFailed;
            }
        },
        Err(error) => {
            log::warn!("查询 pe 表探测空库状态失败，本次跳过: {error:#}");
            return StartupStorageVersionState::ProbeFailed;
        }
    };
    if !is_empty {
        return StartupStorageVersionState::Mismatch {
            stored: None,
            expected,
        };
    }
    match write_storage_version_record_on(db).await {
        Ok(()) => StartupStorageVersionState::InitializedEmpty { version: expected },
        Err(error) => {
            log::warn!("空库启动写入 storage_version:current 失败，将保留主循环重试: {error:#}");
            StartupStorageVersionState::EmptyWriteFailed { version: expected }
        }
    }
}

fn log_startup_storage_version_state(state: StartupStorageVersionState) {
    match state {
        StartupStorageVersionState::Matched { version } => {
            println!("数据库架构版本：storage_version:current.version={version}，与 aios_core 一致");
        }
        StartupStorageVersionState::InitializedEmpty { version } => {
            println!("数据库架构版本：全新空库已写入 storage_version:current（version={version}）");
        }
        StartupStorageVersionState::EmptyWriteFailed { version } => {
            println!(
                "数据库架构版本：库里没有版本记录且为空库，立即写入失败，将在 worker 主循环重试写版本 {version}"
            );
        }
        StartupStorageVersionState::Mismatch { stored, expected } => {
            println!(
                "MODEL_STORAGE_VERSION_MISMATCH stored={} expected={expected}: 库内已有数据且版本与当前 aios_core 不一致（仅启动检查、不触发升级），请确认 aios-database、rs-server 与数据库使用一致的兼容版本",
                stored.map_or_else(|| "none".to_owned(), |v| v.to_string())
            );
        }
        StartupStorageVersionState::ProbeFailed => {}
    }
}

/// 在启动阶段尚未向 `pe` 写入任何必备库/房间数据前，检验库版本兼容性；全新空库在此立即写版本。
pub(crate) async fn probe_fresh_database_before_startup_writes() {
    let mut state = StartupStorageVersionState::ProbeFailed;
    for attempt in 0..3 {
        state = ensure_or_check_storage_version_on(&aios_core::SUL_DB).await;
        if state != StartupStorageVersionState::ProbeFailed {
            break;
        }
        if attempt < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    FRESH_DATABASE.store(
        matches!(state, StartupStorageVersionState::EmptyWriteFailed { .. }),
        Ordering::SeqCst,
    );
    if state != StartupStorageVersionState::ProbeFailed {
        PRE_STARTUP_PROBED.store(true, Ordering::SeqCst);
    }
    let _ = refresh_if_stale().await;
    log_startup_storage_version_state(state);
}

pub(crate) async fn observe_startup() {
    if is_fresh_database() {
        let _ = write_version_if_fresh_database().await;
        return;
    }
    if PRE_STARTUP_PROBED.load(Ordering::SeqCst) {
        return;
    }
    let state = ensure_or_check_storage_version_on(&aios_core::SUL_DB).await;
    FRESH_DATABASE.store(
        matches!(state, StartupStorageVersionState::EmptyWriteFailed { .. }),
        Ordering::SeqCst,
    );
    if state != StartupStorageVersionState::ProbeFailed {
        PRE_STARTUP_PROBED.store(true, Ordering::SeqCst);
    }
    let _ = refresh_if_stale().await;
    log_startup_storage_version_state(state);
}

/// 全新空库早期写版本瞬态失败时，在 worker 主循环重试补写版本记录。
pub async fn write_version_if_fresh_database() -> bool {
    if !FRESH_DATABASE.load(Ordering::SeqCst) {
        return false;
    }
    if last_report()
        .as_ref()
        .is_some_and(|report| report.is_caught_up())
    {
        FRESH_DATABASE.store(false, Ordering::SeqCst);
        return false;
    }
    if let Err(error) = write_storage_version_record().await {
        log::warn!("全新空库补写架构版本记录失败，稍后重试: {error:#}");
        return false;
    }
    FRESH_DATABASE.store(false, Ordering::SeqCst);
    let _ = refresh_if_stale().await;
    println!(
        "存储架构版本：全新空库已补写 storage_version:current（version={}）",
        aios_core::model_storage::MODEL_STORAGE_VERSION
    );
    true
}

/// 最近一次核对的结果，供同步的 `/health` 读取。
/// `model_cache_health` 是同步函数，不能 `await`，所以核对结果存这里，由 [`refresh_if_stale`]
/// 在 `/health` 入口处按需刷新。没跑过核对就是 `None`——`/health` 里表现为 `null`。
static LAST_REPORT: std::sync::RwLock<Option<StorageVersionReport>> = std::sync::RwLock::new(None);

fn report_lock() -> std::sync::RwLockReadGuard<'static, Option<StorageVersionReport>> {
    LAST_REPORT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn store_report(report: StorageVersionReport) {
    *LAST_REPORT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(report);
}

/// 同步读最近一次核对结果（给 `/health` 用）。
pub fn last_report() -> Option<StorageVersionReport> {
    report_lock().clone()
}

/// 要不要再去库里核一次。没核对过（`None`）或版本不一致时再次查询；一致后直接复用缓存。
pub(crate) fn needs_refresh(last: Option<&StorageVersionReport>) -> bool {
    last.is_none_or(|report| !report.is_caught_up())
}

/// `/health` 入口处调用：版本未一致时重读一次库里的版本记录。
pub async fn refresh_if_stale() -> Option<StorageVersionReport> {
    let previous = last_report();
    if !needs_refresh(previous.as_ref()) {
        return previous;
    }
    let Ok(stored) = stored_version().await else {
        // 读库失败：保留上一次的结论，不把这一轮当成「库不一致」。
        return previous;
    };
    let report = StorageVersionReport::from_stored(stored);
    let caught_up = report.is_caught_up();
    store_report(report.clone());
    if caught_up && previous.as_ref().is_some_and(|old| !old.is_caught_up()) {
        log::info!(
            "模型面存储架构版本已一致 stored={} expected={}",
            report.expected,
            report.expected
        );
    }
    Some(report)
}

/// 启动时版本点名核对。只打日志，不触发升级、不阻断启动。
pub(crate) async fn report_and_log(dbnums: &[u32]) -> anyhow::Result<StorageVersionReport> {
    let report = StorageVersionReport::from_stored(stored_version().await?);
    store_report(report.clone());
    if !report.is_caught_up() {
        log::warn!(
            "MODEL_STORAGE_VERSION_MISMATCH stored={} expected={} source=version: 数据库架构版本与当前 aios_core 不一致（仅启动检查、不触发升级），涉及库：{:?}",
            report
                .stored
                .map_or_else(|| "none".to_owned(), |v| v.to_string()),
            report.expected,
            dbnums
        );
        if let Some(rebuild) = &report.rebuild {
            log::warn!("库里记录的说明：{rebuild}");
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current() -> Option<(u32, Option<String>, Option<String>)> {
        Some((
            aios_core::model_storage::MODEL_STORAGE_VERSION,
            Some("shape".to_owned()),
            Some("rebuild".to_owned()),
        ))
    }

    #[test]
    fn a_missing_record_counts_as_stale() {
        let report = StorageVersionReport::from_stored(None);
        assert!(!report.is_caught_up());
        assert_eq!(report.stored, None);
    }

    #[test]
    fn the_current_version_is_not_stale() {
        assert!(StorageVersionReport::from_stored(current()).is_caught_up());
    }

    #[test]
    fn a_newer_version_is_also_stale() {
        let newer = aios_core::model_storage::MODEL_STORAGE_VERSION + 1;
        let report = StorageVersionReport::from_stored(Some((newer, None, None)));
        assert!(!report.is_caught_up());
        assert_eq!(report.stored, Some(newer));
    }

    #[test]
    fn the_record_notes_are_carried_through_for_humans() {
        let report = StorageVersionReport::from_stored(current());
        assert_eq!(report.shape.as_deref(), Some("shape"));
        assert_eq!(report.rebuild.as_deref(), Some("rebuild"));
    }

    #[test]
    fn the_report_is_refreshed_only_while_it_is_not_caught_up() {
        assert!(needs_refresh(None), "没核对过必须先问一次");
        assert!(
            needs_refresh(Some(&StorageVersionReport::from_stored(None))),
            "没有记录 = 未一致，要问"
        );
        assert!(
            needs_refresh(Some(&StorageVersionReport::from_stored(Some((
                aios_core::model_storage::MODEL_STORAGE_VERSION + 1,
                None,
                None
            ))))),
            "比本进程新的库同样未一致，要问"
        );
        assert!(
            !needs_refresh(Some(&StorageVersionReport::from_stored(current()))),
            "已一致不该再付一次库往返"
        );
    }

    #[tokio::test]
    async fn the_version_record_is_readable_from_a_real_engine() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("storage_version_reconcile")
            .await
            .expect("select fixture db");
        assert_eq!(
            stored_version_on(&db).await.expect("空库也要能读"),
            None,
            "没有记录时回 None，不是 Err"
        );

        // 记录已存在但只有 SurrealQL 架构字段（无 version）时，仍应回 None，不能误判为已对齐。
        db.query(format!(
            "UPSERT {} SET schema_version = 5, changelog = [];",
            aios_core::model_storage::STORAGE_VERSION_RECORD
        ))
        .await
        .expect("seed schema-only record")
        .check()
        .expect("seed schema-only check");
        assert_eq!(
            stored_version_on(&db).await.expect("仅含架构字段也要能读"),
            None,
            "缺少 version 格时必须返回 None"
        );
        db.query(format!(
            "UPSERT {} MERGE {{ version: {}, shape: 'sh', rebuild: 'rb' }};",
            aios_core::model_storage::STORAGE_VERSION_RECORD,
            aios_core::model_storage::MODEL_STORAGE_VERSION
        ))
        .await
        .expect("seed reaches db")
        .check()
        .expect("seed statement");
        assert_eq!(
            stored_version_on(&db).await.expect("有记录时读得出来"),
            Some((
                aios_core::model_storage::MODEL_STORAGE_VERSION,
                Some("sh".to_owned()),
                Some("rb".to_owned())
            )),
            "三格都要原样带出来，包括保留字那格 rebuild"
        );
    }

    /// 融合表 `storage_version:current` 的存储版本字段与 SurrealQL 架构字段双向互不覆盖。
    #[tokio::test]
    async fn unified_storage_version_partitions_do_not_clobber_each_other() {
        use aios_core::function::{
            CURRENT_SCHEMA_VERSION, RoomCodeVariant, SchemaCheckStatus, SchemaInitOptions,
            check_surreal_schema_on, init_surreal_schema_on, read_schema_changelog_on,
        };
        use aios_core::model_storage::{MODEL_STORAGE_VERSION, REBUILD_NOTE, SHAPE_NOTE};
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("storage_version_unified")
            .await
            .expect("select fixture db");
        let variant = RoomCodeVariant::default_for_build();
        init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(variant))
            .await
            .expect("init surql schema");

        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("read storage version before write"),
            None
        );

        write_storage_version_record_on(&db)
            .await
            .expect("write storage version");
        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("read storage version after write"),
            Some((
                MODEL_STORAGE_VERSION,
                Some(SHAPE_NOTE.to_owned()),
                Some(REBUILD_NOTE.to_owned())
            ))
        );
        let report = check_surreal_schema_on(&db, variant)
            .await
            .expect("check surql after storage write");
        assert_eq!(report.status, SchemaCheckStatus::Ready);
        assert_eq!(
            report.db_meta.as_ref().map(|m| m.version),
            Some(CURRENT_SCHEMA_VERSION)
        );
        let changelog = read_schema_changelog_on(&db)
            .await
            .expect("read changelog after storage write");
        assert_eq!(
            changelog.last().map(|c| c.version),
            Some(CURRENT_SCHEMA_VERSION)
        );

        init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(variant))
            .await
            .expect("re-init surql schema");
        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("read storage version after schema re-init"),
            Some((
                MODEL_STORAGE_VERSION,
                Some(SHAPE_NOTE.to_owned()),
                Some(REBUILD_NOTE.to_owned())
            ))
        );
    }

    #[tokio::test]
    async fn empty_database_is_stamped_immediately_at_startup_and_survives_restart_after_pe_writes() {
        use aios_core::function::{
            RoomCodeVariant, SchemaCheckStatus, SchemaInitOptions, check_surreal_schema_on,
            init_surreal_schema_on,
        };
        use aios_core::model_storage::{MODEL_STORAGE_VERSION, REBUILD_NOTE, SHAPE_NOTE};
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("empty_stamp_startup")
            .await
            .expect("select fixture db");
        let variant = RoomCodeVariant::default_for_build();
        init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(variant))
            .await
            .expect("init surql schema");

        assert_eq!(
            ensure_or_check_storage_version_on(&db).await,
            StartupStorageVersionState::InitializedEmpty {
                version: MODEL_STORAGE_VERSION
            }
        );
        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("read stored version immediately at startup"),
            Some((
                MODEL_STORAGE_VERSION,
                Some(SHAPE_NOTE.to_owned()),
                Some(REBUILD_NOTE.to_owned())
            ))
        );
        assert_eq!(
            check_surreal_schema_on(&db, variant)
                .await
                .expect("schema remains ready after immediate version stamp")
                .status,
            SchemaCheckStatus::Ready
        );

        db.query("CREATE pe:test SET dbnum = 7997;")
            .await
            .expect("create pe row")
            .check()
            .expect("check pe row");
        init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(variant))
            .await
            .expect("re-init surql schema after restart");

        assert_eq!(
            ensure_or_check_storage_version_on(&db).await,
            StartupStorageVersionState::Matched {
                version: MODEL_STORAGE_VERSION
            }
        );
    }

    #[tokio::test]
    async fn legacy_database_with_pe_and_no_version_is_reported_as_mismatch_without_overwriting() {
        use aios_core::model_storage::MODEL_STORAGE_VERSION;
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("legacy_without_version")
            .await
            .expect("select fixture db");
        db.query("CREATE pe:legacy SET dbnum = 7997;")
            .await
            .expect("create legacy pe row")
            .check()
            .expect("check legacy pe row");

        assert_eq!(
            ensure_or_check_storage_version_on(&db).await,
            StartupStorageVersionState::Mismatch {
                stored: None,
                expected: MODEL_STORAGE_VERSION
            }
        );
        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("read stored version on legacy db"),
            None
        );
    }

    #[tokio::test]
    async fn mismatched_version_database_is_reported_without_overwriting() {
        use aios_core::model_storage::{
            MODEL_STORAGE_VERSION, STORAGE_VERSION_RECORD, STORAGE_VERSION_TABLE,
        };
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test")
            .use_db("mismatched_version")
            .await
            .expect("select fixture db");
        let newer = MODEL_STORAGE_VERSION + 1;
        db.query(format!(
            "DEFINE TABLE IF NOT EXISTS {STORAGE_VERSION_TABLE} SCHEMALESS;\n\
             UPSERT {STORAGE_VERSION_RECORD} MERGE {{ version: {newer}, shape: 's', rebuild: 'r' }};"
        ))
        .await
        .expect("seed newer version")
        .check()
        .expect("check newer version");

        assert_eq!(
            ensure_or_check_storage_version_on(&db).await,
            StartupStorageVersionState::Mismatch {
                stored: Some(newer),
                expected: MODEL_STORAGE_VERSION
            }
        );
        assert_eq!(
            stored_version_on(&db)
                .await
                .expect("stored version preserved"),
            Some((newer, Some("s".to_owned()), Some("r".to_owned())))
        );
    }
}
