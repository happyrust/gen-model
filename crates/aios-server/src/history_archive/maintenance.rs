//! Offline maintenance operates on business tables, never by copying a live catalog/WAL.
use super::{
    engine::literal,
    store::{self, Generation, Store, unique},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::Path,
};

pub(super) const BACKUP_MARKER: &[u8] = b"v4:subscriptions";

pub(super) fn project_sessions(generations: &[Generation]) -> Result<usize> {
    generations.iter().try_fold(0usize, |n, g| {
        n.checked_add(g.sessions).context("工程保存数溢出")
    })
}

fn stamp(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut f = File::create_new(dir.join(name))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

impl Store {
    fn report(&mut self) -> Result<Value> {
        let generations = self.generations()?;
        ensure!(
            !generations.is_empty(),
            "无已发布世代，按需缓存不是完整归档"
        );
        let mut seen = BTreeSet::new();
        let mut current = BTreeSet::new();
        let mut dbs = BTreeSet::new();
        let mut rows = vec![];
        let total = project_sessions(&generations)?;
        for gen_row in generations {
            let k = &gen_row.generation;
            ensure!(seen.insert(k.clone()), "重复世代 {k}");
            dbs.insert(gen_row.dbnum);
            if gen_row.current {
                ensure!(current.insert(gen_row.dbnum), "同库有多个当前世代");
            }
            let chain = self.chain(k)?;
            ensure!(
                chain.len() == gen_row.sessions
                    && chain.first() == Some(&gen_row.first_sesno)
                    && chain.last() == Some(&gen_row.last_sesno)
                    && chain.windows(2).all(|p| p[0] < p[1])
                    && gen_row.revision == Store::revision(k, chain.len(), gen_row.last_sesno),
                "世代 {k} 的保存范围或修订不一致"
            );
            let id = literal(k);
            let records = self.db.rows(&format!(
                "SELECT to_json(struct_pack(pos:=s.chain_pos, n:=s.sesno, prev:=s.previous,
                digest:=s.digest, rev:=b.revision, pins:=d.source_pins, full_frame:=c.is_full))
                FROM hist.sessions s JOIN hist.archive_batches b USING(generation,sesno)
                JOIN hist.source_dependencies d USING(generation,sesno)
                JOIN hist.model_checkpoints c USING(generation,sesno,chain_pos)
                WHERE s.generation={id} ORDER BY s.chain_pos"
            ))?;
            ensure!(
                records.len() == chain.len(),
                "世代 {k} 缺少发布、检查点或依赖记录"
            );
            for (i, line) in records.iter().enumerate() {
                let row: Value = serde_json::from_str(line)?;
                ensure!(
                    row["pos"] == i
                        && row["n"] == chain[i]
                        && (i > 0 || row["full_frame"] == true)
                        && row["prev"] == json!(i.checked_sub(1).map(|p| chain[p]))
                        && row["rev"] == Store::revision(k, i + 1, chain[i]),
                    "世代 {k} 第 {i} 个保存不连续"
                );
            }
            let checked = self.verify(k).with_context(|| format!("校验世代 {k}"))?;
            let assets=self.db.rows(&format!("SELECT DISTINCT mesh_id||':'||digest AS item FROM hist.mesh_assets WHERE generation={id} ORDER BY item"))?;
            rows.push(json!({"generation":k,"dbnum":gen_row.dbnum,"current":gen_row.current,
                "first":gen_row.first_sesno,"last":gen_row.last_sesno,"sessions":checked,
                "meshes":assets.len(),"chain":chain,"digest":store::hash(&serde_json::to_vec(&(records,assets,&gen_row))?)}));
            ensure!(checked == gen_row.sessions, "归档保存数不一致");
        }
        ensure!(current == dbs, "有库缺少当前世代");
        for name in [
            "sessions",
            "model_checkpoints",
            "archive_batches",
            "source_dependencies",
            "mesh_assets",
            "element_changes",
            "attribute_changes",
            "hierarchy_changes",
            "model_instances",
        ] {
            let link = if name == "sessions" {
                "hist.source_generations g USING(generation) WHERE g.generation IS NULL"
            } else {
                "hist.sessions g USING(generation,sesno) WHERE g.generation IS NULL"
            };
            ensure!(
                self.db
                    .rows(&format!(
                        "SELECT 1 FROM hist.{name} a LEFT JOIN {link} LIMIT 1"
                    ))?
                    .is_empty(),
                "孤立表记录 {name}"
            );
        }
        let mut report = json!({"ok":true,"schema_version":self.schema_version,"legacy_unverified":self.schema_version==3,
            "project":self.identity.project,"mdb":self.identity.mdb,"namespace":self.identity.namespace,
            "generations":rows,"sessions":total});
        if self.schema_version == 4 {
            report["subscriptions"] = json!(self.subscriptions()?);
        }
        Ok(report)
    }

    fn checked_report(&mut self) -> Result<Value> {
        let mut report = self.report()?;
        let file = self.root.join("backup.json");
        if !file.try_exists()? {
            return Ok(report);
        }
        let saved: Value = serde_json::from_slice(&fs::read(file)?)?;
        if saved.get("subscriptions").is_none() {
            let label = fs::read(self.root.join("complete"))?;
            ensure!(
                !label.is_empty()
                    && label
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                "备份清单缺少订阅证据"
            );
            let mut legacy = report.clone();
            legacy
                .as_object_mut()
                .context("归档报告无效")?
                .remove("subscriptions");
            ensure!(legacy == saved, "旧备份清单不一致");
            report["subscriptions_verified"] = json!(false);
        } else {
            ensure!(
                fs::read(self.root.join("complete"))? == BACKUP_MARKER && report == saved,
                "备份清单与实际内容不一致"
            );
        }
        Ok(report)
    }

    fn copy_verified(&mut self, out: &Path, backup: bool) -> Result<Value> {
        ensure!(self.schema_version == 4, "旧版归档只读保留，不允许迁移");
        let mut report = self.checked_report()?;
        let legacy = report.get("subscriptions_verified") == Some(&Value::Bool(false));
        if legacy {
            ensure!(!backup, "旧备份订阅未核验，请先恢复到新目录");
            report
                .as_object_mut()
                .context("归档报告无效")?
                .remove("subscriptions_verified");
            report["subscriptions"] = json!([]);
        }
        let parent = out.parent().context("目标目录无上级目录")?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        }
        .canonicalize()?;
        ensure!(
            !parent.starts_with(&self.root) || parent == self.root.join("backups"),
            "不能覆盖或嵌套源目录"
        );
        let out = parent.join(out.file_name().context("需要新的目标目录")?);
        store::check_capacity(&parent)?;
        fs::create_dir(&out).context("目标必须是不存在的新目录")?;
        stamp(&out, ".incomplete", b"unpublished")?;
        self.copy_tables(&out)?;
        if !backup {
            // Restored projects start with an empty cache. Never import on-demand rows.
            let mut engine = super::engine::Engine::open(&store::runtime()?, &out, false)?;
            engine.exec(include_str!("schema.sql"))?;
            if legacy {
                engine.exec("DELETE FROM hist.archive_enabled")?;
            }
        }
        let mut restored =
            Store::open_inner(&out, &store::runtime()?, None).context("打开复制副本失败")?;
        ensure!(
            restored.report().context("副本重开校验失败")? == report,
            "备份回读与来源不一致"
        );
        drop(restored);
        if backup {
            stamp(&out, "backup.json", &serde_json::to_vec(&report)?)?;
            stamp(&out, "complete", BACKUP_MARKER)?;
        } else {
            stamp(&out, "archive-v4", b"4")?;
        }
        fs::remove_file(out.join(".incomplete"))?;
        #[cfg(unix)]
        File::open(&out)?.sync_all()?;
        if legacy {
            report["subscriptions_verified"] = json!(false);
        }
        Ok(report)
    }
    pub(super) fn backup(&mut self) -> Result<()> {
        store::check_capacity(&self.root)?;
        let backup = self.root.join("backups").join(unique());
        fs::create_dir_all(backup.parent().context("缺少备份上级目录")?)?;
        self.copy_verified(&backup, true)?;
        Ok(())
    }

    fn copy_tables(&mut self, backup: &Path) -> Result<()> {
        let uri = literal(&format!(
            "ducklake:{}",
            super::engine::native_path(&backup.join("history.ducklake"))?
        ));
        self.db.exec(&format!("ATTACH {uri} AS saved"))?;
        // Bound the JSON materialized per statement under DuckDB’s 768 MiB limit.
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
        fs::create_dir_all(&dest)?;
        for k in self
            .db
            .rows("SELECT DISTINCT mesh_id FROM hist.mesh_assets")?
        {
            ensure!(store::valid_mesh(&k), "非法资产标识");
            let name = format!("{k}.mesh");
            let target = dest.join(&name);
            fs::copy(self.root.join("meshes").join(&name), &target)?;
            fs::OpenOptions::new()
                .write(true)
                .open(target)?
                .sync_all()?;
        }

        Ok(())
    }
}

pub fn verify_archive(root: &Path) -> Result<Value> {
    Store::open(root, &store::runtime()?, None)?.checked_report()
}
pub fn backup_archive(root: &Path, out: &Path) -> Result<Value> {
    Store::open(root, &store::runtime()?, None)?.copy_verified(out, true)
}
pub fn restore_archive(backup: &Path, root: &Path) -> Result<Value> {
    ensure!(!root.try_exists()?, "恢复目标必须是不存在的新目录");
    let mut db = Store::open(backup, &store::runtime()?, None)?;
    ensure!(
        backup.join("complete").is_file() && backup.join("backup.json").is_file(),
        "仅恢复已完成的 v4 备份"
    );
    db.copy_verified(root, false)
}

/// Independent cold re-evaluation. Deliberately do not pass a predecessor
/// cache to capture(), so incremental reuse errors also fail this comparison.
pub async fn verify_source(root: &Path, dbnum: u32) -> Result<Value> {
    use aios_database::{
        e3d_direct::element_attributes::ElementAttributeProvider, history::archive_capture,
    };
    let mut db = Store::open(root, &store::runtime()?, None)?;
    ensure!(
        db.schema_version == 4,
        "旧世代缺少来源证明，不能执行来源验收"
    );
    let cfg = aios_core::get_db_option();
    let identity = crate::ServiceIdentity::new(&cfg.project_name, &cfg.mdb_name, &cfg.surreal_ns);
    ensure!(db.identity == identity, "归档与工程不一致");
    let generation = db
        .generations()?
        .into_iter()
        .find(|g| g.current && g.dbnum == dbnum)
        .context("无当前世代")?;
    let source = archive_capture::inspect(dbnum)?;
    let chain = db.chain(&generation.generation)?;
    ensure!(
        source.sessions == chain && source.generation == generation.source_key,
        "归档没有覆盖同一来源的完整保存链"
    );
    let mut report = db.report()?;
    let attributes = ElementAttributeProvider::new(&identity.project, &identity.mdb)
        .get()
        .await?;
    let mut units = 0usize;
    let mut nodes = 0usize;
    let mut meshes = BTreeSet::new();
    for (i, &at) in chain.iter().enumerate() {
        let started = std::time::Instant::now();
        let stored = db.load(&generation.generation, at)?;
        let fresh = archive_capture::capture(dbnum, at, &attributes)
            .await
            .with_context(|| format!("独立采集 {at}"))?;
        ensure!(
            fresh["revision"] == source.revision,
            "SOURCE_CHANGED: 复验源库在采集中变化"
        );
        for key in [
            "dbnum",
            "sesno",
            "previous",
            "session_time",
            "user",
            "comment",
            "source_identity",
            "generator",
            "nodes",
            "units",
            "attributes",
            "diagnostics",
            "changes",
            "meshes",
            "comparison_schema",
        ] {
            ensure!(
                stored[key] == fresh[key],
                "保存 {at} 的 {key} 与独立源采集不一致"
            );
        }
        for key in ["sources", "previous_sources"] {
            let clocks = |v: &Value| {
                v[key].as_object().map(|m| {
                    m.iter()
                        .map(|(n, x)| (n.clone(), x["sesno"].clone()))
                        .collect::<std::collections::BTreeMap<_, _>>()
                })
            };
            ensure!(
                clocks(&fresh) == clocks(&stored),
                "保存 {at} 的 {key} 时钟不一致"
            );
        }
        for (n, pin) in fresh["snapshot"]["inputs"]
            .as_object()
            .context("来源证明不完整")?
        {
            ensure!(
                stored["snapshot"]["inputs"][n] == *pin,
                "保存 {at} 库 {n} 依赖证明不一致"
            );
        }
        for key in fresh["meshes"].as_array().context("无网格清单")? {
            let key = key.as_str().context("网格标识损坏")?;
            if meshes.insert(key.to_string()) {
                let path = format!("{key}.mesh");
                ensure!(
                    fs::read(source.mesh_dir.join(&path))?
                        == fs::read(root.join("meshes").join(&path))?,
                    "保存 {at} 网格 {key} 不一致"
                );
            }
        }
        let count = |key: &str| fresh[key].as_array().map_or(0, Vec::len);
        units += count("units");
        nodes += count("nodes");
        eprintln!(
            "verified {}/{} sesno={at} nodes={} units={} meshes={} ms={}",
            i + 1,
            chain.len(),
            count("nodes"),
            count("units"),
            count("meshes"),
            started.elapsed().as_millis()
        );
    }
    ensure!(
        archive_capture::inspect(dbnum)?.revision == source.revision,
        "SOURCE_CHANGED: 复验期间来源变化"
    );
    report["source_parity"] = json!({"dbnum":dbnum,"generation":generation.generation,"saves":chain.len(),"units":units,"nodes":nodes,"meshes":meshes.len()});
    Ok(report)
}
