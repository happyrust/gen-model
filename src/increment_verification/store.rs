use super::*;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, RwLock};

/// Scope all reads and mutations to the server identity. Clients cannot select a
/// database connection, evidence path, or TTY identity.
#[derive(Clone)]
pub struct Service {
    pub(super) site: String,
    pub(super) project: String,
    pub(super) mdb: String,
}

#[derive(Default, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub dbnum: Option<u32>,
    pub status: Option<String>,
    pub task_id: Option<String>,
    pub sesno: Option<i32>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Default, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct DetailFilter {
    pub attempt: Option<u32>,
    pub category: Option<String>,
    pub diagnosis: Option<String>,
    pub gap: Option<bool>,
    pub refno: Option<String>,
    pub field: Option<String>,
    pub reason: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Clone, Deserialize, Serialize, Debug)]
pub(super) struct Job {
    pub job_key: String,
    pub task_id: String,
    pub dbnum: u32,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub revision: u64,
    pub status: String,
    pub attempt: u32,
    pub created_ms: i64,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    pub captured_ms: Option<i64>,
    pub summary: Option<Value>,
    pub note: Option<String>,
    pub evidence_hash: Option<String>,
    #[serde(skip_serializing, default)]
    pub payload: String,
}

static POLICY: LazyLock<RwLock<Map<Policy>>> = LazyLock::new(Default::default);
static UPDATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const COLUMNS: &str = "job_key, task_id, dbnum, start_sesno, end_sesno, revision, status, attempt, created_ms, started_ms, finished_ms, captured_ms, summary, note, evidence_hash";
const TABLE: &str = "rvm_increment_job";

pub(super) fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
}
const MIN_SPACE: u64 = 128 * 1024 * 1024;

fn evidence_root() -> Result<PathBuf> {
    let path = std::env::var_os("RVM_INCREMENT_EVIDENCE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("output").join("increment-verifications"));
    Ok(std::path::absolute(path)?)
}

fn volume_status(active: bool, errors: &mut Vec<&'static str>) -> Option<u64> {
    let Ok(base) = evidence_root() else {
        errors.push("证据目录无效");
        return None;
    };
    if active
        && (std::fs::create_dir_all(&base).is_err()
            || tempfile::Builder::new()
                .prefix(".rvm-probe-")
                .tempfile_in(&base)
                .is_err())
    {
        errors.push("证据目录不可写");
    }
    let free = base
        .ancestors()
        .find(|p| p.exists())
        .and_then(tty::available_space);
    if free.is_some_and(|n| n < MIN_SPACE) {
        errors.push("证据盘空间不足 128 MiB");
    }
    free
}

pub(super) fn dir(key: &str) -> Result<PathBuf> {
    ensure!(valid_key(key), "无效的验证编号");
    Ok(evidence_root()?.join(key))
}

pub(super) fn evidence_bytes(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    for item in walkdir::WalkDir::new(dir).follow_links(false).max_depth(2) {
        let file = item.ok()?;
        if file.file_type().is_file() {
            total = total.checked_add(file.metadata().ok()?.len())?;
        }
    }
    Some(total)
}

pub(super) fn save(path: &Path, bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    let parent = path.parent().context("缺少证据目录")?;
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if let Err(e) = tmp.persist_noclobber(path) {
        if !path.is_file() || std::fs::read(path)? != bytes {
            return Err(e.into());
        }
    }
    Ok(digest(bytes))
}

pub(super) fn encode_ticket(mut t: Ticket) -> (u64, String) {
    let rev = t.policy.revision;
    let raw = serde_json::to_string(&t).expect("serializable ticket");
    if raw.len() < 32768 {
        return (rev, raw);
    }
    if let Ok(hash) = dir(&t.key).and_then(|p| save(&p.join("manifest.json"), raw.as_bytes())) {
        return (rev, format!("sha256:{hash}"));
    }
    t.scope = Scope::default();
    t.dependencies.clear();
    t.scope
        .problems
        .insert("批次清单写入失败，不能确认覆盖范围".into());
    (rev, serde_json::to_string(&t).expect("serializable ticket"))
}
pub(super) fn ticket(key: &str, payload: &str) -> Result<Ticket> {
    let t: Ticket = if let Some(hash) = payload.strip_prefix("sha256:") {
        let data = std::fs::read(dir(key)?.join("manifest.json"))?;
        ensure!(digest(&data) == hash, "批次清单摘要不匹配");
        serde_json::from_slice(&data)?
    } else {
        serde_json::from_str(payload)?
    };
    ensure!(t.key == key && valid_key(key), "任务标识不匹配");
    t.policy.validate()?;
    Ok(t)
}

pub(super) fn read_evidence(job: &Job) -> Result<(Ticket, Evidence)> {
    let t = ticket(&job.job_key, &job.payload)?;
    let hash = job.evidence_hash.as_deref().context("缺少提交证据")?;
    ensure!(valid_key(hash), "证据摘要无效");
    let bytes = std::fs::read(dir(&job.job_key)?.join(format!("{hash}.json")))?;
    ensure!(digest(&bytes) == hash, "证据摘要不匹配");
    let ev: Evidence = serde_json::from_slice(&bytes)?;
    let dir = dir(&job.job_key)?.join("meshes");
    for (key, hash) in &ev.mesh_sha256 {
        ensure!(
            crate::model::mesh_store::is_valid_mesh_key(key) && valid_key(hash),
            "网格证据键无效"
        );
        ensure!(
            digest(std::fs::read(dir.join(format!("{key}.mesh")))?) == *hash,
            "网格摘要不匹配"
        );
    }
    Ok((t, ev))
}

pub(super) async fn get_job(db: &Db, site: &str, key: &str) -> Result<Option<Job>> {
    ensure!(valid_key(key), "无效的验证编号");
    let row: Option<Job> = db
        .query(format!(
            "SELECT {COLUMNS}, payload FROM ONLY type::thing('{TABLE}',$key) WHERE site=$site;"
        ))
        .bind(("key", key.to_owned()))
        .bind(("site", site.to_owned()))
        .await?
        .check()?
        .take(0)?;
    Ok(row)
}

impl Service {
    pub fn new(project: &str, mdb: &str, ns: &str) -> Self {
        let project = project.trim().to_owned();
        let mdb = aios_core::helper::to_e3d_name(mdb.trim()).into_owned();
        let site = digest(json!([&project, &mdb, ns.trim()]).to_string());
        Self { site, project, mdb }
    }
    pub(crate) fn of(opt: &aios_core::options::DbOption) -> Self {
        Self::new(&opt.project_name, &opt.mdb_name, &opt.surreal_ns)
    }
    pub fn start(&self) {
        if crate::options::store_mode().is_durable() {
            worker::start(self.clone())
        }
    }
    pub(super) async fn policy_on(&self, db: &Db) -> Result<Policy> {
        if let Some(p) = POLICY
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.site)
            .cloned()
        {
            return Ok(p);
        }
        let _guard = UPDATE.lock().await;
        self.refresh(db).await
    }
    pub(super) async fn refresh(&self, db: &Db) -> Result<Policy> {
        let row: Option<Policy> = db
            .query("SELECT * OMIT id FROM ONLY type::thing('rvm_increment_verify',$site);")
            .bind(("site", self.site.clone()))
            .await?
            .check()?
            .take(0)?;
        let p = row.unwrap_or_else(Policy::unconfigured);
        p.validate()?;
        let mut cache = POLICY.write().unwrap_or_else(|e| e.into_inner());
        let current = cache.entry(self.site.clone()).or_default();
        if current.revision <= p.revision {
            *current = p;
        }
        Ok(current.clone())
    }
    pub async fn settings(&self) -> Result<Value> {
        let durable = crate::options::store_mode().is_durable();
        let policy = if durable {
            self.refresh(&aios_core::SUL_DB).await?
        } else {
            Policy::unconfigured()
        };
        let supported = cfg!(all(windows, feature = "rvm_verify"))
            && durable
            && !crate::options::data_face().is_read_through();
        let site = self.clone();
        let active = policy.enabled;
        let check = tokio::task::spawn_blocking(move || {
            let mut errors = Vec::new();
            if let Err(e) = tty::readiness(&site.project, &site.mdb) {
                errors.push(e);
            }
            let free = store::volume_status(active, &mut errors);
            (errors.join("；"), free)
        });
        let mut audit_note: Option<&str> = None;
        let (mut audit, last_export_ms) = if durable {
            match self
                .audit_on(
                    &aios_core::SUL_DB,
                    crate::store_ops::task_history_log::TaskHistory::global(),
                )
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    audit_note = Some("校核对账暂时不可用，不能确认覆盖率");
                    (Value::Null, None)
                }
            }
        } else {
            (Value::Null, None)
        };
        let (preflight, free) = check
            .await
            .unwrap_or_else(|_| ("环境预检失败".into(), None));
        if audit.is_object() {
            audit["free_bytes"] = json!(free);
            audit["space_alert"] = json!(free.is_some_and(|n| n < MIN_SPACE));
        }
        Ok(
            json!({"project":self.project, "mdb":self.mdb, "rvm_increment_verify":policy,
            "durable":durable, "supported":supported, "rvm_verify":cfg!(feature="rvm_verify"),
            "preflight":preflight, "rules":RULES, "data_face":crate::options::data_face().as_str(),
            "audit":audit, "audit_error":audit_note, "last_export_ms":last_export_ms}),
        )
    }
    pub async fn configure(&self, p: Policy) -> Result<Value> {
        ensure!(
            crate::options::store_mode().is_durable(),
            "需要持久化数据库"
        );
        if p.enabled {
            ensure!(cfg!(windows), "E3D Design TTY 需要 Windows 执行环境");
            ensure!(cfg!(feature = "rvm_verify"), "服务未编译 rvm_verify");
            ensure!(
                !crate::options::data_face().is_read_through(),
                "需要 ingest 数据面"
            );
        }
        self.configure_on(&aios_core::SUL_DB, p).await?;
        self.settings().await
    }
    pub(super) async fn configure_on(&self, db: &Db, mut p: Policy) -> Result<()> {
        p.validate()?;
        let _guard = UPDATE.lock().await;
        let old = p.revision;
        p.revision = old.checked_add(1).context("配置版本无效")?;
        if old == 0 {
            ensure!(
                self.refresh(db).await?.revision == 0,
                "配置版本冲突，请刷新"
            );
        }
        if p.enabled {
            // Leave never-enabled installations untouched. Create the indexes
            // before accepting the first active policy, outside the batch path.
            // Surreal 2.1 can choose an empty union for an equality prefix of
            // a composite index. Only use fully constrained single-field keys.
            db.query("DEFINE INDEX IF NOT EXISTS idx_rvm_job_status ON rvm_increment_job FIELDS status;
                DEFINE INDEX IF NOT EXISTS idx_rvm_job_task ON rvm_increment_job FIELDS task_id;
                DEFINE INDEX IF NOT EXISTS idx_rvm_job_site ON rvm_increment_job FIELDS site;
                DEFINE INDEX IF NOT EXISTS idx_rvm_attempt_job ON rvm_increment_attempt FIELDS job_key;")
                .await?.check()?;
        }
        let sql = if old == 0 {
            "CREATE type::thing('rvm_increment_verify',$site) CONTENT $policy RETURN VALUE revision;"
        } else {
            "UPDATE type::thing('rvm_increment_verify',$site) CONTENT $policy WHERE revision=$prev RETURN VALUE revision;"
        };
        let changed: Vec<u64> = db
            .query(sql)
            .bind(("site", self.site.clone()))
            .bind(("policy", p.clone()))
            .bind(("prev", old))
            .await?
            .check()?
            .take(0)?;
        ensure!(changed == [p.revision], "配置版本冲突，请刷新");
        POLICY
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.site.clone(), p);
        worker::wake();
        Ok(())
    }
    pub(super) async fn get_on(&self, db: &Db, key: &str) -> Result<Option<Job>> {
        get_job(db, &self.site, key).await
    }

    pub async fn list(&self, q: Filter) -> Result<Value> {
        self.list_on(&aios_core::SUL_DB, q).await
    }
    pub(super) async fn list_on(&self, db: &Db, q: Filter) -> Result<Value> {
        let limit = q.limit.unwrap_or(50).clamp(1, 200);
        let offset = q.offset.unwrap_or_default();
        let mut terms = vec!["site=$site"];
        if q.dbnum.is_some() {
            terms.push("dbnum=$dbnum")
        }
        if q.status.is_some() {
            terms.push("status=$status")
        }
        if q.task_id.is_some() {
            terms.push("task_id=$task")
        }
        if q.sesno.is_some() {
            terms.push("start_sesno <= $ses AND end_sesno >= $ses")
        }
        if q.since_ms.is_some() {
            terms.push("created_ms >= $since")
        }
        if q.until_ms.is_some() {
            terms.push("created_ms <= $until")
        }
        let clause = terms.join(" AND ");
        let index = if q.status.is_some() {
            "idx_rvm_job_status"
        } else {
            "idx_rvm_job_site"
        };
        // count() uses Surreal 2.1's index-only count and ignores residual
        // window/site predicates. Count non-empty job keys on the filtered rows.
        let mut response=db.query(format!(
            "SELECT {COLUMNS} FROM {TABLE} WITH INDEX {index} WHERE {clause} ORDER BY created_ms DESC, job_key DESC LIMIT {limit} START {offset};
             SELECT count(job_key) AS total FROM {TABLE} WITH INDEX {index} WHERE {clause} GROUP ALL;"))
            .bind(("site",self.site.clone())).bind(("dbnum",q.dbnum)).bind(("status",q.status))
            .bind(("task",q.task_id)).bind(("ses",q.sesno)).bind(("since",q.since_ms)).bind(("until",q.until_ms))
            .await?.check()?;
        let jobs: Vec<Job> = response.take(0)?;
        #[derive(Deserialize)]
        struct Count {
            total: usize,
        }
        let count: Vec<Count> = response.take(1)?;
        Ok(
            json!({"items":jobs,"total":count.first().map_or(0,|c|c.total),"limit":limit,"offset":offset}),
        )
    }

    pub async fn retry(&self, key: &str) -> Result<Value> {
        self.retry_on(&aios_core::SUL_DB, key).await
    }
    pub(super) async fn retry_on(&self, db: &Db, key: &str) -> Result<Value> {
        let job = self.get_on(db, key).await?.context("任务不存在")?;
        let next = job.attempt.checked_add(1).context("执行次数无效")?;
        let status = if job.evidence_hash.is_some() {
            "pending"
        } else {
            "capturing"
        };
        let rows:Vec<u32>=db.query("UPDATE type::thing('rvm_increment_job',$key) SET status=$next_status, attempt=$next,
            note=NONE, started_ms=NONE, finished_ms=NONE, lease_until=NONE, lease_id=NONE, summary=NONE
            WHERE site=$site AND attempt=$old AND status IN ['passed','different','incomplete','failed','skipped']
            RETURN VALUE attempt;")
            .bind(("key",key.to_owned())).bind(("site",self.site.clone())).bind(("old",job.attempt))
            .bind(("next_status",status)).bind(("next",next)).await?.check()?.take(0)?;
        ensure!(rows == [next], "任务执行中或已被重验");
        worker::wake();
        Ok(json!({"job_key":key,"attempt":next,"status":status}))
    }

    pub async fn detail(&self, key: &str, q: DetailFilter, export: bool) -> Result<Value> {
        self.detail_on(&aios_core::SUL_DB, key, q, export).await
    }
    pub(super) async fn detail_on(
        &self,
        db: &Db,
        key: &str,
        q: DetailFilter,
        export: bool,
    ) -> Result<Value> {
        let job = self.get_on(db, key).await?.context("任务不存在")?;
        let attempts:Vec<Value>=db.query(
            "SELECT attempt,status,started_ms,finished_ms,summary,note,report_hash FROM rvm_increment_attempt WITH INDEX idx_rvm_attempt_job
             WHERE site=$site AND job_key=$key ORDER BY attempt DESC;")
            .bind(("site",self.site.clone())).bind(("key",key.to_string())).await?.check()?.take(0)?;
        let n = q.attempt.unwrap_or(job.attempt);
        ensure!(n > 0 && n <= job.attempt, "执行次数无效");
        let mut body = json!({"job":job,"attempts":attempts,"attempt":n,"items":[],"total":0});
        if let Ok(t) = ticket(key, &job.payload) {
            // Expose the historical index digest for pairing a SITE receipt with
            // a replayed file. The source token also contains private paths.
            let index = serde_json::from_str::<Value>(&t.source_token)
                .ok()
                .and_then(|v| {
                    v.pointer("/anchor/index_root_sha256")?
                        .as_str()
                        .filter(|s| valid_key(s))
                        .map(str::to_owned)
                });
            body["manifest"] = json!({"project":t.project,"mdb":t.mdb,"sessions":t.sessions,"base":t.base,
                "index_root_sha256":index,
                "generator":t.generator,"policy":t.policy,"rules":t.rules,"model_only":t.model_only,
                "source_sha256":digest(&t.source_token),"dependencies_sha256":digest(serde_json::to_vec(&t.dependencies)?),
                "changed_count":t.changed_count,"roots":t.scope.roots,"removed_roots":t.scope.removed_roots,
                "targets":t.scope.targets,"cross_db":t.scope.cross_db,"net_changed":t.scope.changed.len()});
        }
        let hash = attempts
            .iter()
            .find(|r| r["attempt"] == n)
            .and_then(|row| row["report_hash"].as_str())
            .filter(|s| valid_key(s));
        let Some(hash) = hash else {
            ensure!(!export, "该次执行尚无可下载报告");
            return Ok(body);
        };
        let bytes = tokio::fs::read(dir(key)?.join(format!("report-{hash}.json"))).await?;
        ensure!(digest(&bytes) == hash, "报告摘要不匹配");
        let mut report: Report = serde_json::from_slice(&bytes)?;
        body["summary"] = report.summary();
        if export {
            body["report"] = json!(report);
            return Ok(body);
        }
        report.findings.retain(|f| {
            q.gap.is_none_or(|gap| gap == f.gap)
                && matches(&q.category, &f.category)
                && matches(&q.diagnosis, &f.diagnosis)
                && matches(&q.refno, &f.refno)
                && matches(&q.field, &f.field)
                && matches(&q.reason, &f.reason)
        });
        body["total"] = json!(report.findings.len());
        body["items"] = json!(
            report
                .findings
                .into_iter()
                .skip(q.offset.unwrap_or(0))
                .take(q.limit.unwrap_or(100).clamp(1, 500))
                .collect::<Vec<_>>()
        );
        Ok(body)
    }
}
fn matches(filter: &Option<String>, v: &str) -> bool {
    filter
        .as_ref()
        .is_none_or(|s| v.to_uppercase().contains(&s.trim().to_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_policy_never_expands_and_new_sites_follow_monitored_libraries() {
        let old: Policy =
            serde_json::from_value(json!({"enabled":true,"dbnums":[8000],"revision":3})).unwrap();
        assert_eq!(old.scope_mode, ScopeMode::Selected);
        assert!(old.admits(8000) && !old.admits(8001));
        assert!(serde_json::from_value::<Policy>(json!({"scope_mode":"all"})).is_err());
        let mut p = Policy::unconfigured();
        assert!(!p.admits(8000));
        p.enabled = true;
        assert!(p.validate().is_ok() && p.admits(8001));
        p.dbnums.insert(8000);
        assert!(p.validate().is_err());
        let historical: Policy =
            serde_json::from_value(json!({"enabled":true,"dbnums":[]})).unwrap();
        assert!(historical.validate().is_err());
    }

    #[tokio::test]
    async fn revisions_reject_stale_writes_and_scope_by_mdb() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("v").use_db("policy").await.unwrap();
        let a = Service::new("TEST", "A", "n");
        let b = Service::new("TEST", "B", "n");
        let mut p = a.refresh(&db).await.unwrap();
        assert!(!p.enabled);
        assert_eq!(p.scope_mode, ScopeMode::Monitored);
        p.scope_mode = ScopeMode::Selected;
        assert_eq!(a.list_on(&db, Filter::default()).await.unwrap()["total"], 0);
        p.enabled = true;
        assert!(a.configure_on(&db, p.clone()).await.is_err());
        p.dbnums.insert(8000);
        a.configure_on(&db, p.clone()).await.unwrap();
        assert!(a.configure_on(&db, p).await.is_err());
        let live = a.refresh(&db).await.unwrap();
        assert!(live.admits(8000) && !live.admits(8001) && live.revision == 1);
        a.configure_on(&db, live).await.unwrap();
        assert_eq!(a.refresh(&db).await.unwrap().revision, 2);
        assert!(!b.refresh(&db).await.unwrap().enabled);
    }
}
