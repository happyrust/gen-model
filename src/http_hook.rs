use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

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
