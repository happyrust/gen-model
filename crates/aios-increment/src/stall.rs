use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::effects::QueueRow;
use crate::phase::InitializationSnapshot;

pub const WARN_AFTER_SECS: i64 = 60;
pub const REPEAT_AFTER_SECS: i64 = 300;
pub const STALL_PREFIX: &str = "AIOS-QUEUE-STALL";
pub const FILE_PREFIX: &str = "queue-stalls-";

#[derive(Debug, Default)]
pub struct StallWatchState {
    first_seen: HashMap<String, i64>,
    last_emitted: HashMap<String, i64>,
}

#[derive(Debug, Clone)]
pub struct StallRowContext {
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct StallGateContext {
    pub paused: bool,
    pub auto_work_armed: bool,
    pub data_incremental: bool,
    pub model_incremental: bool,
    pub link_open: bool,
    pub room_resident_pending: bool,
    pub full_model_running: bool,
    pub worker_alive: bool,
    pub worker_idle_secs: Option<u64>,
}

pub fn row_key(row: &QueueRow) -> String {
    if row.task_id.is_empty() {
        format!(
            "dbnum:{}:{}:{}:{}",
            row.dbnum, row.epoch_id, row.start_sesno, row.end_sesno
        )
    } else {
        row.task_id.clone()
    }
}

pub fn should_emit(wait_secs: i64, now_secs: i64, last_emitted: Option<i64>) -> bool {
    wait_secs >= WARN_AFTER_SECS
        && last_emitted.is_none_or(|last| now_secs.saturating_sub(last) >= REPEAT_AFTER_SECS)
}

pub fn classify(
    row: &QueueRow,
    gate: StallGateContext,
    pause_exempt: bool,
    has_running_row: bool,
) -> Vec<String> {
    if !gate.worker_alive {
        return vec!["worker_not_alive".to_string()];
    }
    if row.state == "held"
        || !gate.data_incremental
        || (!gate.model_incremental && row.intent == "model_only")
        || !gate.auto_work_armed
        || (gate.paused && !pause_exempt)
        || !gate.link_open
        || gate.full_model_running
        || (gate.room_resident_pending && row.phase != "meta")
        || has_running_row
    {
        return Vec::new();
    }
    if let Some(phase) = row.blocked_by_phase {
        return vec![format!("blocked_by_phase:{phase}")];
    }
    vec!["dispatcher_not_claiming_eligible_row".to_string()]
}

pub fn format_reasons(reasons: &[String]) -> String {
    reasons
        .iter()
        .map(|code| format_reason_code(code))
        .collect::<Vec<_>>()
        .join("；")
}

fn format_reason_code(code: &str) -> String {
    match code {
        "worker_not_alive" => "后台工作线程已停止".to_string(),
        "dispatcher_not_claiming_eligible_row" => "可运行任务未被派发".to_string(),
        other => match other.strip_prefix("blocked_by_phase:") {
            Some("meta") => "前置阶段（元数据库）阻塞且无任务在跑".to_string(),
            Some("system") => "前置阶段（系统库）阻塞且无任务在跑".to_string(),
            Some("catalogue") => "前置阶段（目录库）阻塞且无任务在跑".to_string(),
            Some("design") => "前置阶段（设计库）阻塞且无任务在跑".to_string(),
            Some("manifest") => "前置阶段（清单）阻塞且无任务在跑".to_string(),
            Some(phase) => format!("前置阶段（{phase}）阻塞且无任务在跑"),
            None => other.to_string(),
        },
    }
}

impl StallWatchState {
    #[allow(clippy::too_many_arguments)]
    pub fn inspect_rows(
        &mut self,
        rows: &[QueueRow],
        row_contexts: &HashMap<String, StallRowContext>,
        gate: StallGateContext,
        pause_exempt_dbnums: &HashSet<u32>,
        initialization: &InitializationSnapshot,
        now_secs: i64,
        now_rfc3339: &str,
    ) -> Vec<Value> {
        let has_running_row = rows.iter().any(|row| row.state == "running");
        let mut active = HashSet::new();
        let mut emitted = Vec::new();

        for row in rows.iter().filter(|row| row.state != "running") {
            let pause_exempt = gate.paused && pause_exempt_dbnums.contains(&row.dbnum);
            let reasons = classify(row, gate, pause_exempt, has_running_row);
            if reasons.is_empty() {
                continue;
            }
            let key = row_key(row);
            active.insert(key.clone());
            let eligible_since = *self.first_seen.entry(key.clone()).or_insert(now_secs);
            let wait_secs = now_secs.saturating_sub(eligible_since);
            let last_emitted = self.last_emitted.get(&key).copied();
            if !should_emit(wait_secs, now_secs, last_emitted) {
                continue;
            }
            let created_at = row_contexts
                .get(&row.task_id)
                .and_then(|c| c.created_at.clone());
            let message = format_reasons(&reasons);
            emitted.push(json!({
                "event": "queue_stall",
                "at": now_rfc3339,
                "task_id": row.task_id,
                "dbnum": row.dbnum,
                "db_type": row.db_type,
                "state": row.state,
                "intent": row.intent,
                "phase": row.phase,
                "epoch_id": row.epoch_id,
                "start_sesno": row.start_sesno,
                "end_sesno": row.end_sesno,
                "created_at": created_at,
                "wait_secs": wait_secs,
                "reasons": reasons,
                "message": message,
                "queue_paused": gate.paused,
                "pause_exempt": pause_exempt,
                "auto_work_armed": gate.auto_work_armed,
                "data_incremental": gate.data_incremental,
                "model_incremental": gate.model_incremental,
                "link_open": gate.link_open,
                "blocked_by_phase": row.blocked_by_phase,
                "worker_alive": gate.worker_alive,
                "worker_idle_secs": gate.worker_idle_secs,
                "initialization": initialization,
            }));
            self.last_emitted.insert(key, now_secs);
        }

        self.first_seen.retain(|key, _| active.contains(key));
        self.last_emitted.retain(|key, _| active.contains(key));
        emitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: &'static str, blocked_by_phase: Option<&'static str>) -> QueueRow {
        QueueRow {
            model_start_sesno: None,
            task_id: "db-1".to_string(),
            dbnum: 7999,
            db_type: "DESI".to_string(),
            phase: "design",
            epoch_id: 7,
            blocked_by_phase,
            intent: "apply_window",
            reinit_trigger: None,
            state,
            start_sesno: 90,
            end_sesno: 92,
        }
    }

    fn open_gate() -> StallGateContext {
        StallGateContext {
            paused: false,
            auto_work_armed: true,
            data_incremental: true,
            model_incremental: true,
            link_open: true,
            room_resident_pending: false,
            full_model_running: false,
            worker_alive: true,
            worker_idle_secs: Some(5),
        }
    }

    #[test]
    fn classify_reports_only_abnormal_stalls() {
        let open = open_gate();

        assert!(classify(&row("queued", None), StallGateContext { paused: true, ..open }, false, false).is_empty());
        assert!(classify(&row("held", None), open, false, false).is_empty());
        assert!(classify(&row("queued", None), StallGateContext { auto_work_armed: false, ..open }, false, false).is_empty());
        assert!(classify(&row("queued", None), StallGateContext { data_incremental: false, ..open }, false, false).is_empty());
        let resident = StallGateContext { room_resident_pending: true, ..open };
        assert!(classify(&row("queued", Some("design")), resident, false, false).is_empty());
        let meta = QueueRow { phase: "meta", ..row("queued", None) };
        assert_eq!(classify(&meta, resident, false, false), ["dispatcher_not_claiming_eligible_row"]);
        assert!(classify(&meta, StallGateContext { full_model_running: true, ..open }, false, false).is_empty());
        let disabled = StallGateContext { model_incremental: false, ..open };
        let model = QueueRow { intent: "model_only", ..row("queued", None) };
        assert!(classify(&model, disabled, false, false).is_empty());
        assert!(!classify(&row("queued", None), disabled, false, false).is_empty());
        assert!(classify(&row("queued", None), StallGateContext { link_open: false, ..open }, false, false).is_empty());
        assert!(classify(&row("queued", None), open, false, true).is_empty());
        assert!(classify(&row("queued", Some("catalogue")), open, false, true).is_empty());

        assert_eq!(
            classify(&row("queued", None), open, false, false),
            ["dispatcher_not_claiming_eligible_row"]
        );
        assert_eq!(
            classify(&row("queued", None), StallGateContext { paused: true, ..open }, true, false),
            ["dispatcher_not_claiming_eligible_row"]
        );
        assert_eq!(
            classify(&row("queued", Some("catalogue")), open, false, false),
            ["blocked_by_phase:catalogue"]
        );
        assert_eq!(
            classify(&row("queued", None), StallGateContext { worker_alive: false, ..open }, false, true),
            ["worker_not_alive"]
        );
    }

    #[test]
    fn stall_warning_starts_after_one_minute_and_repeats_every_five() {
        assert!(!should_emit(59, 1_000, None));
        assert!(should_emit(60, 1_000, None));
        assert!(!should_emit(600, 1_299, Some(1_000)));
        assert!(should_emit(600, 1_300, Some(1_000)));
    }

    #[test]
    fn expected_waits_do_not_emit_queue_stall_records() {
        let mut watch = StallWatchState::default();
        let init = crate::phase::PhaseCoordinator::default().snapshot();
        let rows = vec![
            QueueRow {
                task_id: "db-30525".into(),
                dbnum: 30525,
                ..row("queued", None)
            },
            QueueRow {
                task_id: "db-30511".into(),
                dbnum: 30511,
                ..row("queued", None)
            },
        ];
        let contexts = HashMap::from([
            ("db-30525".into(), StallRowContext { created_at: Some("2026-12-10T12:00:00+08:00".into()) }),
            ("db-30511".into(), StallRowContext { created_at: Some("2026-12-10T12:00:00+08:00".into()) }),
        ]);
        let paused_gate = StallGateContext { paused: true, ..open_gate() };

        let first = watch.inspect_rows(&rows, &contexts, paused_gate, &HashSet::new(), &init, 1_000, "2026-12-10T12:00:00+08:00");
        let later = watch.inspect_rows(&rows, &contexts, paused_gate, &HashSet::new(), &init, 1_300, "2026-12-10T12:05:00+08:00");
        assert!(first.is_empty(), "paused queue must not emit queue_stall: {first:?}");
        assert!(later.is_empty(), "paused queue must not emit queue_stall after 5m: {later:?}");
    }

    #[test]
    fn resuming_after_long_pause_resets_stall_countdown_and_emits_message_only_after_60s() {
        let mut watch = StallWatchState::default();
        let init = crate::phase::PhaseCoordinator::default().snapshot();
        let rows = vec![QueueRow {
            task_id: "db-30525".into(),
            dbnum: 30525,
            ..row("queued", None)
        }];
        let contexts = HashMap::from([
            ("db-30525".into(), StallRowContext { created_at: Some("2026-12-10T11:00:00+08:00".into()) }),
        ]);

        let paused_gate = StallGateContext { paused: true, ..open_gate() };
        assert!(watch.inspect_rows(&rows, &contexts, paused_gate, &HashSet::new(), &init, 1_000, "2026-12-10T11:00:00+08:00").is_empty());
        assert!(watch.inspect_rows(&rows, &contexts, paused_gate, &HashSet::new(), &init, 4_600, "2026-12-10T12:00:00+08:00").is_empty());

        let resumed_gate = open_gate();
        assert!(
            watch.inspect_rows(&rows, &contexts, resumed_gate, &HashSet::new(), &init, 4_605, "2026-12-10T12:00:05+08:00").is_empty(),
            "first tick right after resume must start a fresh countdown"
        );
        assert!(
            watch.inspect_rows(&rows, &contexts, resumed_gate, &HashSet::new(), &init, 4_664, "2026-12-10T12:01:04+08:00").is_empty(),
            "59s after resume is still below threshold"
        );

        let emitted = watch.inspect_rows(&rows, &contexts, resumed_gate, &HashSet::new(), &init, 4_665, "2026-12-10T12:01:05+08:00");
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0]["reasons"], json!(["dispatcher_not_claiming_eligible_row"]));
        assert_eq!(emitted[0]["message"], json!("可运行任务未被派发"));
        assert_eq!(emitted[0]["wait_secs"], json!(60));
    }

    #[test]
    fn phase_blocked_row_emits_only_when_nothing_is_running() {
        let mut watch = StallWatchState::default();
        let init = crate::phase::PhaseCoordinator::default().snapshot();
        let blocked = QueueRow {
            task_id: "db-30999".into(),
            dbnum: 30999,
            ..row("queued", Some("catalogue"))
        };
        let running = QueueRow {
            task_id: "db-8191".into(),
            dbnum: 8191,
            phase: "catalogue",
            ..row("running", None)
        };

        assert!(watch.inspect_rows(&[running.clone(), blocked.clone()], &HashMap::new(), open_gate(), &HashSet::new(), &init, 1_000, "2026-12-10T12:00:00+08:00").is_empty());
        assert!(watch.inspect_rows(&[running, blocked.clone()], &HashMap::new(), open_gate(), &HashSet::new(), &init, 1_120, "2026-12-10T12:02:00+08:00").is_empty());

        assert!(watch.inspect_rows(&[blocked.clone()], &HashMap::new(), open_gate(), &HashSet::new(), &init, 1_200, "2026-12-10T12:03:20+08:00").is_empty());
        let emitted = watch.inspect_rows(&[blocked], &HashMap::new(), open_gate(), &HashSet::new(), &init, 1_260, "2026-12-10T12:04:20+08:00");
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0]["reasons"], json!(["blocked_by_phase:catalogue"]));
        assert_eq!(emitted[0]["message"], json!("前置阶段（目录库）阻塞且无任务在跑"));
    }

    #[test]
    fn pause_exempt_row_still_reports_stall_when_unclaimed_during_pause() {
        let mut watch = StallWatchState::default();
        let init = crate::phase::PhaseCoordinator::default().snapshot();
        let exempt = QueueRow {
            task_id: "db-8000".into(),
            dbnum: 8000,
            ..row("queued", None)
        };
        let ordinary = QueueRow {
            task_id: "db-30525".into(),
            dbnum: 30525,
            ..row("queued", None)
        };
        let paused_gate = StallGateContext { paused: true, ..open_gate() };
        let exempt_set = HashSet::from([8000]);

        assert!(watch.inspect_rows(&[exempt.clone(), ordinary.clone()], &HashMap::new(), paused_gate, &exempt_set, &init, 1_000, "2026-12-10T12:00:00+08:00").is_empty());
        let emitted = watch.inspect_rows(&[exempt, ordinary], &HashMap::new(), paused_gate, &exempt_set, &init, 1_060, "2026-12-10T12:01:00+08:00");
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0]["dbnum"], json!(8000));
        assert_eq!(emitted[0]["pause_exempt"], json!(true));
    }
}
