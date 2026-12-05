use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use aios_core::options::DbOption;

use crate::data_interface::tidb_manager::AiosDBManager;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait HttpServerHook: Send + Sync + 'static {
    fn handoff_deadline(&self) -> Option<std::time::Instant>;
    fn effective_http_api_addr(&self, configured: Option<&str>, server_release_ip: &str) -> String;
    fn public_http_addr(&self, bind_addr: &str, configured: Option<&str>) -> String;
    fn setup_mode_reason(&self, db_option: &DbOption) -> Option<String>;
    fn run_setup_mode(&self, reason: String) -> BoxFuture<'static, anyhow::Result<()>>;
    fn start_configured(
        &self,
        mgr: Arc<AiosDBManager>,
    ) -> BoxFuture<'static, anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>>>;
}

static HOOK: OnceLock<Arc<dyn HttpServerHook>> = OnceLock::new();

pub fn register_hook(hook: Arc<dyn HttpServerHook>) {
    let _ = HOOK.set(hook);
}

pub fn is_registered() -> bool {
    HOOK.get().is_some()
}

pub fn handoff_deadline() -> Option<std::time::Instant> {
    HOOK.get().and_then(|hook| hook.handoff_deadline())
}

pub fn effective_http_api_addr(configured: Option<&str>, server_release_ip: &str) -> String {
    if let Some(hook) = HOOK.get() {
        return hook.effective_http_api_addr(configured, server_release_ip);
    }
    configured
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .or_else(|| {
            let legacy = server_release_ip.trim();
            (!legacy.is_empty()).then_some(legacy)
        })
        .unwrap_or("0.0.0.0:9099")
        .to_owned()
}

pub fn public_http_addr(bind_addr: &str, configured: Option<&str>) -> String {
    if let Some(hook) = HOOK.get() {
        return hook.public_http_addr(bind_addr, configured);
    }
    configured
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| bind_addr.to_owned())
}

pub fn setup_mode_reason(db_option: &DbOption) -> Option<String> {
    HOOK.get().and_then(|hook| hook.setup_mode_reason(db_option))
}

pub async fn run_setup_mode(reason: String) -> anyhow::Result<()> {
    match HOOK.get() {
        Some(hook) => hook.run_setup_mode(reason).await,
        None => anyhow::bail!("HTTP 服务未注册（aios-server hook 缺失），无法进入设置向导模式"),
    }
}

pub async fn start_configured(
    mgr: Arc<AiosDBManager>,
) -> anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>> {
    match HOOK.get() {
        Some(hook) => hook.start_configured(mgr).await,
        None => Ok(tokio::spawn(async { Ok(()) })),
    }
}
