//! 收件箱 worker 正在处理的那一行（Spec 047）。
//!
//! 进程内只有一个槽：worker 一次只落一行。[`InFlightGuard`] 在 Drop 时如果槽里还是这一行就清空，
//! 异常和提前返回都不会把「正在同步」留在面板上。

use std::sync::{LazyLock, Mutex};

use chrono::Utc;
use serde::Serialize;

use super::inbox::InboxRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Judge,
    Download,
    Verify,
    Swap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InFlightActivity {
    pub inbox_id: String,
    pub from: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub sesno: Option<u32>,
    pub stage: Stage,
    pub started_at: String,
    pub attempt: u32,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

static CURRENT: LazyLock<Mutex<Option<InFlightActivity>>> = LazyLock::new(|| Mutex::new(None));

fn with_slot<T>(body: impl FnOnce(&mut Option<InFlightActivity>) -> T) -> T {
    let mut slot = CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body(&mut slot)
}

/// `begin` 到 Drop。只清掉自己登记的那一行，后来的 `begin` 不会被旧 guard 抹掉。
#[must_use = "Drop 时才清掉在途登记"]
pub struct InFlightGuard {
    inbox_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let inbox_id = std::mem::take(&mut self.inbox_id);
        if inbox_id.is_empty() {
            return;
        }
        with_slot(|slot| {
            if slot
                .as_ref()
                .is_some_and(|current| current.inbox_id == inbox_id)
            {
                *slot = None;
            }
        });
    }
}

/// 登记这一行，阶段从 `judge` 开始。`attempt` 是这次尝试（已失败次数 + 1）。
pub fn begin(row: &InboxRow) -> InFlightGuard {
    let activity = InFlightActivity {
        inbox_id: row.id.clone(),
        from: row.location.clone(),
        file_name: row.file_name.clone(),
        dbnum: row.dbnum,
        sesno: row.declared_sesno,
        stage: Stage::Judge,
        started_at: Utc::now().to_rfc3339(),
        attempt: row.attempts.saturating_add(1),
        bytes_done: 0,
        bytes_total: None,
    };
    let inbox_id = activity.inbox_id.clone();
    with_slot(|slot| *slot = Some(activity));
    InFlightGuard { inbox_id }
}

pub fn set_stage(inbox_id: &str, stage: Stage) {
    with_slot(|slot| {
        if let Some(current) = slot.as_mut().filter(|current| current.inbox_id == inbox_id) {
            current.stage = stage;
        }
    });
}

/// 更新已传输字节。`done` 只增不减；`total == None` 时保留已经知道的总量。
pub fn set_bytes(inbox_id: &str, done: u64, total: Option<u64>) {
    with_slot(|slot| {
        if let Some(current) = slot.as_mut().filter(|current| current.inbox_id == inbox_id) {
            if done > current.bytes_done {
                current.bytes_done = done;
            }
            if total.is_some() {
                current.bytes_total = total;
            }
        }
    });
}

pub fn current() -> Option<InFlightActivity> {
    with_slot(|slot| slot.clone())
}

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::inbox::{InboxRow, InboxState};

    fn sample(id: &str, attempts: u32) -> InboxRow {
        InboxRow {
            id: id.into(),
            msg_id: "msg".into(),
            location: "yi-scb".into(),
            file_name: "scb6000_0001".into(),
            dbnum: Some(6000),
            url: "http://peer/a.cba?t=hidden".into(),
            declared_hash: None,
            declared_sesno: Some(113),
            msg_timestamp: None,
            target_path: None,
            state: InboxState::Running,
            attempts,
            next_retry_at: "2026-11-24T00:00:00+00:00".into(),
            last_error: None,
            last_status: None,
            created_at: "2026-11-24T00:00:00+00:00".into(),
            updated_at: "2026-11-24T00:00:00+00:00".into(),
        }
    }

    #[test]
    fn stages_serialize_snake_case() {
        assert_eq!(serde_json::to_value(Stage::Judge).unwrap(), "judge");
        assert_eq!(serde_json::to_value(Stage::Download).unwrap(), "download");
        assert_eq!(serde_json::to_value(Stage::Verify).unwrap(), "verify");
        assert_eq!(serde_json::to_value(Stage::Swap).unwrap(), "swap");
    }

    #[test]
    fn guard_clears_only_the_same_inbox_and_stages_advance() {
        let _lock = super::test_lock();
        let row = sample("inbox-a", 2);
        let guard = begin(&row);
        let seen = current().expect("begin 之后有在途行");
        assert_eq!(seen.inbox_id, "inbox-a");
        assert_eq!(seen.from, "yi-scb");
        assert_eq!(seen.file_name, "scb6000_0001");
        assert_eq!(seen.dbnum, Some(6000));
        assert_eq!(seen.sesno, Some(113));
        assert_eq!(seen.stage, Stage::Judge);
        assert_eq!(seen.attempt, 3);
        assert_eq!(seen.bytes_done, 0);
        assert_eq!(seen.bytes_total, None);
        chrono::DateTime::parse_from_rfc3339(&seen.started_at).expect("started_at 是 RFC3339");

        set_stage("other", Stage::Swap);
        assert_eq!(current().unwrap().stage, Stage::Judge);
        set_stage(&row.id, Stage::Download);
        set_stage(&row.id, Stage::Verify);
        set_stage(&row.id, Stage::Swap);
        assert_eq!(current().unwrap().stage, Stage::Swap);

        let other = sample("inbox-b", 0);
        let other_guard = begin(&other);
        drop(guard);
        assert_eq!(current().unwrap().inbox_id, "inbox-b");
        assert_eq!(current().unwrap().stage, Stage::Judge);
        assert_eq!(current().unwrap().attempt, 1);
        drop(other_guard);
        assert!(current().is_none());
    }

    #[test]
    fn bytes_only_move_forward_for_the_active_inbox() {
        let _lock = super::test_lock();
        let row = sample("inbox-bytes", 0);
        let guard = begin(&row);
        set_bytes(&row.id, 10, Some(100));
        set_bytes("other", 999, Some(1));
        set_bytes(&row.id, 4, None);
        set_bytes(&row.id, 40, None);
        let seen = current().unwrap();
        assert_eq!(seen.bytes_done, 40);
        assert_eq!(seen.bytes_total, Some(100));
        let value = serde_json::to_value(seen).unwrap();
        assert_eq!(value["stage"], "judge");
        assert_eq!(value["bytes_done"], 40);
        assert_eq!(value["bytes_total"], 100);
        drop(guard);
        assert!(current().is_none());
        set_bytes(&row.id, 80, Some(100));
        assert!(current().is_none());
    }
}
