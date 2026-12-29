use super::{
    Archive, blocking,
    engine::literal,
    store::{Generation, Store, stage_meshes, unique},
};
use aios_database::history::archive_capture::{self, Source};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Action {
    Initialize,
    Backfill,
    Rebuild,
    Verify,
    Compact,
    Backup,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Start {
    pub dbnum: u32,
    pub action: Action,
    #[serde(default)]
    pub generation: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Job {
    pub id: String,
    #[serde(flatten)]
    pub request: Start,
    pub state: String,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
}
impl Job {
    fn active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "paused" | "queued")
    }
}

#[derive(Default)]
pub(super) struct Work {
    jobs: Mutex<Vec<Job>>,
    serial: tokio::sync::Mutex<()>,
    enabled: Mutex<BTreeSet<u32>>,
    observed: Mutex<BTreeMap<u32, Observation>>,
}
#[derive(Clone, Default)]
struct Observation {
    head: u32,
    applied: u32,
    gaps: usize,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Archive {
    fn update(&self, id: &str, f: impl FnOnce(&mut Job)) -> Result<Job> {
        let mut jobs = lock(&self.work.jobs);
        let j = jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("归档任务不存在")?;
        f(j);
        Ok(j.clone())
    }
    pub fn job(&self, id: &str) -> Result<Job> {
        self.update(id, |_| {})
    }
    pub fn control(&self, id: &str, cmd: &str) -> Result<Job> {
        let mut jobs = lock(&self.work.jobs);
        let job = jobs
            .iter_mut()
            .find(|j| j.id == id)
            .context("归档任务不存在")?;
        let next = match (cmd, job.state.as_str()) {
            ("pause", "running" | "queued") => "paused",
            ("resume", "paused") => "queued",
            ("cancel", "running" | "queued" | "paused") => "cancelled",
            _ => bail!("当前任务状态不支持此操作"),
        };
        if matches!(
            job.request.action,
            Action::Verify | Action::Backup | Action::Compact
        ) && job.state == "running"
        {
            bail!("维护操作执行期间不可中断")
        }
        job.state = next.into();
        Ok(job.clone())
    }

    pub fn submit(self: &Arc<Self>, req: Start) -> Result<Job> {
        ensure!(!self.offline, "只读历史服务不允许写入");
        ensure!(req.dbnum > 0, "无效库号");
        if let Some(k) = &req.generation {
            ensure!(
                k.len() <= 160
                    && !k.is_empty()
                    && k.bytes()
                        .all(|x| x.is_ascii_alphanumeric() || x == b'_' || x == b'-'),
                "无效归档世代"
            );
        }
        let mut jobs = lock(&self.work.jobs);
        if let Some(existing) = jobs
            .iter()
            .find(|j| j.request.dbnum == req.dbnum && j.active())
        {
            ensure!(
                existing.request.action == req.action
                    && (req.generation.is_none() || existing.request.generation == req.generation),
                "该库已有进行中的归档任务"
            );
            return Ok(existing.clone());
        }
        if jobs.len() >= 200 {
            let idx = jobs
                .iter()
                .position(|j| !j.active())
                .context("归档任务队列已满")?;
            jobs.remove(idx);
        }
        let job = Job {
            id: unique(),
            request: req,
            state: "queued".into(),
            total: 0,
            done: 0,
            error: None,
        };
        jobs.push(job.clone());
        drop(jobs);
        let service = self.clone();
        let j = job.clone();
        tokio::spawn(async move {
            let child = service.clone();
            let id = j.id.clone();
            let result = tokio::spawn(async move { child.perform(&j).await })
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r);
            if let Err(e) = &result {
                log::warn!("归档任务 {id} 结束: {e:#}");
            }
            let _ = service.update(&id, |job| {
                if job.state != "cancelled" {
                    job.state = if result.is_ok() {
                        "succeeded"
                    } else {
                        "failed"
                    }
                    .into();
                    job.error = result
                        .err()
                        .map(|e| e.to_string().chars().take(240).collect());
                }
            });
        });
        Ok(job)
    }

    async fn check_control(&self, id: &str) -> Result<()> {
        loop {
            let j = self.update(id, |j| {
                if j.state == "queued" {
                    j.state = "running".into()
                }
            })?;
            match j.state.as_str() {
                "paused" => tokio::time::sleep(Duration::from_millis(150)).await,
                "cancelled" => bail!("已取消"),
                _ => return Ok(()),
            }
        }
    }
    async fn perform(self: &Arc<Self>, job: &Job) -> Result<()> {
        let dbnum = job.request.dbnum;
        let id = &job.id;
        self.check_control(id).await?;
        let mut guard = self.work.serial.lock().await;
        self.check_control(id).await?;
        let action = job.request.action.clone();
        let all = self.generations().await?;
        let selected = all.iter().find(|g| {
            g.dbnum == dbnum
                && job
                    .request
                    .generation
                    .as_ref()
                    .map_or(g.current, |k| *k == g.generation)
        });
        if job.request.generation.is_some() {
            ensure!(selected.is_some(), "指定世代不存在");
        }
        if matches!(action, Action::Verify | Action::Backup | Action::Compact) {
            let g = selected.context("没有可维护的已发布世代")?.clone();
            self.update(id, |j| j.total = g.sessions)?;
            self.with_store(move |db| {
                let checked = db.verify(&g.generation)?;
                ensure!(checked == g.sessions, "世代覆盖范围变化");
                match action {
                    Action::Compact => db.compact()?,
                    Action::Backup => {
                        db.backup(&g.generation)?;
                    }
                    _ => {}
                }
                Ok(())
            })
            .await?;
            self.update(id, |j| j.done = j.total)?;
            return Ok(());
        }
        ensure!(
            selected.is_none_or(|g| g.current),
            "旧世代只读，不能覆盖或补写"
        );
        let source = blocking(move || archive_capture::inspect(dbnum)).await?;
        let host = self.host.as_ref().context("没有可用的在线工程")?;
        let registered = aios_database::store_ops::dbnum_state::list_registered().await?;
        let row = registered
            .into_iter()
            .find(|r| {
                r.dbnum == dbnum
                    && matches!(r.db_type.to_ascii_uppercase().as_str(), "DESI" | "ISOD")
            })
            .context("仅允许已登记的设计库")?;
        let applied = u32::try_from(row.applied_sesno).context("本库还未应用数据")?;
        let stop = source
            .sessions
            .iter()
            .position(|&s| s == applied)
            .context("已应用会话不在源链上，等实时服务完成对账")?
            + 1;
        self.update(id, |j| j.total = stop)?;
        let atts = host.element_attributes.get().await?;
        let mut generation = format!("db{dbnum}-{}", unique());
        let mut skip = 0;
        let mut prior = None;
        if action != Action::Rebuild
            && let Some(old) = selected
        {
            let k = old.generation.clone();
            let chain = self.with_store(move |db| db.chain(&k)).await?;
            let prior_key = old.generation.clone();
            let history = self.with_store(move |db| db.proofs(&prior_key)).await?;
            let prefix = chain.clone();
            if can_append(old, &chain, &source, stop)
                && blocking(move || archive_capture::prefix_matches(dbnum, &prefix, &history))
                    .await?
            {
                let mut same = true;
                if old.source_revision != source.revision {
                    let stored_key = old.generation.clone();
                    let end = old.last_sesno;
                    let stored = self.with_store(move |db| db.load(&stored_key, end)).await?;
                    let now = archive_capture::capture(dbnum, end, &atts).await?;
                    same = equivalent_tail(&stored, &now);
                    prior = Some(stored);
                }
                if same && stop == chain.len() && old.source_revision != source.revision {
                    let id = literal(&old.generation);
                    let rev = literal(&source.revision);
                    self.with_store(move |db|db.db.exec(&format!("UPDATE hist.source_generations SET source_revision={rev} WHERE generation={id} AND current"))).await?;
                }
                if same {
                    generation = old.generation.clone();
                    skip = chain.len();
                }
            }
        }
        if skip == 0 {
            prior = None;
        }
        let key = generation.clone();
        self.update(id, |j| {
            j.done = skip;
            j.request.generation = Some(key);
        })?;
        if skip > 0 && prior.is_none() && skip < stop {
            let k = generation.clone();
            let last = source.sessions[skip - 1];
            prior = Some(self.with_store(move |db| db.load(&k, last)).await?);
        }
        if action == Action::Initialize || action == Action::Rebuild {
            self.with_store(move |db| db.enable(dbnum)).await?;
            lock(&self.work.enabled).insert(dbnum);
        }
        let archive_root = self.root.clone();
        let mesh_dir = source.mesh_dir.clone();
        for (i, &n) in source.sessions[..stop].iter().enumerate().skip(skip) {
            if self.job(id)?.state == "paused" {
                drop(guard);
                self.check_control(id).await?;
                guard = self.work.serial.lock().await;
            }
            self.check_control(id).await?;
            super::store::check_capacity(&archive_root)?;
            let frame = archive_capture::capture_after(dbnum, n, &atts, prior.as_ref())
                .await
                .with_context(|| format!("库 {dbnum} 保存 {n} 采集失败"))?;
            ensure!(
                frame["revision"] == source.revision,
                "采集时源库变化，等待下一次重试"
            );
            let root = archive_root.clone();
            let dir = mesh_dir.clone();
            let (frame, mesh) = blocking(move || {
                let mesh = stage_meshes(&root, &dir, &frame)?;
                Ok((frame, mesh))
            })
            .await?;
            self.check_control(id).await?;
            let key = generation.clone();
            let origin = source.generation.clone();
            let interval = self.interval;
            prior = Some(
                self.with_store(move |db| {
                    db.put(&key, &origin, &frame, prior.as_ref(), &mesh, interval)?;
                    Ok(frame)
                })
                .await?,
            );
            self.update(id, |j| j.done = i + 1)?;
        }
        lock(&self.work.observed).insert(
            dbnum,
            Observation {
                head: *source.sessions.last().unwrap(),
                applied,
                gaps: source.sessions.len() - stop,
            },
        );
        Ok(())
    }

    async fn scan(self: &Arc<Self>) -> Result<()> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        let dbs = aios_database::store_ops::dbnum_state::list_registered().await?;
        let gs = self.generations().await?;
        for row in dbs {
            if !matches!(row.db_type.to_ascii_uppercase().as_str(), "DESI" | "ISOD") {
                continue;
            }
            let dbnum = row.dbnum;
            let g = gs.iter().find(|g| g.dbnum == dbnum && g.current);
            let applied = row.applied_sesno.max(0) as u32;
            let head = row.file_latest_sesno.max(0) as u32;
            let mut gaps = 0;
            let enabled = lock(&self.work.enabled).contains(&dbnum);
            let cancelled = lock(&self.work.jobs)
                .iter()
                .rev()
                .find(|j| {
                    j.request.dbnum == dbnum
                        && matches!(
                            j.request.action,
                            Action::Initialize | Action::Backfill | Action::Rebuild
                        )
                })
                .is_some_and(|j| j.state == "cancelled");
            if enabled && !cancelled && applied > 0 && !host.increment.is_paused() {
                let k = blocking(move || archive_capture::inspect(dbnum)).await;
                match k {
                    Ok(s) => {
                        gaps = s.sessions.len().saturating_sub(g.map_or(0, |g| g.sessions));
                        if g.is_none_or(|g| {
                            g.last_sesno != applied
                                || g.source_key != s.generation
                                || g.source_revision != s.revision
                        }) && !lock(&self.work.jobs)
                            .iter()
                            .any(|j| j.request.dbnum == dbnum && j.active())
                        {
                            let _ = self.submit(Start {
                                dbnum,
                                action: Action::Backfill,
                                generation: None,
                            });
                        }
                    }
                    Err(e) => log::warn!("归档源库 {dbnum} 暂不可用：{e}"),
                }
            }
            lock(&self.work.observed).insert(
                dbnum,
                Observation {
                    head,
                    applied,
                    gaps,
                },
            );
        }
        Ok(())
    }

    pub fn start_worker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                {
                    let Some(service) = weak.upgrade() else { break };
                    if let Err(e) = service.scan().await {
                        log::warn!("历史归档对账失败：{e}")
                    }
                }
                tokio::select! {
                    _=tokio::time::sleep(Duration::from_secs(60))=>{},
                    _=aios_database::history::archive_capture::archive_wakeup().notified()=>{}
                }
            }
        });
    }
    pub async fn status(self: &Arc<Self>) -> Result<Value> {
        let gs = self.generations().await?;
        let mut observed = lock(&self.work.observed).clone();
        if self.host.is_some() {
            for row in aios_database::store_ops::dbnum_state::list_registered().await? {
                if !matches!(row.db_type.to_ascii_uppercase().as_str(), "DESI" | "ISOD") {
                    continue;
                }
                let o = observed.entry(row.dbnum).or_default();
                o.head = row.file_latest_sesno.max(0) as u32;
                o.applied = row.applied_sesno.max(0) as u32;
            }
        }
        for g in gs.iter().filter(|g| g.current) {
            observed.entry(g.dbnum).or_insert(Observation {
                head: g.last_sesno,
                applied: g.last_sesno,
                gaps: 0,
            });
        }
        let bytes=self.with_store(|db|{
            let mut by_db=BTreeMap::new();
            for line in db.db.rows("SELECT concat(g.dbnum,':',sum(b.logical_bytes)) FROM hist.archive_batches b JOIN hist.source_generations g USING(generation) GROUP BY g.dbnum")?{
                let (a,b)=line.split_once(':').context("归档容量格式")?;
                by_db.insert(a.parse::<u32>()?,b.parse::<u64>()?);
            }
            Ok(by_db)
        }).await?;
        let enabled = lock(&self.work.enabled);
        let jobs = lock(&self.work.jobs);
        let rows=observed.into_iter().map(|(k,v)|{
            let g=gs.iter().find(|g|g.current&&g.dbnum==k);
            let j=jobs.iter().rev().find(|j|j.request.dbnum==k);
            json!({"dbnum":k,"generation":g.map_or("",|x|x.generation.as_str()),
                "latest_sesno":v.head,"applied_sesno":v.applied,
                "archived_sesno":g.map_or(0,|x|x.last_sesno),"gaps":v.gaps,"bytes":bytes.get(&k).copied().unwrap_or(0),
                "enabled":enabled.contains(&k),"state":j.map_or("idle",|j|&j.state),"error":j.and_then(|j|j.error.clone())})
        }).collect::<Vec<_>>();
        Ok(
            json!({"enabled":true,"offline":self.offline,"dbnums":rows,"jobs":jobs.iter().rev().collect::<Vec<_>>() }),
        )
    }
}

pub(super) fn can_append(g: &Generation, chain: &[u32], src: &Source, stop: usize) -> bool {
    !chain.is_empty()
        && chain.len() == g.sessions
        && chain.len() <= stop
        && src.generation == g.source_key
        && src.sessions.starts_with(chain)
}
pub(super) fn equivalent_tail(a: &Value, b: &Value) -> bool {
    [
        "dbnum",
        "sesno",
        "previous",
        "session_time",
        "comment",
        "user",
        "nodes",
        "attributes",
        "changes",
        "meshes",
    ]
    .iter()
    .all(|k| a[*k] == b[*k])
        && a["units"]
            .as_array()
            .zip(b["units"].as_array())
            .is_some_and(|(x, y)| {
                x.len() == y.len()
                    && x.iter().zip(y).all(|(l, r)| {
                        l["unit_refno"] == r["unit_refno"]
                            && l["geometry"]["geometryKey"] == r["geometry"]["geometryKey"]
                    })
            })
}
impl Store {
    pub fn enable(&mut self, n: u32) -> Result<()> {
        self.db.exec(&format!("INSERT INTO hist.archive_enabled SELECT {n} WHERE NOT EXISTS (SELECT 1 FROM hist.archive_enabled WHERE dbnum={n})"))
    }
    pub fn subscriptions(&mut self) -> Result<BTreeSet<u32>> {
        self.db
            .rows("SELECT dbnum FROM hist.archive_enabled")?
            .into_iter()
            .map(|n| Ok(n.parse()?))
            .collect()
    }
    pub(super) fn compact(&mut self) -> Result<()> {
        self.db.exec("CALL ducklake_merge_adjacent_files('hist');")
    }
    pub(super) fn backup(&mut self, id: &str) -> Result<()> {
        super::store::check_capacity(&self.root)?;
        let backup = self.root.join("backups").join(unique());
        std::fs::create_dir_all(backup.parent().context("缺少备份上级目录")?)?;
        self.copy_verified(&backup, Some(id))?;
        Ok(())
    }

    pub(super) fn copy_tables(&mut self, backup: &std::path::Path) -> Result<()> {
        // Copy a stable committed view and mesh content; never copy a live catalog's WAL.

        let uri = literal(&format!(
            "ducklake:{}",
            super::engine::native_path(&backup.join("history.ducklake"))?
        ));
        self.db.exec(&format!("ATTACH {uri} AS saved"))?;
        // A single CTAS over every historical payload can exceed the
        // 768 MB database budget. Publish only the completion marker, not a
        // partly copied catalog. The caller holds the exclusive store lock.
        let copied = (|| -> Result<()> {
            let db = &mut self.db;
            let generations = db.rows("SELECT generation FROM hist.source_generations")?;
            for name in [
                "archive_identity",
                "source_generations",
                "archive_enabled",
                "sessions",
                "source_dependencies",
                "archive_batches",
            ] {
                db.exec(&format!(
                    "CREATE TABLE saved.{name} AS SELECT * FROM hist.{name}"
                ))
                .with_context(|| format!("备份目录表 {name}"))?;
            }
            // Filter before materializing the JSON columns. Keep checkpoints,
            // deltas, ordinals and tombstones exactly as committed.
            for name in [
                "attribute_changes",
                "hierarchy_changes",
                "model_instances",
                "model_checkpoints",
                "mesh_assets",
                "element_changes",
            ] {
                db.exec(&format!(
                    "CREATE TABLE saved.{name} AS SELECT * FROM hist.{name} LIMIT 0"
                ))?;
                for generation in &generations {
                    let g = literal(generation);
                    let sessions = db.rows(&format!(
                        "SELECT sesno FROM hist.sessions WHERE generation={g} ORDER BY chain_pos"
                    ))?.into_iter().map(|v| v.parse::<u32>()).collect::<Result<Vec<_>, _>>()?;
                    for span in sessions.chunks(16) {
                        let lo = span[0];
                        let hi = span[span.len() - 1];
                        db.exec(&format!(
                            "INSERT INTO saved.{name} SELECT * FROM hist.{name} WHERE generation={g} AND sesno BETWEEN {lo} AND {hi}"
                        )).with_context(|| format!("备份 {name} 保存 {lo} 到 {hi}"))?;
                    }
                }
            }
            Ok(())
        })();
        self.db.exec("DETACH saved")?;
        copied?;
        let dest = backup.join("meshes");
        std::fs::create_dir_all(&dest)?;
        for k in self
            .db
            .rows("SELECT DISTINCT mesh_id FROM hist.mesh_assets")?
        {
            ensure!(super::store::valid_mesh(&k), "非法资产标识");
            let name = format!("{k}.mesh");
            let target = dest.join(&name);
            std::fs::copy(self.root.join("meshes").join(&name), &target)?;
            std::fs::OpenOptions::new()
                .write(true)
                .open(target)?
                .sync_all()?;
        }

        Ok(())
    }
}
impl Work {
    pub fn new(enabled: BTreeSet<u32>) -> Self {
        Self {
            enabled: Mutex::new(enabled),
            ..Default::default()
        }
    }
}
