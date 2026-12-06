//! RelayHealth 登记簿（R2）：实例持有的连接、轮询与订阅健康快照，不再写死全局冲突簿。

use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::clock::Clock;
use super::conflicts::{ConflictRegistry, FLAP_THRESHOLD, FLAP_WINDOW_SECS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    Connected,
    Disconnected,
    NotRunning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnCell {
    generation: u64,
    state: ConnState,
    state_changed_at: Option<DateTime<Utc>>,
    last_error: Option<(String, DateTime<Utc>)>,
    last_connack_at: Option<DateTime<Utc>>,
    flaps: u32,
    label: &'static str,
    location: String,
}

impl ConnCell {
    fn new_not_running(label: &'static str, location: String) -> Self {
        Self {
            generation: 0,
            state: ConnState::NotRunning,
            state_changed_at: None,
            last_error: None,
            last_connack_at: None,
            flaps: 0,
            label,
            location,
        }
    }

    fn set_state(&mut self, state: ConnState, at: DateTime<Utc>) {
        if self.state != state {
            self.state = state;
            self.state_changed_at = Some(at);
        }
    }
}

#[derive(Clone)]
pub struct ConnCellHandle {
    cell: Arc<Mutex<ConnCell>>,
    conflicts: ConflictRegistry,
}

#[derive(Debug, Clone, Copy)]
pub struct EffectiveStateInputs {
    pub active: bool,
    pub task_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnSnapshot {
    pub state: ConnState,
    pub state_changed_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
}

impl ConnCellHandle {
    pub fn new_not_running_labeled(label: &'static str, location: &str, conflicts: ConflictRegistry) -> Self {
        Self {
            cell: Arc::new(Mutex::new(ConnCell::new_not_running(label, location.to_string()))),
            conflicts,
        }
    }

    fn lock(&self) -> MutexGuard<'_, ConnCell> { self.cell.lock().unwrap_or_else(|p| p.into_inner()) }

    pub fn reset_for_activation(&self, at: DateTime<Utc>) {
        let mut cell = self.lock();
        cell.generation += 1;
        cell.state = ConnState::Disconnected;
        cell.state_changed_at = Some(at);
        cell.last_error = None;
    }

    pub fn mark_stopped(&self, at: DateTime<Utc>) {
        let mut cell = self.lock();
        cell.generation += 1;
        cell.set_state(ConnState::NotRunning, at);
        cell.last_error = None;
    }

    pub fn reporter(&self, clock: Arc<dyn Clock>) -> ConnReporter {
        let generation = self.lock().generation;
        ConnReporter {
            cell: self.cell.clone(),
            conflicts: self.conflicts.clone(),
            generation,
            clock,
        }
    }

    pub fn snapshot(&self, inputs: EffectiveStateInputs, now: DateTime<Utc>) -> ConnSnapshot {
        let mut cell = self.lock();
        let effective = if !inputs.active || !inputs.task_running {
            if cell.state != ConnState::NotRunning {
                cell.generation += 1;
                cell.set_state(ConnState::NotRunning, now);
                cell.last_error = None;
            }
            ConnState::NotRunning
        } else {
            cell.state
        };
        let (last_error, last_error_at) = if effective == ConnState::Disconnected {
            match &cell.last_error {
                Some((summary, at)) => (Some(summary.clone()), Some(*at)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        ConnSnapshot { state: effective, state_changed_at: cell.state_changed_at, last_error, last_error_at }
    }
}

#[derive(Clone)]
pub struct ConnReporter {
    cell: Arc<Mutex<ConnCell>>,
    conflicts: ConflictRegistry,
    generation: u64,
    clock: Arc<dyn Clock>,
}

impl ConnReporter {
    fn with_current_gen<F: FnOnce(&mut ConnCell, DateTime<Utc>)>(&self, f: F) {
        let now = self.clock.now_utc();
        let mut cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        if cell.generation != self.generation {
            return;
        }
        f(&mut cell, now);
    }

    pub fn connack(&self) {
        self.with_current_gen(|cell, now| {
            cell.set_state(ConnState::Connected, now);
            cell.last_error = None;
            cell.last_connack_at = Some(now);
        });
    }

    pub fn error(&self, summary: &str) {
        let truncated = super::text::truncate_summary(summary);
        let mut flap_report: Option<(&'static str, String, u32)> = None;
        self.with_current_gen(|cell, now| {
            cell.set_state(ConnState::Disconnected, now);
            cell.last_error = Some((truncated.clone(), now));
            let recent = cell
                .last_connack_at
                .is_some_and(|at| (now - at).num_seconds() <= FLAP_WINDOW_SECS);
            cell.last_connack_at = None;
            if recent {
                cell.flaps = cell.flaps.saturating_add(1);
                if cell.flaps >= FLAP_THRESHOLD {
                    flap_report = Some((cell.label, cell.location.clone(), cell.flaps));
                }
            } else {
                cell.flaps = 0;
            }
        });
        if let Some((label, location, flaps)) = flap_report {
            self.conflicts.record_mqtt_flapping(label, &location, flaps, &truncated);
        }
    }

    pub fn suback_rejected(&self) {
        self.error("broker 拒绝订阅 Sync/E3d");
    }
}

#[derive(Debug, Default)]
struct WatchCell {
    last_round_completed_at: Option<DateTime<Utc>>,
    interval_secs: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WatchHandle {
    cell: Arc<Mutex<WatchCell>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchSnapshot {
    pub running: bool,
    pub last_round_completed_at: Option<DateTime<Utc>>,
}

impl WatchHandle {
    pub fn new() -> Self { Self { cell: Arc::new(Mutex::new(WatchCell::default())) } }

    pub fn reporter(&self, clock: Arc<dyn Clock>) -> WatchReporter {
        WatchReporter { cell: self.cell.clone(), clock }
    }

    pub fn snapshot(&self, task_running: bool) -> WatchSnapshot {
        let cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        WatchSnapshot { running: task_running, last_round_completed_at: cell.last_round_completed_at }
    }
}

impl Default for WatchHandle {
    fn default() -> Self { Self::new() }
}

pub struct WatchReporter {
    cell: Arc<Mutex<WatchCell>>,
    clock: Arc<dyn Clock>,
}

impl WatchReporter {
    pub fn round_completed(&self) {
        let now = self.clock.now_utc();
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).last_round_completed_at = Some(now);
    }

    pub fn set_interval(&self, secs: u64) {
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).interval_secs = Some(secs);
    }
}

#[derive(Debug, Default)]
struct SubCell {
    last_message_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct SubHandle {
    cell: Arc<Mutex<SubCell>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubSnapshot {
    pub running: bool,
    pub last_message_at: Option<DateTime<Utc>>,
}

impl SubHandle {
    pub fn new() -> Self { Self { cell: Arc::new(Mutex::new(SubCell::default())) } }

    pub fn reporter(&self, clock: Arc<dyn Clock>) -> SubReporter {
        SubReporter { cell: self.cell.clone(), clock }
    }

    pub fn snapshot(&self, task_running: bool) -> SubSnapshot {
        let cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        SubSnapshot { running: task_running, last_message_at: cell.last_message_at }
    }
}

impl Default for SubHandle {
    fn default() -> Self { Self::new() }
}

#[derive(Clone)]
pub struct SubReporter {
    cell: Arc<Mutex<SubCell>>,
    clock: Arc<dyn Clock>,
}

impl SubReporter {
    pub fn message_received(&self) {
        let now = self.clock.now_utc();
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).last_message_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use proptest::prelude::*;

    fn clock_at(secs: i64) -> Arc<ManualClock> {
        Arc::new(ManualClock::new(DateTime::<Utc>::from_timestamp(secs, 0).unwrap()))
    }

    fn advance(clock: &ManualClock, by: chrono::Duration) {
        clock.set(clock.now_utc() + by);
    }

    #[test]
    fn repeated_connect_then_drop_is_reported_as_flapping() {
        let clock = clock_at(5_000);
        let conflicts = ConflictRegistry::new(clock.clone());
        let handle = ConnCellHandle::new_not_running_labeled("publisher", "unit-health-flap", conflicts.clone());
        handle.reset_for_activation(clock.now_utc());
        let reporter = handle.reporter(clock.clone());
        reporter.connack();
        advance(clock.as_ref(), chrono::Duration::seconds(60));
        reporter.error("connection reset");
        assert!(conflicts.active().is_empty());
        for _ in 0..3 {
            advance(clock.as_ref(), chrono::Duration::seconds(1));
            reporter.connack();
            advance(clock.as_ref(), chrono::Duration::seconds(2));
            reporter.error("Mqtt state: Connection closed by peer abruptly");
        }
        let active = conflicts.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].kind, "mqtt_flapping");
        assert_eq!(active[0].source, "publisher");
    }

    #[test]
    fn connack_then_error_and_stale_gen() {
        let clock = clock_at(1_000);
        let conflicts = ConflictRegistry::new(clock.clone());
        let handle = ConnCellHandle::new_not_running_labeled("publisher", "site-a", conflicts);
        handle.reset_for_activation(clock.now_utc());
        let stale = handle.reporter(clock.clone());
        handle.reset_for_activation(clock.now_utc());
        stale.connack();
        assert_eq!(
            handle.snapshot(EffectiveStateInputs { active: true, task_running: true }, clock.now_utc()).state,
            ConnState::Disconnected
        );
        let reporter = handle.reporter(clock.clone());
        reporter.connack();
        assert_eq!(
            handle.snapshot(EffectiveStateInputs { active: true, task_running: true }, clock.now_utc()).state,
            ConnState::Connected
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn prop_conn_cell_invariants(events in prop::collection::vec(0u8..=3, 0..30)) {
            let clock = clock_at(1_000);
            let conflicts = ConflictRegistry::new(clock.clone());
            let handle = ConnCellHandle::new_not_running_labeled("publisher", "p", conflicts);
            handle.reset_for_activation(clock.now_utc());
            let mut reporter = handle.reporter(clock.clone());
            for (i, event) in events.iter().enumerate() {
                advance(clock.as_ref(), chrono::Duration::seconds(1));
                match event {
                    0 => reporter.connack(),
                    1 => reporter.error(&format!("err-{i}")),
                    2 => reporter.suback_rejected(),
                    _ => {
                        handle.reset_for_activation(clock.now_utc());
                        reporter = handle.reporter(clock.clone());
                    }
                }
                let snap = handle.snapshot(EffectiveStateInputs { active: true, task_running: true }, clock.now_utc());
                if snap.state != ConnState::Disconnected {
                    prop_assert!(snap.last_error.is_none());
                }
            }
        }
    }
}
