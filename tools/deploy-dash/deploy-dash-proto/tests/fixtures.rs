//! 每个端点一份样例 JSON（`tests\fixtures\*.json`）：解析成对应的类型、再序列化回去，必须和原文逐字段相等。
//! 夹具里多写了类型里没有的字段、或者漏了字段，这里都会失败——夹具就是协议的样子，面板那边的单测读同一份。

use std::path::PathBuf;

use deploy_dash_proto::*;
use serde::Serialize;
use serde::de::DeserializeOwned;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
}

fn round_trip<T: DeserializeOwned + Serialize>(name: &str) -> T {
    let text = std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| panic!("{name}：{e}"));
    let original: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name} 不是 JSON：{e}"));
    let typed: T = decode(&text).unwrap_or_else(|e| panic!("{name}：{e}"));
    let again: serde_json::Value = serde_json::from_str(&encode(&typed)).unwrap();
    assert_eq!(original, again, "{name}：往返之后不一样");
    typed
}

/// 端点 → 夹具。新增端点时在这里加一行，`every_fixture_is_covered` 会盯着。
const COVERED: [&str; 68] = [
    "ping.json",
    "info.json",
    "status.json",
    "status-summary.json",
    "status-summary-starting.json",
    "jobs-summary-progress.json",
    "logs.json",
    "notices.json",
    "job-request.json",
    "job-accepted.json",
    "job.json",
    "jobs.json",
    "job-output.json",
    "config.json",
    "configure-request.json",
    "fs-probe.json",
    "e3d-projects.json",
    "e3d-mdbs.json",
    "dbnums.json",
    "rooms.json",
    "queue-switch.json",
    "refresh.json",
    "debug-fault.json",
    "debug-fixture.json",
    "debug-response.json",
    "error-busy.json",
    "error-unauthorized.json",
    // 自动升级（设计第 4 节）
    "upgrade-inventory.json",
    "upgrade-inventory-brief.json",
    "upgrade-nonce.json",
    "upgrade-session-created.json",
    "upgrade-manifest.json",
    "upgrade-manifest-agent-only.json",
    "upgrade-session.json",
    "upgrade-blob-ack.json",
    "upgrade-history.json",
    "upgrade-report.json",
    "upgrade-report-rolled-back.json",
    // 多站点（规范 042）
    "sites.json",
    "site-create-request.json",
    "site-create-accepted.json",
    "site-new-defaults.json",
    // 服务守护（规范 045）
    "watchdog.json",
    // 异地协同（规范 046、047）
    "collab-forward.json",
    "collab-activity.json",
    "collab-group.json",
    "collab-group-put.json",
    "broker-status.json",
    "broker-start.json",
    "broker-account-put.json",
    "broker-account-delete.json",
    // 数据管理（ADR-109）
    "db-info.json",
    "db-tables.json",
    "db-table.json",
    "db-records.json",
    "db-count.json",
    "db-record.json",
    "db-query-request.json",
    "db-query.json",
    "db-query-parse-error.json",
    "db-write-request.json",
    "db-migration-connected.json",
    "db-migration-plan.json",
    "db-migration-accepted.json",
    // 项目管理（ADR-108）
    "project-meta.json",
    "project-elements.json",
    // 名称口径（gen-model ADR-098）
    "name-diff.json",
    // 规范校验只读监控
    "rule-check-overview.json",
];

#[test]
fn fixture_constants_match_the_files() {
    use deploy_dash_proto::fixtures as f;
    let pairs = [
        ("ping.json", f::PING),
        ("info.json", f::INFO),
        ("status.json", f::STATUS),
        ("status-summary.json", f::STATUS_SUMMARY),
        ("status-summary-starting.json", f::STATUS_SUMMARY_STARTING),
        ("jobs-summary-progress.json", f::JOBS_SUMMARY_PROGRESS),
        ("logs.json", f::LOGS),
        ("notices.json", f::NOTICES),
        ("job-request.json", f::JOB_REQUEST),
        ("job-accepted.json", f::JOB_ACCEPTED),
        ("job.json", f::JOB),
        ("jobs.json", f::JOBS),
        ("job-output.json", f::JOB_OUTPUT),
        ("config.json", f::CONFIG),
        ("configure-request.json", f::CONFIGURE_REQUEST),
        ("fs-probe.json", f::FS_PROBE),
        ("e3d-projects.json", f::E3D_PROJECTS),
        ("e3d-mdbs.json", f::E3D_MDBS),
        ("dbnums.json", f::DBNUMS),
        ("rooms.json", f::ROOMS),
        ("queue-switch.json", f::QUEUE_SWITCH),
        ("refresh.json", f::REFRESH),
        ("debug-fault.json", f::DEBUG_FAULT),
        ("debug-fixture.json", f::DEBUG_FIXTURE),
        ("debug-response.json", f::DEBUG_RESPONSE),
        ("error-busy.json", f::ERROR_BUSY),
        ("error-unauthorized.json", f::ERROR_UNAUTHORIZED),
        ("upgrade-inventory.json", f::UPGRADE_INVENTORY),
        ("upgrade-inventory-brief.json", f::UPGRADE_INVENTORY_BRIEF),
        ("upgrade-nonce.json", f::UPGRADE_NONCE),
        ("upgrade-session-created.json", f::UPGRADE_SESSION_CREATED),
        ("upgrade-manifest.json", f::UPGRADE_MANIFEST),
        ("upgrade-manifest-agent-only.json", f::UPGRADE_MANIFEST_AGENT_ONLY),
        ("upgrade-session.json", f::UPGRADE_SESSION),
        ("upgrade-blob-ack.json", f::UPGRADE_BLOB_ACK),
        ("upgrade-history.json", f::UPGRADE_HISTORY),
        ("upgrade-report.json", f::UPGRADE_REPORT),
        ("upgrade-report-rolled-back.json", f::UPGRADE_REPORT_ROLLED_BACK),
        ("sites.json", f::SITES),
        ("site-create-request.json", f::SITE_CREATE_REQUEST),
        ("site-create-accepted.json", f::SITE_CREATE_ACCEPTED),
        ("site-new-defaults.json", f::SITE_NEW_DEFAULTS),
        ("watchdog.json", f::WATCHDOG),
        ("collab-forward.json", f::COLLAB_FORWARD),
        ("collab-activity.json", f::COLLAB_ACTIVITY),
        ("collab-group.json", f::COLLAB_GROUP),
        ("collab-group-put.json", f::COLLAB_GROUP_PUT),
        ("broker-status.json", f::BROKER_STATUS),
        ("broker-start.json", f::BROKER_START),
        ("broker-account-put.json", f::BROKER_ACCOUNT_PUT),
        ("broker-account-delete.json", f::BROKER_ACCOUNT_DELETE),
        ("db-info.json", f::DB_INFO),
        ("db-tables.json", f::DB_TABLES),
        ("db-table.json", f::DB_TABLE),
        ("db-records.json", f::DB_RECORDS),
        ("db-count.json", f::DB_COUNT),
        ("db-record.json", f::DB_RECORD),
        ("db-query-request.json", f::DB_QUERY_REQUEST),
        ("db-query.json", f::DB_QUERY),
        ("db-query-parse-error.json", f::DB_QUERY_PARSE_ERROR),
        ("db-write-request.json", f::DB_WRITE_REQUEST),
        ("db-migration-connected.json", f::DB_MIGRATION_CONNECTED),
        ("db-migration-plan.json", f::DB_MIGRATION_PLAN),
        ("db-migration-accepted.json", f::DB_MIGRATION_ACCEPTED),
        ("project-meta.json", f::PROJECT_META),
        ("project-elements.json", f::PROJECT_ELEMENTS),
        ("name-diff.json", f::NAME_DIFF),
        ("rule-check-overview.json", f::RULE_CHECK_OVERVIEW),
    ];
    assert_eq!(pairs.len(), COVERED.len());
    for (name, text) in pairs {
        assert_eq!(std::fs::read_to_string(dir().join(name)).unwrap(), text, "{name}");
    }
    let s: StatusSnapshot = decode(f::STATUS).unwrap();
    assert_eq!(s.seq, 1842);
}

#[test]
fn every_fixture_is_covered() {
    let mut on_disk: Vec<String> = std::fs::read_dir(dir()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".json")).collect();
    on_disk.sort();
    let mut covered: Vec<String> = COVERED.iter().map(|s| s.to_string()).collect();
    covered.sort();
    assert_eq!(on_disk, covered);
}

#[test]
fn db_management() {
    let info: DbInfo = round_trip("db-info.json");
    assert_eq!((info.state.as_str(), info.ns.as_str(), info.db.as_str(), info.viewer_ready, info.write_allowed), (db_state::OK, "1516", "AvevaMarineSample", true, true));

    let tables: DbTables = round_trip("db-tables.json");
    let kinds: Vec<&str> = tables.tables.iter().map(|t| t.kind.as_str()).collect();
    assert_eq!(kinds, [db_table_kind::NORMAL, db_table_kind::NORMAL, db_table_kind::RELATION, db_table_kind::VIEW]);
    let table: DbTableInfo = round_trip("db-table.json");
    assert_eq!((table.fields.len(), table.indexes.len()), (2, 1));

    let page: DbRecordsPage = round_trip("db-records.json");
    assert!(page.has_more && page.sorted);
    let id = &page.rows[0]["id"];
    assert_eq!((id[DB_TYPED_MARK].as_str(), id["q"].as_str()), (Some(db_value_kind::RECORD), Some("pe:13292_0")));
    assert_eq!(page.rows[0]["scale"]["q"], "1f", "值是整数的浮点带着写法，到了网页也分得清");
    assert!(page.rows[1]["odd"].get("q").is_none(), "认不得的值没有写法");
    assert_eq!(page.rows[1]["meta"][DB_TYPED_MARK], db_value_kind::OBJECT);

    let count: DbCount = round_trip("db-count.json");
    assert_eq!(count.count, Some(23780));
    let record: DbRecord = round_trip("db-record.json");
    assert!(record.record.as_ref().is_some_and(|r| r.get("PASS").is_some()), "数据管理页不隐去口令类属性");

    let q: DbQueryRequest = round_trip("db-query-request.json");
    assert_eq!(q.sql.lines().count(), 3);
    let r: DbQueryResult = round_trip("db-query.json");
    assert_eq!((r.mode.as_str(), r.statements.len(), r.truncated), (db_mode::READ, 3, true));
    assert_eq!((r.statements[0].rows, r.statements[0].truncated), (Some(23780), true));
    assert_eq!((r.statements[1].status.as_str(), r.statements[1].rows), ("ERR", None));
    let bad: DbQueryResult = round_trip("db-query-parse-error.json");
    assert_eq!((bad.state.as_str(), bad.error_line, bad.error_column, bad.statements.len()), (db_state::PARSE_ERROR, Some(1), Some(7), 0));

    let w: DbWriteRequest = round_trip("db-write-request.json");
    assert!(w.confirm);
    let connection: DbMigrationConnected = round_trip("db-migration-connected.json");
    assert_eq!(connection.idle_seconds, 900);
    let accepted: JobAccepted = round_trip("db-migration-accepted.json");
    assert_eq!(accepted.job.kind, JobKindName::DbMigration);
    assert_eq!(accepted.job.migration.unwrap().tables[0].state, DbMigrationState::Pending);
    let migration: DbMigrationPlan = round_trip("db-migration-plan.json");
    assert!(migration.tables[0].selected && migration.tables[0].target.is_none());
    assert!(!migration.tables[1].eligible);
    assert_eq!(migration.tables[1].source.as_ref().unwrap().count, None);
    assert!(decode::<DbMigrationChoice>(r#"{"name":"review_tasks","replace":true}"#).is_err());
    let choice: DbMigrationChoice = decode(r#"{"name":"review_tasks","action":"clear_import"}"#).unwrap();
    assert_eq!(choice.action, DbMigrationAction::ClearImport);
    let no_confirm: DbWriteRequest = decode(r#"{"sql":"DELETE pe:1;"}"#).unwrap();
    assert!(!no_confirm.confirm, "没写 confirm 就是没确认");
    let old: DbInfo = decode(r#"{"schema":1,"agent_version":"0.1.0","state":"ok","something_new":1}"#).unwrap();
    assert_eq!((old.tables, old.write_allowed), (0, false), "少写的字段取缺省值，多出来的忽略");
}

#[test]
fn ping_and_info() {
    let p: Ping = round_trip("ping.json");
    assert_eq!((p.agent.as_str(), p.schema), (AGENT_NAME, SCHEMA));
    let i: AgentInfo = round_trip("info.json");
    assert!(!i.mock);
    assert!(i.caps.iter().any(|c| c == "fs.probe"));
}

#[test]
fn status_full_and_summary() {
    let s: StatusSnapshot = round_trip("status.json");
    assert_eq!(s.services.len(), 4);
    let rs = s.service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.reason_code, rs.cpu_pct, rs.pid), (SvcState::Bad, ReasonCode::NotRunning, None, 0));
    assert_eq!(s.service(SvcName::Database).unwrap().reason_code, ReasonCode::None);
    assert_eq!(s.service(SvcName::Frontend).unwrap().reason_code, ReasonCode::WaitingStorageVersion);
    assert_eq!(s.job.as_ref().unwrap().progress.as_ref().unwrap().step, "rs-server");
    assert_eq!(s.jobs_summary.as_ref().unwrap().rows[0].state, QueueState::Running);
    assert_eq!(s.log_heads["backend"], 12990);
    // summary() 摘出来的和 summary 夹具同形
    let sum: StatusSummary = round_trip("status-summary.json");
    assert_eq!(s.summary().services.iter().map(|x| x.name).collect::<Vec<_>>(), sum.services.iter().map(|x| x.name).collect::<Vec<_>>());
}

/// Spec 043 加的 `waiting_on_link`：往返不变；门开着的行不发这一格，没有的时刻不发那一项。
#[test]
fn queue_row_waiting_on_link() {
    let wire = serde_json::json!({
        "dbnum": 7333, "state": "queued", "intent": "增量", "phase": "catalog", "since": null, "task_id": "",
        "waiting_on_link": { "reason": "settling", "since": "2026-11-20T10:02:13+08:00", "until": "2026-11-20T10:05:13+08:00" }
    });
    let row: QueueRow = serde_json::from_value(wire.clone()).unwrap();
    let settling = LinkWaitRow {
        reason: "settling".into(),
        since: Some("2026-11-20T10:02:13+08:00".into()),
        until: Some("2026-11-20T10:05:13+08:00".into()),
    };
    assert_eq!(row.extra.waiting_on_link.as_ref(), Some(&settling));
    assert_eq!(serde_json::to_value(&row).unwrap(), wire, "往返不变");
    let down = LinkWaitRow { reason: "down".into(), ..LinkWaitRow::default() };
    assert_eq!(serde_json::to_value(&down).unwrap(), serde_json::json!({ "reason": "down" }));
    let open = QueueRow { extra: QueueRowExtra::default(), ..row };
    assert!(serde_json::to_value(&open).unwrap().get("waiting_on_link").is_none(), "门开着：不发这一格");
}

/// 前置库已经失败停跑：`waiting_on_blocked` 往返不变，空的不发。
#[test]
fn queue_row_waiting_on_blocked_round_trips_and_stays_absent_when_empty() {
    let wire = serde_json::json!({
        "dbnum": 8000, "state": "queued", "intent": "增量", "phase": "design", "since": null, "task_id": "",
        "waiting_on": [1112, 24381], "waiting_on_blocked": [1112]
    });
    let row: QueueRow = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(row.extra.waiting_on, vec![1112, 24381]);
    assert_eq!(row.extra.waiting_on_blocked, vec![1112]);
    assert_eq!(serde_json::to_value(&row).unwrap(), wire, "往返不变");
    let clear = QueueRow { extra: QueueRowExtra { waiting_on_blocked: Vec::new(), ..row.extra.clone() }, ..row };
    assert!(serde_json::to_value(&clear).unwrap().get("waiting_on_blocked").is_none(), "空的不发");
}

/// 失败记录的 `id`：往返不变；老代理、老后端的记录没有，读出来是 `None`，`None` 也不发。
#[test]
fn failure_row_id_round_trips_and_stays_absent_for_old_records() {
    let wire = serde_json::json!({ "at": "2026-12-03T13:09:14+08:00", "dbnum": 5100, "message": "extent 1 page 47 is page type 4294967295", "id": "bf-20261203T130914.123-5100-1" });
    let row: FailureRow = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(row.id.as_deref(), Some("bf-20261203T130914.123-5100-1"));
    assert_eq!(serde_json::to_value(&row).unwrap(), wire, "往返不变");
    let old = serde_json::json!({ "at": "2026-11-12T18:40:00+08:00", "dbnum": 8000, "message": "解析失败：元件 0042 的属性表读不到" });
    let row: FailureRow = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(row.id, None);
    assert_eq!(serde_json::to_value(&row).unwrap(), old, "没有 id 不发");
}

/// Spec 043 加的目录依赖两格：往返不变；没报的时候不发，老样例读出来是空的。
#[test]
fn row_progress_dependency_cells() {
    let wire = serde_json::json!({
        "dbnum": 7997, "state": "running", "intent": "初始化", "phase": "design", "since": null, "task_id": "db-7",
        "progress": { "stage": "dependency_write", "data_done": 42252, "data_total": 42252, "dependency_done": 3, "dependency_total": 1068 }
    });
    let row: QueueRow = serde_json::from_value(wire.clone()).unwrap();
    let p = row.extra.progress.clone().unwrap();
    assert_eq!((p.dependency_done, p.dependency_total), (Some(3), Some(1068)));
    assert_eq!(serde_json::to_value(&row).unwrap(), wire, "往返不变");
    let without = serde_json::to_value(RowProgress { dependency_done: None, dependency_total: None, ..p }).unwrap();
    assert!(without.get("dependency_done").is_none() && without.get("dependency_total").is_none(), "{without}");
    let j: BackendJobsSummary = round_trip("jobs-summary-progress.json");
    let old = j.rows[0].extra.progress.as_ref().unwrap();
    assert_eq!((old.dependency_done, old.dependency_total), (None, None), "不报这一段的后端");
}

/// Spec 041 加的格子：带进度的样例往返不变；老代理不发时读成缺省值；老面板读新样例不出错、挂起的行落到 `Unknown`。
#[test]
fn jobs_summary_with_progress() {
    let j: BackendJobsSummary = round_trip("jobs-summary-progress.json");
    let run = &j.rows[0];
    assert_eq!((run.state, run.extra.source.as_str(), run.extra.origin_refno.as_str()), (QueueState::Running, "node_generate", "24381/535"));
    let p = run.extra.progress.as_ref().unwrap();
    assert_eq!((p.data_done, p.data_total, p.units_done, p.units_total, p.units_failed), (Some(127564), Some(170086), Some(4131), Some(6772), Some(2)));
    assert_eq!(run.extra.prerequisites, Some(PrereqProgress { total: 5, done: 5, failed: 0, running_dbnum: None }));
    assert_eq!((j.rows[3].state, j.rows[3].extra.waiting_on.as_slice()), (QueueState::Held, &[7333][..]));
    assert_eq!(j.rows[2].extra.model_start_sesno, Some(39));
    assert_eq!((j.recent.len(), j.done_24h), (2, Some(DoneCount { ok: 18, failed: 1 })));

    // 老代理：只有原来那几格
    let s: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    let old = s.jobs_summary.unwrap();
    assert!(old.rows.iter().all(|r| r.extra == QueueRowExtra::default()));
    assert_eq!((old.recent.len(), old.done_24h), (0, None));

    // 老面板：只认原来的行格子，状态认不出的落到自己的兜底
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OldState {
        Running,
        Queued,
        #[serde(other)]
        Unknown,
    }
    #[derive(serde::Deserialize)]
    struct OldRow {
        dbnum: u32,
        state: OldState,
    }
    #[derive(serde::Deserialize)]
    struct OldJobs {
        held: u32,
        rows: Vec<OldRow>,
    }
    let old_panel: OldJobs = decode(fixtures::JOBS_SUMMARY_PROGRESS).unwrap();
    assert_eq!(old_panel.held, 1);
    let listed: Vec<u32> = old_panel.rows.iter().filter(|r| !matches!(r.state, OldState::Unknown)).map(|r| r.dbnum).collect();
    assert_eq!(listed, [7997, 7333, 8000]);
    assert!(matches!(old_panel.rows[0].state, OldState::Running) && matches!(old_panel.rows[1].state, OldState::Queued));
}

/// 摘要后加的 `stack.first_run`、`stack.lock_command`：从完整快照摘出来；老代理不发时读成缺省值；老面板读新摘要不出错。
#[test]
fn summary_first_run_and_lock_command() {
    let starting: StatusSummary = round_trip("status-summary-starting.json");
    assert_eq!((starting.stack.first_run, starting.stack.lock_command.as_str(), starting.job.is_none()), (false, "up", true));

    let mut s: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    assert_eq!((s.summary().stack.first_run, s.summary().stack.lock_command.as_str()), (false, "up"), "status.json 的锁被 up 占着");
    s.stack.first_run = true;
    s.lock = LockInfo::default();
    assert_eq!((s.summary().stack.first_run, s.summary().stack.lock_command.as_str()), (true, ""));
    s.lock = LockInfo { held: true, command: " ".into(), pid: 1, since: String::new() };
    assert_eq!(s.summary().stack.lock_command, "unknown", "占着锁但读不出命令名");

    // 老代理：摘要里没有这两个字段
    let mut old: serde_json::Value = serde_json::from_str(fixtures::STATUS_SUMMARY_STARTING).unwrap();
    let stack = old["stack"].as_object_mut().unwrap();
    stack.remove("first_run");
    stack.remove("lock_command");
    let from_old: StatusSummary = decode(&old.to_string()).unwrap();
    assert_eq!((from_old.stack.name.as_str(), from_old.stack.first_run, from_old.stack.lock_command.as_str()), ("plant-stack", false, ""));

    // 老面板：只认 stack.name 的类型读新摘要，多出来的字段忽略
    #[derive(serde::Deserialize)]
    struct OldStack {
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct OldSummary {
        schema: u32,
        stack: OldStack,
    }
    let o: OldSummary = decode(fixtures::STATUS_SUMMARY_STARTING).unwrap();
    assert_eq!((o.schema, o.stack.name.as_str()), (SCHEMA, "plant-stack"));
}

#[test]
fn logs_and_notices() {
    let l: LogsResponse = round_trip("logs.json");
    assert_eq!((l.source, l.from, l.next, l.lines.len()), (LogSourceName::Backend, 12346, 12348, 3));
    assert_eq!(l.lines[1].level, LogLevel::Warn);
    let n: NoticesResponse = round_trip("notices.json");
    assert_eq!(n.notices[0].kind, NoticeKind::Warning);
}

#[test]
fn jobs() {
    let r: JobRequest = round_trip("job-request.json");
    assert_eq!((r.kind, r.args.dbnums.as_deref(), r.confirm), (JobKindName::Init, Some(&[7997u32, 8000][..]), true));
    let a: JobAccepted = round_trip("job-accepted.json");
    assert_eq!((a.job_id, a.job.state), (18, JobState::Queued));
    let d: JobDetail = round_trip("job.json");
    assert_eq!((d.job.id, d.job.exit_code, d.job.busy_reasons.len()), (17, Some(6), 1));
    let l: JobList = round_trip("jobs.json");
    assert_eq!(l.jobs.iter().map(|j| j.state).collect::<Vec<_>>(), vec![JobState::Done, JobState::Done, JobState::Rejected]);
    assert_eq!(l.jobs[0].result.as_ref().unwrap().doctor.as_ref().unwrap().problems[0].field, "project.e3d_root");
    assert_eq!(l.jobs[1].result.as_ref().unwrap().preview.as_ref().unwrap()[0], PreviewRow { dbnum: 7997, changes: 12 });
    assert_eq!(l.jobs[2].args.service, Some(SvcName::RsServer));
    let o: JobOutput = round_trip("job-output.json");
    assert_eq!((o.job_id, o.next), (17, 3));
}

#[test]
fn config_probe_dbnums_queue_refresh() {
    let c: ConfigSummary = round_trip("config.json");
    assert_eq!(c.guard.protect_ports, vec![8023, 8029]);
    assert_eq!((c.database.host.as_str(), c.database.password_set), ("127.0.0.1", false));
    assert_eq!(c.rs_server, RsServerConfigSummary::default());
    // 老代理没有 database / rs_server 字段时也能反序列化并回落默认值
    let mut legacy: serde_json::Value = serde_json::from_str(fixtures::CONFIG).unwrap();
    legacy.as_object_mut().unwrap().remove("database");
    legacy.as_object_mut().unwrap().remove("rs_server");
    let c_legacy: ConfigSummary = decode(&legacy.to_string()).unwrap();
    assert_eq!((c_legacy.database.host.as_str(), c_legacy.database.password_set), ("127.0.0.1", false));
    assert_eq!(c_legacy.rs_server, RsServerConfigSummary::default());
    assert_eq!((c.rooms.enabled, c.rooms.key_words.as_slice()), (true, ["-RM".to_string()].as_slice()));
    // 老代理不报 rooms：按有房间、关键字不知道
    legacy.as_object_mut().unwrap().remove("rooms");
    let c_legacy: ConfigSummary = decode(&legacy.to_string()).unwrap();
    assert_eq!(c_legacy.rooms, RoomsConfig::default());
    // 工程名锁没锁（规范 042）：没锁时不带这一项，老代理不报也按没锁读；锁了才带
    assert!(!c.project_name_locked && !c_legacy.project_name_locked && !encode(&c).contains("project_name_locked"));
    let locked = ConfigSummary { project_name_locked: true, ..c.clone() };
    let sent: serde_json::Value = serde_json::from_str(&encode(&locked)).unwrap();
    assert_eq!(sent["project_name_locked"], true);
    assert_eq!(decode::<ConfigSummary>(&sent.to_string()).unwrap(), locked);
    let q: ConfigureRequest = round_trip("configure-request.json");
    assert_eq!((q.project.code.as_str(), q.confirm), ("1516", true));
    let f: FsProbe = round_trip("fs-probe.json");
    assert!(f.exists && f.is_dir && f.readable);
    let ps: E3dProjectList = round_trip("e3d-projects.json");
    assert_eq!((ps.projects[0].name.as_str(), ps.projects[0].code.as_str()), ("AvevaMarineSample", "AMS"));
    let ms: E3dMdbList = round_trip("e3d-mdbs.json");
    assert_eq!(ms.mdbs.first().map(String::as_str), Some("ALL"));
    let d: DbnumList = round_trip("dbnums.json");
    assert_eq!(d.dbnums[1].pieces, None);
    let s: QueueSwitch = round_trip("queue-switch.json");
    assert_eq!(s.paused, Some(true));
    let o: OkResponse = round_trip("refresh.json");
    assert!(o.ok);
}

#[test]
fn debug_and_errors() {
    let f: DebugFault = round_trip("debug-fault.json");
    assert_eq!(f.fault, FaultName::FieldIncident);
    let x: DebugFixture = round_trip("debug-fixture.json");
    assert_eq!(x.fixture, FixtureName::RunningHealthy);
    let r: DebugResponse = round_trip("debug-response.json");
    let seed = r.history_seed.unwrap();
    assert_eq!((seed.states.len(), seed.cpu[2][1]), (4, None));
    let b: ErrorBody = round_trip("error-busy.json");
    assert_eq!((b.error.as_str(), b.busy_job_id), (error_code::BUSY, Some(17)));
    let u: ErrorBody = round_trip("error-unauthorized.json");
    assert_eq!(u.error, error_code::UNAUTHORIZED);
}

/// 老面板遇到新代理多出来的字段、取值：字段忽略，枚举落到 `Unknown`，不会整份解析失败。
#[test]
fn unknown_fields_and_values_are_tolerated() {
    let text = r#"{ "name": "database", "state": "hibernating", "reason_code": "cosmic_ray", "brand_new_field": 1 }"#;
    let s: SummaryService = decode(text).unwrap();
    assert_eq!((s.name, s.state, s.reason_code), (SvcName::Database, SvcState::Unknown, ReasonCode::Unknown));
    let k: JobRequest = decode(r#"{ "kind": "teleport" }"#).unwrap();
    assert_eq!(k.kind, JobKindName::Unknown);
    assert_eq!((k.args, k.confirm), (JobArgs::default(), false), "args、confirm 可以不写");
    assert_eq!(encode(&ReasonCode::None), "\"\"");
    assert_eq!(encode(&SvcName::RsServer), "\"rs_server\"");
    assert_eq!(encode(&JobKindName::PreviewUpdate), "\"preview_update\"");
    assert_eq!(encode(&JobArgs { force: Some(true), ..Default::default() }), r#"{"force":true}"#, "没用到的参数不写");
}

/// 状态的 `backend` 后加的三格必备数据（ADR-110：结论、原因、计数）：老快照里没有，读成空的，往返之后也不多出来；
/// 带了就原样往返，空的格子不写出；只带结论、计数少几格、多出不认识的格子都读得出来。「还在入库」「没入库」两个判据只认
/// 后端报了的，老后端不报（空串）两样都不算。
#[test]
fn essential_data_fields_are_additive() {
    // 老快照：读成缺省值，写回去不出现
    let old: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    let b = old.backend.clone().unwrap();
    assert_eq!((b.essential_verdict.as_str(), b.essential_reason.as_str(), b.essential_counts), ("", "", None));
    assert!(!b.essential_loading() && !b.essential_failed(), "老后端不报这一格：两样都不算");
    let again: serde_json::Value = serde_json::from_str(&encode(&old)).unwrap();
    for key in ["essential_verdict", "essential_reason", "essential_counts"] {
        assert!(again["backend"].get(key).is_none(), "老快照往返之后多出了 {key}");
    }

    // 新快照：没有全部入库
    let mut s = old.clone();
    let backend = s.backend.as_mut().unwrap();
    backend.essential_verdict = "failed".into();
    backend.essential_reason = "DICT 5100：入库失败 3 次，已停止自动重试：文件被占用".into();
    backend.essential_counts = Some(EssentialCounts { total: 17, reached: 16, failed: 1, behind: 0 });
    let text = encode(&s);
    let back: StatusSnapshot = decode(&text).unwrap();
    assert_eq!(back, s);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["backend"]["essential_verdict"], "failed");
    assert_eq!(json["backend"]["essential_counts"], serde_json::json!({ "total": 17, "reached": 16, "failed": 1, "behind": 0 }));
    let b = back.backend.as_ref().unwrap();
    assert!(b.essential_failed() && !b.essential_loading());

    // 全部入库：没有原因，那一格不写出
    let backend = s.backend.as_mut().unwrap();
    backend.essential_verdict = "ready".into();
    backend.essential_reason = String::new();
    backend.essential_counts = Some(EssentialCounts { total: 17, reached: 17, failed: 0, behind: 0 });
    let json: serde_json::Value = serde_json::from_str(&encode(&s)).unwrap();
    assert!(json["backend"].get("essential_reason").is_none(), "空的原因不该写出");
    assert_eq!(json["backend"]["essential_verdict"], "ready");

    // 只带了结论、计数少几格、多出不认识的格子：照样读得出来
    let partial: BackendHealth = decode(
        r#"{"status":"ok","degraded_sections":[],"mdb_closure_status":"ok","worker_alive":true,"worker_idle_secs":1,"requests_total":null,"queue_paused":false,"storage_caught_up":true,"essential_verdict":"loading","essential_counts":{"total":17,"reached":3,"later":9},"essential_later":true}"#,
    )
    .unwrap();
    assert!(partial.essential_loading() && !partial.essential_failed());
    assert_eq!(partial.essential_reason, "");
    assert_eq!(partial.essential_counts, Some(EssentialCounts { total: 17, reached: 3, failed: 0, behind: 0 }));
    // 读透形态（不入库）：结论是 off，没有计数，两个判据都不算
    let off = BackendHealth { essential_verdict: "off".into(), ..Default::default() };
    assert!(!off.essential_loading() && !off.essential_failed());
    assert!(serde_json::from_str::<serde_json::Value>(&encode(&off)).unwrap().get("essential_counts").is_none());
}

/// 房间那一节后加的字段（阶段进度、认定的三个数、现行规则、重新初始化的回执）：老快照里没有，往返之后也不多出来；
/// 新字段写出去再读回来一样、空的格子不写出；回执还没收尾时算在忙，生成模型要挡住。
#[test]
fn room_reinit_fields_are_additive() {
    // 老快照：读成缺省值，写回去不出现
    let old: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    let b = old.backend.clone().unwrap();
    assert_eq!((b.room_progress_done, b.room_progress_total, b.room_funnel, b.room_rule.clone(), b.room_reinit.clone()), (0, 0, None, None, None));
    assert!(!b.room_busy());
    let again: serde_json::Value = serde_json::from_str(&encode(&old)).unwrap();
    for key in ["room_progress_done", "room_progress_total", "room_funnel", "room_rule", "room_reinit"] {
        assert!(again["backend"].get(key).is_none(), "老快照往返之后多出了 {key}");
    }

    // 新快照：一趟正在重新生成面板
    let mut s = old.clone();
    let backend = s.backend.as_mut().unwrap();
    backend.room_status = "ready".into();
    backend.room_phase = "panel-generate".into();
    backend.room_progress_done = 57;
    backend.room_progress_total = 230;
    backend.room_funnel = Some(RoomFunnel { candidates: 7339, keyword_hits: 215, compliant: 215 });
    backend.room_rule = Some(RoomRule { room_noun: "FRMW".into(), panel_depth: 2, key_words: vec!["-RM".into()], extract_rule: None, name_rule: Some(r"^[A-Z]\d{3}$".into()), name_rule_text: "房间号须为 1 位大写字母加 3 位数字，如 R972".into() });
    backend.room_reinit = Some(RoomReinit {
        state: "running".into(),
        stage: "panel-generate".into(),
        started_at: "2026-11-18T15:01:05.123+08:00".into(),
        cleared: true,
        clear: "房间关系 63,632 行".into(),
        ..Default::default()
    });
    let text = encode(&s);
    let back: StatusSnapshot = decode(&text).unwrap();
    assert_eq!(back, s);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let reinit = &json["backend"]["room_reinit"];
    assert_eq!((&reinit["state"], &reinit["cleared"]), (&serde_json::json!("running"), &serde_json::json!(true)));
    for key in ["finished_at", "duration_ms", "error", "generate", "recompute", "rooms", "panels", "libraries", "libraries_failed", "startup_action", "startup_duration_ms", "startup_error"] {
        assert!(reinit.get(key).is_none(), "空的 {key} 不该写出");
    }
    // 状态写着 ready，但这一趟还没收尾：算在忙，勾了「忽略缺口」也要挡住
    let b = back.backend.as_ref().unwrap();
    assert!(b.room_busy());
    assert!(b.room_init_block(true).unwrap().contains("正在初始化"));

    // 回执各种结局下「忙」的判据
    let mut r = RoomReinit { state: "succeeded".into(), ..Default::default() };
    assert!(!r.in_progress());
    r.state = "interrupted".into();
    assert!(!r.in_progress(), "被中断、补齐还没开张：不算在忙");
    r.startup_action = "recompute".into();
    assert!(r.completing() && r.in_progress(), "后端重启后正在补齐");
    r.startup_duration_ms = Some(812);
    r.startup_error = "库 7997 没算成".into();
    assert!(!r.in_progress(), "补齐没做成：不再算忙");

    // 只带了几格的回执照样读得出来，多出来的格子忽略
    let partial: BackendHealth = decode(
        r#"{"status":"ok","degraded_sections":[],"mdb_closure_status":"ok","worker_alive":true,"worker_idle_secs":1,"requests_total":null,"queue_paused":false,"storage_caught_up":true,"room_status":"ready","room_reinit":{"state":"succeeded","rooms":215,"brand_new_field":1},"room_funnel":{"candidates":3}}"#,
    )
    .unwrap();
    let r = partial.room_reinit.clone().unwrap();
    assert_eq!((r.state.as_str(), r.rooms, r.panels, r.cleared), ("succeeded", Some(215), None, false));
    assert_eq!(partial.room_funnel, Some(RoomFunnel { candidates: 3, keyword_hits: 0, compliant: 0 }));
    assert!(!partial.room_busy());
}

/// 房间清单（`GET /v1/rooms`）：样例往返；字段少了照样能读；不认识的 `state` / `counts` 取值原样读成字符串；
/// 构件数「不知道」写出去是 `null`，和 0 分得开。状态里的 `room_generation`：老快照没有也能读，空的不写出。
#[test]
fn rooms_list_and_room_generation() {
    let r: RoomList = round_trip("rooms.json");
    assert_eq!((r.schema, r.seq, r.at.as_deref()), (SCHEMA, 3, Some("2026-11-19T10:15:42+08:00")));
    assert!(r.read.is_ok());
    assert_eq!((r.read.state.as_str(), r.read.counts.as_str()), (rooms_state::OK, rooms_counts::READY));
    assert_eq!((r.read.reason.as_str(), r.read.counts_reason.as_str()), ("", ""));
    assert_eq!(r.read.owed_dbnums, Some(vec![8000]));
    assert_eq!(r.read.generation.len(), 64);
    let rows = &r.read.rooms;
    assert_eq!(rows.len(), 5);
    // 不同库里同一个房间号：两行都在，靠编号和所在库分得开
    assert_eq!((rows[0].room_num.as_str(), rows[1].room_num.as_str()), ("R101", "R101"));
    assert_ne!(rows[0].refno, rows[1].refno);
    assert_eq!((rows[0].dbnum, rows[1].dbnum), (Some(7997), Some(8000)));
    // 没有名称是空串；所在库答不出是 null
    assert_eq!((rows[2].name.as_str(), rows[3].dbnum), ("", None));
    // 0 个构件和「不知道」是两回事，写出去也分得开
    assert_eq!((rows[2].member_count, rows[4].member_count), (Some(0), None));
    assert!(encode(&rows[2]).contains(r#""member_count":0"#));
    assert!(encode(&rows[4]).contains(r#""member_count":null"#));
    assert_eq!((rows[0].panel_count, rows[0].member_count, rows[4].panel_count), (6, Some(482), 0));

    // 字段少了照样能读：全是缺省值，不会被当成一份可用的清单
    let bare: RoomList = decode("{}").unwrap();
    assert_eq!(bare, RoomList::default());
    assert!(!bare.read.is_ok());
    assert_eq!((bare.at.clone(), bare.read.owed_dbnums.clone(), bare.read.rooms.len()), (None, None, 0));
    let row: RoomRow = decode(r#"{"refno":"24381_100"}"#).unwrap();
    assert_eq!((row.refno.as_str(), row.dbnum, row.panel_count, row.member_count), ("24381_100", None, 0, None));

    // 新代理多出来的取值和字段：取值原样留成字符串（怎么说由面板定），字段忽略，不会整份解析失败
    let odd: RoomList = decode(r#"{"schema":1,"state":"hibernating","counts":"estimated","brand_new_field":1,"rooms":[{"refno":"24381_100","brand_new_field":2}]}"#).unwrap();
    assert_eq!((odd.read.state.as_str(), odd.read.counts.as_str(), odd.read.rooms.len()), ("hibernating", "estimated", 1));
    assert!(!odd.read.is_ok());

    // 读不到清单的回答：不带行，构件数是「不知道」，欠账的库也是「不知道」（null），不是空表
    let down = RoomList { schema: SCHEMA, agent_version: "0.1.0".into(), at: None, seq: 0, read: RoomsRead::unavailable(rooms_state::BACKEND_DOWN, "后端没有应答") };
    let text = encode(&down);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "schema": 1, "agent_version": "0.1.0", "at": null, "seq": 0,
            "state": "backend_down", "reason": "后端没有应答", "generation": "",
            "counts": "unknown", "counts_reason": "", "owed_dbnums": null, "rooms": []
        })
    );
    let back: RoomList = decode(&text).unwrap();
    assert_eq!(back, down);

    // 状态里的房间代号：老快照没有 → 空串，往返之后不多出来；有值照写照读
    let old: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    assert_eq!(old.backend.as_ref().unwrap().room_generation, "");
    let again: serde_json::Value = serde_json::from_str(&encode(&old)).unwrap();
    assert!(again["backend"].get("room_generation").is_none(), "老快照往返之后多出了 room_generation");
    let mut s = old.clone();
    s.backend.as_mut().unwrap().room_generation = r.read.generation.clone();
    let text = encode(&s);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["backend"]["room_generation"], serde_json::json!(r.read.generation));
    let back: StatusSnapshot = decode(&text).unwrap();
    assert_eq!(back, s);
}

/// 名称口径（`GET /v1/name-diff`）：样例往返，后端的应答原样留在 `report` 里（代理不解释，多出来的字段也不丢）；
/// 读不到的回答只有 `state`、`reason`、`code` 有话，`report` 写出去是 `null`。
#[test]
fn name_diff_view() {
    let v: NameDiffView = round_trip("name-diff.json");
    assert_eq!((v.state.as_str(), v.code.as_str()), (project_state::OK, ""));
    let report = v.report.as_ref().expect("样例带结果");
    assert_eq!((&report["dbnum"], &report["a"], &report["target_sesno"]), (&serde_json::json!(8000), &serde_json::json!(787), &serde_json::json!(788)));
    let rows = report["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 4);
    assert_eq!((rows[0]["category"].as_str(), rows[0]["renumbered"].as_bool()), (Some("modified"), Some(true)));
    assert_eq!(report["counts"]["renumbered"], 2);

    let bare: NameDiffView = decode("{}").unwrap();
    assert_eq!(bare, NameDiffView::default());
    let odd: NameDiffView = decode(r#"{"state":"ok","brand_new_field":1,"report":{"brand_new_field":[1,2]}}"#).unwrap();
    assert_eq!(odd.report.as_ref().unwrap()["brand_new_field"][1], 2, "report 里不认识的字段原样留着");

    let failed = NameDiffView {
        schema: SCHEMA,
        agent_version: "0.1.8".into(),
        state: project_state::ERROR.into(),
        reason: "会话 9 不在 dbnum 8000 的会话链上".into(),
        code: "SESSION_NOT_FOUND".into(),
        report: None,
    };
    let back: NameDiffView = decode(&encode(&failed)).unwrap();
    assert_eq!(back, failed);
    assert!(encode(&failed).contains(r#""report":null"#));
}

/// 项目管理（`GET /v1/project`、`GET /v1/project/elements`，ADR-108）：样例往返；元素数「数不出来」写出去是 `null`，
/// 和 0 行分得开；字段少了、多了照样能读；读不到的回答只有 `state` 与 `reason` 有话。
#[test]
fn project_meta_and_elements() {
    let m: ProjectMeta = round_trip("project-meta.json");
    assert_eq!((m.state.as_str(), m.data_face.as_str(), m.queue_paused), (project_state::OK, "ingest", true));
    let libs: Vec<(u32, &str)> = m.libraries.iter().map(|l| (l.dbnum, l.db_type.as_str())).collect();
    assert_eq!(libs, [(8191, "SYST"), (8190, "COMM"), (8002, "DICT")]);
    let (syst, comm, dict) = (&m.libraries[0], &m.libraries[1], &m.libraries[2]);
    assert_eq!((syst.file_latest_sesno, syst.applied_sesno, syst.initialized, syst.elements), (1512, 1512, true, Some(47)));
    assert_eq!(syst.nouns.iter().map(|n| n.rows).sum::<u64>(), 47);
    assert_eq!(syst.write_state.as_ref().map(|w| w.status.as_str()), Some("finished"));
    // 暂停中排着的人工重新初始化
    assert_eq!(comm.queue.len(), 1);
    assert_eq!((comm.queue[0].intent.as_str(), comm.queue[0].reinit_trigger.as_deref()), ("reinitialize", Some("manual")));
    // 元素数数不出来和 0 行是两回事，写出去也分得开
    assert_eq!((comm.elements, dict.elements), (None, Some(0)));
    assert!(encode(comm).contains(r#""elements":null"#));
    assert!(encode(dict).contains(r#""elements":0"#));
    // 从没被任务写过：写状态是 null；首载在跑
    assert_eq!((dict.initialized, dict.write_state.is_none(), dict.queue[0].state.as_str()), (false, true, "running"));

    // 字段少了照样能读：全是缺省值；新代理多出来的取值原样留成字符串，字段忽略
    let bare: ProjectMeta = decode("{}").unwrap();
    assert_eq!(bare, ProjectMeta::default());
    let odd: ProjectMeta = decode(r#"{"state":"hibernating","brand_new_field":1,"libraries":[{"dbnum":8191,"brand_new_field":2}]}"#).unwrap();
    assert_eq!((odd.state.as_str(), odd.libraries.len(), odd.libraries[0].elements), ("hibernating", 1, None));

    // 读不到的回答：没有行，往返不变
    let down = ProjectMeta {
        schema: SCHEMA,
        agent_version: "0.1.6".into(),
        state: project_state::BACKEND_DOWN.into(),
        reason: "后端没在跑：先一键启动".into(),
        ..ProjectMeta::default()
    };
    let back: ProjectMeta = decode(&encode(&down)).unwrap();
    assert_eq!(back, down);
    assert!(back.libraries.is_empty());

    let p: MetaElementPage = round_trip("project-elements.json");
    assert_eq!((p.dbnum, p.db_type.as_str(), p.noun.as_deref(), p.q.as_deref()), (8191, "SYST", Some("USER"), None));
    assert_eq!((p.start, p.limit, p.total, p.items.len()), (0, 2, 4, 2));
    assert_eq!(p.redacted, ["PASEXT", "PASS"]);
    assert!(p.items.iter().all(|r| !r.attributes.contains_key("PASS") && !r.attributes.contains_key("PASEXT")));
    assert!(p.truncated.is_empty());
    // 值太长只给了开头的键名；老后端不带这一项也能读
    let cut: MetaElementPage = decode(r#"{"dbnum":8190,"truncated":["UCURD"]}"#).unwrap();
    assert_eq!(cut.dbnum, 8190);
    assert_eq!(cut.truncated, ["UCURD"]);
    let old: MetaElementPage = decode(r#"{"dbnum":8191,"redacted":["PASS"]}"#).unwrap();
    assert!(old.truncated.is_empty());
    assert_eq!((p.items[0].sesno, p.items[1].sesno), (Some(1500), None));
    assert_eq!(p.items[0].attributes["TEAM"], serde_json::json!(["8191_3"]));
    // 库顶的元素没有父
    let top: MetaElementRow = decode(r#"{"refno":"8191_1","name":"/*","noun":"WORL"}"#).unwrap();
    assert_eq!((top.owner, top.attributes.len()), (None, 0));
}

/// 站点清单：默认站点排第一条；读不到的（端口、服务数）写出去是 `null`，和 0 分得开。
#[test]
fn site_list() {
    let list: SiteList = round_trip("sites.json");
    assert_eq!((list.schema, list.sites.len()), (SCHEMA, 3));
    assert_eq!(list.sites.iter().filter(|s| s.is_default).count(), 1, "默认站点有且只有一个");
    let (first, second, gone) = (&list.sites[0], &list.sites[1], &list.sites[2]);
    assert!(first.is_default && first.dir.is_empty(), "默认站点排第一条，不在 sites\\ 下");
    assert_eq!((first.state, first.services), (SiteState::Configured, Some(SiteServiceCount { enabled: 4, ok: 4 })));
    // 名字里有空格和冒号：名字原样给，文件夹名是另一回事
    assert_eq!((second.name.as_str(), second.dir.as_str()), ("示例 二期:扩建", "示例 二期_扩建"));
    assert_eq!(second.ports, Some(SitePorts { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 }));
    // 文件夹不在了：端口、服务数是「不知道」（null），版本是空串
    assert_eq!((gone.state, gone.ports, gone.services, gone.version.as_str()), (SiteState::Missing, None, None, ""));
    assert!(encode(gone).contains(r#""ports":null"#) && encode(gone).contains(r#""services":null"#));

    // 字段少了照样能读：没给的是「不知道」，不拿 0 冒充
    let bare: SiteList = decode(r#"{"schema":1,"agent_version":"0.1.0"}"#).unwrap();
    assert!(bare.sites.is_empty());
    let one: SiteSummary = decode("{}").unwrap();
    assert_eq!(one, SiteSummary::default());
    assert_eq!((one.state, one.ports, one.services), (SiteState::Unknown, None, None));

    // 新代理多出来的状态和字段：状态落到 Unknown，字段忽略，端口里缺的几项取缺省，不会整份解析失败
    let odd: SiteList = decode(r#"{"schema":1,"sites":[{"name":"B","state":"archived","ports":{"database":8109},"brand_new_field":[1,2]}],"brand_new_field":1}"#).unwrap();
    assert_eq!((odd.sites[0].name.as_str(), odd.sites[0].state), ("B", SiteState::Unknown));
    assert_eq!(odd.sites[0].ports, Some(SitePorts { database: 8109, ..Default::default() }));

    // 三种状态、能力名、路径、错误码在线上的写法：改了就是改协议，文档（PROTOCOL.md 6.12）要跟着改
    for (state, text) in [(SiteState::Configured, "configured"), (SiteState::Unconfigured, "unconfigured"), (SiteState::Missing, "missing")] {
        assert_eq!(encode(&state), format!("\"{text}\""));
        assert_eq!(decode::<SiteState>(&format!("\"{text}\"")).unwrap(), state);
    }
    assert_eq!((CAP_SITES, paths::SITES, site_error_code::SITE_NOT_FOUND), ("sites.v1", "/v1/sites", "site_not_found"));
    // 工程代号是后加的：老夹具不带这个键，读成空串；空串写回去也不多这个键
    assert!(first.code.is_empty() && !encode(first).contains("\"code\""));
    let mut coded = first.clone();
    coded.code = "SCB".into();
    assert!(encode(&coded).contains("\"code\":\"SCB\""));
}

/// 新建站点：请求、`202`、向导的缺省值。口令不进调试输出；可选项没写就不出现；任务类型是新加的一种。
#[test]
fn site_create() {
    let req: CreateSiteRequest = round_trip("site-create-request.json");
    assert_eq!((req.project.name.as_str(), req.project.code.as_str(), req.start, req.check_only), ("示例二期", "1617", true, false));
    assert_eq!((req.services.database, req.services.backend, req.services.rs_server, req.services.frontend), (8109, 8122, 9198, 3200));
    assert_eq!((req.services.room_enabled, req.services.room_key_words.clone()), (Some(true), Some(vec!["-RM".to_string()])));
    // 口令不进调试输出（日志里常有 {:?}）
    let secret = req.services.database_password.clone().unwrap();
    let shown = format!("{req:?}");
    assert!(!shown.contains(&secret) && shown.contains("database_password: Some(\"***\")"), "{shown}");
    assert!(format!("{:?}", NewSiteServices::default()).contains("database_password: None"));

    // 最少要写的：工程参数和四个端口；其余取缺省，可选项写出去不出现；多出来的字段忽略
    let bare: CreateSiteRequest =
        decode(r#"{"project":{"e3d_root":"D:/p","name":"B","dir":"","code":"2","mdb":"","e3d_version":"e3d31"},"services":{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200},"brand_new_field":1}"#).unwrap();
    assert_eq!((bare.start, bare.check_only, bare.note.as_str(), bare.services.loopback_only), (false, false, "", false));
    assert_eq!((bare.services.database_host.clone(), bare.services.database_password.clone(), bare.services.room_enabled), (None, None, None));
    assert_eq!(encode(&bare.services), r#"{"database":8109,"backend":8122,"rs_server":9198,"frontend":3200,"loopback_only":false}"#);
    // 什么都没写也读得出来（名字是空的，代理按「名字不合法」拒绝）
    assert_eq!(decode::<CreateSiteRequest>("{}").unwrap(), CreateSiteRequest::default());

    let acc: SiteCreateAccepted = round_trip("site-create-accepted.json");
    assert_eq!((acc.job_id, acc.job.id, acc.job.kind, acc.job.state), (31, 31, JobKindName::CreateSite, JobState::Running));
    assert_eq!((acc.site.as_str(), acc.dir.as_str()), ("示例二期", "示例二期"));
    assert_eq!(acc.job.args.project.as_ref().map(|p| p.name.as_str()), Some("示例二期"));
    // 只认 JobAccepted 的客户端读同一份应答，拿得到任务号
    let plain: JobAccepted = decode(fixtures::SITE_CREATE_ACCEPTED).unwrap();
    assert_eq!((plain.job_id, plain.job.kind), (31, JobKindName::CreateSite));
    // 新建站点不是起停类也不是升级类；不认识它的老客户端读成 Unknown（`unknown_fields_and_values_are_tolerated` 管）
    assert!(!JobKindName::CreateSite.is_lifecycle() && !JobKindName::CreateSite.is_upgrade());
    assert_eq!((JobKindName::CreateSite.as_str(), encode(&JobKindName::CreateSite)), ("create_site", "\"create_site\"".to_string()));

    let d: NewSiteDefaults = round_trip("site-new-defaults.json");
    assert!(d.can_create && d.reason.is_empty());
    assert_eq!(d.ports, Some(SitePorts { database: 8109, backend: 8122, rs_server: 9198, frontend: 3200 }));
    // 不能新建时：原因在 reason / message，端口可以是 null
    let no: NewSiteDefaults = decode(r#"{"schema":1,"can_create":false,"reason":"not_managed","message":"…","ports":null}"#).unwrap();
    assert_eq!((no.can_create, no.reason.as_str(), no.ports), (false, site_error_code::NOT_MANAGED, None));

    let checked: SiteCreateChecked = decode(r#"{"schema":1,"agent_version":"0.1.0","site":"B","dir":"B","disk_needed_bytes":10,"disk_free_bytes":0}"#).unwrap();
    assert_eq!((checked.site.as_str(), checked.disk_needed_bytes, checked.disk_free_bytes), ("B", 10, 0));

    // 路径和错误码在线上的写法：改了就是改协议，文档（PROTOCOL.md 6.12）要跟着改
    assert_eq!(paths::SITES_NEW_DEFAULTS, "/v1/sites/new-defaults");
    use site_error_code as c;
    assert_eq!(
        [c::SITE_EXISTS, c::SITE_CODE_TAKEN, c::SITE_PORT_CONFLICT, c::SITE_DIR_EXISTS, c::SITE_NAME_INVALID, c::SITE_PATH_TOO_LONG, c::DISK_FULL, c::NOT_MANAGED, c::UPGRADING],
        ["site_exists", "site_code_taken", "site_port_conflict", "site_dir_exists", "site_name_invalid", "site_path_too_long", "disk_full", "not_managed", "upgrading"]
    );
    // 已有的站点改配置时多出来的一个：工程名锁了（PROTOCOL.md 6.3）
    assert_eq!(c::SITE_NAME_READONLY, "site_name_readonly");
}

#[test]
fn upgrade_inventory_and_session() {
    let inv: UpgradeInventory = round_trip("upgrade-inventory.json");
    assert!(inv.enabled && inv.managed && inv.can_rollback);
    assert_eq!(inv.key_id, "3fa9c2e1");
    assert_eq!(inv.files.len(), 3);
    assert_eq!(inv.files[1].state, UpgradeFileState::Modified);
    assert_eq!(inv.files[2].state, UpgradeFileState::Missing);
    assert_eq!(inv.agent_exe.as_ref().unwrap().kind, agent_kind::HEADLESS);
    assert_eq!(inv.busy.stack_lock, "");
    assert_eq!(inv.files[0].installed_sha256, "", "和已装清单一样的不用再给一遍");
    assert_eq!((inv.files[1].installed_sha256.len(), inv.files[2].installed_sha256.len()), (64, 64));
    assert_eq!(inv.release_json_sha256.len(), 64);

    // 老代理不给这两个字段：照样读得进来，都是空串
    let text = std::fs::read_to_string(dir().join("upgrade-inventory.json")).unwrap();
    let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
    old.as_object_mut().unwrap().remove("release_json_sha256");
    for f in old["files"].as_array_mut().unwrap() {
        f.as_object_mut().unwrap().remove("installed_sha256");
    }
    let old: UpgradeInventory = decode(&old.to_string()).unwrap_or_else(|e| panic!("老代理的库存清单：{e}"));
    assert_eq!(old.release_json_sha256, "");
    assert!(old.files.iter().all(|f| f.installed_sha256.is_empty()));
    assert_eq!(old.files.len(), 3);

    let brief: UpgradeInventory = round_trip("upgrade-inventory-brief.json");
    assert!(brief.files.is_empty(), "files=0 时不给文件清单");
    assert_eq!(brief.digest, "");
    assert_eq!(brief.agent_exe.as_ref().unwrap().kind, agent_kind::PANEL);
    assert_eq!(brief.busy.job_id, Some(17));

    let n: UpgradeNonce = round_trip("upgrade-nonce.json");
    assert_eq!(n.nonce.len(), 64);
    let c: UpgradeSessionCreated = round_trip("upgrade-session-created.json");
    assert_eq!(c.max_chunk_bytes, MAX_CHUNK_BYTES);

    let m: UpgradeManifest = round_trip("upgrade-manifest.json");
    assert_eq!(m.files.len(), 2);
    assert!(m.release_json.is_some());
    let only_agent: UpgradeManifest = round_trip("upgrade-manifest-agent-only.json");
    assert!(only_agent.release.is_none() && only_agent.files.is_empty());

    let s: UpgradeSession = round_trip("upgrade-session.json");
    assert_eq!(s.state, UpgradeSessionState::Open);
    assert_eq!(s.missing[0].have, 16777216);
    let p = s.plan.as_ref().unwrap();
    assert_eq!((p.add, p.replace, p.delete, p.needs_stop), (2, 5, 1, true));
    assert_eq!(p.conflicts, vec!["config/DbOption.factory.toml"]);

    let a: UpgradeBlobAck = round_trip("upgrade-blob-ack.json");
    assert_eq!((a.have, a.complete), (33554432, false));
}

#[test]
fn upgrade_reports_and_history() {
    let r: UpgradeReport = round_trip("upgrade-report.json");
    assert_eq!(r.outcome, UpgradeOutcome::Ok);
    assert_eq!((r.files.added, r.files.replaced, r.files.deleted), (2, 5, 1));
    assert_eq!(r.failed_step, failed_step::NONE);
    assert!(r.rollback.is_none());
    assert_eq!(r.kind, JobKindName::Upgrade);

    let rb: UpgradeReport = round_trip("upgrade-report-rolled-back.json");
    assert_eq!(rb.outcome, UpgradeOutcome::RolledBack);
    assert_eq!(rb.failed_step, failed_step::UP);
    assert!(rb.rollback.as_ref().unwrap().ok);

    let h: UpgradeHistory = round_trip("upgrade-history.json");
    assert_eq!(h.items.len(), 2);
    assert_eq!(h.items[0].outcome, UpgradeOutcome::RolledBack, "新的在前");
}

/// 升级的三个 kind 走同一套枚举；`upgrade` 是升级类、不混进起停类。
#[test]
fn upgrade_job_kinds_are_upgrade_class_only() {
    for (name, kind) in [("upgrade", JobKindName::Upgrade), ("rollback", JobKindName::Rollback), ("upgrade_agent", JobKindName::UpgradeAgent)] {
        assert_eq!(kind.as_str(), name);
        assert!(kind.is_upgrade(), "{name} 应当是升级类");
        assert!(!kind.is_lifecycle(), "{name} 不是起停类");
        assert_eq!(encode(&kind), format!("\"{name}\""));
    }
    let req: JobRequest = decode(r#"{"kind":"upgrade","confirm":true,"args":{"upgrade":{"session":"u1","wait_idle_secs":60}}}"#).unwrap();
    let u = req.args.upgrade.as_ref().unwrap();
    assert_eq!((u.session.as_deref(), u.wait_idle_secs), (Some("u1"), Some(60)));
    assert!(!u.allow_storage_rebuild && !u.ignore_unhealthy);
    assert_eq!(encode(&JobKindName::UpgradeAgent), "\"upgrade_agent\"");
}

/// `result.upgrade` 和 `status::BackendJobs::upgrade`（库架构升级进度）不是一个东西：前者是报告、后者是 (done, total)。
#[test]
fn job_result_upgrade_report_coexists_with_backend_upgrade_progress() {
    let text = r#"{"exit_code":0,"message":"升级完成","doctor":null,"preview":null,"upgrade":{"id":"0003-x","kind":"upgrade","session":"s","outcome":"ok","from":null,"to":null,"started_at":"","finished_at":"","stopped_services":false,"downtime_ms":null,"files":{"added":0,"replaced":1,"deleted":0},"kept_modified":[],"conflicts":[],"failed_step":"","message":"","rollback":null,"by":"","from_ip":"","key_id":""}}"#;
    let r: JobResult = decode(text).unwrap();
    assert_eq!(r.upgrade.as_ref().unwrap().outcome, UpgradeOutcome::Ok);
    let legacy: JobResult = decode(r#"{"exit_code":0,"message":"","doctor":null,"preview":null}"#).unwrap();
    assert!(legacy.upgrade.is_none(), "老夹具没有这个字段也能解析");
    assert_eq!(encode(&legacy), r#"{"exit_code":0,"message":"","doctor":null,"preview":null}"#, "没有时不写这个字段");
}

#[test]
fn watchdog_names_and_the_get_response() {
    assert_eq!((CAP_WATCHDOG, paths::WATCHDOG, paths::WATCHDOG_RESUME), ("watchdog.v1", "/v1/watchdog", "/v1/watchdog/resume"));
    assert_eq!((WATCHDOG_BY, WATCHDOG_FROM), ("守护", "local"));

    let w: WatchdogResponse = round_trip("watchdog.json");
    assert!(w.view.enabled);
    assert_eq!(w.view.services.iter().map(|s| s.service).collect::<Vec<_>>(), SvcName::ALL.to_vec());
    let rs = w.view.service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.paused, rs.restarts_in_window), (WatchdogState::Paused, true, 3));
    assert_eq!(rs.last.as_ref().map(|l| (l.job_id, l.result, l.pid)), Some((61, WatchdogResult::Failed, None)));
    assert_eq!(w.view.service(SvcName::Frontend).unwrap().state, WatchdogState::Suspect);
    assert_eq!(w.view.service(SvcName::Database).unwrap().last, None);
    assert_eq!(w.recent.iter().map(|r| r.job_id).collect::<Vec<_>>(), vec![61, 60, 59, 57], "新的在前");
}

/// 老代理的快照没有 `watchdog`：读成「没有」，写回去也不多这个键；新代理带上的那一节往返不变。
#[test]
fn an_old_snapshot_has_no_watchdog_and_a_new_one_carries_it() {
    let old: StatusSnapshot = decode(fixtures::STATUS).unwrap();
    assert_eq!(old.watchdog, None);
    let again: serde_json::Value = serde_json::from_str(&encode(&old)).unwrap();
    assert!(again.get("watchdog").is_none(), "没有就不写这个键");

    let w: WatchdogResponse = decode(fixtures::WATCHDOG).unwrap();
    let mut s = old.clone();
    s.watchdog = Some(w.view.clone());
    let back: StatusSnapshot = decode(&encode(&s)).unwrap();
    assert_eq!(back.watchdog.as_ref(), Some(&w.view));
}

#[test]
fn watchdog_values_from_a_newer_agent_read_as_unknown() {
    let text = r#"{"enabled":true,"services":[{"service":"rs_server","state":"cooling_down","last":{"at":"t","service":"rs_server","job_id":3,"result":"skipped"}}],"extra":1}"#;
    let v: WatchdogView = decode(text).unwrap();
    let rs = &v.services[0];
    assert_eq!((rs.state, rs.last.as_ref().unwrap().result), (WatchdogState::Unknown, WatchdogResult::Unknown));
    assert_eq!((rs.reason.as_str(), rs.paused, rs.restarts_in_window), ("", false, 0), "缺的字段取缺省");
}

#[test]
fn watchdog_request_bodies() {
    let r: WatchdogSetRequest = decode(r#"{"enabled":false}"#).unwrap();
    assert!(!r.enabled);
    let r: WatchdogResumeRequest = decode(r#"{"service":"rs_server"}"#).unwrap();
    assert_eq!(r.service, SvcName::RsServer);
    let r: WatchdogResumeRequest = decode(r#"{"service":"printer"}"#).unwrap();
    assert_eq!(r.service, SvcName::Unknown, "不认识的服务名读成 Unknown，代理回 400");
    let missing: Result<WatchdogResumeRequest, String> = decode("{}");
    assert!(missing.is_err());
}

/// 异地协同（规范 046、047）：能力名、路径、错误码、组定义、实况和 broker 账。口令不进调试输出。
#[test]
fn collab_and_broker_names_and_fixtures() {
    assert_eq!((CAP_COLLAB, CAP_COLLAB_ACTIVITY, CAP_BROKER), ("collab.v1", "collab.activity.v1", "broker.v1"));
    assert_eq!(COLLAB_ACTIVITY, "/v1/collab/activity");
    assert_eq!(paths::COLLAB_ACTIVITY, COLLAB_ACTIVITY);
    assert_eq!((CAP_COLLAB_EVENTS, COLLAB_EVENTS), ("collab.events.v1", "/v1/collab/events"));
    assert_eq!(paths::COLLAB_EVENTS, COLLAB_EVENTS);
    assert_eq!(
        (paths::COLLAB_STATUS, paths::COLLAB_CONFIG, paths::COLLAB_GROUP, paths::BROKER_STATUS, paths::BROKER_ACCOUNTS),
        ("/v1/collab/status", "/v1/collab/config", "/v1/collab/group", "/v1/broker/status", "/v1/broker/accounts")
    );
    assert_eq!(
        (error_code::COLLAB_UNSUPPORTED, error_code::BROKER_NOT_INSTALLED, error_code::BROKER_PORT_TAKEN),
        ("collab_unsupported", "broker_not_installed", "broker_port_taken")
    );
    assert!(is_ident("scb-main") && is_ident("A") && !is_ident("") && !is_ident("a/b") && !is_ident("-x") && !is_ident(&"a".repeat(33)));

    let env: CollabForward<serde_json::Value> = round_trip("collab-forward.json");
    assert_eq!((env.schema, env.site.as_str(), env.data["group_id"].as_str()), (SCHEMA, "SCB", Some("scb-main")));
    let bare: CollabForward<serde_json::Value> = decode(r#"{"schema":1,"agent_version":"0.1.6","data":{}}"#).unwrap();
    assert!(bare.site.is_empty(), "老应答没写 site 时读成空串");

    let act: CollabForward<serde_json::Value> = round_trip("collab-activity.json");
    assert_eq!(act.data["location"].as_str(), Some("ding-scb"));
    assert_eq!(act.data["queued"].as_u64(), Some(0));
    assert_eq!(act.data["in_flight"]["stage"].as_str(), Some("download"));
    assert_eq!((act.data["in_flight"]["bytes_done"].as_u64(), act.data["in_flight"]["bytes_total"].as_u64()), (Some(2_604_000), Some(4_200_000)));
    assert_eq!(act.data["published"][0]["diff"]["modified"].as_u64(), Some(12));
    assert_eq!(act.data["landed"][0]["outcome"].as_str(), Some("landed"));
    assert_eq!(act.data["landed"][0]["increment"]["state"].as_str(), Some("queued"));
    assert!(act.data["landed"][0]["error"].is_null() && act.data["landed"][0]["next_retry_at"].is_null());

    let group: CollabGroup = round_trip("collab-group.json");
    assert_eq!((group.group_id.as_str(), group.rev, group.members.len()), ("scb-main", 3, 2));
    assert_eq!(group.members[0].location_dbs, vec![6000, 6001]);
    assert!(!encode(&group).contains("password") && !encode(&group).contains("shared_secret"));

    let put: PutGroupRequest = round_trip("collab-group-put.json");
    assert_eq!((put.expect_rev, put.group.rev), (Some(2), 3));
    let no_rev: PutGroupRequest = decode(r#"{"group":{"group_id":"g","project_code":"P","rev":1}}"#).unwrap();
    assert_eq!(no_rev.expect_rev, None);

    let st: BrokerStatus = round_trip("broker-status.json");
    assert!(st.installed && st.running && st.port_owner.is_none() && st.last_error.is_none());
    assert_eq!((st.version.as_str(), st.accounts[0].username.as_str(), st.firewall.rule_name.as_str()), ("2.1.2", "collab-scb-main", "AiosCollabBroker-1883"));
    let down: BrokerStatus = decode(r#"{"schema":1,"agent_version":"0.1.6"}"#).unwrap();
    assert!(!down.installed && down.pid.is_none() && down.accounts.is_empty());

    let start: BrokerStartRequest = round_trip("broker-start.json");
    assert_eq!((start.port, start.bind.as_deref()), (Some(1883), Some("0.0.0.0")));
    assert_eq!(decode::<BrokerStartRequest>("{}").unwrap(), BrokerStartRequest::default());

    let account: PutBrokerAccountRequest = round_trip("broker-account-put.json");
    let shown = format!("{account:?}");
    assert!(!shown.contains(&account.password) && shown.contains("password: \"***\""), "{shown}");
    let del: DeleteBrokerAccountRequest = round_trip("broker-account-delete.json");
    assert_eq!(del.group_id, "scb-main");
}

/// 规范校验只读监控（`GET /v1/rule-check/overview`）：样例往返，未知引擎/状态枚举走 `Unknown` 兜底。
#[test]
fn rule_check_overview() {
    let ov: RuleCheckOverviewReply = round_trip("rule-check-overview.json");
    assert_eq!((ov.ready_engines, ov.total_engines, ov.total_rules), (4, 4, 8));
    assert_eq!(ov.rules.len(), 8);
    assert_eq!(ov.config.state, RuleCheckConfigState::Loaded);

    let odd: RuleCheckOverviewReply = decode(r#"{"schema":1,"engines":[{"engine":"future_eng","state":"future_st"}],"config":{"state":"future_cfg"}}"#).unwrap();
    assert_eq!(odd.engines[0].engine, RuleCheckEngineKind::Unknown);
    assert_eq!(odd.engines[0].state, RuleCheckEngineState::Unknown);
    assert_eq!(odd.config.state, RuleCheckConfigState::Unknown);
}

#[test]
fn init_report_round_trip_and_backward_compatibility() {
    let old_job: JobDetail = decode(fixtures::JOB).unwrap();
    assert_eq!(old_job.job.init, None);
    let encoded_old: serde_json::Value = serde_json::from_str(&encode(&old_job)).unwrap();
    assert!(encoded_old.get("init").is_none(), "没有 init 时不写该键");
    assert!(encoded_old.get("result").and_then(|r| r.get("init")).is_none());

    let mut report = InitReport {
        outcome: InitOutcome::Partial,
        current_dbnum: Some(8000),
        current_stage: Some("生成模型".into()),
        stalled_secs: Some(190),
        queue_temporarily_resumed: true,
        entries: vec![
            InitDbRecord {
                dbnum: 7997,
                name: "/1RX".into(),
                state: InitDbState::Succeeded,
                task_id: Some("t-1".into()),
                pieces: Some(120),
                model_verdict: Some("ready".into()),
                ..Default::default()
            },
            InitDbRecord {
                dbnum: 8000,
                name: "/PIPE".into(),
                state: InitDbState::Failed,
                stage: Some(InitFailureStage::DataIngest),
                task_id: Some("t-2".into()),
                failure_id: Some("bf-8000-1".into()),
                error: Some("bad page".into()),
                elapsed_ms: Some(1400),
                ..Default::default()
            },
            InitDbRecord {
                dbnum: 9001,
                name: "".into(),
                state: InitDbState::Blocked,
                stage: Some(InitFailureStage::Preflight),
                error: Some("missing".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    report.recount();
    assert_eq!((report.total, report.succeeded, report.failed, report.blocked), (3, 1, 1, 1));
    assert_eq!(report.done_count(), 3);
    assert_eq!(report.issue_count(), 2);
    assert_eq!(report.failed_dbnums(), vec![8000, 9001]);

    let mut detail = old_job.clone();
    detail.job.exit_code = Some(EXIT_PARTIAL);
    detail.job.init = Some(report.clone());
    detail.job.result = Some(JobResult {
        exit_code: EXIT_PARTIAL,
        message: "部分完成".into(),
        doctor: None,
        preview: None,
        upgrade: None,
        init: Some(report.clone()),
    });
    let back: JobDetail = decode(&encode(&detail)).unwrap();
    assert_eq!(back.job.init.as_ref(), Some(&report));
    assert_eq!(back.job.result.as_ref().and_then(|r| r.init.as_ref()), Some(&report));

    let future_json = r#"{"outcome":"future_outcome","entries":[{"dbnum":1,"state":"future_state","stage":"future_stage"}]}"#;
    let future: InitReport = decode(future_json).unwrap();
    assert_eq!(future.outcome, InitOutcome::Unknown);
    assert_eq!(future.entries[0].state, InitDbState::Unknown);
    assert_eq!(future.entries[0].stage, Some(InitFailureStage::Unknown));

    let skip: JobSkipRequest = decode(r#"{"dbnum":8000}"#).unwrap();
    assert_eq!(skip.dbnum, Some(8000));
    assert_eq!(decode::<JobSkipRequest>("{}").unwrap().dbnum, None);
}

#[test]
fn db_storage_version_check_and_stamp_round_trip() {
    let check = DbStorageVersionCheck {
        schema: SCHEMA,
        agent_version: "0.1.18".into(),
        state: db_state::OK.into(),
        reason: String::new(),
        status: StorageVersionStatus::Mismatch,
        stored: Some(2),
        expected: 1,
        schema_version: Some(5),
        shape: Some("shape note".into()),
        rebuild: Some("rebuild note".into()),
        addr: "127.0.0.1:8009".into(),
        ns: "1516".into(),
        db: "AvevaMarineSample".into(),
    };
    let back: DbStorageVersionCheck = decode(&encode(&check)).unwrap();
    assert_eq!(back, check);

    let future: DbStorageVersionCheck = decode(r#"{"status":"future_status","expected":3}"#).unwrap();
    assert_eq!(future.status, StorageVersionStatus::Unknown);
    assert_eq!(future.expected, 3);

    let req = DbStorageVersionStampRequest { force: true, confirm: true };
    assert_eq!(decode::<DbStorageVersionStampRequest>(&encode(&req)).unwrap(), req);

    let res = DbStorageVersionStampResult {
        schema: SCHEMA,
        agent_version: "0.1.18".into(),
        state: db_state::OK.into(),
        reason: String::new(),
        written: true,
        forced: true,
        previous: Some(2),
        current: 1,
        addr: "127.0.0.1:8009".into(),
        ns: "1516".into(),
        db: "AvevaMarineSample".into(),
    };
    assert_eq!(decode::<DbStorageVersionStampResult>(&encode(&res)).unwrap(), res);
}


