//! Archive state is outside the release inventory. Only replace its runtime with a complete package.
use crate::{config_apply, stackcfg, upgrade_store as store};
use deploy_dash_proto::UpgradeManifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(crate) fn configured(root: &Path) -> Result<bool, String> {
    let file = root.join("stack.toml");
    if !file.try_exists().map_err(|_| "无法确定站点配置")? {
        return Ok(false);
    }
    let cfg = stackcfg::read_toml_file(&file).ok_or("无法核对站点归档设置")?;
    Ok(stackcfg::archive_env(&cfg, stackcfg::ARCHIVE_DIR).is_some())
}

const BACKEND: &str = "bin/aios-database.exe";
const LIBRARY: &str = "bin/duckdb/duckdb.dll";
const EXTENSION: &str = "bin/duckdb/ducklake.duckdb_extension";

pub(crate) fn check_package(root: &Path, m: &UpgradeManifest) -> Result<(), String> {
    if m.release.is_none() && m.files.is_empty() && m.release_json.is_none() {
        return Ok(()); // An agent-only update does not touch the backend.
    }
    if !cfg!(windows)
        && !m
            .files
            .iter()
            .any(|f| f.path == BACKEND || f.path == LIBRARY)
    {
        return Ok(());
    }
    let bundled = m
        .files
        .iter()
        .any(|f| f.path.to_ascii_lowercase().starts_with("bin/duckdb/"));
    if !bundled && !configured(root)? {
        return Ok(());
    }
    let runtime = m
        .files
        .iter()
        .filter(|f| f.path.to_ascii_lowercase().starts_with("bin/duckdb/"));
    if runtime.count() != 2 || m.release_json.is_none() {
        return Err("历史归档需要完整的后端与 DuckLake 运行库清单".into());
    }
    for name in [BACKEND, LIBRARY, EXTENSION] {
        let entry = m
            .files
            .iter()
            .find(|f| f.path == name && f.bytes > 0)
            .ok_or("历史归档升级缺少后端或运行库")?;
        if name == BACKEND
            && !m.components.iter().any(|c| {
                c.id == "backend"
                    && !c.dirty
                    && c.path == name
                    && c.sha256 == entry.sha256
                    && c.bytes == entry.bytes
            })
        {
            return Err("归档后端与升级清单不符".into());
        }
    }
    Ok(())
}

pub(crate) fn check_files(
    root: &Path,
    m: &UpgradeManifest,
    decision: &store::Decision,
) -> Result<(), String> {
    check_package(root, m)?;
    if !m.files.iter().any(|f| f.path == LIBRARY) {
        return Ok(());
    }
    store::check_manifest_paths(m)?;
    let release = m.release_json.as_ref().ok_or("缺少归档清单")?;
    let blob = |sha: &str| store::blobs_dir(root).join(sha);
    let path = if store::release_json_sha256(root).as_ref() == Some(&release.sha256) {
        root.join("release.json")
    } else {
        blob(&release.sha256)
    };
    let bytes = std::fs::read(path).map_err(|_| "无法读取归档升级清单")?;
    if bytes.len() as u64 != release.bytes
        || crate::upgrade_apply::sha256_hex(&bytes) != release.sha256
    {
        return Err("归档升级清单已变化".into());
    }
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| "归档升级清单无效")?;
    if doc["history_runtime"]["schema_version"] != 4
        || doc["history_runtime"]["version"] != "1.5.2"
        || doc["history_runtime"]["platform"] != "windows-x64"
    {
        return Err("归档运行库版本不兼容".into());
    }
    let declared = doc["files"].as_array().ok_or("缺少归档文件清单")?;
    if declared.len() != m.files.len() {
        return Err("程序清单与交付文件数量不一致".into());
    }
    if let Some(installed) = store::installed_manifest(root) {
        for f in &installed.files {
            if matches!(f.path.as_str(), BACKEND | LIBRARY | EXTENSION) {
                store::check_no_reparse(root, &f.path)?;
                let path = store::safe_join(root, &f.path)?;
                if store::file_sha256(&path).ok().as_ref() != Some(&f.sha256) {
                    return Err("当前后端或归档运行库与本站清单不符，无法保证回退".into());
                }
            }
        }
    }
    for f in m
        .files
        .iter()
        .filter(|f| matches!(f.path.as_str(), BACKEND | LIBRARY | EXTENSION))
    {
        store::check_no_reparse(root, &f.path)?;
        let mut matches = declared.iter().filter(|row| row["path"] == f.path);
        let item = matches.next().ok_or("归档组件未列入交付清单")?;
        if matches.next().is_some()
            || item["sha256"] != f.sha256
            || item["bytes"] != f.bytes
            || decision.conflicts.contains(&f.path)
            || decision.kept_modified.contains(&f.path)
        {
            return Err("归档组件有冲突或与清单不一致，未停服".into());
        }
        let file = if decision.add.contains(&f.path) || decision.replace.contains(&f.path) {
            blob(&f.sha256)
        } else {
            store::safe_join(root, &f.path)?
        };
        if store::file_sha256(&file).ok().as_ref() != Some(&f.sha256) {
            return Err("归档组件损坏，未停服".into());
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    identity: [String; 3],
    subscriptions: BTreeSet<u32>,
    generations: BTreeMap<String, (u32, u32, u32, u64)>,
}

impl Checkpoint {
    pub(crate) fn read(port: u16, idle: bool) -> Result<Self, String> {
        let status = config_apply::archive_status(port).map_err(|e| e.to_string())?;
        if idle {
            config_apply::check_archive_idle(&status).map_err(|e| e.to_string())?;
        }
        let (code, body) = tokio::runtime::Handle::try_current()
            .map_err(|_| "无法查询归档目录")?
            .block_on(crate::server::send_backend_json(
                "GET",
                port,
                "/api/v1/history-archive/catalog",
                "",
                std::time::Duration::from_secs(10),
            ))
            .map_err(|_| "归档目录无应答")?;
        if code != 200 {
            return Err("无法核对归档工程身份".into());
        }
        let catalog: Value = serde_json::from_str(&body).map_err(|_| "无法解析归档目录")?;
        Self::parse(&status, &catalog)
    }

    pub(super) fn parse(status: &Value, catalog: &Value) -> Result<Self, String> {
        if status["enabled"] != true
            || status["offline"] != false
            || status["schema_version"] != 4
            || status["configured"] == false
            || !status["startup_error"].is_null()
            || catalog["offline"] != false
            || catalog["schema_version"] != 4
        {
            return Err("配置要求的在线历史归档没有正常启动".into());
        }
        let text = |v: &Value| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or("归档标识缺失")
        };
        let number = |v: &Value| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("归档编号无效")
        };
        let mut snapshot = Self {
            identity: [
                text(&catalog["project"])?,
                text(&catalog["mdb"])?,
                text(&catalog["namespace"])?,
            ],
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for row in status["dbnums"].as_array().ok_or("归档订阅缺失")? {
            let db = number(&row["dbnum"])?;
            if !seen.insert(db) {
                return Err("归档库号重复".into());
            }
            if row["enabled"].as_bool().ok_or("归档订阅未知")? {
                snapshot.subscriptions.insert(db);
            }
        }
        for row in catalog["generations"].as_array().ok_or("归档世代缺失")? {
            let key = text(&row["generation"])?;
            let range = (
                number(&row["dbnum"])?,
                number(&row["first_sesno"])?,
                number(&row["last_sesno"])?,
                row["sessions"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("归档保存数缺失")?,
            );
            if range.1 > range.2 || snapshot.generations.insert(key, range).is_some() {
                return Err("归档世代重复或范围无效".into());
            }
        }
        Ok(snapshot)
    }

    pub(crate) fn verify(&self, after: &Self) -> Result<(), String> {
        if self.identity != after.identity || self.subscriptions != after.subscriptions {
            return Err("历史归档工程或订阅发生变化".into());
        }
        for (key, &(db, first, last, count)) in &self.generations {
            let &(new_db, new_first, end, n) =
                after.generations.get(key).ok_or("升级后缺少原归档世代")?;
            if (db, first) != (new_db, new_first)
                || end < last
                || n < count
                || (n == count) != (end == last)
            {
                return Err("升级后归档保存范围不连续".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restart_permits_append_but_rejects_disabled_lost_history_and_wrong_site() {
        let status = json!({"enabled":true,"offline":false,"schema_version":4,"dbnums":[{"dbnum":8000,"enabled":true}]});
        let catalog = json!({"project":"AMS","mdb":"/ALL","namespace":"1516","offline":false,"schema_version":4,
            "generations":[{"dbnum":8000,"generation":"one","first_sesno":1,"last_sesno":4,"sessions":3}]});
        let before = Checkpoint::parse(&status, &catalog).unwrap();
        let mut next = catalog.clone();
        next["generations"][0]["last_sesno"] = json!(7);
        next["generations"][0]["sessions"] = json!(4);
        before
            .verify(&Checkpoint::parse(&status, &next).unwrap())
            .unwrap();
        for (field, value) in [
            ("project", json!("new")),
            ("mdb", json!("/TEST")),
            ("namespace", json!("2")),
            ("generations", json!([])),
        ] {
            let mut bad = catalog.clone();
            bad[field] = value;
            assert!(
                before
                    .verify(&Checkpoint::parse(&status, &bad).unwrap())
                    .is_err()
            );
        }
        let mut bad = status.clone();
        bad["dbnums"][0]["enabled"] = json!(false);
        assert!(
            before
                .verify(&Checkpoint::parse(&bad, &catalog).unwrap())
                .is_err()
        );
        bad["enabled"] = json!(false);
        assert!(Checkpoint::parse(&bad, &catalog).is_err());
        for (field, value) in [
            ("last_sesno", 2),
            ("sessions", 1),
            ("dbnum", 7),
            ("first_sesno", 2),
        ] {
            let mut bad = catalog.clone();
            bad["generations"][0][field] = json!(value);
            assert!(
                before
                    .verify(&Checkpoint::parse(&status, &bad).unwrap())
                    .is_err()
            );
        }
    }
}
