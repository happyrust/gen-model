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
    pub queued_at_secs: Option<i64>,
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
    paused: bool,
    auto_work_armed: bool,
    data_incremental: bool,
    worker_alive: bool,
    has_running_row: bool,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if paused {
        reasons.push("queue_paused".to_string());
    }
    if row.state == "held" {
        reasons.push("held_until_real_trigger".to_string());
    }
    if !auto_work_armed {
        reasons.push("auto_work_not_armed".to_string());
    }
    if !data_incremental {
        reasons.push("data_incremental_disabled".to_string());
    }
    if let Some(phase) = row.blocked_by_phase {
        reasons.push(format!("blocked_by_phase:{phase}"));
    }
    if !worker_alive {
        reasons.push("worker_not_alive".to_string());
    }
    if reasons.is_empty() && !(has_running_row && row.state == "queued") {
        reasons.push("dispatcher_not_claiming_eligible_row".to_string());
    }
    reasons
}

impl StallWatchState {
    #[allow(clippy::too_many_arguments)]
    pub fn inspect_rows(
        &mut self,
        rows: &[QueueRow],
        row_contexts: &HashMap<String, StallRowContext>,
        paused: bool,
        auto_work_armed: bool,
        data_incremental: bool,
        worker_alive: bool,
        worker_idle_secs: Option<u64>,
        initialization: &InitializationSnapshot,
        now_secs: i64,
        now_rfc3339: &str,
    ) -> Vec<Value> {
        let has_running_row = rows.iter().any(|row| row.state == "running");
        let mut active = HashSet::new();
        let mut emitted = Vec::new();

        for row in rows.iter().filter(|row| row.state != "running") {
            let key = row_key(row);
            active.insert(key.clone());
            let first_seen = *self.first_seen.entry(key.clone()).or_insert(now_secs);
            let ctx = row_contexts.get(&row.task_id);
            let created_at = ctx.and_then(|c| c.created_at.clone());
            let queued_at = ctx.and_then(|c| c.queued_at_secs).unwrap_or(first_seen);
            let wait_secs = now_secs.saturating_sub(queued_at);
            let last_emitted = self.last_emitted.get(&key).copied();
            if !should_emit(wait_secs, now_secs, last_emitted) {
                continue;
            }
            let reasons = classify(
                row,
                paused,
                auto_work_armed,
                data_incremental,
                worker_alive,
                has_running_row,
            );
            if reasons.is_empty() {
                continue;
            }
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
                "queue_paused": paused,
                "auto_work_armed": auto_work_armed,
                "data_incremental": data_incremental,
                "blocked_by_phase": row.blocked_by_phase,
                "worker_alive": worker_alive,
                "worker_idle_secs": worker_idle_secs,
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

    #[test]
    fn stall_reason_explains_every_closed_dispatch_gate() {
        let reasons = classify(&row("held", Some("catalogue")), true, false, false, false, false);
        assert_eq!(
            reasons,
            [
                "queue_paused",
                "held_until_real_trigger",
                "auto_work_not_armed",
                "data_incremental_disabled",
                "blocked_by_phase:catalogue",
                "worker_not_alive",
            ]
        );
        assert_eq!(
            classify(&row("queued", None), false, true, true, true, false),
            ["dispatcher_not_claiming_eligible_row"]
        );
        assert!(classify(&row("queued", None), false, true, true, true, true).is_empty());
        assert_eq!(
            classify(&row("queued", None), false, true, true, false, true),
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
        let mut contexts = HashMap::new();
        contexts.insert(
            "db-30525".into(),
            StallRowContext {
                created_at: Some("2026-12-10T12:00:00+08:00".into()),
                queued_at_secs: Some(1_000),
            },
        );
        contexts.insert(
            "db-30511".into(),
            StallRowContext {
                created_at: Some("2026-12-10T12:00:00+08:00".into()),
                queued_at_secs: Some(1_000),
            },
        );

        let emitted = watch.inspect_rows(
            &rows,
            &contexts,
            true,
            true,
            true,
            true,
            Some(5),
            &init,
            1_300,
            "2026-12-10T12:05:00+08:00",
        );
        assert!(
            emitted.is_empty(),
            "paused queue with waiting non-exempt batches must not emit queue_stall, got: {emitted:?}"
        );
    }
}
