//! 启动自恢复（规范 8.1.14）。
//!
//! 进程起来后由 [`spawn`] 起一个任务：读 `paths.config`（`relay.toml`）和 `paths.state`
//! （`state.json`）。`state::resume_decision` 不该拉就记 `skipped` 并返回。该拉就
//! `relay::start`，成功记 `done`（不写 `state.json`，意图已经是 active）。失败记 `retrying`
//! 与 `last_error`，隔 [`RETRY_INTERVAL`] 再读一遍。`intent = active` 但 toml 读不了或解析不了
//! 同样按失败重试；toml 不行且意图不是 active 则 `skipped`，不重试。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;

use super::config::RelayConfig;
use super::paths::RelayPaths;
use super::state::{self, Intent};

/// 失败后的重试间隔。
pub const RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeState {
    /// 进程刚起、还没判定。
    Idle,
    /// 意图不是 active，或配置读不了且意图也不是 active。本次启动不恢复。
    Skipped,
    /// `relay::start` 失败，或意图是 active 但 toml 解析不了。等待重试。
    Retrying,
    /// 已由本任务拉起中继。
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
        Self {
            state: ResumeState::Idle,
            attempts: 0,
            reason: None,
            last_error: None,
            updated_at: None,
        }
    }
}

static STATE: Mutex<Option<ResumeSnapshot>> = Mutex::new(None);
static RUN_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn set(snapshot: ResumeSnapshot) {
    *STATE.lock().unwrap_or_else(|p| p.into_inner()) = Some(snapshot);
}

pub fn snapshot() -> ResumeSnapshot {
    STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_default()
}

/// 工程根由控制面在每次尝试时现算（激活前后目录可能变）。
pub struct ResumeHooks {
    pub paths: RelayPaths,
    pub backend_project_code: String,
    pub project_roots: Arc<dyn Fn() -> Vec<(String, std::path::PathBuf)> + Send + Sync>,
}

enum Plan {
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
    super::config::parse_toml(&text).map_err(|errors| {
        let detail = errors
            .iter()
            .map(|error| format!("{}: {}", error.field, error.reason))
            .collect::<Vec<_>>()
            .join("; ");
        format!("config_invalid: {detail}")
    })
}

/// toml 解析失败且意图不是 active → 跳过；意图是 active 但 toml 不行 → 重试；
/// 其余交给 [`state::resume_decision`] 与 `project_matches`。
fn plan(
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
    if let Err(reason) = state::resume_decision(intent, already_active) {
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

/// 起恢复任务。没在跑也只是自己判定，不写 `state.json`。
pub fn spawn(hooks: ResumeHooks) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(hooks))
}

async fn run(hooks: ResumeHooks) {
    let _guard = RUN_LOCK.get_or_init(|| AsyncMutex::new(())).lock().await;
    let mut attempts = 0u32;
    loop {
        let step_result = {
            let _lifecycle = crate::relay::lock_lifecycle().await;
            let intent = state::load(&hooks.paths.state).map(|file| file.intent);
            let parsed = read_config(&hooks.paths);
            match plan(
                parsed,
                intent,
                crate::relay::is_active().await,
                &hooks.backend_project_code,
            ) {
                Plan::Skip(reason) => {
                    if attempts == 0 {
                        log::info!("[relay-resume] 本次启动不自动恢复中继: {reason}");
                    } else {
                        log::info!("[relay-resume] 停止重试: {reason}");
                    }
                    set(ResumeSnapshot {
                        state: ResumeState::Skipped,
                        attempts,
                        reason: Some(reason),
                        last_error: snapshot().last_error,
                        updated_at: Some(Utc::now()),
                    });
                    return;
                }
                Plan::Retry(error) => {
                    attempts += 1;
                    Err(error)
                }
                Plan::Start(config) => {
                    attempts += 1;
                    match super::start(super::StartRequest {
                        config: Arc::new(config),
                        paths: hooks.paths.clone(),
                        project_roots: (hooks.project_roots)(),
                    })
                    .await
                    {
                        Ok(_) => Ok(()),
                        Err(error) => Err(format!("{error:#}")),
                    }
                }
            }
        };

        match step_result {
            Ok(()) => {
                log::info!("[relay-resume] 进程重启后已按 relay.toml 自动拉起中继（第 {attempts} 次尝试）");
                set(ResumeSnapshot {
                    state: ResumeState::Done,
                    attempts,
                    reason: None,
                    last_error: None,
                    updated_at: Some(Utc::now()),
                });
                return;
            }
            Err(error) => {
                let summary = super::text::truncate_summary(&error);
                log::warn!(
                    "[relay-resume] 自动拉起中继失败（第 {attempts} 次），{}s 后重试: {summary}",
                    RETRY_INTERVAL.as_secs()
                );
                set(ResumeSnapshot {
                    state: ResumeState::Retrying,
                    attempts,
                    reason: None,
                    last_error: Some(summary),
                    updated_at: Some(Utc::now()),
                });
                tokio::time::sleep(RETRY_INTERVAL).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::state::Intent;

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
        assert!(matches!(
            plan(Err("config_missing".into()), Some(Intent::Active), true, "SCB"),
            Plan::Retry(_)
        ));
    }

    #[test]
    fn resume_decision_gates_a_parsed_config() {
        let config = RelayConfig::for_test("scb-main", "site-a");
        assert!(matches!(
            plan(Ok(config.clone()), Some(Intent::Stopped), false, "SCB"),
            Plan::Skip(reason) if reason == "intent_stopped"
        ));
        assert!(matches!(
            plan(Ok(config.clone()), None, false, "SCB"),
            Plan::Skip(reason) if reason == "intent_never"
        ));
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
        let paths = crate::relay::paths::RelayPaths::under(dir.path());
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
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("对象")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["attempts", "last_error", "reason", "state", "updated_at"]
        );
        assert_eq!(value["state"], "retrying");
        assert_eq!(value["attempts"], 2);
        assert_eq!(value["last_error"], "boom");
        assert_eq!(ResumeSnapshot::default().state, ResumeState::Idle);
    }

    #[tokio::test]
    async fn project_mismatch_skips_auto_resume() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::relay::paths::RelayPaths::under(dir.path());
        paths.ensure_dirs().unwrap();
        let mismatched = sample_toml().replace("project_code = \"SCB\"", "project_code = \"OTHER\"");
        std::fs::write(&paths.config, mismatched).unwrap();
        crate::relay::state::store(&paths.state, Intent::Active).unwrap();
        let hooks = ResumeHooks {
            paths: paths.clone(),
            backend_project_code: "SCB".into(),
            project_roots: Arc::new(Vec::new),
        };
        let finished = tokio::time::timeout(Duration::from_millis(200), run(hooks)).await;
        assert!(finished.is_ok(), "project_mismatch 应当直接 Skip 返回，不应进入重试循环");
        let snap = snapshot();
        assert_eq!(snap.state, ResumeState::Skipped);
        assert!(
            snap.reason.as_deref().unwrap_or("").contains("project_mismatch"),
            "{snap:?}"
        );
    }
}
