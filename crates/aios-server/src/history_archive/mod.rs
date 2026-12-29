//! Optional local archive of E3D history, independent of the live model store.
mod batch;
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
impl Archive {
    fn open(root: &Path, host: Option<AppState>) -> Result<Arc<Self>> {
        Self::open_mode(root, host, None)
    }
    fn open_mode(
        root: &Path,
        host: Option<AppState>,
        preview: Option<demand::Preview>,
    ) -> Result<Arc<Self>> {
        let interval = std::env::var("AIOS_HISTORY_CHECKPOINT_INTERVAL")
            .ok()
            .map(|v| v.parse::<usize>())
            .transpose()?
            .unwrap_or(50);
        ensure!(
            (1..=1000).contains(&interval),
            "归档检查点间隔必须在 1 到 1000 之间"
        );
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
        Ok(Arc::new(Self {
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
        }))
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
    let mut db = Store::open(&root, &store::runtime()?, Some(&id))?;
    let mut generation = format!("db{dbnum}-{}", store::unique());
    let mut prev = None;
    let mut offset = 0;
    let interval = std::env::var("AIOS_HISTORY_CHECKPOINT_INTERVAL")
        .ok()
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(50);
    ensure!(
        (1..=1000).contains(&interval),
        "检查点间隔应在 1 到 1000 内"
    );
    if !rebuild
        && let Some(g) = db
            .generations()?
            .into_iter()
            .find(|x| x.dbnum == dbnum && x.current)
    {
        let chain = db.chain(&g.generation)?;
        if through.is_some() && stop < chain.len() && src.sessions.starts_with(&chain) {
            anyhow::bail!("指定终点早于已归档版本，请使用原有归档查询历史");
        }
        if scheduler::can_append(&g, &chain, &src, stop)
            && archive_capture::prefix_matches(dbnum, &chain, &db.proofs(&g.generation)?)?
        {
            let prior = db.load(&g.generation, g.last_sesno)?;
            if g.source_revision == src.revision
                || scheduler::equivalent_tail(
                    &prior,
                    &archive_capture::capture(dbnum, g.last_sesno, &attributes).await?,
                )
            {
                offset = chain.len();
                prev = Some(prior);
                generation = g.generation;
            }
        }
    }
    println!(
        "库 {dbnum}，归档 {generation}，源链 {}，目标 {stop}，已完成 {offset}",
        src.sessions.len()
    );
    for (i, &n) in src.sessions[..stop].iter().enumerate().skip(offset) {
        store::check_capacity(&db.root)?;
        let started = std::time::Instant::now();
        let frame = archive_capture::capture_after(dbnum, n, &attributes, prev.as_ref())
            .await
            .with_context(|| format!("采集保存 {n}"))?;
        ensure!(frame["revision"] == src.revision, "来源修订变化，停止发布");
        let meshes = store::stage_meshes(&db.root, &src.mesh_dir, &frame)?;
        let captured = started.elapsed().as_millis();
        db.put(
            &generation,
            &src.generation,
            &frame,
            prev.as_ref(),
            &meshes,
            interval,
        )?;
        let count = |k: &str| frame[k].as_array().map_or(0, Vec::len);
        println!(
            "published {}/{} sesno={n} nodes={} units={} meshes={} changes={} capture_ms={} total_ms={}",
            i + 1,
            stop,
            count("nodes"),
            count("units"),
            meshes.len(),
            count("changes"),
            captured,
            started.elapsed().as_millis()
        );
        prev = Some(frame);
    }
    Ok(())
}
