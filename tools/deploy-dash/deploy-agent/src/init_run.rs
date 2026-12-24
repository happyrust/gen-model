//! 原生 HTTP 一键初始化设计数据编排器（取代面板调 `stack.ps1/sh init` 子进程）。
//!
//! 职责：
//! 1. 启动前执行一次全局门禁检查（后端健康、非 setup 模式、房间门禁已由 `submit_job` 拦截）。
//! 2. 读取 `GET /api/v1/dbnums` 对点名库逐一分桶：缺失记 `Blocked(Preflight)`，已初始化记 `AlreadyInitialized`。
//! 3. 若初始队列处于暂停态，临时恢复出队并在整轮收尾后才恢复暂停，绝不在单库失败时提前暂停。
//! 4. 逐库入队并绑定精确 `task_id`，结合 `/api/v1/tasks/{id}`、`/api/v1/queue`、`/api/v1/health`
//!    和 `/api/v1/error-log` 跟踪进度、归因失败阶段、提取 `failure_id`，单库异常自动跳过继续后续库。
//! 5. 支持运行时安全取消剩余库（`cancel_flag`）及停滞库人工跳过（`skip_target`）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deploy_dash_proto as proto;
use proto::{
    EXIT_PARTIAL, InitDbRecord, InitDbState, InitFailureStage, InitOutcome, InitReport, JobRequest, LogLevel, NoticeKind,
};
use serde_json::{Value, json};

use crate::backend::BackendCommand;
use crate::config::InitRunnerTuning;
use crate::http::percent_encode;
use crate::server::{Shared, Site, send_backend_json};
use crate::timefmt;

const PERSIST_THROTTLE: Duration = Duration::from_secs(3);

struct DbnumMeta {
    name: String,
    initialized: bool,
    design: bool,
    pieces: Option<u64>,
    model_verdict: Option<String>,
}

impl DbnumMeta {
    fn model_ready(&self) -> bool {
        self.initialized && match self.model_verdict.as_deref() {
            Some("in_sync") => true,
            Some("ok") | None => !self.design,
            _ => false,
        }
    }
}

struct TaskCheck {
    state: String,
    stage: String,
    fingerprint: String,
    error: Option<String>,
    failure_id: Option<String>,
}

/// 入口：由 `submit_job` 在 `tokio::spawn` 中启动。
pub(crate) async fn run_job(sh: Arc<Shared>, site: Arc<Site>, id: u64, jr: JobRequest, pairing: Option<crate::model_pair::Pending>) {
    let raw_dbnums = jr.args.dbnums.clone().unwrap_or_default();
    let allow_degraded_rooms = jr.args.allow_degraded_rooms.unwrap_or(false);
    let dbnums = dedup_preserve_order(&raw_dbnums);
    let tuning = sh.cfg.init_tuning;

    if site.mock {
        run_mock_init(&sh, &site, id, &dbnums, tuning).await;
    } else {
        let session = crate::model_pair::Session::claim(&site, pairing).await;
        run_real_init(&sh, &site, id, &dbnums, allow_degraded_rooms, tuning, &session).await;
        if let Ok(Some(session)) = session {
            session.logout(&site).await;
        }
    }
}

fn dedup_preserve_order(input: &[u32]) -> Vec<u32> {
    let mut seen = HashSet::with_capacity(input.len());
    let mut out = Vec::with_capacity(input.len());
    for &db in input {
        if seen.insert(db) {
            out.push(db);
        }
    }
    out
}

fn is_cancelled(cancel_flag: &Option<Arc<AtomicBool>>, sh: &Shared) -> bool {
    cancel_flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst)) || sh.is_shutting_down()
}

fn take_skip_for(skip_target: &Option<Arc<AtomicU32>>, dbnum: u32) -> bool {
    let Some(target) = skip_target else { return false };
    let val = target.load(Ordering::SeqCst);
    if val == u32::MAX || val == dbnum {
        let _ = target.compare_exchange(val, 0, Ordering::SeqCst, Ordering::SeqCst);
        return true;
    }
    false
}

fn clear_wildcard_skip(skip_target: &Option<Arc<AtomicU32>>) {
    if let Some(target) = skip_target {
        let _ = target.compare_exchange(u32::MAX, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

struct WildcardSkipGuard<'a>(&'a Option<Arc<AtomicU32>>);

impl Drop for WildcardSkipGuard<'_> {
    fn drop(&mut self) {
        clear_wildcard_skip(self.0);
    }
}

fn now_epoch_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_rfc3339_secs(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |from: usize, to: usize| s.get(from..to)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    let tz = &s[i..];
    let offset = match tz {
        "" | "Z" | "z" => 0,
        _ if tz.len() == 6 && (tz.starts_with('+') || tz.starts_with('-')) && tz.as_bytes()[3] == b':' => {
            let v = tz.get(1..3)?.parse::<i64>().ok()? * 3600 + tz.get(4..6)?.parse::<i64>().ok()? * 60;
            if tz.starts_with('-') { -v } else { v }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset)
}

async fn sleep_watch(dur: Duration, cancel_flag: &Option<Arc<AtomicBool>>, skip_target: &Option<Arc<AtomicU32>>, dbnum: u32, sh: &Shared) {
    let deadline = Instant::now() + dur;
    let slice = Duration::from_millis(25);
    loop {
        if is_cancelled(cancel_flag, sh) {
            return;
        }
        if let Some(target) = skip_target {
            let v = target.load(Ordering::SeqCst);
            if v == u32::MAX || v == dbnum {
                return;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        tokio::time::sleep((deadline - now).min(slice)).await;
    }
}

struct ReportSink<'a> {
    sh: &'a Arc<Shared>,
    site: &'a Arc<Site>,
    id: u64,
    last_persist: Instant,
}

impl<'a> ReportSink<'a> {
    fn new(sh: &'a Arc<Shared>, site: &'a Arc<Site>, id: u64) -> Self {
        Self { sh, site, id, last_persist: Instant::now() - PERSIST_THROTTLE }
    }

    fn log(&self, level: LogLevel, text: impl Into<String>) {
        self.site.append_init_log(self.id, level, text.into());
        self.site.bump_logs();
    }

    fn push(&mut self, report: &mut InitReport, force_persist: bool) {
        report.recount();
        let persist_now = force_persist || self.last_persist.elapsed() >= PERSIST_THROTTLE;
        if persist_now {
            self.last_persist = Instant::now();
        }
        self.site.update_init_report(self.id, report.clone(), persist_now);
        self.sh.publish(self.site);
    }
}

fn stage_label(raw: &str) -> String {
    match raw.trim() {
        "data_ingest" | "ingest" | "parse" | "解析" => "解析保存".into(),
        "dependency" | "cata" | "catalog" | "目录依赖" => "目录依赖".into(),
        "model_gen" | "model" | "units" | "生成模型" => "生成模型".into(),
        "room_align" | "room" | "房间对齐" => "房间对齐".into(),
        other if !other.is_empty() => other.to_string(),
        _ => "执行中".into(),
    }
}

fn classify_failure_stage(stage: &str, err: &str) -> InitFailureStage {
    let s = stage.to_ascii_lowercase();
    let e = err.to_ascii_lowercase();
    if s.contains("room") || err.contains("房间") {
        InitFailureStage::RoomAlign
    } else if s.contains("model") || s.contains("depend") || s.contains("cata") || err.contains("模型") || err.contains("网格") {
        InitFailureStage::ModelGen
    } else if s.contains("ingest") || s.contains("parse") || s.contains("data") || err.contains("解析") || e.contains("db_file") {
        InitFailureStage::DataIngest
    } else {
        InitFailureStage::DataIngest
    }
}

fn parse_dbnums_map(text: &str) -> Result<HashMap<u32, DbnumMeta>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("解析 /api/v1/dbnums 失败：{e}"))?;
    let arr = v
        .get("dbnums")
        .and_then(Value::as_array)
        .ok_or_else(|| "后端 /api/v1/dbnums 缺少 dbnums 数组".to_string())?;
    let mut map = HashMap::with_capacity(arr.len());
    for item in arr {
        let Some(dbnum) = item.get("dbnum").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        let initialized = item.get("initialized").and_then(Value::as_bool).unwrap_or(false);
        let pieces = item.get("pieces").and_then(Value::as_u64);
        let model_verdict = item.get("model_verdict").and_then(Value::as_str).map(str::to_string);
        let design = item.get("db_type").and_then(Value::as_str)
            .is_some_and(|kind| kind.eq_ignore_ascii_case("DESI"));
        map.insert(dbnum, DbnumMeta { name, initialized, design, pieces, model_verdict });
    }
    Ok(map)
}

fn extract_task_error(v: &Value) -> (Option<String>, Option<String>) {
    let result = v.get("result");
    let err = v
        .get("error")
        .and_then(Value::as_str)
        .or_else(|| result.and_then(|r| r.get("error")).and_then(Value::as_str))
        .or_else(|| result.and_then(|r| r.pointer("/batch/message")).and_then(Value::as_str))
        .or_else(|| result.and_then(|r| r.get("message")).and_then(Value::as_str))
        .or_else(|| v.get("message").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let fid = v
        .get("failure_id")
        .and_then(Value::as_str)
        .or_else(|| result.and_then(|r| r.get("failure_id")).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (err, fid)
}

fn parse_task_check(text: &str) -> Result<TaskCheck, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("解析任务响应失败：{e}"))?;
    let state = v.get("state").and_then(Value::as_str).unwrap_or("queued").to_ascii_lowercase();
    let stage = v.get("current_stage").and_then(Value::as_str).unwrap_or_default().to_string();
    let dp_done = v.pointer("/data_progress/done").and_then(Value::as_u64).unwrap_or(0);
    let dp_total = v.pointer("/data_progress/total").and_then(Value::as_u64).unwrap_or(0);
    let dep_done = v.pointer("/dependency_write_progress/done").and_then(Value::as_u64).unwrap_or(0);
    let dep_parsed = v.get("dependency_refnos_parsed").and_then(Value::as_u64).unwrap_or(0);
    let units_done = v.get("units_done").and_then(Value::as_u64).unwrap_or(0);
    let units_failed = v.get("units_failed").and_then(Value::as_u64).unwrap_or(0);
    let events_seen = v.get("events_seen").and_then(Value::as_u64).unwrap_or(0);
    let fingerprint = format!("{state}|{stage}|{dp_done}/{dp_total}|{dep_done}/{dep_parsed}|{units_done}/{units_failed}|{events_seen}");
    let (error, failure_id) = extract_task_error(&v);
    Ok(TaskCheck { state, stage, fingerprint, error, failure_id })
}

fn phase_rank(p: &str) -> Option<u8> {
    match p.trim().to_ascii_lowercase().as_str() {
        "meta" => Some(0),
        "catalogue" => Some(1),
        "design" => Some(2),
        _ => None,
    }
}

fn record_is_recent(rec: &Value, since_epoch: i64) -> bool {
    for key in ["last_at", "at", "recorded_at", "finished_at", "timestamp", "created_at", "first_at"] {
        if let Some(ts) = rec.get(key).and_then(Value::as_str).and_then(parse_rfc3339_secs) {
            return ts >= since_epoch - 5;
        }
    }
    false
}

fn is_batch_failure_event(rec: &Value) -> bool {
    rec.get("event")
        .or_else(|| rec.get("kind"))
        .and_then(Value::as_str)
        .is_none_or(|ev| ev == "batch_failure" || ev == "batch_park")
}

async fn lookup_failure_details(port: u16, dbnum: u32, task_id: &str, db_started_epoch: i64) -> (Option<String>, Option<String>) {
    let mut found_id = None;
    let mut found_msg = None;
    if let Ok((st, body)) = send_backend_json("GET", port, &format!("/api/v1/error-log?kind=batch_failure&dbnum={dbnum}&limit=20"), "", Duration::from_secs(10)).await
        && (200..300).contains(&st)
        && let Ok(v) = serde_json::from_str::<Value>(&body)
        && let Some(records) = v.get("records").and_then(Value::as_array)
    {
        let matched = records
            .iter()
            .filter(|r| is_batch_failure_event(r))
            .find(|r| r.get("task_id").and_then(Value::as_str) == Some(task_id))
            .or_else(|| {
                records
                    .iter()
                    .filter(|r| is_batch_failure_event(r))
                    .find(|r| r.get("dbnum").and_then(Value::as_u64) == Some(u64::from(dbnum)) && record_is_recent(r, db_started_epoch))
            });
        if let Some(rec) = matched {
            found_id = rec
                .get("id")
                .or_else(|| rec.get("failure_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            found_msg = rec
                .get("reason")
                .or_else(|| rec.get("last_reason"))
                .or_else(|| rec.get("message"))
                .or_else(|| rec.get("error"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }
    if found_msg.is_none()
        && let Ok((st, body)) = send_backend_json("GET", port, "/api/v1/health", "", Duration::from_secs(8)).await
        && (200..300).contains(&st)
        && let Ok(v) = serde_json::from_str::<Value>(&body)
        && let Some(entry) = v.get("batch_failures").and_then(|bf| bf.get(dbnum.to_string()))
        && (entry.get("task_id").and_then(Value::as_str) == Some(task_id) || record_is_recent(entry, db_started_epoch))
        && let Some(reason) = entry.get("reason").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        found_msg = Some(reason.to_string());
    }
    (found_msg, found_id)
}

async fn check_queue_prerequisite(port: u16, dbnum: u32, task_id: &str) -> Option<(String, String)> {
    let (st, body) = send_backend_json("GET", port, "/api/v1/queue", "", Duration::from_secs(8)).await.ok()?;
    if !(200..300).contains(&st) {
        return None;
    }
    let v: Value = serde_json::from_str(&body).ok()?;
    let rows = v.get("rows").and_then(Value::as_array)?;
    let row = rows.iter().find(|r| {
        r.get("task_id").and_then(Value::as_str) == Some(task_id)
            || r.get("dbnum").and_then(Value::as_u64) == Some(u64::from(dbnum))
    })?;
    let row_phase = row.get("phase").and_then(Value::as_str).unwrap_or("design").trim();
    if let Some(blocked_phase) = row.get("blocked_by_phase").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        && let Some(blockers) = v.get("blockers").and_then(Value::as_array)
        && !blockers.is_empty()
    {
        let active_blocked_phase = rows.iter().any(|r| {
            if std::ptr::eq(r, row) {
                return false;
            }
            let r_phase = r.get("phase").and_then(Value::as_str).unwrap_or_default().trim();
            let r_state = r.get("state").and_then(Value::as_str).unwrap_or_default();
            let r_blocked = r.get("blocked_by_phase").and_then(Value::as_str).map(str::trim).unwrap_or_default();
            r_phase == blocked_phase && (r_state == "running" || (r_state == "queued" && r_blocked.is_empty()))
        });
        if !active_blocked_phase {
            let waiting_on: Vec<u64> = row
                .get("waiting_on")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default();
            let target_db = u64::from(dbnum);
            let matched: Vec<String> = blockers
                .iter()
                .filter(|b| {
                    let b_phase = b.get("phase").and_then(Value::as_str).unwrap_or_default().trim();
                    let b_db = b.get("dbnum").and_then(Value::as_u64);
                    match (phase_rank(b_phase), phase_rank(row_phase)) {
                        (Some(br), Some(rr)) if br < rr => {
                            b_db.is_none() || b_db.is_some_and(|d| waiting_on.contains(&d)) || (waiting_on.is_empty() && b_phase == blocked_phase)
                        }
                        _ if b_phase == row_phase => b_db.is_none() || b_db == Some(target_db),
                        _ => false,
                    }
                })
                .map(|b| {
                    let bdb = b.get("dbnum").and_then(Value::as_u64).map(|d| format!("库 {d}")).unwrap_or_else(|| blocked_phase.to_string());
                    let msg = b.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("前置任务失败");
                    format!("{bdb}：{msg}")
                })
                .collect();
            if !matched.is_empty() {
                return Some((
                    format!("前置阶段（{blocked_phase}）失败阻塞（{}），当前库已自动跳过等待", matched.join("；")),
                    String::new(),
                ));
            }
        }
    }
    let stage = row
        .get("stage")
        .or_else(|| row.pointer("/progress/stage"))
        .or_else(|| row.get("phase"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !stage.is_empty() {
        return Some((String::new(), stage));
    }
    None
}

fn find_task_id_in_receipt(receipt: &Value, dbnum: u32) -> Option<String> {
    let target = u64::from(dbnum);
    for key in ["enqueued", "merged"] {
        if let Some(arr) = receipt.get(key).and_then(Value::as_array)
            && let Some(item) = arr.iter().find(|x| x.get("dbnum").and_then(Value::as_u64) == Some(target))
            && let Some(tid) = item.get("task_id").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            return Some(tid.to_string());
        }
    }
    None
}

fn find_blocked_reason(receipt: &Value, dbnum: u32) -> Option<String> {
    let target = u64::from(dbnum);
    if let Some(arr) = receipt.get("blocked").and_then(Value::as_array)
        && let Some(item) = arr.iter().find(|x| x.get("dbnum").and_then(Value::as_u64) == Some(target))
    {
        let reason = item.get("reason").and_then(Value::as_str).unwrap_or("后端拦截，未入队").trim();
        return Some(reason.to_string());
    }
    None
}

fn contains_dbnum_token(text: &str, prefix: &str, dbnum: u32) -> bool {
    let needle = format!("{prefix}{dbnum}");
    let mut start = 0;
    while let Some(pos) = text[start..].find(&needle) {
        let after = start + pos + needle.len();
        if !text.as_bytes().get(after).is_some_and(|b| b.is_ascii_digit()) {
            return true;
        }
        start = after;
    }
    false
}

fn find_warning_reason(receipt: &Value, dbnum: u32) -> String {
    if let Some(arr) = receipt.get("warnings").and_then(Value::as_array)
        && let Some(w) = arr
            .iter()
            .filter_map(Value::as_str)
            .find(|s| contains_dbnum_token(s, "dbnum=", dbnum) || contains_dbnum_token(s, "库 ", dbnum))
    {
        return w.trim().to_string();
    }
    format!("库 {dbnum} 未入队（后端未返回任务编号）")
}

fn finalize_outcome(report: &mut InitReport, cancelled: bool) -> (i32, String, NoticeKind, &'static str) {
    report.current_dbnum = None;
    report.current_stage = None;
    report.stalled_secs = None;
    report.recount();
    let ok_count = report.succeeded + report.already_initialized;
    let issue_count = report.issue_count();

    if let Some(reason) = report.global_abort_reason.clone() {
        report.outcome = InitOutcome::Failed;
        let msg = format!("初始化中止：{reason}（已完成 {ok_count} 个，异常跳过 {issue_count} 个）");
        return (4, msg, NoticeKind::Error, "初始化中止");
    }
    if cancelled {
        report.outcome = InitOutcome::Cancelled;
        let msg = format!(
            "已取消剩余初始化任务：已完成 {ok_count} 个，异常跳过 {issue_count} 个，已取消 {} 个",
            report.cancelled
        );
        return (1, msg, NoticeKind::Info, "初始化已取消");
    }
    if issue_count == 0 {
        report.outcome = InitOutcome::Succeeded;
        let msg = format!("一键初始化完成：共 {} 个设计库全部就绪", report.total);
        return (0, msg, NoticeKind::Success, "一键初始化完成");
    }
    if ok_count == 0 {
        report.outcome = InitOutcome::Failed;
        let msg = format!("一键初始化失败：{} 个设计库全部未成功", report.total);
        return (4, msg, NoticeKind::Error, "一键初始化失败");
    }
    report.outcome = InitOutcome::Partial;
    let msg = format!("部分完成：成功 {ok_count} 个，跳过异常 {issue_count} 个");
    (EXIT_PARTIAL, msg, NoticeKind::Warning, "一键初始化部分完成")
}

fn mark_remaining_aborted(report: &mut InitReport, from_idx: usize, reason: &str) {
    let now = timefmt::now_iso();
    for entry in report.entries.iter_mut().skip(from_idx) {
        if !entry.state.is_terminal() {
            entry.state = InitDbState::Blocked;
            entry.stage = Some(InitFailureStage::BackendAbort);
            entry.error = Some(reason.to_string());
            entry.finished_at = Some(now.clone());
        }
    }
}

fn mark_remaining_cancelled(report: &mut InitReport, from_idx: usize) {
    let now = timefmt::now_iso();
    for entry in report.entries.iter_mut().skip(from_idx) {
        if !entry.state.is_terminal() {
            entry.state = InitDbState::Cancelled;
            entry.finished_at = Some(now.clone());
            entry.error = Some("用户取消剩余初始化任务".to_string());
        }
    }
}

async fn fetch_backend_health(port: u16) -> Result<Value, String> {
    match send_backend_json("GET", port, "/api/v1/health", "", Duration::from_secs(10)).await {
        Ok((st, body)) if (200..300).contains(&st) => serde_json::from_str(&body).map_err(|e| format!("后端健康响应解析失败：{e}")),
        Ok((st, body)) => Err(format!("后端健康接口返回异常（HTTP {st}）：{}", body.trim())),
        Err(e) => Err(format!("连不上后端健康接口：{e}")),
    }
}

async fn run_real_init(
    sh: &Arc<Shared>,
    site: &Arc<Site>,
    id: u64,
    dbnums: &[u32],
    allow_degraded_rooms: bool,
    tuning: InitRunnerTuning,
    authorization: &Result<Option<crate::model_pair::Session>, String>,
) {
    let cancel_flag = site.job_cancel_flag(id);
    let skip_target = site.init_skip_target(id);
    let mut sink = ReportSink::new(sh, site, id);
    let port = site.backend_port();
    let project_name = site.project_name();

    let mut report = InitReport {
        outcome: InitOutcome::Running,
        entries: dbnums
            .iter()
            .map(|&dbnum| InitDbRecord { dbnum, name: String::new(), state: InitDbState::Pending, ..Default::default() })
            .collect(),
        ..Default::default()
    };
    sink.log(LogLevel::Info, format!("开始一键初始化：共 {} 个设计库（后端端口 {port}）", dbnums.len()));
    sink.push(&mut report, true);
    site.set_job_cancellable(id, true);

    let health_val = match fetch_backend_health(port).await {
        Ok(v) => v,
        Err(why) => {
            report.global_abort_reason = Some(why.clone());
            mark_remaining_aborted(&mut report, 0, &why);
            site.set_job_cancellable(id, false);
            finish_init(&mut sink, site, id, report, false);
            return;
        }
    };
    if is_cancelled(&cancel_flag, sh) {
        mark_remaining_cancelled(&mut report, 0);
        site.set_job_cancellable(id, false);
        finish_init(&mut sink, site, id, report, true);
        return;
    }

    if health_val.get("mode").and_then(Value::as_str) == Some("setup") {
        let why = "后端处于设置模式（配置不完整），不能初始化设计库".to_string();
        report.global_abort_reason = Some(why.clone());
        mark_remaining_aborted(&mut report, 0, &why);
        finish_init(&mut sink, site, id, report, false);
        return;
    }

    let dbnums_resp = send_backend_json("GET", port, "/api/v1/dbnums", "", Duration::from_secs(60)).await;
    let db_map = match dbnums_resp {
        Ok((st, body)) if (200..300).contains(&st) => match parse_dbnums_map(&body) {
            Ok(m) => m,
            Err(why) => {
                report.global_abort_reason = Some(why.clone());
                mark_remaining_aborted(&mut report, 0, &why);
                finish_init(&mut sink, site, id, report, false);
                return;
            }
        },
        Ok((st, body)) => {
            let why = format!("读取后端库列表失败（HTTP {st}）：{}", body.trim());
            report.global_abort_reason = Some(why.clone());
            mark_remaining_aborted(&mut report, 0, &why);
            finish_init(&mut sink, site, id, report, false);
            return;
        }
        Err(e) => {
            let why = format!("读取后端库列表失败：{e}");
            report.global_abort_reason = Some(why.clone());
            mark_remaining_aborted(&mut report, 0, &why);
            finish_init(&mut sink, site, id, report, false);
            return;
        }
    };

    let now_iso = timefmt::now_iso();
    for entry in &mut report.entries {
        if let Some(meta) = db_map.get(&entry.dbnum) {
            entry.name = meta.name.clone();
            if meta.model_ready() {
                entry.state = InitDbState::AlreadyInitialized;
                entry.pieces = meta.pieces;
                entry.model_verdict = meta.model_verdict.clone();
                entry.finished_at = Some(now_iso.clone());
            }
        } else {
            entry.state = InitDbState::Blocked;
            entry.stage = Some(InitFailureStage::Preflight);
            entry.error = Some(format!("库 {} 不在后端库列表中（当前 MDB 未包含或库文件缺失）", entry.dbnum));
            entry.finished_at = Some(now_iso.clone());
            sink.log(LogLevel::Warn, format!("库 {} 预检未通过，已自动跳过：不在后端库列表中", entry.dbnum));
        }
    }
    sink.push(&mut report, true);

    let has_pending = report.entries.iter().any(|e| e.state == InitDbState::Pending);
    if !has_pending {
        site.set_job_cancellable(id, false);
        finish_init(&mut sink, site, id, report, false);
        return;
    }
    if is_cancelled(&cancel_flag, sh) {
        mark_remaining_cancelled(&mut report, 0);
        site.set_job_cancellable(id, false);
        finish_init(&mut sink, site, id, report, true);
        return;
    }

    // Check the complete pending set before changing the queue or submitting a single library.
    let session = authorization.as_ref().ok().and_then(Option::as_ref);
    let preflight = match authorization {
        Err(reason) => Err(reason.clone()),
        Ok(Some(session)) => {
            let pending: Vec<_> = report.entries.iter().filter(|e| e.state == InitDbState::Pending).map(|e| e.dbnum).collect();
            session.preflight(site, &pending).await
        }
        Ok(None) => Ok(()),
    };
    if let Err(reason) = preflight {
        report.global_abort_reason = Some(reason.clone());
        mark_remaining_aborted(&mut report, 0, &reason);
        sink.log(LogLevel::Error, reason);
        finish_init(&mut sink, site, id, report, false);
        return;
    }
    if is_cancelled(&cancel_flag, sh) {
        mark_remaining_cancelled(&mut report, 0);
        finish_init(&mut sink, site, id, report, true);
        return;
    }
    let site_for_take = site.clone();
    let took_initial_pause = tokio::task::spawn_blocking(move || site_for_take.take_pending_initial_pause()).await.unwrap_or(false);
    let health_after_take = match fetch_backend_health(port).await {
        Ok(v) => v,
        Err(why) => {
            report.global_abort_reason = Some(why.clone());
            mark_remaining_aborted(&mut report, 0, &why);
            finish_init(&mut sink, site, id, report, false);
            return;
        }
    };
    let queue_was_paused = health_after_take.get("queue_paused").and_then(Value::as_bool).unwrap_or(false);
    let mut temporarily_resumed = false;
    if queue_was_paused {
        match crate::model_pair::write(session, site, port, "/api/v1/queue/resume", "{}", Duration::from_secs(20)).await {
            Ok((st, _)) if (200..300).contains(&st) => {
                temporarily_resumed = true;
                report.queue_temporarily_resumed = true;
                sink.log(LogLevel::Info, "后端任务队列原为暂停状态，已临时恢复出队，本轮全部收尾后再暂停回去");
                sink.push(&mut report, true);
            }
            Ok((st, body)) => {
                let why = format!("后端任务队列处于暂停态且临时恢复失败（HTTP {st}）：{}", body.trim());
                report.global_abort_reason = Some(why.clone());
                mark_remaining_aborted(&mut report, 0, &why);
                finish_init(&mut sink, site, id, report, false);
                return;
            }
            Err(e) => {
                let why = format!("后端任务队列处于暂停态且临时恢复失败：{e}");
                report.global_abort_reason = Some(why.clone());
                mark_remaining_aborted(&mut report, 0, &why);
                finish_init(&mut sink, site, id, report, false);
                return;
            }
        }
    } else if took_initial_pause {
        report.queue_temporarily_resumed = true;
        sink.log(LogLevel::Info, "已接管全新部署首次自动暂停队列标记：本轮初始化全部收尾后由编排器关闭队列");
        sink.push(&mut report, true);
    }
    let should_repause = temporarily_resumed || took_initial_pause;
    let mut cancelled = false;

    for idx in 0..report.entries.len() {
        if report.entries[idx].state != InitDbState::Pending {
            continue;
        }
        if is_cancelled(&cancel_flag, sh) {
            cancelled = true;
            mark_remaining_cancelled(&mut report, idx);
            sink.log(LogLevel::Warn, "收到取消请求，停止向后端提交剩余设计库");
            break;
        }
        let dbnum = report.entries[idx].dbnum;
        if take_skip_for(&skip_target, dbnum) {
            report.entries[idx].state = InitDbState::SkippedByUser;
            report.entries[idx].stage = Some(InitFailureStage::UserSkipped);
            report.entries[idx].error = Some("用户提前跳过该库".into());
            report.entries[idx].finished_at = Some(timefmt::now_iso());
            sink.log(LogLevel::Warn, format!("库 {dbnum} 已被用户跳过"));
            sink.push(&mut report, true);
            continue;
        }
        let _clear_wild = WildcardSkipGuard(&skip_target);

        let db_started = Instant::now();
        let db_started_epoch = now_epoch_secs();
        report.entries[idx].state = InitDbState::Queued;
        report.entries[idx].started_at = Some(timefmt::now_iso());
        report.current_dbnum = Some(dbnum);
        report.current_stage = Some("提交入队".into());
        report.stalled_secs = None;
        sink.push(&mut report, true);

        let mut req_body = json!({
            "dbnums": [dbnum],
            "allow_degraded_rooms": allow_degraded_rooms,
        });
        if !project_name.is_empty() {
            req_body["project"] = Value::String(project_name.clone());
        }
        let exec_resp = crate::model_pair::enqueue(session, site, port, &req_body.to_string(), || is_cancelled(&cancel_flag, sh)).await;
        let Some(exec_resp) = exec_resp else {
            cancelled = true;
            mark_remaining_cancelled(&mut report, idx);
            break;
        };
        let receipt: Value = match exec_resp {
            Ok((st, body)) if (200..300).contains(&st) => match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(e) => {
                    report.entries[idx].state = InitDbState::Blocked;
                    report.entries[idx].stage = Some(InitFailureStage::Enqueue);
                    report.entries[idx].error = Some(format!("解析入队回执失败：{e}"));
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    sink.log(LogLevel::Error, format!("库 {dbnum} 入队回执异常，已跳过：{e}"));
                    sink.push(&mut report, true);
                    continue;
                }
            },
            Ok((st, _)) if st == 401 || (session.is_some() && matches!(st, 403 | 409 | 503)) => {
                let reason = format!("库 {dbnum} {}", crate::model_pair::rejection(st));
                report.entries[idx].state = InitDbState::Failed;
                report.entries[idx].stage = Some(InitFailureStage::Enqueue);
                report.entries[idx].error = Some(reason.clone());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                report.global_abort_reason = Some(reason.clone());
                mark_remaining_aborted(&mut report, idx + 1, &reason);
                sink.log(LogLevel::Error, reason);
                sink.push(&mut report, true);
                break;
            }
            Ok((st, body)) => {
                let err_msg = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("message").or_else(|| v.get("error")).and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| format!("HTTP {st}: {}", body.trim()));
                report.entries[idx].state = InitDbState::Blocked;
                report.entries[idx].stage = Some(InitFailureStage::Enqueue);
                report.entries[idx].error = Some(err_msg.clone());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                sink.log(LogLevel::Error, format!("库 {dbnum} 被后端拒收，已跳过：{err_msg}"));
                sink.push(&mut report, true);
                continue;
            }
            Err(e) => {
                let disconnect_started = Instant::now();
                let mut recovered = false;
                loop {
                    if send_backend_json("GET", port, "/api/v1/health", "", Duration::from_secs(5))
                        .await
                        .is_ok_and(|(st, _)| (200..300).contains(&st))
                    {
                        recovered = true;
                        break;
                    }
                    if is_cancelled(&cancel_flag, sh) {
                        cancelled = true;
                        mark_remaining_cancelled(&mut report, idx);
                        sink.log(LogLevel::Warn, "入队网络异常期间收到取消请求，停止剩余初始化任务");
                        break;
                    }
                    if disconnect_started.elapsed() >= tuning.disconnect_abort {
                        let why = format!("入队库 {dbnum} 时后端连续 {} 秒失联：{e}", tuning.disconnect_abort.as_secs());
                        report.global_abort_reason = Some(why.clone());
                        mark_remaining_aborted(&mut report, idx, &why);
                        break;
                    }
                    tokio::time::sleep(tuning.poll_interval).await;
                }
                if !recovered {
                    break;
                }
                report.entries[idx].state = InitDbState::Blocked;
                report.entries[idx].stage = Some(InitFailureStage::Enqueue);
                report.entries[idx].error = Some(format!("入队请求失败：{e}"));
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                sink.log(LogLevel::Error, format!("库 {dbnum} 入队失败，已跳过：{e}"));
                sink.push(&mut report, true);
                continue;
            }
        };

        if let Some(reason) = find_blocked_reason(&receipt, dbnum) {
            report.entries[idx].state = InitDbState::Blocked;
            report.entries[idx].stage = Some(InitFailureStage::Enqueue);
            report.entries[idx].error = Some(reason.clone());
            report.entries[idx].finished_at = Some(timefmt::now_iso());
            report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
            sink.log(LogLevel::Warn, format!("库 {dbnum} 入队被挡，已跳过：{reason}"));
            sink.push(&mut report, true);
            continue;
        }

        let Some(task_id) = find_task_id_in_receipt(&receipt, dbnum) else {
            let covered = receipt
                .get("already_covered")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|x| x.as_u64() == Some(u64::from(dbnum))));
            if covered {
                report.entries[idx].state = InitDbState::Succeeded;
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                sink.log(LogLevel::Info, format!("库 {dbnum} 已被覆盖，无需重复入队"));
            } else {
                let warn = find_warning_reason(&receipt, dbnum);
                report.entries[idx].state = InitDbState::Blocked;
                report.entries[idx].stage = Some(InitFailureStage::Enqueue);
                report.entries[idx].error = Some(warn.clone());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                sink.log(LogLevel::Warn, format!("库 {dbnum} 未入队，已跳过：{warn}"));
            }
            sink.push(&mut report, true);
            continue;
        };

        report.entries[idx].task_id = Some(task_id.clone());
        report.current_stage = Some("排队等待".into());
        sink.log(LogLevel::Info, format!("库 {dbnum} 已入队（task_id={task_id}）"));
        sink.push(&mut report, true);

        let task_path = format!("/api/v1/tasks/{}", percent_encode(&task_id));
        let mut last_fp = String::new();
        let mut stall_since = Instant::now();
        let mut disconnect_since: Option<Instant> = None;
        let mut consecutive_missing_or_err: u32 = 0;

        loop {
            if is_cancelled(&cancel_flag, sh) {
                cancelled = true;
                report.entries[idx].state = InitDbState::Cancelled;
                report.entries[idx].error = Some("用户取消剩余初始化任务（已入队批次由后端收尾）".into());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                mark_remaining_cancelled(&mut report, idx + 1);
                sink.log(LogLevel::Warn, format!("收到取消请求：在库 {dbnum} 处停止后续库入队"));
                break;
            }
            if take_skip_for(&skip_target, dbnum) {
                report.entries[idx].state = InitDbState::SkippedByUser;
                report.entries[idx].stage = Some(InitFailureStage::UserSkipped);
                report.entries[idx].error = Some("用户手动跳过等待，继续初始化后续设计库".into());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                report.stalled_secs = None;
                sink.log(LogLevel::Warn, format!("库 {dbnum} 已被手动跳过等待，继续下一个库"));
                sink.push(&mut report, true);
                clear_wildcard_skip(&skip_target);
                break;
            }

            let task_resp = send_backend_json("GET", port, &task_path, "", Duration::from_secs(10)).await;
            let mut missing_or_parse_err = false;
            let check = match task_resp {
                Ok((st, body)) if (200..300).contains(&st) => {
                    disconnect_since = None;
                    match parse_task_check(&body) {
                        Ok(c) => {
                            consecutive_missing_or_err = 0;
                            Some(c)
                        }
                        Err(e) => {
                            missing_or_parse_err = true;
                            consecutive_missing_or_err += 1;
                            sink.log(LogLevel::Warn, format!("库 {dbnum} 任务状态解析异常：{e}"));
                            None
                        }
                    }
                }
                Ok((404, _)) => {
                    missing_or_parse_err = true;
                    consecutive_missing_or_err += 1;
                    if send_backend_json("GET", port, "/api/v1/health", "", Duration::from_secs(5)).await.is_ok() {
                        disconnect_since = None;
                    }
                    None
                }
                _ => {
                    let since = *disconnect_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= tuning.disconnect_abort {
                        let why = format!("后端连续 {} 秒无应答，中止剩余初始化任务", tuning.disconnect_abort.as_secs());
                        report.global_abort_reason = Some(why.clone());
                        mark_remaining_aborted(&mut report, idx, &why);
                        break;
                    }
                    None
                }
            };

            if report.global_abort_reason.is_some() {
                break;
            }

            if missing_or_parse_err && consecutive_missing_or_err >= 5 {
                let already_done = send_backend_json("GET", port, "/api/v1/dbnums", "", Duration::from_secs(10))
                    .await
                    .ok()
                    .filter(|(st, _)| (200..300).contains(st))
                    .and_then(|(_, body)| parse_dbnums_map(&body).ok())
                    .and_then(|latest| latest.get(&dbnum).filter(|m| m.model_ready()).map(|m| (m.pieces, m.model_verdict.clone())));
                if let Some((pieces, verdict)) = already_done {
                    report.entries[idx].pieces = pieces;
                    report.entries[idx].model_verdict = verdict;
                    report.entries[idx].state = InitDbState::Succeeded;
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    report.stalled_secs = None;
                    sink.log(LogLevel::Info, format!("✓ 库 {dbnum} 初始化完成（从库表确认）"));
                } else {
                    report.entries[idx].state = InitDbState::Failed;
                    report.entries[idx].stage = Some(InitFailureStage::DataIngest);
                    report.entries[idx].error = Some(format!("后端任务状态连续缺失或解析异常（task_id={task_id}）"));
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    report.stalled_secs = None;
                    sink.log(LogLevel::Error, format!("✗ 库 {dbnum} 任务状态连续 5 次缺失/异常，已自动跳过"));
                }
                sink.push(&mut report, true);
                clear_wildcard_skip(&skip_target);
                break;
            }

            let Some(check) = check else {
                if stall_since.elapsed() >= tuning.stall_threshold {
                    report.stalled_secs = Some(stall_since.elapsed().as_secs());
                    sink.push(&mut report, false);
                }
                sleep_watch(tuning.poll_interval, &cancel_flag, &skip_target, dbnum, sh).await;
                continue;
            };

            match check.state.as_str() {
                "succeeded" => {
                    let ready = if let Ok((st, body)) = send_backend_json("GET", port, "/api/v1/dbnums", "", Duration::from_secs(15)).await
                        && (200..300).contains(&st)
                        && let Ok(latest) = parse_dbnums_map(&body)
                        && let Some(meta) = latest.get(&dbnum)
                    {
                        report.entries[idx].pieces = meta.pieces;
                        report.entries[idx].model_verdict = meta.model_verdict.clone();
                        meta.model_ready()
                    } else {
                        false
                    };
                    if !ready {
                        report.entries[idx].state = InitDbState::Failed;
                        report.entries[idx].stage = Some(InitFailureStage::ModelGen);
                        report.entries[idx].error = Some("任务已结束，尚未确认模型同步。请刷新库列表后再决定是否重试。".into());
                        report.entries[idx].finished_at = Some(timefmt::now_iso());
                        report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                        report.stalled_secs = None;
                        sink.log(LogLevel::Error, format!("库 {dbnum} 尚未确认模型同步"));
                        sink.push(&mut report, true);
                        clear_wildcard_skip(&skip_target);
                        break;
                    }
                    report.entries[idx].state = InitDbState::Succeeded;
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    report.stalled_secs = None;
                    sink.log(
                        LogLevel::Info,
                        format!("✓ 库 {dbnum} 初始化完成（用时 {} ms）", report.entries[idx].elapsed_ms.unwrap_or(0)),
                    );
                    sink.push(&mut report, true);
                    clear_wildcard_skip(&skip_target);
                    break;
                }
                "partial" => {
                    let (fallback_msg, fallback_fid) = lookup_failure_details(port, dbnum, &task_id, db_started_epoch).await;
                    let err_msg = check.error.or(fallback_msg).unwrap_or_else(|| "部分模型根生成失败".into());
                    let fid = check.failure_id.or(fallback_fid);
                    report.entries[idx].state = InitDbState::Partial;
                    report.entries[idx].stage = Some(classify_failure_stage(&check.stage, &err_msg));
                    report.entries[idx].error = Some(err_msg.clone());
                    report.entries[idx].failure_id = fid;
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    report.stalled_secs = None;
                    sink.log(LogLevel::Warn, format!("⚠ 库 {dbnum} 部分完成，已记录异常并继续：{err_msg}"));
                    sink.push(&mut report, true);
                    clear_wildcard_skip(&skip_target);
                    break;
                }
                "failed" | "yielded" | "cancelled" => {
                    let (fallback_msg, fallback_fid) = lookup_failure_details(port, dbnum, &task_id, db_started_epoch).await;
                    let default_msg = match check.state.as_str() {
                        "yielded" => "任务被后端让出中止（yielded）",
                        "cancelled" => "任务在后端被取消",
                        _ => "任务执行失败",
                    };
                    let err_msg = check.error.or(fallback_msg).unwrap_or_else(|| default_msg.into());
                    let fid = check.failure_id.or(fallback_fid);
                    report.entries[idx].state = InitDbState::Failed;
                    report.entries[idx].stage = Some(classify_failure_stage(&check.stage, &err_msg));
                    report.entries[idx].error = Some(err_msg.clone());
                    report.entries[idx].failure_id = fid;
                    report.entries[idx].finished_at = Some(timefmt::now_iso());
                    report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                    report.stalled_secs = None;
                    sink.log(LogLevel::Error, format!("✗ 库 {dbnum} 初始化失败（{}），已自动跳过：{err_msg}", check.state));
                    sink.push(&mut report, true);
                    clear_wildcard_skip(&skip_target);
                    break;
                }
                _ => {
                    let mut stage_now = if check.stage.is_empty() {
                        if check.state == "running" { "执行中".to_string() } else { "排队等待".to_string() }
                    } else {
                        stage_label(&check.stage)
                    };
                    if let Some((blocked_err, queue_stage)) = check_queue_prerequisite(port, dbnum, &task_id).await {
                        if !blocked_err.is_empty() {
                            report.entries[idx].state = InitDbState::Blocked;
                            report.entries[idx].stage = Some(InitFailureStage::Prerequisite);
                            report.entries[idx].error = Some(blocked_err.clone());
                            report.entries[idx].finished_at = Some(timefmt::now_iso());
                            report.entries[idx].elapsed_ms = Some(db_started.elapsed().as_millis() as u64);
                            report.stalled_secs = None;
                            sink.log(LogLevel::Error, format!("✗ 库 {dbnum} {blocked_err}"));
                            sink.push(&mut report, true);
                            clear_wildcard_skip(&skip_target);
                            break;
                        }
                        if check.stage.is_empty() && !queue_stage.is_empty() {
                            stage_now = stage_label(&queue_stage);
                        }
                    }

                    let prev_state = report.entries[idx].state;
                    if check.state == "running" {
                        report.entries[idx].state = InitDbState::Running;
                    }
                    let stage_changed = report.current_stage.as_deref() != Some(stage_now.as_str());
                    report.current_stage = Some(stage_now);

                    let fp = format!("{}|{}", check.fingerprint, report.current_stage.as_deref().unwrap_or_default());
                    if fp != last_fp {
                        last_fp = fp;
                        stall_since = Instant::now();
                        report.stalled_secs = None;
                    } else if stall_since.elapsed() >= tuning.stall_threshold {
                        report.stalled_secs = Some(stall_since.elapsed().as_secs());
                    }

                    if prev_state != report.entries[idx].state || stage_changed || report.stalled_secs.is_some() {
                        sink.push(&mut report, false);
                    }
                    sleep_watch(tuning.poll_interval, &cancel_flag, &skip_target, dbnum, sh).await;
                }
            }
        }

        if cancelled || report.global_abort_reason.is_some() {
            break;
        }
    }

    site.set_job_cancellable(id, false);
    if should_repause {
        let failure = match crate::model_pair::write(session, site, port, "/api/v1/queue/pause", "{}", Duration::from_secs(20)).await {
            Ok((st, _)) if (200..300).contains(&st) => {
                sink.log(LogLevel::Info, "本轮初始化全部收尾：已将后端任务队列恢复为暂停状态");
                None
            }
            Ok((st, _)) => Some(format!("未能自动恢复队列暂停（HTTP {st}），请核对增量同步状态")),
            Err(_) => Some("未能确认队列恢复暂停，请核对增量同步状态".into()),
        };
        if let Some(reason) = failure {
            sink.log(LogLevel::Warn, reason.clone());
            if session.is_some() {
                let previous = report.global_abort_reason.take();
                report.global_abort_reason = Some(match previous {
                    Some(message) => format!("{message}。{reason}"),
                    None => reason,
                });
            }
        }
    }

    finish_init(&mut sink, site, id, report, cancelled);
}

async fn run_mock_init(sh: &Arc<Shared>, site: &Arc<Site>, id: u64, dbnums: &[u32], tuning: InitRunnerTuning) {
    let cancel_flag = site.job_cancel_flag(id);
    let skip_target = site.init_skip_target(id);
    let mut sink = ReportSink::new(sh, site, id);

    if site.dbnums_snapshot().is_empty() {
        site.backend_send(BackendCommand::ListDbnums);
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let db_map: HashMap<u32, (String, bool, Option<u64>)> = site
        .dbnums_snapshot()
        .into_iter()
        .map(|row| (row.dbnum, (row.name, row.initialized, row.pieces)))
        .collect();

    let now_iso = timefmt::now_iso();
    let mut report = InitReport {
        outcome: InitOutcome::Running,
        entries: dbnums
            .iter()
            .map(|&dbnum| {
                if let Some((name, initialized, pieces)) = db_map.get(&dbnum) {
                    if *initialized {
                        InitDbRecord {
                            dbnum,
                            name: name.clone(),
                            state: InitDbState::AlreadyInitialized,
                            pieces: *pieces,
                            model_verdict: Some("ready".into()),
                            finished_at: Some(now_iso.clone()),
                            ..Default::default()
                        }
                    } else {
                        InitDbRecord { dbnum, name: name.clone(), state: InitDbState::Pending, ..Default::default() }
                    }
                } else {
                    InitDbRecord {
                        dbnum,
                        name: String::new(),
                        state: InitDbState::Blocked,
                        stage: Some(InitFailureStage::Preflight),
                        error: Some(format!("库 {dbnum} 不在模拟工程库列表中")),
                        finished_at: Some(now_iso.clone()),
                        ..Default::default()
                    }
                }
            })
            .collect(),
        ..Default::default()
    };
    sink.log(LogLevel::Info, format!("开始模拟一键初始化：共 {} 个设计库", dbnums.len()));
    sink.push(&mut report, true);

    site.set_job_cancellable(id, true);
    let step_delay = tuning.poll_interval.min(Duration::from_millis(220));
    let mut cancelled = false;
    let mut succeeded_dbs = Vec::new();

    for idx in 0..report.entries.len() {
        if report.entries[idx].state != InitDbState::Pending {
            continue;
        }
        if is_cancelled(&cancel_flag, sh) {
            cancelled = true;
            mark_remaining_cancelled(&mut report, idx);
            break;
        }
        let dbnum = report.entries[idx].dbnum;
        let _clear_wild = WildcardSkipGuard(&skip_target);
        let started = Instant::now();
        report.entries[idx].state = InitDbState::Running;
        report.entries[idx].started_at = Some(timefmt::now_iso());
        report.entries[idx].task_id = Some(format!("mock-init-{id}-{dbnum}"));
        report.current_dbnum = Some(dbnum);

        for stage in ["解析保存", "目录依赖", "生成模型"] {
            if is_cancelled(&cancel_flag, sh) {
                cancelled = true;
                report.entries[idx].state = InitDbState::Cancelled;
                report.entries[idx].error = Some("用户取消剩余初始化任务".into());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                mark_remaining_cancelled(&mut report, idx + 1);
                break;
            }
            if take_skip_for(&skip_target, dbnum) {
                report.entries[idx].state = InitDbState::SkippedByUser;
                report.entries[idx].stage = Some(InitFailureStage::UserSkipped);
                report.entries[idx].error = Some("用户手动跳过该库".into());
                report.entries[idx].finished_at = Some(timefmt::now_iso());
                report.entries[idx].elapsed_ms = Some(started.elapsed().as_millis() as u64);
                break;
            }
            report.current_stage = Some(stage.into());
            sink.push(&mut report, false);
            sleep_watch(step_delay, &cancel_flag, &skip_target, dbnum, sh).await;
        }
        if cancelled {
            break;
        }
        if report.entries[idx].state == InitDbState::Running {
            report.entries[idx].state = InitDbState::Succeeded;
            report.entries[idx].pieces = Some(48);
            report.entries[idx].model_verdict = Some("ready".into());
            report.entries[idx].finished_at = Some(timefmt::now_iso());
            report.entries[idx].elapsed_ms = Some(started.elapsed().as_millis() as u64);
            succeeded_dbs.push(dbnum);
            sink.log(LogLevel::Info, format!("✓ 库 {dbnum} 模拟初始化完成"));
            sink.push(&mut report, true);
            clear_wildcard_skip(&skip_target);
        }
    }

    site.set_job_cancellable(id, false);
    if !succeeded_dbs.is_empty() {
        site.backend_send(BackendCommand::MarkDbnumsInitialized(succeeded_dbs));
    }
    finish_init(&mut sink, site, id, report, cancelled);
}

fn finish_init(sink: &mut ReportSink<'_>, site: &Arc<Site>, id: u64, mut report: InitReport, cancelled: bool) {
    site.set_job_cancellable(id, false);
    let (exit_code, msg, notice_kind, notice_title) = finalize_outcome(&mut report, cancelled);
    let level = match exit_code {
        0 => LogLevel::Info,
        EXIT_PARTIAL => LogLevel::Warn,
        _ => if cancelled { LogLevel::Warn } else { LogLevel::Error },
    };
    sink.log(level, msg.clone());
    site.finish_init_job(id, exit_code, msg.clone(), report, cancelled);
    site.notify_public(notice_kind, notice_title.into(), msg);
    site.backend_send(BackendCommand::ListDbnums);
    sink.sh.publish(site);
}

#[cfg(test)]
mod model_sync_tests {
    use super::parse_dbnums_map;

    #[test]
    fn a_design_database_needs_an_explicit_matching_model_receipt() {
        for (kind, initialized, verdict, expected) in [
            ("DESI", true, None, false),
            ("desi", true, Some("not_judged"), false),
            ("DESI", true, Some("ok"), false),
            ("DESI", true, Some("behind"), false),
            ("DESI", false, Some("in_sync"), false),
            ("DESI", true, Some("in_sync"), true),
            ("CATA", true, None, true),
            ("CATA", false, None, false),
        ] {
            let data = serde_json::json!({"dbnums": [{
                "dbnum": 7997, "db_type": kind, "initialized": initialized, "model_verdict": verdict
            }]});
            let rows = parse_dbnums_map(&data.to_string()).unwrap();
            assert_eq!(rows[&7997].model_ready(), expected, "{kind} {initialized} {verdict:?}");
        }
    }
}
