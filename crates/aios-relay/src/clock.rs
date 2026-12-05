//! 中继自己的时钟。原先在 `monitor::clock`，监控面不搬，这里留最小的一份。

use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Utc};

pub trait Clock: Send + Sync + 'static {
    fn now_utc(&self) -> DateTime<Utc>;
    fn now_mono(&self) -> tokio::time::Instant;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn now_mono(&self) -> tokio::time::Instant {
        tokio::time::Instant::now()
    }
}

#[derive(Debug)]
pub struct ManualClock {
    utc: Mutex<DateTime<Utc>>,
}

impl ManualClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            utc: Mutex::new(start),
        }
    }

    pub fn set(&self, at: DateTime<Utc>) {
        *self.utc_guard() = at;
    }

    fn utc_guard(&self) -> MutexGuard<'_, DateTime<Utc>> {
        self.utc
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Clock for ManualClock {
    fn now_utc(&self) -> DateTime<Utc> {
        *self.utc_guard()
    }

    fn now_mono(&self) -> tokio::time::Instant {
        tokio::time::Instant::now()
    }
}

/// 线格式与 `state.json` 用的时刻：RFC 3339，UTC。
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub fn fmt_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339()
}
