//! RelayHealth 登记簿（R2）：中继两条 MQTT 连接与两个任务的细化运行态，供 Overview 读取。
//!
//! - Publisher_Connection / Subscriber_Connection 各一个 `ConnCell`：Connection_State
//!   （`connected` / `disconnected` / `not_running`）、状态变化时刻（只在取值改变或激活重置时更新）、
//!   最近一次错误（摘要 ≤ 200 码点 + 时刻，仅「因错误断开」时有值）、代次（每次重置 +1，
//!   旧事件循环的迟到上报据此丢弃）。
//! - Watch_Task 最近一次完成一轮检测的时刻与生效的 `detect_interval`；Subscriber_Task 最近一次
//!   收到 `Sync/E3d` 消息的时刻；本次激活时刻。
//! - 供事件循环上报的句柄：`ConnReporter`（ConnAck / 事件循环错误 / 订阅被拒）、
//!   `WatchReporter`（一轮完成 / 当前轮询间隔）、`SubReporter`（收到消息）。
//!
//! 并发：每个单元一把 `std::sync::Mutex`，事件循环写、Overview 读，临界区只做赋值、不跨 `.await`。
//! 既有的 [`super::file_sync::MQTT_CONNECT_STATUS`]（两条连接共用、停止后不复位）原样保留，
//! 与这里分开维护（R2.19）。

use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::clock::Clock;

/// 一条连接的种类：发布端（Watch_Task 持有）或订阅端（Subscriber_Task 持有）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnKind {
    Publisher,
    Subscriber,
}

/// Connection_State（R2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    Connected,
    Disconnected,
    NotRunning,
}

/// 一条连接的登记簿内容；克隆一份即「快照」，不持有锁。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnCell {
    /// 每次激活重置 +1；旧事件循环的迟到上报据此丢弃。
    generation: u64,
    state: ConnState,
    /// 本进程内从未变化过（含激活重置本身，若状态与重置目标一致）时可能仍为 None——
    /// 只在取值真正改变、或激活 / 停止显式设置时才更新。
    state_changed_at: Option<DateTime<Utc>>,
    /// 仅「因错误断开」时有值：`(截断后的摘要, 发生时刻)`。
    last_error: Option<(String, DateTime<Utc>)>,
    /// 最近一次 ConnAck 的时刻；出错时据此判「连上即掉」（relay-sim-regions R6：同 location 的两个实例 client id 相同，
    /// broker 互踢，表现为每秒一次 ConnAck → 断开）。出错即清，避免一次 ConnAck 被算多次。
    last_connack_at: Option<DateTime<Utc>>,
    /// 连续「连上即掉」次数；正常断开（上次 ConnAck 不在窗口内）归零。
    flaps: u32,
    /// 这条连接的角色（`publisher` / `subscriber`）与本站 location，登记冲突时用。
    label: &'static str,
    location: String,
}

impl ConnCell {
    fn new_not_running() -> Self {
        Self {
            generation: 0,
            state: ConnState::NotRunning,
            state_changed_at: None,
            last_error: None,
            last_connack_at: None,
            flaps: 0,
            label: "connection",
            location: String::new(),
        }
    }

    fn set_state(&mut self, state: ConnState, at: DateTime<Utc>) {
        if self.state != state {
            self.state = state;
            self.state_changed_at = Some(at);
        }
    }
}

/// 一条连接的登记簿：事件循环与激活 / 停止逻辑通过 [`ConnReporter`] 写，Overview 读取快照。
#[derive(Debug, Clone)]
pub struct ConnCellHandle {
    cell: Arc<Mutex<ConnCell>>,
}

/// 读取快照时用到的「有效状态」判定输入：持有该连接的任务是否仍在运行、Relay_Runtime 是否已激活。
#[derive(Debug, Clone, Copy)]
pub struct EffectiveStateInputs {
    pub active: bool,
    pub task_running: bool,
}

/// 读出来的连接快照（已应用「有效状态」规则，R2.6）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnSnapshot {
    pub state: ConnState,
    pub state_changed_at: Option<DateTime<Utc>>,
    /// 只在 `state == Disconnected` 时有值。
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
}

impl ConnCellHandle {
    pub fn new_not_running() -> Self {
        Self {
            cell: Arc::new(Mutex::new(ConnCell::new_not_running())),
        }
    }

    /// 带角色与本站 location 的版本：flapping 登记到 `conflicts` 时要说清是哪条连接、哪个站。
    pub fn new_not_running_labeled(label: &'static str, location: &str) -> Self {
        let mut cell = ConnCell::new_not_running();
        cell.label = label;
        cell.location = location.to_string();
        Self {
            cell: Arc::new(Mutex::new(cell)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ConnCell> {
        self.cell.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 激活重置（R2.2）：新建连接时调用——代次 +1，标 `Disconnected`，时刻 = 激活时刻，清错误。
    pub fn reset_for_activation(&self, at: DateTime<Utc>) {
        let mut cell = self.lock();
        cell.generation += 1;
        cell.state = ConnState::Disconnected;
        cell.state_changed_at = Some(at);
        cell.last_error = None;
    }

    /// 停止（`relay::stop()`）：标 `NotRunning`，变化才更新时刻，清错误，代次 +1（迟到上报失效）。
    pub fn mark_stopped(&self, at: DateTime<Utc>) {
        let mut cell = self.lock();
        cell.generation += 1;
        cell.set_state(ConnState::NotRunning, at);
        cell.last_error = None;
    }

    /// 当前代次（配给 [`ConnReporter`]，使事件循环只能用自己那一代写入）。
    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// 取一个绑定当前代次的上报句柄。
    pub fn reporter(&self, clock: Arc<dyn Clock>) -> ConnReporter {
        ConnReporter {
            cell: self.cell.clone(),
            generation: self.generation(),
            clock,
        }
    }

    /// 按「有效状态」规则读出快照（R2.6）：未激活或任务已结束 → 惰性记为 `NotRunning`
    /// （时刻 = 读取时刻，仅当当前记录值不是 `NotRunning` 时才改时刻/清错误）；否则取记录值。
    /// `last_error` 只在有效状态为 `disconnected` 时输出。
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
        ConnSnapshot {
            state: effective,
            state_changed_at: cell.state_changed_at,
            last_error,
            last_error_at,
        }
    }
}

/// 事件循环上报句柄：绑定创建时的代次，过期代次的上报静默丢弃（迟到的旧连接事件循环）。
pub struct ConnReporter {
    cell: Arc<Mutex<ConnCell>>,
    generation: u64,
    clock: Arc<dyn Clock>,
}

impl ConnReporter {
    fn with_current_gen<F: FnOnce(&mut ConnCell, DateTime<Utc>)>(&self, f: F) {
        let now = self.clock.now_utc();
        let mut cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        if cell.generation != self.generation {
            return; // 迟到上报：这一代已经被重置/停止覆盖，丢弃
        }
        f(&mut cell, now);
    }

    /// 收到 `ConnAck`：→ `Connected`，清 `last_error`（R2.3、R2.4）。已是 `Connected` 时不改时刻。
    pub fn connack(&self) {
        self.with_current_gen(|cell, now| {
            cell.set_state(ConnState::Connected, now);
            cell.last_error = None;
            cell.last_connack_at = Some(now);
        });
    }

    /// 事件循环错误（含 `Err(e)`）：→ `Disconnected`，`last_error` = (截断摘要, now)（R2.5）。
    /// 上次 ConnAck 在 [`super::conflicts::FLAP_WINDOW_SECS`] 内 → 记一次「连上即掉」，连续达到
    /// [`super::conflicts::FLAP_THRESHOLD`] 次起每次都登记到冲突簿（同 location 两实例互踢的症状）。
    pub fn error(&self, summary: &str) {
        let truncated = super::text::truncate_summary(summary);
        let mut flap_report: Option<(&'static str, String, u32)> = None;
        self.with_current_gen(|cell, now| {
            cell.set_state(ConnState::Disconnected, now);
            cell.last_error = Some((truncated.clone(), now));
            let recent = cell
                .last_connack_at
                .is_some_and(|at| (now - at).num_seconds() <= super::conflicts::FLAP_WINDOW_SECS);
            cell.last_connack_at = None;
            if recent {
                cell.flaps = cell.flaps.saturating_add(1);
                if cell.flaps >= super::conflicts::FLAP_THRESHOLD {
                    flap_report = Some((cell.label, cell.location.clone(), cell.flaps));
                }
            } else {
                cell.flaps = 0;
            }
        });
        if let Some((label, location, flaps)) = flap_report {
            super::conflicts::record_mqtt_flapping(label, &location, flaps, &truncated);
        }
    }

    /// `SubAck` 含 Failure：按 broker 拒绝订阅处理。
    pub fn suback_rejected(&self) {
        self.error("broker 拒绝订阅 Sync/E3d");
    }
}

/// Watch_Task 的健康状态：最近一次完成一轮检测的时刻、当前生效的轮询间隔。
#[derive(Debug, Default)]
struct WatchCell {
    last_round_completed_at: Option<DateTime<Utc>>,
    interval_secs: Option<u64>,
    running: bool,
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
    pub fn new() -> Self {
        Self {
            cell: Arc::new(Mutex::new(WatchCell::default())),
        }
    }

    pub fn mark_running(&self) {
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).running = true;
    }

    pub fn mark_stopped(&self) {
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).running = false;
    }

    pub fn reporter(&self, clock: Arc<dyn Clock>) -> WatchReporter {
        WatchReporter {
            cell: self.cell.clone(),
            clock,
        }
    }

    pub fn snapshot(&self, task_running: bool) -> WatchSnapshot {
        let cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        WatchSnapshot {
            running: task_running,
            last_round_completed_at: cell.last_round_completed_at,
        }
    }

    pub fn interval_secs(&self) -> Option<u64> {
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).interval_secs
    }
}

impl Default for WatchHandle {
    fn default() -> Self {
        Self::new()
    }
}

pub struct WatchReporter {
    cell: Arc<Mutex<WatchCell>>,
    clock: Arc<dyn Clock>,
}

impl WatchReporter {
    /// `run_cycle` 返回 `Ok`：记一轮完成的时刻。
    pub fn round_completed(&self) {
        let now = self.clock.now_utc();
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).last_round_completed_at = Some(now);
    }

    /// 每轮开始前记当前生效的轮询间隔（激活时先置 30）。
    pub fn interval(&self, secs: u64) {
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).interval_secs = Some(secs);
    }
}

/// Subscriber_Task 的健康状态：最近一次收到 `Sync/E3d` 消息的时刻。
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
    pub fn new() -> Self {
        Self {
            cell: Arc::new(Mutex::new(SubCell::default())),
        }
    }

    pub fn reporter(&self, clock: Arc<dyn Clock>) -> SubReporter {
        SubReporter {
            cell: self.cell.clone(),
            clock,
        }
    }

    pub fn snapshot(&self, task_running: bool) -> SubSnapshot {
        let cell = self.cell.lock().unwrap_or_else(|p| p.into_inner());
        SubSnapshot {
            running: task_running,
            last_message_at: cell.last_message_at,
        }
    }
}

impl Default for SubHandle {
    fn default() -> Self {
        Self::new()
    }
}

pub struct SubReporter {
    cell: Arc<Mutex<SubCell>>,
    clock: Arc<dyn Clock>,
}

impl SubReporter {
    /// 收到任意 `Sync/E3d` Publish（能否解析、是否本站回声都算，R2.7）。
    pub fn message_received(&self) {
        let now = self.clock.now_utc();
        self.cell.lock().unwrap_or_else(|p| p.into_inner()).last_message_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::clock::ManualClock;
    use proptest::prelude::*;

    fn clock_at(secs: i64) -> Arc<ManualClock> {
        Arc::new(ManualClock::new(
            DateTime::<Utc>::from_timestamp(secs, 0).unwrap(),
        ))
    }

    fn advance(clock: &ManualClock, by: chrono::Duration) {
        clock.set(clock.now_utc() + by);
    }

    /// relay-sim-regions R6：ConnAck 后几秒内就断、连续三次 → 冲突簿记 mqtt_flapping；隔很久才断的不算。
    #[test]
    fn repeated_connect_then_drop_is_reported_as_flapping() {
        let _guard = super::super::conflicts::test_lock();
        let clock = clock_at(5_000);
        let handle = ConnCellHandle::new_not_running_labeled("publisher", "unit-health-flap");
        handle.reset_for_activation(clock.now_utc());
        let reporter = handle.reporter(clock.clone());
        // 正常断网：上次 ConnAck 在 60 s 前 → 不算 flap
        reporter.connack();
        advance(clock.as_ref(), chrono::Duration::seconds(60));
        reporter.error("connection reset");
        assert!(super::super::conflicts::active().iter().all(|c| c.location != "unit-health-flap"));
        // 互踢：连上 1–2 s 就掉，三次
        for _ in 0..3 {
            advance(clock.as_ref(), chrono::Duration::seconds(1));
            reporter.connack();
            advance(clock.as_ref(), chrono::Duration::seconds(2));
            reporter.error("Mqtt state: Connection closed by peer abruptly");
        }
        let conflicts = super::super::conflicts::active();
        let flap = conflicts.iter().find(|c| c.kind == "mqtt_flapping" && c.location == "unit-health-flap").expect("flapping recorded");
        assert_eq!(flap.source, "publisher");
        assert!(flap.detail.contains("连续 3 次"), "{}", flap.detail);
        // 之后一次正常的长连接再断：计数归零，不再新增
        let before = flap.count;
        advance(clock.as_ref(), chrono::Duration::seconds(1));
        reporter.connack();
        advance(clock.as_ref(), chrono::Duration::seconds(120));
        reporter.error("broker restart");
        assert_eq!(super::super::conflicts::active().iter().find(|c| c.kind == "mqtt_flapping" && c.location == "unit-health-flap").unwrap().count, before);
    }

    #[test]
    fn connack_then_error_then_connack_tracks_state_and_error() {
        let clock = clock_at(1_000);
        let handle = ConnCellHandle::new_not_running();
        handle.reset_for_activation(clock.now_utc());
        let reporter = handle.reporter(clock.clone());

        reporter.connack();
        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: true,
                task_running: true,
            },
            clock.now_utc(),
        );
        assert_eq!(snap.state, ConnState::Connected);
        assert!(snap.last_error.is_none());

        clock.set(DateTime::<Utc>::from_timestamp(1_010, 0).unwrap());
        reporter.error("connection refused");
        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: true,
                task_running: true,
            },
            clock.now_utc(),
        );
        assert_eq!(snap.state, ConnState::Disconnected);
        assert_eq!(snap.last_error.as_deref(), Some("connection refused"));
        assert!(snap.last_error_at.is_some());

        // connack 清错误
        reporter.connack();
        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: true,
                task_running: true,
            },
            clock.now_utc(),
        );
        assert_eq!(snap.state, ConnState::Connected);
        assert!(snap.last_error.is_none());
    }

    #[test]
    fn stale_generation_report_is_dropped() {
        let clock = clock_at(1_000);
        let handle = ConnCellHandle::new_not_running();
        handle.reset_for_activation(clock.now_utc());
        let stale_reporter = handle.reporter(clock.clone());
        // 再来一次激活重置：代次 +1，上面拿到的 reporter 变成旧代次
        handle.reset_for_activation(clock.now_utc());
        stale_reporter.connack();
        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: true,
                task_running: true,
            },
            clock.now_utc(),
        );
        // 新一代仍是 Disconnected（激活重置的初值），旧代次的 connack 没有生效
        assert_eq!(snap.state, ConnState::Disconnected);
    }

    #[test]
    fn effective_state_not_running_when_inactive_or_task_finished() {
        let clock = clock_at(1_000);
        let handle = ConnCellHandle::new_not_running();
        handle.reset_for_activation(clock.now_utc());
        handle.reporter(clock.clone()).connack();

        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: false,
                task_running: true,
            },
            clock.now_utc(),
        );
        assert_eq!(snap.state, ConnState::NotRunning);

        // 任务已结束同样算 not_running，即使 active = true
        handle.reset_for_activation(clock.now_utc());
        handle.reporter(clock.clone()).connack();
        let snap = handle.snapshot(
            EffectiveStateInputs {
                active: true,
                task_running: false,
            },
            clock.now_utc(),
        );
        assert_eq!(snap.state, ConnState::NotRunning);
    }

    #[test]
    fn state_changed_at_only_updates_on_change() {
        let clock = clock_at(1_000);
        let handle = ConnCellHandle::new_not_running();
        handle.reset_for_activation(clock.now_utc());
        let reporter = handle.reporter(clock.clone());
        reporter.connack();
        let t1 = handle
            .snapshot(
                EffectiveStateInputs {
                    active: true,
                    task_running: true,
                },
                clock.now_utc(),
            )
            .state_changed_at;
        clock.set(DateTime::<Utc>::from_timestamp(2_000, 0).unwrap());
        reporter.connack(); // 已是 Connected，不应改时刻
        let t2 = handle
            .snapshot(
                EffectiveStateInputs {
                    active: true,
                    task_running: true,
                },
                clock.now_utc(),
            )
            .state_changed_at;
        assert_eq!(t1, t2);
    }

    // Feature: relay-monitoring, Property 4: 连接状态单元不变式
    // Validates: Requirements 2.1, 2.3, 2.4, 2.5
    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn prop_conn_cell_invariants(
            events in prop::collection::vec(0u8..=3, 0..30),
        ) {
            let clock = clock_at(1_000);
            let handle = ConnCellHandle::new_not_running();
            handle.reset_for_activation(clock.now_utc());
            let mut reporter = handle.reporter(clock.clone());
            for (i, event) in events.iter().enumerate() {
                advance(clock.as_ref(), chrono::Duration::seconds(1));
                match event {
                    0 => reporter.connack(),
                    1 => reporter.error(&format!("err-{i}")),
                    2 => reporter.suback_rejected(),
                    _ => {
                        // 激活重置：生成新 reporter，旧的变成过期代次
                        handle.reset_for_activation(clock.now_utc());
                        reporter = handle.reporter(clock.clone());
                    }
                }
                let snap = handle.snapshot(
                    EffectiveStateInputs { active: true, task_running: true },
                    clock.now_utc(),
                );
                // last_error 只在 Disconnected 时有值（不变式）
                if snap.state != ConnState::Disconnected {
                    prop_assert!(snap.last_error.is_none());
                }
            }
        }
    }
}
