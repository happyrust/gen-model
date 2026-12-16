use std::path::PathBuf;
use std::sync::OnceLock;

pub const STORE_MODE_ENV: &str = "AIOS_STORE_MODE";
pub const REVIEW_ALLOW_EPHEMERAL_STORE_ENV: &str = "PLANT_REVIEW_ALLOW_EPHEMERAL_STORE";

pub const DEFAULT_REVIEW_DEBUG_PROJECT_ID: &str = "debug-project";
pub const DEFAULT_REVIEW_DEBUG_USER_ID: &str = "designer_001";
pub const DEFAULT_REVIEW_DEBUG_ROLE: &str = "sj";
pub const DEFAULT_REVIEW_ATTACHMENTS_DIR: &str = "review_attachments";

#[derive(Clone, Debug, Default)]
pub struct ReviewAuthConfig {
    pub enabled: Option<bool>,
    pub debug_project_id: Option<String>,
    pub debug_user_id: Option<String>,
    pub debug_role: Option<String>,
}

fn non_blank(value: Option<&String>) -> Option<&str> {
    value
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

impl ReviewAuthConfig {
    pub fn enabled(&self) -> bool { self.enabled.unwrap_or(true) }

    pub fn debug_project_id(&self) -> &str {
        non_blank(self.debug_project_id.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_PROJECT_ID)
    }

    pub fn debug_user_id(&self) -> &str {
        non_blank(self.debug_user_id.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_USER_ID)
    }

    pub fn debug_role(&self) -> &str { non_blank(self.debug_role.as_ref()).unwrap_or(DEFAULT_REVIEW_DEBUG_ROLE) }
}

#[derive(Clone, Debug, Default)]
pub struct PlatformAuthConfig {
    pub enabled: Option<bool>,
    pub debug_token: Option<String>,
    pub review_web_base_url: Option<String>,
}

impl PlatformAuthConfig {
    pub fn enabled(&self) -> bool { self.enabled.unwrap_or(true) }

    pub fn debug_token(&self) -> &str {
        self.debug_token.as_deref().unwrap_or_default()
    }

    pub fn review_web_base_url(&self) -> Option<&str> { non_blank(self.review_web_base_url.as_ref()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    Mem,
    RocksDb,
    SurrealKv,
}

impl StoreMode {
    pub const fn rocksdb() -> Self {
        Self::RocksDb
    }

    pub const fn surrealkv() -> Self {
        Self::SurrealKv
    }

    pub const fn mem() -> Self {
        Self::Mem
    }

    pub fn is_durable(self) -> bool { matches!(self, Self::RocksDb | Self::SurrealKv) }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mem => "mem",
            Self::RocksDb => "rocksdb",
            Self::SurrealKv => "surrealkv",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ReviewHostHooks {
    pub review_auth: fn() -> ReviewAuthConfig,
    pub platform_auth: fn() -> PlatformAuthConfig,
    pub review_attachments_dir: fn() -> PathBuf,
    pub store_mode: fn() -> StoreMode,
    pub review_allow_ephemeral_store: fn() -> bool,
}

static HOST_HOOKS: OnceLock<ReviewHostHooks> = OnceLock::new();

pub fn install_host_hooks(hooks: ReviewHostHooks) {
    let _ = HOST_HOOKS.set(hooks);
}

pub fn review_auth() -> ReviewAuthConfig {
    HOST_HOOKS
        .get()
        .map(|h| (h.review_auth)())
        .unwrap_or_default()
}

pub fn platform_auth() -> PlatformAuthConfig {
    HOST_HOOKS
        .get()
        .map(|h| (h.platform_auth)())
        .unwrap_or_default()
}

pub fn review_attachments_dir() -> PathBuf {
    HOST_HOOKS
        .get()
        .map(|h| (h.review_attachments_dir)())
        .unwrap_or_else(|| PathBuf::from("assets").join(DEFAULT_REVIEW_ATTACHMENTS_DIR))
}

pub fn store_mode() -> StoreMode {
    HOST_HOOKS
        .get()
        .map(|h| (h.store_mode)())
        .unwrap_or_else(|| {
            match std::env::var(STORE_MODE_ENV)
                .ok()
                .as_deref()
                .map(str::trim)
                .map(|raw| raw.to_ascii_lowercase().replace('_', "-"))
                .as_deref()
            {
                Some("mem" | "embedded-mem" | "kv-mem" | "spawned-mem" | "memory") => {
                    StoreMode::mem()
                }
                Some("rocksdb" | "external" | "spawned-rocksdb") => StoreMode::rocksdb(),
                _ => StoreMode::surrealkv(),
            }
        })
}

pub fn review_allow_ephemeral_store() -> bool {
    HOST_HOOKS
        .get()
        .map(|h| (h.review_allow_ephemeral_store)())
        .unwrap_or_else(|| {
            std::env::var(REVIEW_ALLOW_EPHEMERAL_STORE_ENV)
                .ok()
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
                .unwrap_or(false)
        })
}

pub fn is_retryable_surreal_write_error(error: &str) -> bool {
    error.contains("read or write conflict") || error.contains("transaction can be retried")
}

fn conflict_retry_backoff(attempt: usize) -> std::time::Duration {
    const BASE_MS: u64 = 25;
    const MAX_SHIFT: usize = 6;
    let backoff_ms = BASE_MS << attempt.min(MAX_SHIFT);
    let jitter_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or_default()
        % backoff_ms;
    std::time::Duration::from_millis(backoff_ms + jitter_ms)
}

pub async fn retry_surreal_write_operation<T, E, F, Fut>(
    context: &str,
    mut operation: F,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 1..=MAX_ATTEMPTS {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let message = error.to_string();
                if attempt == MAX_ATTEMPTS || !is_retryable_surreal_write_error(&message) {
                    return Err(anyhow::anyhow!("{context}: {message}"));
                }
                tokio::time::sleep(conflict_retry_backoff(attempt)).await;
            }
        }
    }
    unreachable!("bounded retry loop always returns")
}

pub type ReviewAuthSection = ReviewAuthConfig;
pub type PlatformAuthSection = PlatformAuthConfig;
