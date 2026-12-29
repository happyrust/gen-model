use super::{
    Archive, blocking,
    engine::literal,
    store::{Generation, Store, stage_meshes, unique},
};
use aios_database::history::archive_capture::{self, Source};
use aios_database::store_ops::dbnum_state::{self, DbnumState};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Queued,
    Running,
    Paused,
    Cancelled,
    Failed,
    Succeeded,
}

impl Action {
    fn capture(&self) -> bool {
        matches!(self, Self::Initialize | Self::Backfill | Self::Rebuild)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Job {
    pub id: String,
    #[serde(flatten)]
    pub request: Start,
    pub state: State,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
    pub target_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_after: Option<i64>,
}
impl Job {
    fn selected<'a>(&self, all: &'a [Generation]) -> Result<Option<&'a Generation>> {
        // A rebuild makes the originally requested generation historical on its first commit.
        let key = self
            .target_generation
            .as_ref()
            .or(self.request.generation.as_ref());
        let selected = all.iter().find(|g| {
            g.dbnum == self.request.dbnum && key.map_or(g.current, |k| *k == g.generation)
        });
        if self.target_generation.is_none() && key.is_some() {
            ensure!(selected.is_some(), "指定世代不存在");
        }
        if !matches!(self.request.action, Action::Verify | Action::Backup) {
            ensure!(
                selected.is_none_or(|g| g.current),
                "旧世代只读，不能覆盖或补写"
            );
        }
        Ok(selected)
    }
    fn active(&self) -> bool {
        matches!(self.state, State::Running | State::Paused | State::Queued)
    }
}

#[derive(Default)]
pub(super) struct Work {
    ready: Arc<tokio::sync::Notify>,
    // A maintenance operation holds the single writer for its entire duration.
    pub(super) maintenance: tokio::sync::RwLock<Option<Snapshot>>,
    observed: Mutex<BTreeMap<u32, Observation>>,
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) generations: Vec<Generation>,
    enabled: BTreeSet<u32>,
    jobs: Vec<Job>,
    bytes: BTreeMap<u32, u64>,
    demand: Value,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.ready.notify_one();
    }
}

#[derive(Clone, Default)]
struct Observation {
    row: Option<DbnumState>,
    revision: Option<String>,
    head: u32,
    applied: u32,
    pending_apply: Option<usize>,
    stop: Option<usize>,
    origin: Option<String>,
    error: Option<String>,
}
impl Observation {
    fn registered(row: &DbnumState) -> Self {
        Self {
            head: row.file_latest_sesno.max(0) as u32,
            applied: row.applied_sesno.max(0) as u32,
            row: Some(row.clone()),
            ..Default::default()
        }
    }
    fn valid_for(&self, row: &DbnumState) -> bool {
        self.row.as_ref().is_some_and(|last| {
            last.file_path == row.file_path
                && last.db_type == row.db_type
                && last.applied_sesno == row.applied_sesno
                && last.applied_sesno_time == row.applied_sesno_time
                && last.file_latest_sesno == row.file_latest_sesno
                && last.file_size == row.file_size
                && last.initialized == row.initialized
        })
    }
    fn inspected(row: &DbnumState, source: &Source, stop: usize) -> Self {
        Self {
            head: *source.sessions.last().unwrap(),
            stop: Some(stop),
            pending_apply: Some(source.sessions.len() - stop),
            origin: Some(source.generation.clone()),
            revision: Some(source.revision.clone()),
            ..Self::registered(row)
        }
    }
    fn gaps(&self, current: Option<&Generation>) -> Option<usize> {
        let stop = self.stop?;
        let Some(g) = current else { return Some(stop) };
        if self.origin.as_ref() != Some(&g.source_key) {
            return Some(stop);
        }
        if self.revision.as_ref() != Some(&g.source_revision) {
            return None;
        }
        stop.checked_sub(g.sessions)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn applied_stop(chain: &[u32], applied: i32) -> Result<usize> {
    ensure!(applied > 0, "尚无已应用保存");
    Ok(chain
        .binary_search(&(applied as u32))
        .ok()
        .context("已应用保存不在当前源链")?
        + 1)
}

fn design(row: &DbnumState) -> bool {
    row.db_type.eq_ignore_ascii_case("DESI") || row.db_type.eq_ignore_ascii_case("ISOD")
}

fn checked_stop(row: &DbnumState, source: &Source) -> Result<usize> {
    ensure!(
        row.initialized && design(row),
        "仅归档已登记并初始化的设计库"
    );
    let stop = applied_stop(&source.sessions, row.applied_sesno)?;
    ensure!(
        row.applied_sesno <= row.file_latest_sesno
            && source
                .sessions
                .last()
                .is_some_and(|&head| row.file_latest_sesno as u32 <= head),
        "已应用水位与文件记录不一致"
    );
    ensure!(
        source.db_type.eq_ignore_ascii_case(&row.db_type)
            && !row.file_path.is_empty()
            && std::fs::canonicalize(dbnum_state::normalize_stored_file_path(&row.file_path))
                .is_ok_and(|p| p == source.file),
        "登记库与当前源文件身份不一致"
    );
    if let Some(expected) = row.applied_sesno_time.as_deref().filter(|s| !s.is_empty()) {
        let actual = source
            .times
            .get(stop - 1)
            .and_then(Option::as_deref)
            .context("源保存缺少可核对的时间")?;
        ensure!(
            expected == actual
                || chrono::DateTime::parse_from_rfc3339(expected)?
                    == chrono::DateTime::parse_from_rfc3339(actual)?,
            "已应用保存时间与源文件不一致"
        );
    }
    Ok(stop)
}

impl Store {
    pub(super) fn recover_queue(&mut self) -> Result<()> {
        ensure!(
            !self.read_only && self.schema_version == 4,
            "仅 v4 在线归档可恢复调度"
        );
        self.db
            .exec("CREATE TABLE IF NOT EXISTS hist.archive_scheduler (payload VARCHAR)")?;
        let rows = self.db.rows("SELECT payload FROM hist.archive_scheduler")?;
        ensure!(rows.len() <= 1, "归档队列记录重复");
        if let Some(row) = rows.first() {
            let mut jobs: Vec<Job> = serde_json::from_str(row)?;
            ensure!(jobs.len() <= 200, "归档任务队列超限");
            let mut active = BTreeSet::new();
            let mut ids = BTreeSet::new();
            let published = self.generations()?;
            for job in &mut jobs {
                ensure!(
                    job.request.dbnum > 0 && !job.id.is_empty() && ids.insert(job.id.clone()),
                    "归档队列标识无效"
                );
                if !job.active() {
                    continue;
                }
                ensure!(
                    active.insert(job.request.dbnum),
                    "同一库存在多个待处理归档任务"
                );
                if job.state == State::Running {
                    if job.request.action.capture() {
                        job.state = State::Queued
                    } else {
                        job.state = State::Failed;
                        job.error = Some("维护任务因进程退出中断，请核对结果后手动重试".into())
                    }
                }
                if let Some(target) = &job.target_generation {
                    job.done = published
                        .iter()
                        .find(|g| g.generation == *target && g.dbnum == job.request.dbnum)
                        .map_or(0, |g| g.sessions);
                }
            }
            self.save_jobs(jobs, None)?;
        }
        Ok(())
    }

    fn save_jobs(&mut self, jobs: Vec<Job>, subscription: Option<(u32, bool)>) -> Result<()> {
        let payload = literal(&serde_json::to_string(&jobs)?);
        self.db.transaction(|db| {
            if let Some((n, enabled)) = subscription {
                db.exec(&format!("DELETE FROM hist.archive_enabled WHERE dbnum={n}"))?;
                if enabled {
                    db.exec(&format!("INSERT INTO hist.archive_enabled VALUES ({n})"))?;
                }
            }
            db.exec("DELETE FROM hist.archive_scheduler")?;
            db.exec(&format!(
                "INSERT INTO hist.archive_scheduler VALUES ({payload})"
            ))
        })?;
        self.jobs = jobs;
        Ok(())
    }
    fn job(&self, id: &str) -> Result<Job> {
        self.jobs
            .iter()
            .find(|j| j.id == id)
            .cloned()
            .context("归档任务不存在")
    }
    fn change(&mut self, job: Job, subscription: Option<(u32, bool)>) -> Result<Job> {
        let mut jobs = self.jobs.clone();
        let slot = jobs
            .iter_mut()
            .find(|j| j.id == job.id)
            .context("归档任务不存在")?;
        *slot = job.clone();
        self.save_jobs(jobs, subscription)?;
        Ok(job)
    }
    fn enqueue(&mut self, req: Start, automatic: bool) -> Result<Option<Job>> {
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
        if automatic
            && (!self.subscriptions()?.contains(&req.dbnum)
                || self
                    .jobs
                    .iter()
                    .rev()
                    .find(|j| j.request.dbnum == req.dbnum && j.request.action.capture())
                    .and_then(|j| j.retry_after)
                    .is_some_and(|t| t > chrono::Utc::now().timestamp()))
        {
            return Ok(None);
        }
        if let Some(existing) = self
            .jobs
            .iter()
            .find(|j| j.request.dbnum == req.dbnum && j.active())
        {
            if automatic {
                return Ok(None);
            }
            ensure!(
                existing.request.action == req.action
                    && (req.generation.is_none() || existing.request.generation == req.generation),
                "该库已有进行中的归档任务"
            );
            return Ok(Some(existing.clone()));
        }
        let mut jobs = self.jobs.clone();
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
            state: State::Queued,
            total: 0,
            done: 0,
            error: None,
            target_generation: None,
            retry_after: None,
        };
        jobs.push(job.clone());
        self.save_jobs(jobs, None)?;
        Ok(Some(job))
    }
    fn claim(&mut self) -> Result<Option<Job>> {
        let Some(mut job) = self.jobs.iter().find(|j| j.state == State::Queued).cloned() else {
            return Ok(None);
        };
        job.state = State::Running;
        self.change(job, None).map(Some)
    }
    fn control_job(&mut self, id: &str, cmd: &str) -> Result<Job> {
        let mut job = self.job(id)?;
        let capture = job.request.action.capture();
        ensure!(
            job.state != State::Running || capture,
            "维护操作执行期间不可中断"
        );
        job.state = match (cmd, job.state) {
            ("pause", State::Running | State::Queued) => State::Paused,
            ("resume", State::Paused) => State::Queued,
            ("cancel", State::Running | State::Queued | State::Paused) => State::Cancelled,
            _ => bail!("当前任务状态不支持此操作"),
        };
        let disable =
            (capture && job.state == State::Cancelled).then_some((job.request.dbnum, false));
        self.change(job, disable)
    }
    fn running(&self, id: &str) -> Result<Job> {
        let job = self.job(id)?;
        ensure!(job.state == State::Running, "已暂停或取消");
        Ok(job)
    }
    fn begin_capture(&mut self, id: &str, target: &str, done: usize, total: usize) -> Result<()> {
        let mut job = self.running(id)?;
        job.target_generation = Some(target.to_owned());
        job.done = done;
        job.total = total;
        let enable = matches!(job.request.action, Action::Initialize | Action::Rebuild)
            .then_some((job.request.dbnum, true));
        self.change(job, enable)?;
        Ok(())
    }
}

impl Archive {
    pub(super) async fn submit(
        self: &Arc<Self>,
        req: Start,
        automatic: bool,
    ) -> Result<Option<Job>> {
        ensure!(self.host.is_some(), "只读历史服务不允许写入");
        let gate = self.work.maintenance.read().await;
        ensure!(gate.is_none(), "正在维护归档，请稍后再试");
        let action = self.clone();
        self.with_store(move |db| {
            let job = db.enqueue(req, automatic)?;
            if job.is_some() {
                action.work.ready.notify_one();
            }
            Ok(job)
        })
        .await
    }
    pub(super) async fn job(self: &Arc<Self>, id: String) -> Result<Job> {
        let gate = self.work.maintenance.read().await;
        if let Some(view) = gate.as_ref() {
            return view
                .jobs
                .iter()
                .find(|j| j.id == id)
                .cloned()
                .context("归档任务不存在");
        }
        self.with_store(move |db| db.job(&id)).await
    }
    pub(super) async fn control(self: &Arc<Self>, id: String, cmd: String) -> Result<Job> {
        ensure!(self.host.is_some(), "只读历史服务不允许写入");
        let gate = self.work.maintenance.read().await;
        ensure!(gate.is_none(), "正在维护归档，请稍后再试");
        let action = self.clone();
        self.with_store(move |db| {
            let job = db.control_job(&id, &cmd)?;
            if job.state == State::Queued {
                action.work.ready.notify_one();
            }
            Ok(job)
        })
        .await
    }
    async fn perform(self: &Arc<Self>, job: Job) -> Result<()> {
        let dbnum = job.request.dbnum;
        let id = &job.id;
        let action = job.request.action.clone();
        let all = self.generations().await?;
        let selected = job.selected(&all)?;
        if matches!(action, Action::Verify | Action::Backup | Action::Compact) {
            let g = selected.context("没有可维护的已发布世代")?.clone();
            let task = id.clone();
            let total = g.sessions;
            self.with_store(move |db| {
                let mut job = db.running(&task)?;
                job.total = total;
                db.change(job, None)?;
                Ok(())
            })
            .await?;
            {
                let mut gate = self.work.maintenance.write().await;
                *gate = Some(self.snapshot().await?);
            }
            let result = self
                .with_store(move |db| {
                    if action == Action::Backup {
                        // copy_verified validates every generation and the copy.
                        return db.backup(&g.generation);
                    }
                    ensure!(db.verify(&g.generation)? == total, "世代覆盖范围变化");
                    if action == Action::Compact {
                        db.compact()?;
                    }
                    Ok(())
                })
                .await;
            *self.work.maintenance.write().await = None;
            return result;
        }
        let row = dbnum_state::read_committed(dbnum)
            .await?
            .filter(|r| r.dbnum == dbnum && design(r))
            .context("未登记的设计库")?;
        let source = blocking(move || archive_capture::inspect(dbnum)).await?;
        let host = self.host.as_ref().context("没有可用的在线工程")?;
        let stop = checked_stop(&row, &source)?;
        lock(&self.work.observed).insert(dbnum, Observation::inspected(&row, &source, stop));
        let atts = host.element_attributes.get().await?;
        let mut generation = job
            .target_generation
            .clone()
            .unwrap_or_else(|| format!("db{dbnum}-{}", unique()));
        let mut skip = 0;
        let mut prior = None;
        if (action != Action::Rebuild || job.target_generation.is_some())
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
                    ensure!(now["revision"] == source.revision, "核对时源库变化，请重试");
                    same = equivalent_tail(&stored, &now);
                    prior = Some(stored);
                }
                if same && stop == chain.len() && old.source_revision != source.revision {
                    let generation = literal(&old.generation);
                    let rev = literal(&source.revision);
                    let task = id.clone();
                    self.with_store(move |db| {
                        db.running(&task)?;
                        db.db.exec(&format!("UPDATE hist.source_generations SET source_revision={rev} WHERE generation={generation} AND current"))
                    }).await?;
                }
                if same {
                    generation = old.generation.clone();
                    skip = chain.len();
                }
            }
        }
        if skip == 0 {
            ensure!(
                job.target_generation.is_none() || selected.is_none(),
                "归档来源已变化，不能续写旧任务"
            );
            prior = None;
        }
        let key = generation.clone();
        let task = id.clone();
        self.with_store(move |db| db.begin_capture(&task, &key, skip, stop))
            .await?;
        if skip > 0 && prior.is_none() && skip < stop {
            let k = generation.clone();
            let last = source.sessions[skip - 1];
            prior = Some(self.with_store(move |db| db.load(&k, last)).await?);
        }
        let archive_root = self.root.clone();
        let mesh_dir = source.mesh_dir.clone();
        for (i, &n) in source.sessions[..stop].iter().enumerate().skip(skip) {
            if self.job(id.clone()).await?.state != State::Running {
                return Ok(());
            }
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
            let latest = dbnum_state::read_committed(dbnum)
                .await?
                .filter(|r| r.dbnum == dbnum)
                .context("登记库已移除")?;
            ensure!(
                checked_stop(&latest, &source)? >= stop,
                "已应用水位发生回退，停止归档"
            );
            let task = id.clone();
            let key = generation.clone();
            let origin = source.generation.clone();
            let interval = self.interval;
            prior = Some(
                self.with_store(move |db| {
                    db.running(&task)?;
                    db.put(&key, &origin, &frame, prior.as_ref(), &mesh, interval)?;
                    if let Some(job) = db.jobs.iter_mut().find(|j| j.id == task) {
                        job.done = i + 1;
                    }
                    Ok(frame)
                })
                .await?,
            );
        }
        Ok(())
    }

    async fn scan(self: &Arc<Self>) -> Result<()> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        let dbs = dbnum_state::list_registered().await?;
        let (gs, enabled) = self
            .with_store(|db| Ok((db.generations()?, db.subscriptions()?)))
            .await?;
        for row in dbs
            .into_iter()
            .filter(|r| design(r) && enabled.contains(&r.dbnum))
        {
            let dbnum = row.dbnum;
            let mut observed = Observation::registered(&row);
            let ready = blocking(move || {
                let source = archive_capture::inspect(dbnum)
                    .context("无法核对设计库保存链，请检查文件与依赖")?;
                let stop = checked_stop(&row, &source)?;
                Ok(Observation::inspected(&row, &source, stop))
            })
            .await;
            match ready {
                Ok(checked) => {
                    observed = checked;
                    let old = gs.iter().find(|g| g.dbnum == dbnum && g.current);
                    if !host.increment.is_paused()
                        && old.is_none_or(|g| {
                            g.last_sesno != observed.applied
                                || observed.origin.as_ref() != Some(&g.source_key)
                                || observed.revision.as_ref() != Some(&g.source_revision)
                        })
                    {
                        if let Err(e) = self
                            .submit(
                                Start {
                                    dbnum,
                                    action: Action::Backfill,
                                    generation: None,
                                },
                                true,
                            )
                            .await
                        {
                            observed.error = Some(e.to_string());
                        }
                    }
                }
                Err(e) => observed.error = Some(e.to_string().chars().take(240).collect()),
            }
            lock(&self.work.observed).insert(dbnum, observed);
        }
        Ok(())
    }

    pub fn start_worker(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(service) = weak.upgrade() else { break };
                if let Err(e) = service.scan().await {
                    log::warn!("历史归档对账失败：{e}");
                }
                drop(service);
                tokio::select! {
                    _=tokio::time::sleep(Duration::from_secs(60))=>{},
                    _=archive_capture::archive_wakeup().notified()=>{}
                }
            }
        });
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(service) = weak.upgrade() {
                let job = match service.with_store(Store::claim).await {
                    Ok(Some(job)) => job,
                    Ok(None) => {
                        let ready = service.work.ready.clone();
                        drop(service);
                        ready.notified().await;
                        continue;
                    }
                    Err(e) => {
                        log::warn!("归档队列读取失败: {e:#}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                };
                let child = service.clone();
                let id = job.id.clone();
                let result = tokio::spawn(async move { child.perform(job).await })
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|r| r);
                if let Err(e) = &result {
                    log::warn!("归档任务 {id} 结束: {e:#}");
                }
                let error = result
                    .err()
                    .map(|e| e.to_string().chars().take(240).collect::<String>());
                loop {
                    let task = id.clone();
                    let detail = error.clone();
                    match service
                        .with_store(move |db| {
                            // A cancelled job can age out while a long capture is finishing.
                            let Some(mut j) = db.jobs.iter().find(|j| j.id == task).cloned() else {
                                return Ok(());
                            };
                            if j.state == State::Running {
                                j.error = detail;
                                j.state = if j.error.is_some() {
                                    if j.request.action.capture() {
                                        j.retry_after = Some(chrono::Utc::now().timestamp() + 60);
                                    }
                                    State::Failed
                                } else {
                                    j.done = j.total;
                                    State::Succeeded
                                };
                                db.change(j, None)?;
                            }
                            Ok(())
                        })
                        .await
                    {
                        Ok(()) => break,
                        Err(e) => {
                            log::warn!("归档结果持久化失败: {e:#}");
                            tokio::time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                }
            }
        });
    }
    async fn snapshot(self: &Arc<Self>) -> Result<Snapshot> {
        let demand = if self.offline {
            Value::Null
        } else {
            self.demand_status().await?
        };
        self.with_store(move |db| {
            let mut bytes = BTreeMap::new();
            let sql = "SELECT concat(g.dbnum,':',sum(b.logical_bytes))
                       FROM hist.archive_batches b JOIN hist.source_generations g USING(generation)
                       GROUP BY g.dbnum";
            for line in db.db.rows(sql)? {
                let (a, b) = line.split_once(':').context("归档容量格式")?;
                bytes.insert(a.parse()?, b.parse()?);
            }
            Ok(Snapshot {
                generations: db.generations()?,
                enabled: db.subscriptions()?,
                jobs: db.jobs.clone(),
                bytes,
                demand,
            })
        })
        .await
    }

    pub async fn status(self: &Arc<Self>) -> Result<Value> {
        let mut observed = BTreeMap::new();
        if self.host.is_some() {
            let rows = dbnum_state::list_registered().await?;
            let cache = lock(&self.work.observed);
            for row in rows.into_iter().filter(design) {
                let v = cache
                    .get(&row.dbnum)
                    .filter(|o| o.valid_for(&row))
                    .cloned()
                    .unwrap_or_else(|| Observation::registered(&row));
                observed.insert(row.dbnum, v);
            }
        }
        let gate = self.work.maintenance.read().await;
        let busy = gate.is_some();
        let Snapshot {
            generations: gs,
            enabled,
            jobs,
            bytes,
            demand,
        } = match gate.as_ref() {
            Some(view) => view.clone(),
            None => self.snapshot().await?,
        };
        drop(gate);
        for &n in enabled
            .iter()
            .chain(gs.iter().filter(|g| g.current).map(|g| &g.dbnum))
        {
            observed.entry(n).or_insert_with(|| Observation {
                error: self
                    .host
                    .is_some()
                    .then(|| "当前未登记该设计库，已保留归档".to_owned()),
                ..Default::default()
            });
        }
        let rows = observed.into_iter().map(|(k,v)| {
            let g = gs.iter().find(|g| g.current && g.dbnum == k);
            let j = jobs.iter().rev().find(|j| j.request.dbnum == k);
            json!({
                "dbnum": k, "generation": g.map_or("", |x| x.generation.as_str()),
                "latest_sesno": v.head, "applied_sesno": v.applied,
                "archived_sesno": g.map_or(0, |x| x.last_sesno),
                "gaps": v.gaps(g), "pending_apply": v.pending_apply, "reconcile_error": v.error,
                "bytes": bytes.get(&k).copied().unwrap_or(0), "enabled": enabled.contains(&k),
                "state": j.map_or(json!("idle"), |j| json!(j.state)), "error": j.and_then(|j| j.error.as_ref())
            })
        }).collect::<Vec<_>>();
        let mut status = json!({
            "enabled": true, "offline": self.offline, "dbnums": rows,
            "jobs": jobs.iter().rev().collect::<Vec<_>>(),
            "read_only": busy || self.host.is_none(), "maintenance_active": busy
        });
        if !self.offline {
            status["on_demand"] = demand;
        }
        Ok(status)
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
    #[cfg(test)]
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
#[cfg(test)]
mod online_tests {
    use super::*;
    fn request(n: u32, action: Action) -> Start {
        Start {
            dbnum: n,
            action,
            generation: None,
        }
    }

    #[test]
    #[ignore = "requires signed AIOS_DUCKDB_DIR"]
    fn controls_survive_reopen_without_replaying_maintenance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let id = crate::ServiceIdentity::new("TEST", "ALL", "ns");
        let open = || -> Result<Store> {
            let mut db = Store::open(dir.path(), &super::super::store::runtime()?, Some(&id))?;
            db.recover_queue()?;
            Ok(db)
        };
        let mut db = open()?;
        let first = db.enqueue(request(8, Action::Initialize), false)?.unwrap();
        assert_eq!(
            first.id,
            db.enqueue(request(8, Action::Initialize), false)?
                .unwrap()
                .id
        );
        assert!(db.enqueue(request(8, Action::Rebuild), false).is_err());
        db.claim()?.unwrap();
        db.begin_capture(&first.id, "started", 0, 2)?;
        assert!(db.subscriptions()?.contains(&8));
        db.control_job(&first.id, "pause")?;
        let other = db.enqueue(request(9, Action::Backfill), false)?.unwrap();
        assert_eq!(db.claim()?.unwrap().id, other.id);
        db.begin_capture(&other.id, "target", 0, 4)?;
        drop(db);
        let mut db = open()?;
        assert_eq!(db.job(&first.id)?.state, State::Paused);
        let resumed = db.claim()?.unwrap();
        assert_eq!(resumed.id, other.id);
        assert_eq!(resumed.target_generation.as_deref(), Some("target"));
        db.control_job(&other.id, "cancel")?;
        assert!(!db.subscriptions()?.contains(&9));
        db.control_job(&first.id, "resume")?;
        assert_eq!(db.claim()?.unwrap().id, first.id);
        db.control_job(&first.id, "cancel")?;
        db.enable(7)?;
        let maintenance = db.enqueue(request(7, Action::Backup), false)?.unwrap();
        db.claim()?.unwrap();
        assert!(db.control_job(&maintenance.id, "cancel").is_err());
        drop(db);
        let mut db = open()?;
        assert_eq!(db.job(&other.id)?.state, State::Cancelled);
        assert!(!db.subscriptions()?.contains(&8));
        let mut failed = db.enqueue(request(7, Action::Backfill), true)?.unwrap();
        failed.state = State::Failed;
        failed.retry_after = Some(chrono::Utc::now().timestamp() + 60);
        db.change(failed, None)?;
        assert!(db.enqueue(request(7, Action::Backfill), true)?.is_none());
        assert!(db.enqueue(request(9, Action::Backfill), true)?.is_none());
        assert_eq!(db.job(&maintenance.id)?.state, State::Failed);
        assert!(db.claim()?.is_none());
        assert!(db.subscriptions()?.contains(&7));
        assert!(db.enqueue(request(9, Action::Initialize), false)?.is_some());
        Ok(())
    }
    #[tokio::test]
    #[ignore = "requires signed AIOS_DUCKDB_DIR"]
    async fn maintenance_reads_do_not_wait_for_the_writer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let identity = crate::ServiceIdentity::new("TEST", "ALL", "ns");
        let mut db = Store::open(
            dir.path(),
            &super::super::store::runtime()?,
            Some(&identity),
        )?;
        db.recover_queue()?;
        let job = db.enqueue(request(8, Action::Backup), false)?.unwrap();
        db.claim()?;
        let jobs = db.jobs.clone();
        drop(db);
        let archive = Archive::open(dir.path(), None)?;
        let mut snapshot = archive.snapshot().await?;
        snapshot.jobs = jobs;
        *archive.work.maintenance.write().await = Some(snapshot);
        let locked = archive.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (release, done) = tokio::sync::oneshot::channel::<()>();
        let writer = tokio::task::spawn_blocking(move || {
            let _guard = locked.store.lock().unwrap();
            tx.send(()).unwrap();
            let _ = done.blocking_recv();
        });
        rx.await?;
        let view = tokio::time::timeout(Duration::from_secs(2), async {
            let s = archive.status().await?;
            ensure!(
                s["maintenance_active"] == true && s["read_only"] == true,
                "维护状态缺失"
            );
            ensure!(
                archive.job(job.id).await?.state == State::Running,
                "任务状态错误"
            );
            archive.generations().await
        })
        .await;
        drop(release);
        writer.await?;
        assert!(view??.is_empty());
        Ok(())
    }

    #[test]
    fn checked_source_binds_identity_time_and_watermark() -> Result<()> {
        let f = tempfile::NamedTempFile::new()?;
        let src = Source {
            file: f.path().canonicalize()?,
            db_type: "DESI".into(),
            sessions: vec![1, 4, 9, 20],
            times: vec![None, Some("2026-01-02T02:00:00Z".into()), None, None],
            revision: "r1".into(),
            generation: "design".into(),
            mesh_dir: Default::default(),
        };
        let mut row = DbnumState {
            dbnum: 8,
            db_type: "desi".into(),
            initialized: true,
            file_path: f.path().to_string_lossy().into_owned(),
            file_latest_sesno: 20,
            applied_sesno: 4,
            applied_sesno_time: Some("2026-01-02T10:00:00+08:00".into()),
            ..Default::default()
        };
        let observation = Observation::inspected(&row, &src, checked_stop(&row, &src)?);
        assert_eq!(observation.pending_apply, Some(2));
        assert_eq!(observation.gaps(None), Some(2));
        assert!(observation.valid_for(&row));
        row.applied_sesno_time = Some("2026-01-02T02:01:00Z".into());
        assert!(!observation.valid_for(&row));
        assert!(checked_stop(&row, &src).is_err());
        row.applied_sesno_time = None;
        row.file_latest_sesno = 1;
        assert!(checked_stop(&row, &src).is_err());
        row.file_latest_sesno = 21;
        assert!(checked_stop(&row, &src).is_err());
        row.file_latest_sesno = 20;
        row.file_path = f.path().parent().unwrap().to_string_lossy().into_owned();
        assert!(!observation.valid_for(&row));
        assert!(checked_stop(&row, &src).is_err());
        Ok(())
    }

    #[test]
    fn bound_rebuild_uses_its_target_not_the_retired_request() -> Result<()> {
        let mut job = Job {
            id: "1".into(),
            request: Start {
                generation: Some("old".into()),
                ..request(8, Action::Rebuild)
            },
            state: State::Queued,
            done: 0,
            total: 2,
            error: None,
            retry_after: None,
            target_generation: None,
        };
        let old = Generation {
            dbnum: 8,
            generation: "old".into(),
            current: false,
            sessions: 2,
            first_sesno: 1,
            last_sesno: 4,
            source_key: "source".into(),
            source_revision: "r".into(),
            revision: "old-r".into(),
            sites: vec![],
        };
        let new = Generation {
            generation: "new".into(),
            current: true,
            ..old.clone()
        };
        let all = [old, new];
        assert!(job.selected(&all).is_err());
        job.target_generation = Some("new".into());
        assert_eq!(job.selected(&all)?.unwrap().generation, "new");
        let mut seen = Observation {
            stop: Some(2),
            origin: Some("source".into()),
            revision: Some("r".into()),
            ..Default::default()
        };
        assert_eq!(seen.gaps(Some(&all[1])), Some(0));
        seen.stop = Some(1);
        assert_eq!(seen.gaps(Some(&all[1])), None);
        seen.stop = Some(3);
        seen.revision = Some("other".into());
        assert_eq!(seen.gaps(Some(&all[1])), None);
        Ok(())
    }

    #[test]
    fn nonconsecutive_source_counts_only_applied_saves() {
        assert_eq!(applied_stop(&[1, 4, 9, 20], 9).unwrap(), 3);
        assert!(applied_stop(&[1, 4, 9, 20], 8).is_err());
        assert!(applied_stop(&[1, 4, 9, 20], 0).is_err());
    }
}
