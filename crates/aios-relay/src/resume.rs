//! 启动自恢复（规范 8.1.14）。
//! 进程起来后由 `Relay::spawn_resume` 起一个任务：读 `relay.toml` 与 `state.json`。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;

use super::Relay;
use super::clock::Clock;
use super::config::{self, Intent, RelayConfig, RelayPaths};

/// 失败后的重试间隔。
pub const RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeState {
    Idle,
    Skipped,
    Retrying,
    Done,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResumeSnapshot {
    pub state: ResumeState,
    pub attempts: u32,
    pub reason: Option<String>,
    pub last_error: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Default for ResumeSnapshot {
    fn default() -> Self {
        Self { state: ResumeState::Idle, attempts: 0, reason: None, last_error: None, updated_at: None }
    }
}

pub(crate) struct ResumeTracker {
    state: Mutex<Option<ResumeSnapshot>>,
    run_lock: AsyncMutex<()>,
    clock: Arc<dyn Clock>,
}

impl ResumeTracker {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { state: Mutex::new(None), run_lock: AsyncMutex::new(()), clock }
    }

    pub fn snapshot(&self) -> ResumeSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_default()
    }

    fn set(&self, snapshot: ResumeSnapshot) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = Some(snapshot);
    }
}

pub(crate) enum Plan {
    Skip(String),
    Retry(String),
    Start(RelayConfig),
}

fn read_config(paths: &RelayPaths) -> Result<RelayConfig, String> {
    let text = match std::fs::read_to_string(&paths.config) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("config_missing: relay.toml 不在".into());
        }
        Err(error) => return Err(format!("config_unreadable: {error}")),
    };
    config::parse_toml(&text).map_err(|errors| {
        let detail = errors
            .iter()
            .map(|error| format!("{}: {}", error.field, error.reason))
            .collect::<Vec<_>>()
            .join("; ");
        format!("config_invalid: {detail}")
    })
}

fn resume_decision(intent: Option<Intent>, already_active: bool) -> Result<(), &'static str> {
    match intent {
        Some(Intent::Stopped) => Err("intent_stopped"),
        None => Err("intent_never"),
        Some(Intent::Active) if already_active => Err("already_active"),
        Some(Intent::Active) => Ok(()),
    }
}

/// toml 解析失败且意图不是 active -> 跳过；意图是 active 但 toml 不行 -> 重试；
/// 其余检查恢复意图与 `project_matches`。
pub(crate) fn plan(
    parsed: Result<RelayConfig, String>,
    intent: Option<Intent>,
    already_active: bool,
    backend_project_code: &str,
) -> Plan {
    let config = match parsed {
        Ok(config) => config,
        Err(error) => {
            if intent != Some(Intent::Active) {
                return Plan::Skip(error);
            }
            return Plan::Retry(error);
        }
    };
    if let Err(reason) = resume_decision(intent, already_active) {
        return Plan::Skip(reason.to_string());
    }
    if !config.project_matches(backend_project_code) {
        return Plan::Skip(format!(
            "project_mismatch: 配置 {} 与后端 {} 不同",
            config.project_code, backend_project_code
        ));
    }
    Plan::Start(config)
}

pub(crate) async fn run(tracker: Arc<ResumeTracker>, relay: Relay) {
    let _guard = tracker.run_lock.lock().await;
    let mut attempts = 0u32;
    let paths = relay.paths().clone();
    let backend_project_code = relay.backend_project_code().to_string();
    loop {
        let step_result = {
            let _lifecycle = relay.lock_lifecycle().await;
            let intent = config::load_state(&paths.state).map(|file| file.intent);
            let parsed = read_config(&paths);
            match plan(parsed, intent, relay.is_active().await, &backend_project_code) {
                Plan::Skip(reason) => {
                    if attempts == 0 {
                        log::info!("[relay-resume] 本次启动不自动恢复中继: {reason}");
                    } else {
                        log::info!("[relay-resume] 停止重试: {reason}");
                    }
                    tracker.set(ResumeSnapshot {
                        state: ResumeState::Skipped,
                        attempts,
                        reason: Some(reason),
                        last_error: tracker.snapshot().last_error,
                        updated_at: Some(tracker.clock.now_utc()),
                    });
                    return;
                }
                Plan::Retry(error) => {
                    attempts += 1;
                    Err(error)
                }
                Plan::Start(cfg) => {
                    attempts += 1;
                    match relay.start_with_config(Arc::new(cfg)).await {
                        Ok(_) => Ok(()),
                        Err(error) => Err(format!("{error:#}")),
                    }
                }
            }
        };
        match step_result {
            Ok(()) => {
                log::info!("[relay-resume] 进程重启后已按 relay.toml 自动拉起中继（第 {attempts} 次尝试）");
                tracker.set(ResumeSnapshot {
                    state: ResumeState::Done,
                    attempts,
                    reason: None,
                    last_error: None,
                    updated_at: Some(tracker.clock.now_utc()),
                });
                return;
            }
            Err(error) => {
                let summary = super::text::truncate_summary(&error);
                log::warn!("[relay-resume] 自动拉起中继失败（第 {attempts} 次），{}s 后重试: {summary}", RETRY_INTERVAL.as_secs());
                tracker.set(ResumeSnapshot {
                    state: ResumeState::Retrying,
                    attempts,
                    reason: None,
                    last_error: Some(summary),
                    updated_at: Some(tracker.clock.now_utc()),
                });
                tokio::time::sleep(RETRY_INTERVAL).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RelayInit;
    use crate::clock::SystemClock;

    fn sample_toml() -> &'static str {
        r#"
schema = 1
group_id = "scb-main"
project_code = "SCB"
location = "site-a"
location_dbs = [6000]
broker_host = "127.0.0.1"
broker_port = 1883
broker_username = "collab-scb-main"
broker_password = "pw"
shared_secret = "0123456789abcdef0123456789abcdef"
advertise_base = "http://127.0.0.1:9099"
"#
    }

    #[test]
    fn retry_interval_is_thirty_seconds() {
        assert_eq!(RETRY_INTERVAL, Duration::from_secs(30));
    }

    #[test]
    fn skip_when_config_is_bad_and_intent_is_not_active() {
        assert!(matches!(
            plan(Err("config_missing".into()), None, false, "SCB"),
            Plan::Skip(reason) if reason == "config_missing"
        ));
        assert!(matches!(
            plan(Err("config_invalid".into()), Some(Intent::Stopped), false, "SCB"),
            Plan::Skip(reason) if reason == "config_invalid"
        ));
    }

    #[test]
    fn active_intent_with_bad_toml_retries() {
        assert!(matches!(
            plan(Err("config_invalid: group_id".into()), Some(Intent::Active), false, "SCB"),
            Plan::Retry(error) if error.contains("config_invalid")
        ));
        assert!(matches!(plan(Err("config_missing".into()), Some(Intent::Active), true, "SCB"), Plan::Retry(_)));
    }

    #[test]
    fn resume_decision_gates_a_parsed_config() {
        let config = RelayConfig::for_test("scb-main", "site-a");
        assert!(matches!(
            plan(Ok(config.clone()), Some(Intent::Stopped), false, "SCB"),
            Plan::Skip(reason) if reason == "intent_stopped"
        ));
        assert!(matches!(plan(Ok(config.clone()), None, false, "SCB"), Plan::Skip(reason) if reason == "intent_never"));
        assert!(matches!(
            plan(Ok(config.clone()), Some(Intent::Active), true, "SCB"),
            Plan::Skip(reason) if reason == "already_active"
        ));
        assert!(matches!(
            plan(Ok(config), Some(Intent::Active), false, "SCB"),
            Plan::Start(started) if started.group_id == "scb-main"
        ));
    }

    #[test]
    fn missing_toml_is_config_missing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path());
        let error = read_config(&paths).expect_err("没有文件");
        assert!(error.starts_with("config_missing"), "{error}");
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(&paths.config, "group_id = \"").unwrap();
        let error = read_config(&paths).expect_err("坏 toml");
        assert!(error.starts_with("config_invalid"), "{error}");
        std::fs::write(&paths.config, sample_toml()).unwrap();
        let config = read_config(&paths).expect("合法 toml");
        assert_eq!(config.location, "site-a");
        assert_eq!(config.detect_interval_secs, 30);
    }

    #[test]
    fn snapshot_status_shape() {
        let snap = ResumeSnapshot {
            state: ResumeState::Retrying,
            attempts: 2,
            reason: None,
            last_error: Some("boom".into()),
            updated_at: None,
        };
        let value = serde_json::to_value(&snap).expect("可序列化");
        let mut keys: Vec<&str> = value.as_object().expect("对象").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["attempts", "last_error", "reason", "state", "updated_at"]);
        assert_eq!(value["state"], "retrying");
        assert_eq!(value["attempts"], 2);
        assert_eq!(value["last_error"], "boom");
        assert_eq!(ResumeSnapshot::default().state, ResumeState::Idle);
    }

    #[tokio::test]
    async fn project_mismatch_skips_auto_resume() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path());
        paths.ensure_dirs().unwrap();
        let mismatched = sample_toml().replace("project_code = \"SCB\"", "project_code = \"OTHER\"");
        std::fs::write(&paths.config, mismatched).unwrap();
        config::store_state(&paths.state, Intent::Active).unwrap();
        let relay = Relay::new(RelayInit {
            paths,
            backend_project_code: "SCB".into(),
            project_roots: Arc::new(Vec::new),
            clock: Arc::new(SystemClock),
        });
        let finished = tokio::time::timeout(Duration::from_millis(200), relay.run_resume_once_for_test()).await;
        assert!(finished.is_ok(), "project_mismatch 应当直接 Skip 返回，不应进入重试循环");
        let snap = relay.resume_snapshot();
        assert_eq!(snap.state, ResumeState::Skipped);
        assert!(snap.reason.as_deref().unwrap_or("").contains("project_mismatch"), "{snap:?}");
    }
}
