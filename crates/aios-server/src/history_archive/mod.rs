//! Optional local archive of E3D history, independent of the live model store.
mod batch;
mod capture;
mod demand;
mod engine;
mod identity;
mod integrity;
mod maintenance;
pub(crate) use integrity::HistoricalMeshes;
pub use maintenance::{backup_archive, restore_archive, verify_archive, verify_source};
mod scheduler;
mod stage;
mod store;

use crate::{AppState, ServiceIdentity};
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use store::{Generation, Store};

struct Archive {
    root: PathBuf,
    identity: ServiceIdentity,
    offline: bool,
    schema_version: u32,
    interval: usize,
    store: Mutex<Store>,
    host: Option<AppState>,
    work: scheduler::Work,
    demand: demand::Cache,
    preview: Option<demand::Preview>,
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}
fn checkpoint_interval() -> Result<usize> {
    let interval = std::env::var("AIOS_HISTORY_CHECKPOINT_INTERVAL")
        .ok()
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(50);
    ensure!(
        (1..=1000).contains(&interval),
        "归档检查点间隔必须在 1 到 1000 之间"
    );
    Ok(interval)
}

impl Archive {
    fn open(root: &Path, host: Option<AppState>) -> Result<Arc<Self>> {
        Self::open_mode(root, host, None)
    }
    fn open_mode(
        root: &Path,
        host: Option<AppState>,
        preview: Option<demand::Preview>,
    ) -> Result<Arc<Self>> {
        let interval = checkpoint_interval()?;
        let mut store = Store::open(
            root,
            &store::runtime()?,
            host.as_ref()
                .map(|s| &s.identity)
                .or_else(|| preview.as_ref().map(|s| &s.state.identity)),
        )?;
        if host.is_some() {
            store.recover_queue()?;
        }
        Ok(Self::from_store(store, host, preview, interval))
    }
    fn from_store(
        store: Store,
        host: Option<AppState>,
        preview: Option<demand::Preview>,
        interval: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            root: store.root.clone(),
            schema_version: store.schema_version,
            identity: store.identity.clone(),
            offline: host.is_none() && preview.is_none(),
            demand: Default::default(),
            preview,
            interval,
            store: Mutex::new(store),
            host,
            work: Default::default(),
        })
    }
    async fn with_store<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let service = self.clone();
        blocking(move || {
            let mut guard = service
                .store
                .lock()
                .map_err(|_| anyhow::anyhow!("归档存储不可用"))?;
            f(&mut guard)
        })
        .await
    }
    async fn generations(self: &Arc<Self>) -> Result<Vec<Generation>> {
        let gate = self.work.maintenance.read().await;
        if let Some(view) = gate.as_ref() {
            return Ok(view.generations.clone());
        }
        self.with_store(Store::generations).await
    }
}
mod routes;
pub(crate) use routes::install;
pub use routes::{serve, serve_on_demand};
impl Archive {
    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, Store>> {
        self.store
            .lock()
            .map_err(|_| anyhow::anyhow!("历史存储不可用"))
    }
    fn frame(
        &self,
        id: &str,
        n: u32,
        route: &str,
        params: &std::collections::BTreeMap<String, String>,
    ) -> Result<Arc<serde_json::Value>> {
        let mut db = self.lock_store()?;
        if matches!(route, "element/attributes-at" | "element/attribute-diff") {
            let key = params
                .get("refno")
                .ok_or_else(|| anyhow::anyhow!("缺少构件号"))?
                .replace('/', "_");
            return Ok(Arc::new(stage::load_element(&mut db.db, id, n, &key)?));
        }
        if route == "node/diff-summary" {
            return Ok(Arc::new(stage::load_parts(&mut db.db, id, n, true, None)?));
        }
        if let Some(entry) = db.hot.iter().find(|x| x.0 == id && x.1 == n) {
            return Ok(entry.2.clone());
        }
        let f = Arc::new(stage::load_parts(&mut db.db, id, n, false, None)?);
        while db.hot.len() >= 2 {
            db.hot.pop_front();
        }
        db.hot.push_back((id.into(), n, f.clone()));
        Ok(f)
    }
}
/// Build an archive from an explicitly selected, local source. No running
/// SurrealDB is required. A bounded prefix is useful for restoring a baseline.
pub async fn export(root: PathBuf, dbnum: u32, through: Option<u32>, rebuild: bool) -> Result<()> {
    use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
    use aios_database::history::archive_capture;
    use anyhow::Context as _;
    ensure!(dbnum > 0, "库号必须为正数");
    let cfg = aios_core::get_db_option();
    let id = ServiceIdentity::new(&cfg.project_name, &cfg.mdb_name, &cfg.surreal_ns);
    let src = archive_capture::inspect(dbnum)?;
    let stop = match through {
        Some(at) => {
            src.sessions
                .iter()
                .position(|&n| n == at)
                .context("指定保存不在当前链中")?
                + 1
        }
        None => src.sessions.len(),
    };
    let provider = ElementAttributeProvider::new(&id.project, &id.mdb);
    let attributes = provider.get().await?;
    let interval = checkpoint_interval()?;
    let db = Store::open(&root, &store::runtime()?, Some(&id))?;
    let archive = Archive::from_store(db, None, None, interval);
    let current = if rebuild {
        None
    } else {
        archive
            .generations()
            .await?
            .into_iter()
            .find(|g| g.current && g.dbnum == dbnum)
    };
    archive
        .capture_range(
            dbnum,
            &src,
            stop,
            &attributes,
            current.as_ref(),
            capture::Mode::Export {
                bounded: through.is_some(),
            },
        )
        .await
}
