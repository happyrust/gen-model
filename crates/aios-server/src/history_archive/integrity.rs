//! All historical mesh consumers verify the bytes they actually deliver.
//! Immutable generations are authoritative and are never repaired here.
use super::{Archive, blocking, engine::Engine, identity, store};
use aios_database::history::{
    archive_capture::demand_source, cancel::CancelToken, realtime::query::RealtimeHistoryState,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, atomic::Ordering},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Origin {
    dbnum: u32,
    revision: String,
    unit: String,
    sesno: u32,
    generator: String,
    #[serde(default)]
    primary: Option<u32>,
    #[serde(default)]
    anchor: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Assets {
    #[serde(default)]
    pub hashes: BTreeMap<String, String>,
    pub origin: Option<Origin>,
}
impl Assets {
    pub fn anchor(&mut self, primary: u32, anchor: Option<u32>) {
        if let Some(o) = &mut self.origin {
            o.primary = Some(primary);
            o.anchor = anchor;
        }
    }
    pub fn new(
        hashes: BTreeMap<String, String>,
        dbnum: u32,
        revision: &str,
        body: &serde_json::Value,
    ) -> Result<Self> {
        let unit = body["unit_refno"].as_str().context("几何缺少单元")?;
        let sesno = u32::try_from(body["sesno"].as_u64().context("几何缺少保存")?)?;
        ensure!(sesno > 0 && body["dbnum"] == dbnum, "几何和工程库不一致");
        Ok(Self {
            hashes,
            origin: Some(Origin {
                dbnum,
                revision: revision.into(),
                unit: unit.into(),
                sesno,
                generator: identity::generator(),
                primary: None,
                anchor: None,
            }),
        })
    }
}

#[derive(Clone, Debug)]
struct Registration {
    expected: String,
    // A full archive registration always wins over demand results sharing the same key.
    immutable: bool,
    origins: Vec<Arc<Origin>>,
}

#[derive(Default)]
pub(super) struct Registry(BTreeMap<String, Registration>);

impl Registry {
    pub(super) fn load(db: &mut Engine, read_only: bool) -> Result<Self> {
        let mut registry = Self::default();
        for row in db.rows("SELECT DISTINCT mesh_id||':'||digest FROM hist.mesh_assets")? {
            let (key, digest) = row.split_once(':').context("归档网格索引格式无效")?;
            registry.insert(key, digest, None)?;
        }
        // Backups and v1 histories may have no demand table or no verified recovery context.
        if !read_only {
            let sql = "SELECT DISTINCT meshes FROM hist.on_demand_history
                     WHERE route='model/history/geometry' AND meshes LIKE '{\"hashes\":%'
                     AND sha256(payload||chr(10)||headers||chr(10)||meshes)=digest";
            for row in db.rows(sql)? {
                let entry: Assets = serde_json::from_str(&row)?;
                registry.register(&entry)?;
            }
        }
        Ok(registry)
    }

    fn insert(&mut self, key: &str, digest: &str, origin: Option<Arc<Origin>>) -> Result<()> {
        ensure!(
            store::valid_mesh(key)
                && digest.len() == 64
                && digest.bytes().all(|x| x.is_ascii_hexdigit()),
            "无效历史网格登记"
        );
        let slot = self.0.entry(key.into()).or_insert_with(|| Registration {
            expected: digest.into(),
            immutable: false,
            origins: vec![],
        });
        ensure!(slot.expected == digest, "网格摘要登记冲突 {key}");
        if let Some(src) = origin {
            if !slot.immutable
                && !slot.origins.iter().any(|old| {
                    old.dbnum == src.dbnum
                        && old.revision == src.revision
                        && old.generator == src.generator
                        && old.anchor == src.anchor
                        && old.primary == src.primary
                })
            {
                slot.origins.push(src);
            }
        } else {
            slot.immutable = true;
            slot.origins.clear()
        }
        Ok(())
    }
    pub fn register(&mut self, assets: &Assets) -> Result<()> {
        let origin = assets.origin.clone().map(Arc::new);
        for (key, digest) in &assets.hashes {
            self.insert(key, digest, origin.clone())?;
        }
        Ok(())
    }
    pub fn archive(&mut self, hashes: &BTreeMap<String, String>) -> Result<()> {
        for (key, digest) in hashes {
            self.insert(key, digest, None)?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn registered(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
    pub fn is_immutable(&self, key: &str) -> bool {
        self.0.get(key).is_some_and(|r| r.immutable)
    }
    pub fn check(&self, key: &str, expected: &str) -> Result<()> {
        ensure!(
            self.0.get(key).is_none_or(|old| old.expected == expected),
            "网格登记与来源冲突 {key}"
        );
        Ok(())
    }
}

fn verified(path: &Path, expected: &str) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(meta.is_file(), "历史网格路径不是普通文件"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let bytes = fs::read(path)?;
    Ok((!bytes.is_empty() && store::hash(&bytes) == expected).then_some(bytes))
}

fn recover(source: &Origin, key: &str, expected: &str) -> Result<Vec<u8>> {
    let (rev, dir) = demand_source(source.dbnum)?;
    ensure!(
        rev == source.revision && source.generator == identity::generator(),
        "来源修订或生成器已变化"
    );
    let path = dir.join(format!("{key}.mesh"));
    if let Some(bytes) = verified(&path, expected)? {
        return Ok(bytes);
    }
    let root = aios_database::model::service::parse_refno(&source.unit)?;
    ensure!(root.dbno() == source.dbnum, "网格与来源库不一致");
    let _permit = RealtimeHistoryState::global()
        .gate()
        .try_acquire()
        .map_err(|_| anyhow::anyhow!("历史几何计算繁忙"))?;
    let service = aios_database::history::historical_model::source_service()?;
    let primary = source.primary.unwrap_or(source.dbnum);
    ensure!(
        primary == source.dbnum || source.anchor.is_some(),
        "缺少外库修复锚点"
    );
    let mut frozen = aios_database::history::archive_capture::HistorySourceSnapshot::new(
        &service,
        primary,
        source.anchor.unwrap_or(source.sesno),
    )?;
    let response = frozen.compute(
        &service,
        source.dbnum,
        source.sesno,
        root,
        &CancelToken::new(),
    )?;
    frozen.proof()?;
    let result: serde_json::Value = serde_json::from_slice(&response.body)?;
    ensure!(
        result["stats"]["failed"] == 0 && mesh_keys(&result)?.contains(key),
        "重建未产生目标网格"
    );
    verified(&path, expected)?.context("重新生成网格与原登记摘要不同")
}

impl Archive {
    pub(super) async fn mesh(self: &Arc<Self>, key: &str) -> Result<Option<(Vec<u8>, bool)>> {
        ensure!(store::valid_mesh(key), "非法网格标识");
        let lease = self.demand.gate(&format!("mesh/{key}")).lock_owned().await;
        let archive = self.clone();
        let key = key.to_owned();
        blocking(move || {
            let _lease = lease;
            let Some(reg) = archive.lock_store()?.registry.0.get(&key).cloned() else {
                return Ok(None);
            };
            let path = archive.root.join("meshes").join(format!("{key}.mesh"));
            if let Some(bytes) = verified(&path, &reg.expected)? {
                return Ok(Some((bytes, false)));
            }
            ensure!(
                !archive.offline && !reg.immutable,
                "完整归档网格缺失或损坏 {key}"
            );
            store::check_capacity(&archive.root)?;
            for src in &reg.origins {
                let recovered = match recover(src, &key, &reg.expected) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        log::warn!(
                            "无法恢复历史网格 {key}，库 {} 保存 {}：{e:#}",
                            src.dbnum,
                            src.sesno
                        );
                        continue;
                    }
                };
                let db = archive.lock_store()?;
                let current = db.registry.0.get(&key).context("网格登记失效")?;
                ensure!(
                    !current.immutable && reg.expected == current.expected,
                    "网格归档状态已改变"
                );
                if let Some(bytes) = verified(&path, &current.expected)? {
                    return Ok(Some((bytes, false)));
                }
                store::replace_verified(&path, &recovered, &current.expected, || {
                    ensure!(
                        demand_source(src.dbnum)?.0 == src.revision,
                        "网格修复时工程修订发生变化"
                    );
                    Ok(())
                })?;
                archive.demand.repairs.fetch_add(1, Ordering::Relaxed);
                log::info!("已修复历史网格 {key}，库 {} 保存 {}", src.dbnum, src.sesno);
                return Ok(Some((recovered, true)));
            }
            bail!("历史网格缺失或损坏，无法从匹配的修订恢复 {key}")
        })
        .await
    }

    pub(super) async fn verify_meshes(
        self: &Arc<Self>,
        keys: impl IntoIterator<Item = String>,
    ) -> Result<bool> {
        let mut repaired = false;
        for key in keys {
            let (_, changed) = self.mesh(&key).await?.context("网格没有可信登记")?;
            repaired |= changed;
        }
        Ok(repaired)
    }
}

pub(super) fn mesh_keys(value: &serde_json::Value) -> Result<std::collections::BTreeSet<String>> {
    let mut keys = std::collections::BTreeSet::new();
    for kind in ["instances", "tubes"] {
        for row in value[kind].as_array().context("缺少几何明细")? {
            if kind == "tubes" && row["invalid"] == true {
                continue;
            }
            let key = row["mesh_id"].as_str().context("缺少网格标识")?;
            ensure!(store::valid_mesh(key), "非法网格标识");
            keys.insert(key.to_string());
        }
    }
    Ok(keys)
}

#[derive(Clone)]
pub(crate) struct HistoricalMeshes(Arc<Archive>);
impl HistoricalMeshes {
    pub(super) fn new(a: Arc<Archive>) -> Self {
        Self(a)
    }
    pub(crate) async fn read(&self, key: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0
            .mesh(key)
            .await
            .map(|v| v.map(|x| x.0))
            .map_err(std::io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immutable_registration_precedes_demand_and_detects_collisions() -> Result<()> {
        let mut r = Registry::default();
        let expected = store::hash(b"verified");
        let assets = Assets::new(
            BTreeMap::from([("A".into(), expected.clone())]),
            8000,
            "rev",
            &serde_json::json!({"unit_refno":"24384_2506","dbnum":8000,"sesno":711}),
        )?;
        r.register(&assets)?;
        assert!(!r.0["A"].immutable);
        r.archive(&assets.hashes)?;
        r.register(&assets)?;
        assert!(r.0["A"].immutable && r.0["A"].origins.is_empty());
        assert!(r.check("A", &store::hash(b"foreign")).is_err());
        assert!(r.insert("../bad", &expected, None).is_err());
        Ok(())
    }
    #[test]
    fn atomic_replacement_requires_both_the_recorded_hash_and_a_current_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mesh.mesh");
        let digest = store::hash(b"verified");
        fs::write(&path, b"corrupt")?;
        assert!(verified(&path, &digest)?.is_none());
        assert!(store::replace_verified(&path, b"wrong", &digest, || Ok(())).is_err());
        assert!(
            store::replace_verified(&path, b"verified", &digest, || bail!("source changed"))
                .is_err()
        );
        assert_eq!(fs::read(&path)?, b"corrupt");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        store::replace_verified(&path, b"verified", &digest, || Ok(()))?;
        assert_eq!(verified(&path, &digest)?.unwrap(), b"verified");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_link_cannot_be_read_or_replaced_as_a_verified_mesh() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("link.mesh");
        let real = dir.path().join("target.mesh");
        fs::write(&real, b"verified")?;
        std::os::unix::fs::symlink(&real, &path)?;
        let digest = store::hash(b"verified");
        assert!(verified(&path, &digest).is_err());
        assert!(store::replace_verified(&path, b"verified", &digest, || Ok(())).is_err());
        assert!(path.is_symlink());
        Ok(())
    }
}
