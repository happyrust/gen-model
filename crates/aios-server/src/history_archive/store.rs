use super::{
    engine::{Engine, literal},
    stage,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const SCHEMA: &str = include_str!("schema.sql");
static ID: AtomicU64 = AtomicU64::new(1);
pub(super) fn unique() -> String {
    format!(
        "{:x}-{:x}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        ID.fetch_add(1, Ordering::Relaxed)
    )
}
pub(super) fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
// Hash the same canonical JSON regardless of column insertion order. Serialize
// through a buffered writer so individual UTF-8 escapes do not call SHA per byte.
pub(super) fn canonical_digest(v: &Value) -> Result<String> {
    use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
    struct Canonical<'a>(&'a Value);
    impl Serialize for Canonical<'_> {
        fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            match self.0 {
                Value::Object(m) => {
                    let mut keys = m.keys().collect::<Vec<_>>();
                    keys.sort_unstable();
                    let mut writer = s.serialize_map(Some(keys.len()))?;
                    for k in keys {
                        writer.serialize_entry(k, &Canonical(&m[k]))?;
                    }
                    writer.end()
                }
                Value::Array(items) => {
                    let mut writer = s.serialize_seq(Some(items.len()))?;
                    for item in items {
                        writer.serialize_element(&Canonical(item))?;
                    }
                    writer.end()
                }
                v => v.serialize(s),
            }
        }
    }
    let mut digest = Sha256::new();
    let mut buf = std::io::BufWriter::with_capacity(131072, &mut digest);
    serde_json::to_writer(&mut buf, &Canonical(v))?;
    buf.flush()?;
    drop(buf);
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn valid_mesh(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes()
            .all(|x| x.is_ascii_alphanumeric() || x == b'_' || x == b'-')
}
pub(super) fn runtime() -> Result<PathBuf> {
    Ok(match std::env::var_os("AIOS_DUCKDB_DIR") {
        Some(x) => PathBuf::from(x),
        None => std::env::current_exe()?
            .parent()
            .context("没有程序目录")?
            .join("duckdb"),
    })
}

pub(super) struct Store {
    pub root: PathBuf,
    pub timeline_cache:
        std::collections::VecDeque<(String, std::sync::Arc<BTreeMap<u32, std::sync::Arc<Value>>>)>,
    pub hot: std::collections::VecDeque<(String, u32, std::sync::Arc<Value>)>,
    pub db: Engine,
    pub budget: super::demand::WriteBudget,
    pub identity: crate::ServiceIdentity,
    pub read_only: bool,
    pub(super) jobs: Vec<super::scheduler::Job>,
    pub schema_version: u32,
    pub registry: super::integrity::Registry,
    _writer: Option<File>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Generation {
    pub dbnum: u32,
    pub generation: String,
    pub source_key: String,
    pub current: bool,
    pub first_sesno: u32,
    pub last_sesno: u32,
    pub sessions: usize,
    pub revision: String,
    pub source_revision: String,
    pub sites: Vec<Value>,
}

impl Generation {
    pub(super) fn hide_sources(rows: &mut [Self]) {
        for row in rows {
            row.source_key.clear();
            row.source_revision.clear();
        }
    }
}

fn single_string(db: &mut Engine, sql: &str) -> Result<String> {
    let mut rows = db.rows(sql)?;
    ensure!(rows.len() == 1, "目录记录数量异常，期望一行");
    Ok(rows.remove(0))
}

fn session_number(f: &Value, key: &str) -> Result<u32> {
    let n = u32::try_from(f[key].as_u64().context("缺失保存标识")?)?;
    ensure!(n > 0, "保存标识不能为 0");
    Ok(n)
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
impl Temp {
    fn put(root: &Path, bytes: &[u8]) -> Result<Self> {
        let p = root.join(format!("stage-{}.tmp", unique()));
        let mut w = OpenOptions::new().create_new(true).write(true).open(&p)?;
        let t = Self(p);
        w.write_all(bytes)?;
        w.sync_all()?;
        drop(w);
        Ok(t)
    }
}

pub(super) fn replace_verified(
    path: &Path,
    bytes: &[u8],
    digest: &str,
    validate: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure!(
        !bytes.is_empty() && hash(bytes) == digest,
        "网格修复摘要不匹配"
    );
    let dir = path.parent().context("缺少网格目录")?;
    ensure!(dir.symlink_metadata()?.is_dir(), "网格目录无效");
    let temp = Temp::put(dir, bytes)?;
    ensure!(hash(&fs::read(&temp.0)?) == digest, "临时网格摘要不匹配");
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(meta.is_file(), "无效历史网格路径");
    }
    validate()?;
    fs::rename(&temp.0, path)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

// The archive owns mesh bytes, not links to the live mesh GC tree.
pub(super) fn stage_meshes(
    root: &Path,
    dir: &Path,
    frame: &Value,
) -> Result<BTreeMap<String, String>> {
    stage_registered_meshes(root, dir, frame, None)
}

pub(super) fn stage_registered_meshes(
    root: &Path,
    dir: &Path,
    frame: &Value,
    registry: Option<&super::integrity::Registry>,
) -> Result<BTreeMap<String, String>> {
    let mut hashes = BTreeMap::new();
    let meshes = root.join("meshes");
    ensure!(meshes.symlink_metadata()?.is_dir(), "网格目录无效");
    for entry in frame["meshes"].as_array().context("缺失网格清单")? {
        let key = entry.as_str().context("网格标识格式")?;
        ensure!(valid_mesh(key), "网格标识非法");
        if hashes.contains_key(key) {
            continue;
        }
        let filename = format!("{key}.mesh");
        let source = dir.join(&filename);
        ensure!(source.symlink_metadata()?.is_file(), "历史网格来源无效");
        let data = fs::read(&source).with_context(|| format!("缺少历史网格 {key}"))?;
        ensure!(!data.is_empty(), "空历史网格 {key}");
        let digest = hash(&data);
        let target = meshes.join(&filename);
        if let Some(index) = registry {
            index.check(key, &digest)?;
            ensure!(
                !index.is_immutable(key) || target.exists(),
                "完整归档网格缺失 {key}"
            );
        }
        if target.exists() {
            ensure!(
                target.symlink_metadata()?.is_file() && hash(&fs::read(&target)?) == digest,
                "网格内容冲突 {key}"
            );
        } else {
            let temp = Temp::put(&meshes, &data)?;
            // Never replace a concurrent publication, even if a generation
            // and a live read stage the same mesh at the same time.
            match fs::hard_link(&temp.0, &target) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    ensure!(
                        target.symlink_metadata()?.is_file() && hash(&fs::read(&target)?) == digest,
                        "网格内容冲突 {key}"
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        hashes.insert(key.to_owned(), digest);
    }
    #[cfg(unix)]
    File::open(&meshes)?.sync_all()?;
    Ok(hashes)
}

impl Store {
    pub fn open(
        root: &Path,
        bin: &Path,
        identity: Option<&crate::ServiceIdentity>,
    ) -> Result<Self> {
        ensure!(!root.join(".incomplete").try_exists()?, "归档复制尚未完成");
        if root.join("backup.json").try_exists()? || root.join("complete").try_exists()? {
            ensure!(root.join("backup.json").is_file(), "备份缺少清单");
            ensure!(root.join("complete").is_file(), "备份缺少完成标记");
            ensure!(identity.is_none(), "备份只读，请先恢复到新目录");
        }
        Self::open_inner(root, bin, identity)
    }

    pub(super) fn open_inner(
        root: &Path,
        bin: &Path,
        identity: Option<&crate::ServiceIdentity>,
    ) -> Result<Self> {
        let read_only = identity.is_none();
        let catalog = root.join("history.ducklake");
        let exists = catalog.try_exists()?;
        if !read_only && exists {
            ensure!(
                fs::read(root.join("archive-v4")).ok().as_deref() == Some(&b"4"[..]),
                "历史目录未标识为 v4；旧版只能只读打开，请另建目录"
            );
        }
        if !read_only {
            fs::create_dir_all(root.join("meshes"))?;
        }
        let root = root.canonicalize()?;
        let lock = if !read_only {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join("writer.lock"))?;
            f.try_lock().context("历史目录已有写入进程")?;
            Some(f)
        } else {
            None
        };
        let create = !read_only && !catalog.try_exists()?;
        if create {
            ensure!(!exists, "目录在打开期间被替换");
            check_capacity(&root)?;
            let marker = root.join("archive-v4");
            if !marker.try_exists()? {
                let mut f = File::create_new(marker)?;
                f.write_all(b"4")?;
                f.sync_all()?;
            } else {
                ensure!(fs::read(marker)? == b"4", "v4 标识损坏");
            }
        }
        let mut db = Engine::open(bin, &root, read_only)?;
        if let Some(id) = identity.filter(|_| create) {
            db.transaction(|db| {
                db.exec(SCHEMA)?;
                if db
                    .rows("SELECT project FROM hist.archive_identity")?
                    .is_empty()
                {
                    db.exec(&format!(
                        "INSERT INTO hist.archive_identity VALUES (4,{},{},{})",
                        literal(&id.project),
                        literal(&id.mdb),
                        literal(&id.namespace)
                    ))?;
                }
                Ok(())
            })?;
        }
        let row: Value = serde_json::from_str(&single_string(
            &mut db,
            "SELECT to_json(t) FROM hist.archive_identity t",
        )?)?;
        let schema_version =
            u32::try_from(row["schema_version"].as_u64().context("缺少归档格式")?)?;
        ensure!(
            schema_version == 4 || (read_only && schema_version == 3),
            "历史归档格式不兼容，v3 仅可只读打开"
        );
        let id = crate::ServiceIdentity::new(
            row["project"].as_str().context("项目缺失")?,
            row["mdb"].as_str().context("MDB 缺失")?,
            row["ns"].as_str().context("命名空间缺失")?,
        );
        ensure!(identity.is_none_or(|i| i == &id), "归档工程身份不匹配");
        let registry = super::integrity::Registry::load(&mut db, read_only)?;
        let mut store = Self {
            budget: Default::default(),
            registry,
            root,
            db,
            identity: id,
            read_only,
            schema_version,
            jobs: Vec::new(),
            _writer: lock,
            hot: Default::default(),
            timeline_cache: Default::default(),
        };
        // A restart must not reset the write bound while inline rows survive.
        if !store.read_only
            && !store
                .db
                .rows("SELECT 1 FROM hist.on_demand_history LIMIT 1")?
                .is_empty()
        {
            store.budget.defer_existing();
        }
        Ok(store)
    }

    pub fn generations(&mut self) -> Result<Vec<Generation>> {
        self.db.rows("SELECT to_json(g) FROM hist.source_generations g ORDER BY dbnum, current DESC, generation DESC")?
            .into_iter().map(|s|{
                let mut o:Value=serde_json::from_str(&s)?;
                o["sites"]=serde_json::from_str(o["sites"].as_str().context("缺少站点清单")?)?;
                Ok(serde_json::from_value(o)?)
            }).collect()
    }
    pub fn chain(&mut self, id: &str) -> Result<Vec<u32>> {
        let sql = format!(
            "SELECT sesno FROM hist.sessions WHERE generation={} ORDER BY chain_pos",
            literal(id)
        );
        self.db
            .rows(&sql)?
            .into_iter()
            .map(|n| Ok(n.parse()?))
            .collect()
    }
    // Rebuild the chained commit record in chain order rather than trusting the
    // tail alone. The stored frame digest binds every dependency to its payload.
    pub(super) fn proofs(&mut self, generation: &str) -> Result<Vec<Value>> {
        let id = literal(generation);
        let mut proofs = Vec::new();
        let mut prior = String::new();
        let sql=format!("SELECT to_json(struct_pack(pos:=s.chain_pos,n:=s.sesno,digest:=s.digest,snapshot:=d.snapshot,seal:=d.prefix_digest,pins:=d.source_pins))
            FROM hist.sessions s JOIN hist.source_dependencies d USING(generation,sesno)
            WHERE s.generation={id} ORDER BY s.chain_pos");
        for line in self.db.rows(&sql)? {
            let r: Value = serde_json::from_str(&line)?;
            let proof: Value =
                serde_json::from_str(r["snapshot"].as_str().context("缺少来源快照")?)?;
            let pins: Value = serde_json::from_str(r["pins"].as_str().context("缺少外库来源")?)?;
            ensure!(
                r["pos"] == proofs.len() && r["n"] == proof["at"],
                "来源证明链断开"
            );
            prior = canonical_digest(&json!([
                generation,
                prior,
                r["pos"],
                r["n"],
                r["digest"],
                proof,
                pins
            ]))?;
            ensure!(r["seal"] == prior, "保存 {} 来源前缀摘要不符", r["n"]);
            proofs.push(proof);
        }
        Ok(proofs)
    }

    pub fn revision(g: &str, n: usize, head: u32) -> String {
        format!("{g}:{n}:{head}")
    }
    pub fn put(
        &mut self,
        generation: &str,
        source_key: &str,
        frame: &Value,
        prior: Option<&Value>,
        meshes: &BTreeMap<String, String>,
        checkpoint: usize,
    ) -> Result<()> {
        ensure!(!self.read_only, "只读归档");
        aios_database::history::archive_capture::validate_proof(frame)?;
        let dbnum = session_number(frame, "dbnum")?;
        let sesno = session_number(frame, "sesno")?;
        ensure!(frame["format"] == 1, "未知采集格式");
        let source_revision = frame["revision"].as_str().context("缺少源版本")?;
        let mut sites = BTreeMap::new();
        let digest = canonical_digest(frame)?;
        let id = literal(generation);
        let generations = self.generations()?;
        let found = generations.iter().find(|g| g.generation == generation);
        let n = found.map_or(0, |g| g.sessions);
        if let Some(g) = found {
            ensure!(
                g.current && g.dbnum == dbnum && g.source_key == source_key,
                "只读世代或源库身份错误"
            );
            if g.last_sesno == sesno {
                let existing = single_string(
                    &mut self.db,
                    &format!(
                        "SELECT digest FROM hist.sessions WHERE generation={id} AND sesno={sesno}"
                    ),
                )?;
                ensure!(existing == digest, "同一保存内容不同，须建立新世代");
                return Ok(());
            }
            ensure!(
                g.last_sesno < sesno && frame["previous"] == g.last_sesno,
                "保存链缺口"
            );
            for site in &g.sites {
                sites.insert(
                    site["refno"].as_str().context("无效站点")?.to_string(),
                    site.clone(),
                );
            }
        } else {
            ensure!(frame["previous"].is_null(), "新世代须从第一条保存开始");
        }
        for node in frame["nodes"].as_array().context("无历史树")? {
            if node["noun"] == "SITE" {
                let k = node["refno"].as_str().context("无站点参考号")?;
                sites.insert(
                    k.to_string(),
                    json!({"refno":k,"name":node["name"].as_str().unwrap_or(k),"noun":"SITE"}),
                );
            }
        }
        ensure!(
            frame["meshes"]
                .as_array()
                .context("缺少网格")?
                .iter()
                .all(|k| k.as_str().is_some_and(|k| meshes.contains_key(k))),
            "网格没有完整落盘"
        );
        let full = n % checkpoint.max(1) == 0 || prior.is_none();
        if !full {
            let p = prior.context("缺少前驱")?;
            ensure!(
                p["sesno"] == frame["previous"] && p["dbnum"] == dbnum,
                "前驱版本不匹配"
            );
            ensure!(
                single_string(
                    &mut self.db,
                    &format!(
                        "SELECT digest FROM hist.sessions WHERE generation={id} AND sesno={}",
                        session_number(p, "sesno")?
                    )
                )? == canonical_digest(p)?,
                "前驱快照不符"
            );
        }
        let mut staged =
            stage::Staging::prepare(&self.root, if full { None } else { prior }, frame, meshes)?;
        let revision = literal(&Self::revision(generation, n + 1, sesno));
        let first = found.map_or(sesno, |g| g.first_sesno);
        let previous = found.map_or_else(|| "NULL".to_string(), |g| g.last_sesno.to_string());
        let sites = literal(&serde_json::to_string(
            &sites.into_values().collect::<Vec<_>>(),
        )?);
        let text = |key: &str| {
            frame[key]
                .as_str()
                .map(literal)
                .unwrap_or_else(|| "NULL".into())
        };
        let author = text("user");
        let time = text("session_time");
        let comment = text("comment");
        let changes = frame["changes"].as_array().context("缺失变化列表")?;
        let source = literal(source_key);
        let frozen = literal(source_revision);
        let deps = literal(&frame["sources"].to_string());
        let proof = literal(&frame["snapshot"].to_string());
        let head = if let Some(g) = found {
            single_string(
                &mut self.db,
                &format!(
                    "SELECT prefix_digest FROM hist.source_dependencies WHERE generation={id} AND sesno={}",
                    g.last_sesno
                ),
            )?
        } else {
            String::new()
        };
        let seal = canonical_digest(&json!([
            generation,
            head,
            n,
            sesno,
            digest,
            frame["snapshot"],
            frame["sources"]
        ]))?;
        let logical_bytes = staged.bytes();
        for (key, value) in meshes {
            self.registry.check(key, value)?;
        }
        self.db.transaction(|db|{
            if n==0 {db.exec(&format!("UPDATE hist.source_generations SET current=false WHERE dbnum={dbnum} AND current"))?;}
            else{db.exec(&format!("DELETE FROM hist.source_generations WHERE generation={id}"))?;}
            db.exec(&format!("INSERT INTO hist.source_generations VALUES ({dbnum},{id},{source},true,{first},{sesno},{},{revision},{frozen},{sites})",n+1))?;
            db.exec(&format!("INSERT INTO hist.sessions VALUES ({id},{n},{sesno},{previous},{time},{author},{comment},{},'{}',{frozen})",changes.len(),digest))?;
            staged.publish(db,&id,n,sesno,full)?;
            db.exec(&format!("INSERT INTO hist.source_dependencies VALUES ({id},{sesno},{deps},{proof},'{seal}')"))?;
            db.exec(&format!("INSERT INTO hist.archive_batches VALUES ({id},{sesno},{revision},current_timestamp,{logical_bytes})"))?;
            Ok(())
        })?;
        self.registry.archive(meshes)
    }

    pub fn load(&mut self, generation: &str, sesno: u32) -> Result<Value> {
        let g = literal(generation);
        let frame = stage::load_parts(&mut self.db, generation, sesno, true, None)?;
        let digest = single_string(
            &mut self.db,
            &format!("SELECT digest FROM hist.sessions WHERE generation={g} AND sesno={sesno}"),
        )?;
        ensure!(digest == canonical_digest(&frame)?, "历史保存校验失败");
        Ok(frame)
    }
    pub fn verify(&mut self, generation: &str) -> Result<usize> {
        let g = literal(generation);
        let sessions = self.chain(generation)?;
        ensure!(!sessions.is_empty(), "不存在的归档世代");
        let mut previous = Value::Null;
        let mut registered: BTreeMap<u32, std::collections::BTreeSet<String>> = BTreeMap::new();
        for r in self.db.rows(&format!(
            "SELECT sesno::VARCHAR || ':' || mesh_id FROM hist.mesh_assets WHERE generation={g}"
        ))? {
            let (n, key) = r.split_once(':').context("网格登记损坏")?;
            ensure!(
                registered.entry(n.parse()?).or_default().insert(key.into()),
                "重复网格登记 {key}"
            );
        }
        let proofs = if self.schema_version == 4 {
            let v = self.proofs(generation)?;
            ensure!(v.len() == sessions.len(), "保存来源证明不完整");
            Some(v)
        } else {
            None
        };
        for (i, s) in sessions.iter().enumerate() {
            let f = self
                .load(generation, *s)
                .with_context(|| format!("回读保存 {s}"))?;
            if let Some(rows) = &proofs {
                aios_database::history::archive_capture::validate_proof(&f)?;
                ensure!(rows[i] == f["snapshot"], "保存 {s} 的来源记录与帧不一致");
            }
            ensure!(f["previous"] == previous, "历史保存前驱不连续");
            let keys = f["meshes"]
                .as_array()
                .context("缺少网格清单")?
                .iter()
                .map(|v| v.as_str().map(str::to_owned).context("错误的网格引用"))
                .collect::<Result<std::collections::BTreeSet<_>>>()?;
            ensure!(
                keys == registered.remove(s).unwrap_or_default(),
                "保存 {s} 的网格清单与登记不符"
            );
            let mut actual = std::collections::BTreeSet::new();
            for unit in f["units"].as_array().context("缺少单元")? {
                let geo = &unit["geometry"];
                ensure!(
                    geo["unit_refno"] == unit["unit_refno"] && geo["stats"]["failed"] == 0,
                    "保存 {s} 单元几何损坏"
                );
                actual.extend(super::integrity::mesh_keys(geo)?);
            }
            ensure!(keys == actual, "保存 {s} 单元与网格清单不一致");
            previous = json!(s);
        }
        ensure!(registered.is_empty(), "孤立网格登记");
        let corrupt=self.db.rows(&format!("SELECT s.sesno FROM hist.sessions s LEFT JOIN hist.element_changes e USING(generation,sesno) WHERE s.generation={g} GROUP BY s.sesno,s.change_count HAVING count(e.ordinal)<>s.change_count OR count(e.ordinal)<>count(DISTINCT e.ordinal)"))?;
        ensure!(corrupt.is_empty(), "历史变化明细不一致");
        for row in self.db.rows(&format!(
            "SELECT DISTINCT mesh_id||':'||digest FROM hist.mesh_assets WHERE generation={g}"
        ))? {
            let (key, digest) = row.split_once(':').context("缺少网格摘要")?;
            ensure!(
                valid_mesh(key)
                    && self
                        .root
                        .join("meshes")
                        .join(format!("{key}.mesh"))
                        .symlink_metadata()?
                        .is_file()
                    && hash(&fs::read(
                        self.root.join("meshes").join(format!("{key}.mesh"))
                    )?) == digest,
                "网格校验失败"
            );
        }
        Ok(sessions.len())
    }
}
#[cfg(test)]
pub(super) fn example(mut f: Value) -> Value {
    let n = f["sesno"].clone();
    let identity = "a".repeat(64);
    f["sources"] = json!({});
    f["source_identity"] = json!(identity);
    f["generator"] = json!("fixture");
    f["comparison_schema"] = json!(2);
    f["snapshot"] = json!({"primary":8000,"at":n,"dict_order":[],"inputs":{"8000":{"kind":"DESI","session":n,"identity":identity}},"generator":"fixture","unit_types":["EQUI"]});
    f
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "AIOS_DUCKDB_DIR"]
    fn roundtrip_isolated_generations() -> Result<()> {
        let bin = runtime()?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("history");
        let id = crate::ServiceIdentity::new("AMS", "ALL", "1516");
        let mut db = Store::open(&root, &bin, Some(&id))?;
        assert!(Store::open(&root, &bin, Some(&id)).is_err());
        let a = example(
            json!({"format":1,"previous":null,"sesno":5,"dbnum":8000,"nodes":[{"refno":"24384_22399","name":"P'号","noun":"SITE"}],"units":[],"attributes":{},"changes":[],"meshes":[],"revision":"one"}),
        );
        let mut b = a.clone();
        b["sesno"] = json!(7);
        b = example(b);
        b["previous"] = json!(5);
        b["comment"] = json!("上下班 ' 授权");
        b["changes"] =
            json!([{"kind":"modified","refno":"24384_22399","noun":"SITE","name":"P'号"}]);
        b["nodes"][0]["name"] = json!("新名");
        let meshes = BTreeMap::new();
        db.put("g1", "source", &a, None, &meshes, 50)?;
        db.put("g1", "source", &b, Some(&a), &meshes, 50)?;
        db.put("g1", "source", &b, Some(&a), &meshes, 50)?;
        assert_eq!(stage::load_parts(&mut db.db, "g1", 5, true, None)?, a);
        assert_eq!(stage::load_parts(&mut db.db, "g1", 7, true, None)?, b);
        assert_eq!(db.verify("g1")?, 2);
        assert_eq!(db.load("g1", 7)?, b);
        b["comment"] = json!("同会话换代");
        assert!(db.put("g1", "source", &b, Some(&a), &meshes, 50).is_err());
        db.put("g2", "other", &a, None, &meshes, 50)?;
        db.put("g2", "other", &b, Some(&a), &meshes, 50)?;
        drop(db);
        let mut db = Store::open(&root, &bin, None)?;
        assert_eq!(db.verify("g1")?, 2);
        assert_ne!(db.load("g1", 7)?, db.load("g2", 7)?);
        assert!(db.generations()?[0].current);
        assert!(!db.generations()?[1].current);
        Ok(())
    }
}
impl Store {
    pub fn timeline(
        &mut self,
        g: &Generation,
        attribute_ref: Option<&str>,
    ) -> Result<std::sync::Arc<BTreeMap<u32, std::sync::Arc<Value>>>> {
        use std::sync::Arc;
        let key = literal(&g.generation);
        let limit = g.sessions;
        let cache_key = format!("{}:{}", g.revision, attribute_ref.unwrap_or(""));
        if let Some(hit) = self.timeline_cache.iter().find(|(k, _)| k == &cache_key) {
            return Ok(hit.1.clone());
        }
        let headers=self.db.rows(&format!("SELECT to_json(struct_pack(sesno:=s.sesno,previous:=s.previous,session_time:=s.session_time,author:=s.author,comment:=s.comment,change_count:=s.change_count,pins:=d.source_pins)) FROM hist.sessions s JOIN hist.source_dependencies d USING (generation,sesno) WHERE s.generation={key} AND chain_pos<{limit} ORDER BY chain_pos"))?;
        ensure!(headers.len() == limit, "归档保存记录不完整");
        let mut out = BTreeMap::new();
        let filter = attribute_ref
            .map(|k| format!(" AND refno={}", literal(k)))
            .unwrap_or_default();
        let projection = if attribute_ref.is_some() {
            "details"
        } else {
            "summary"
        };
        let changes=self.db.rows(&format!("SELECT sesno::VARCHAR || ':' || {projection} FROM hist.element_changes WHERE generation={key} AND sesno<={} {filter} ORDER BY sesno,ordinal",g.last_sesno))?;
        let mut by_session: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
        for entry in changes {
            let (n, row) = entry.split_once(':').context("归档变化格式异常")?;
            by_session
                .entry(n.parse()?)
                .or_default()
                .push(serde_json::from_str(row)?);
        }
        for raw in headers {
            let mut row: Value = serde_json::from_str(&raw)?;
            let n = session_number(&row, "sesno")?;
            let count = row["change_count"].as_u64().context("变更计数缺失")? as usize;
            let entries = by_session.remove(&n).unwrap_or_default();
            ensure!(
                attribute_ref.is_some() || entries.len() == count,
                "归档变化明细不完整"
            );
            row["format"] = json!(1);
            row["dbnum"] = json!(g.dbnum);
            row["user"] = row["author"].take();
            row["changes"] = Value::Array(entries);
            row["sources"] = serde_json::from_str(row["pins"].as_str().context("缺少跨库锚点")?)?;
            out.insert(n, Arc::new(row));
        }
        ensure!(by_session.is_empty(), "存在孤立归档变化");
        let out = Arc::new(out);
        while self.timeline_cache.len() >= 4 {
            self.timeline_cache.pop_front();
        }
        self.timeline_cache.push_back((cache_key, out.clone()));
        Ok(out)
    }
}

/// Keep source ingestion and the OS running even if a large archive fills the volume.
pub(super) fn check_capacity(root: &Path) -> Result<()> {
    let min = std::env::var("AIOS_HISTORY_MIN_FREE_MIB")
        .ok()
        .map(|v| v.parse::<u64>())
        .transpose()?
        .unwrap_or(4096)
        .max(512);
    let bytes = available_bytes(root)?;
    ensure!(
        bytes / (1024 * 1024) >= min,
        "归档卷可用容量 {} MiB，低于保留量 {min} MiB，已在会话边界停止",
        bytes / (1024 * 1024)
    );
    Ok(())
}
fn available_bytes(root: &Path) -> Result<u64> {
    // Canonicalize first (follow junctions), then remove the Windows verbatim
    // prefix. sysinfo reports ordinary drive/UNC mount points.
    let real = PathBuf::from(super::engine::native_path(&root.canonicalize()?)?);
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| real.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().components().count())
        .map(|d| d.available_space())
        .context("无法确定归档卷可用空间")
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;
    #[test]
    #[ignore = "full private AMS copy; set AIOS_HISTORY_ACCEPTANCE_ROOT to a directory inside TEMP"]
    fn verify_private_ams_backup_end_to_end() -> Result<()> {
        let path = PathBuf::from(
            std::env::var_os("AIOS_HISTORY_ACCEPTANCE_ROOT")
                .context("需提供独立的 AMS 验收目录")?,
        )
        .canonicalize()?;
        let temp = std::env::temp_dir().canonicalize()?;
        ensure!(
            path.starts_with(&temp) && path != temp,
            "仅可验证临时目录中的私有副本"
        );
        let rt = runtime()?;
        let original = Store::open(&path, &rt, None)?;
        let identity = original.identity.clone();
        drop(original);
        let mut source = Store::open(&path, &rt, Some(&identity))?;
        let active = source
            .generations()?
            .into_iter()
            .find(|g| g.dbnum == 8000 && g.current)
            .context("找不到 AMS 8000 的当前世代")?;
        ensure!(active.sessions == 1214, "需要完整的 1214 次保存");
        let chain = source.chain(&active.generation)?;
        ensure!(
            chain.len() == active.sessions && chain.last() == Some(&active.last_sesno),
            "源保存链不连续"
        );
        println!("verify original {}", chain.len());
        assert_eq!(source.verify(&active.generation)?, chain.len());
        // Use the actual maintenance implementation; any backup belongs
        // exclusively to this test and is released on both success and error.
        let scratch = tempfile::tempdir_in(&temp)?;
        let meshes = scratch.path().join("meshes");
        fs::create_dir(&meshes)?;
        for item in fs::read_dir(path.join("meshes"))? {
            let item = item?;
            if item.file_type()?.is_file() {
                fs::copy(item.path(), meshes.join(item.file_name()))?;
            }
        }
        source.root = scratch.path().to_path_buf();
        println!("backing up {}", active.generation);
        source.backup()?;
        drop(source);
        let backup = fs::read_dir(scratch.path().join("backups"))?
            .next()
            .context("未创建备份")??
            .path();
        ensure!(
            fs::read(backup.join("complete"))? == super::super::maintenance::BACKUP_MARKER,
            "备份尚未完成"
        );
        let mut restored = Store::open(&backup, &rt, None)?;
        ensure!(
            restored.identity == identity && restored.chain(&active.generation)? == chain,
            "备份身份或保存链改变"
        );
        println!("verify restored {}", chain.len());
        assert_eq!(restored.verify(&active.generation)?, chain.len());
        Ok(())
    }

    #[test]
    fn capacity_uses_resolved_volume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let nested = dir.path().join("历史 archive");
        fs::create_dir(&nested)?;
        assert!(available_bytes(&nested.canonicalize()?)? > 0);
        assert!(available_bytes(&nested.join("missing")).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "AIOS_DUCKDB_DIR"]
    fn restore_and_check_archive_backup() -> Result<()> {
        let rt = runtime()?;
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().join("local archive");
        let id = crate::ServiceIdentity::new("AMS", "ALL", "1516");
        let mut db = Store::open(&base, &rt, Some(&id))?;
        let unit = example(
            json!({"format":1,"dbnum":8000,"sesno":5,"previous":null,"revision":"r5","meshes":["test"],"nodes":[{"refno":"24384_22399","noun":"SITE","name":"站点"}],"changes":[{"refno":"24384_22399","kind":"added","noun":"SITE","delta":[{"name":"COMMENT","before":null,"after":"X"}]}],"units":[{"unit_refno":"24384_22399","geometry":{"unit_refno":"24384_22399","stats":{"failed":0},"instances":[{"mesh_id":"test"}],"tubes":[]}}],"attributes":{"24384_22399":{"rows":"[]","complete":true}}}),
        );
        fs::write(tmp.path().join("test.mesh"), b"sample mesh")?;
        let m = stage_meshes(&base, tmp.path(), &unit)?;
        db.put("trial", "src", &unit, None, &m, 50)?;
        let g = db.generations()?.remove(0);
        let timeline = db.timeline(&g, None)?;
        assert!(timeline[&5]["changes"][0].get("delta").is_none());
        assert_eq!(
            db.timeline(&g, Some("24384_22399"))?[&5]["changes"][0]["delta"][0]["after"],
            "X"
        );
        db.enable(8000)?;
        db.enable(8000)?;
        assert_eq!(db.subscriptions()?.len(), 1);
        db.compact()?;
        db.backup()?;
        let dir = fs::read_dir(base.join("backups"))?.next().unwrap()?.path();
        ensure!(dir.join("complete").is_file(), "没有备份完成标志");
        let mut restored = Store::open(&dir, &rt, None)?;
        assert_eq!(restored.verify("trial")?, 1);
        assert_eq!(restored.load("trial", 5)?, unit);
        fs::write(dir.join("meshes/test.mesh"), b"changed")?;
        assert!(restored.verify("trial").is_err());
        assert_eq!(db.verify("trial")?, 1);
        Ok(())
    }
}

#[cfg(test)]
mod point_tests {
    use super::*;
    #[test]
    #[ignore = "AIOS_DUCKDB_DIR"]
    fn point_lookup_after_deletion_and_new_checkpoint() -> Result<()> {
        let rt = runtime()?;
        let dir = tempfile::tempdir()?;
        let id = crate::ServiceIdentity::new("AMS", "ALL", "1516");
        let mut db = Store::open(dir.path(), &rt, Some(&id))?;
        let mesh = BTreeMap::new();
        let a = example(
            json!({"format":1,"dbnum":8000,"sesno":10,"previous":null,"nodes":[{"refno":"24384_1","noun":"EQUI"},{"refno":"24384_2","unit":"24384_1","noun":"BOX"},{"refno":"24384_3","noun":"BRAN"}],"units":[],"changes":[],"attributes":{"24384_2":{"rows":"[]","complete":true}},"revision":"a","meshes":[]}),
        );
        let mut b = a.clone();
        b["sesno"] = json!(13);
        b = example(b);
        b["previous"] = json!(10);
        b["changes"] = json!([{"refno":"24384_2","kind":"modified"}]);
        let mut c = b.clone();
        c["sesno"] = json!(15);
        c = example(c);
        c["previous"] = json!(13);
        c["nodes"].as_array_mut().unwrap().remove(1);
        c["attributes"] = json!({});
        c["changes"] = json!([{"refno":"24384_2","kind":"deleted"}]);
        db.put("g", "x", &a, None, &mesh, 2)?;
        db.put("g", "x", &b, Some(&a), &mesh, 2)?;
        db.put("g", "x", &c, Some(&b), &mesh, 2)?;
        let prev = stage::load_element(&mut db.db, "g", 13, "24384_2")?;
        assert_eq!(prev["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(prev["attributes"], a["attributes"]);
        assert_eq!(prev["changes"], b["changes"]);
        let now = stage::load_element(&mut db.db, "g", 15, "24384_2")?;
        assert_eq!(now["nodes"], json!([]));
        assert_eq!(now["attributes"], json!({}));
        assert_eq!(db.verify("g")?, 3);
        Ok(())
    }
}

#[cfg(test)]
mod pilot_tests {
    use super::*;
    use crate::history_archive::{backup_archive, restore_archive, verify_archive};

    fn sample() -> Value {
        example(
            json!({"format":1,"dbnum":8000,"sesno":1,"previous":null,"nodes":[],"units":[],"attributes":{},"changes":[],"meshes":[],"revision":"r"}),
        )
    }

    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    fn verify_subscriptions_and_legacy_restore() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("online");
        let backup = tmp.path().join("copy");
        let restored = tmp.path().join("restored");
        let id = crate::ServiceIdentity::new("TEST", "ALL", "n");
        let mut db = Store::open(&root, &runtime()?, Some(&id))?;
        db.put("g", "src", &sample(), None, &BTreeMap::new(), 50)?;
        db.enable(8000)?;
        db.enable(7997)?;
        drop(db);
        let actual = backup_archive(&root, &backup)?;
        assert_eq!(actual["subscriptions"], json!([7997, 8000]));
        let file = backup.join("backup.json");
        let mut manifest = actual.clone();
        manifest["subscriptions"] = json!([8000]);
        fs::write(&file, serde_json::to_vec(&manifest)?)?;
        assert!(verify_archive(&backup).is_err());
        assert!(restore_archive(&backup, &restored).is_err());
        assert!(!restored.exists());
        manifest.as_object_mut().unwrap().remove("subscriptions");
        fs::write(&file, serde_json::to_vec(&manifest)?)?;
        assert!(verify_archive(&backup).is_err());
        fs::write(backup.join("complete"), b"v4")?;
        assert_eq!(verify_archive(&backup)?["subscriptions_verified"], false);
        let result = restore_archive(&backup, &restored)?;
        assert_eq!(result["subscriptions_verified"], false);
        assert_eq!(verify_archive(&restored)?["subscriptions"], json!([]));
        assert_eq!(verify_archive(&root)?["subscriptions"], json!([7997, 8000]));
        Ok(())
    }

    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    fn full_backup_checks_non_current_and_cold_restore() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("原始");
        let backup = tmp.path().join("backup");
        let dest = tmp.path().join("restore");
        let id = crate::ServiceIdentity::new("TEST", "ALL", "n");
        let mut store = Store::open(&root, &runtime()?, Some(&id))?;
        for name in ["old", "current"] {
            store.put(name, "src", &sample(), None, &BTreeMap::new(), 50)?;
        }
        drop(store);
        let report = verify_archive(&root)?;
        assert_eq!(report["sessions"], 2);
        assert_eq!(backup_archive(&root, &backup)?, report);
        assert!(backup_archive(&root, &backup).is_err());
        assert!(restore_archive(&backup, &root).is_err());
        assert_eq!(restore_archive(&backup, &dest)?, report);
        assert_eq!(verify_archive(&dest)?, report);
        let mut restored = Store::open(&dest, &runtime()?, Some(&id))?;
        assert!(
            restored
                .db
                .rows("SELECT cache_key FROM hist.on_demand_history")?
                .is_empty()
        );
        restored.db.exec(
            "UPDATE hist.source_dependencies SET prefix_digest='broken' WHERE generation='old'",
        )?;
        drop(restored);
        let bad = tmp.path().join("corrupt");
        assert!(backup_archive(&dest, &bad).is_err());
        assert!(!bad.join("complete").exists());
        fs::remove_file(backup.join("complete"))?;
        assert!(restore_archive(&backup, &bad).is_err());
        assert_eq!(verify_archive(&root)?, report);
        Ok(())
    }

    #[test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    fn legacy_is_read_only_and_missing_mesh_registration_is_fatal() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("v3");
        let id = crate::ServiceIdentity::new("TEST", "ALL", "n");
        let mut db = Store::open(&root, &runtime()?, Some(&id))?;
        let mut row = sample();
        row["meshes"] = json!(["mesh1"]);
        row["units"] = json!([{"unit_refno":"24384_9","geometry":{"unit_refno":"24384_9","stats":{"failed":0},"instances":[{"mesh_id":"mesh1"}],"tubes":[]}}]);
        fs::write(root.join("meshes/mesh1.mesh"), b"mesh")?;
        db.put(
            "g",
            "src",
            &row,
            None,
            &BTreeMap::from([("mesh1".into(), hash(b"mesh"))]),
            50,
        )?;
        db.verify("g")?;
        db.db.exec("DELETE FROM hist.mesh_assets")?;
        assert!(db.verify("g").is_err());
        db.db
            .exec("UPDATE hist.archive_identity SET schema_version=3")?;
        drop(db);
        fs::remove_file(root.join("archive-v4"))?;
        let path = root.join("history.ducklake");
        let before = hash(&fs::read(&path)?);
        assert!(Store::open(&root, &runtime()?, Some(&id)).is_err());
        assert_eq!(Store::open(&root, &runtime()?, None)?.schema_version, 3);
        assert_eq!(before, hash(&fs::read(path)?));
        Ok(())
    }
}
