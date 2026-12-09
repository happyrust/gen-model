use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use aios_core::options::DbOption;
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::pdms_types::EleTreeNode;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{RefU64, RefnoEnum};
use e3d_io::db_element::DbMetadata;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const RES_TOL_MM: f64 = 0.051;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RvmCheckSection {
    #[serde(default)]
    pub e3d_launcher: Option<String>,
    #[serde(default)]
    pub work_dir: Option<String>,
    #[serde(default)]
    pub alive_timeout_secs: Option<u64>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct RvmTreeDb {
    pub dbnum: u32,
    pub db_type: String,
    pub file: PathBuf,
    pub sesno: u32,
}

pub trait RvmTreeView: Send + Sync {
    fn databases(&self) -> anyhow::Result<Vec<RvmTreeDb>>;
    fn world_of(&self, dbnum: u32) -> anyhow::Result<Option<RefU64>>;
    fn children(&self, parent: RefU64) -> anyhow::Result<Vec<EleTreeNode>>;
    fn roots(&self) -> anyhow::Result<Vec<EleTreeNode>>;
    fn ancestors(&self, start: RefU64) -> anyhow::Result<Vec<RefnoEnum>>;
    fn noun_of(&self, refno: RefU64) -> anyhow::Result<String>;
    fn name_of(&self, refno: RefU64) -> Option<String>;
    fn dbnum_of(&self, refno: RefU64) -> Option<u32>;
    fn source_metadata(&self, dbnum: u32) -> anyhow::Result<DbMetadata>;
}

impl<T: RvmTreeView + ?Sized> RvmTreeView for Arc<T> {
    fn databases(&self) -> anyhow::Result<Vec<RvmTreeDb>> { (**self).databases() }
    fn world_of(&self, dbnum: u32) -> anyhow::Result<Option<RefU64>> { (**self).world_of(dbnum) }
    fn children(&self, parent: RefU64) -> anyhow::Result<Vec<EleTreeNode>> { (**self).children(parent) }
    fn roots(&self) -> anyhow::Result<Vec<EleTreeNode>> { (**self).roots() }
    fn ancestors(&self, start: RefU64) -> anyhow::Result<Vec<RefnoEnum>> { (**self).ancestors(start) }
    fn noun_of(&self, refno: RefU64) -> anyhow::Result<String> { (**self).noun_of(refno) }
    fn name_of(&self, refno: RefU64) -> Option<String> { (**self).name_of(refno) }
    fn dbnum_of(&self, refno: RefU64) -> Option<u32> { (**self).dbnum_of(refno) }
    fn source_metadata(&self, dbnum: u32) -> anyhow::Result<DbMetadata> { (**self).source_metadata(dbnum) }
}

pub trait RvmTaskSink: Send + Sync {
    fn set_stage(&self, task_id: &str, stage: &str);
    fn set_units_done(&self, task_id: &str, done: u32);
    fn set_dbnum(&self, task_id: &str, dbnum: u32, db_type: &str);
    fn set_detail(&self, task_id: &str, detail: Value);
}

pub trait RvmCheckHost: Send + Sync + 'static {
    fn tessellate_libgm_param(&self, param: &PdmsGeoParam) -> anyhow::Result<Option<PlantMesh>>;
    fn default_e3d_version(&self) -> &'static str;
    fn configured_e3d_version(&self) -> anyhow::Result<Option<String>>;
    fn rvm_check_section(&self) -> RvmCheckSection;
    fn configured_search_roots(&self) -> Vec<PathBuf>;
    fn template_dir_from_env(&self) -> anyhow::Result<PathBuf>;
    fn store_is_durable(&self) -> bool;
    fn db_option_inner(&self) -> DbOption;
    fn attach_store_connected(&self) -> BoxFuture<'_, anyhow::Result<()>>;
    fn open_tree(&self, project: &str, mdb: &str) -> anyhow::Result<Arc<dyn RvmTreeView>>;
    fn normalize_path_input(&self, raw: &str) -> PathBuf;
    fn path_key(&self, path: &Path) -> String;
    fn logical_components(&self, path: &Path) -> Vec<String>;
    fn is_absolute_input(&self, raw: &str) -> bool;
    fn collect_db_dirs_in(&self, project_dir: &Path) -> anyhow::Result<Vec<PathBuf>>;
}

static HOST: OnceLock<Arc<dyn RvmCheckHost>> = OnceLock::new();

pub fn register_host(host: Arc<dyn RvmCheckHost>) {
    let _ = HOST.set(host);
}

#[cfg(not(test))]
pub(crate) fn host() -> &'static Arc<dyn RvmCheckHost> {
    HOST.get()
        .expect("aios_rvm_check host is not registered; initialize through gen-model bridge")
}

#[cfg(test)]
pub(crate) fn host() -> &'static Arc<dyn RvmCheckHost> { HOST.get_or_init(|| Arc::new(StandaloneTestHost)) }

#[cfg(test)]
struct StandaloneTestHost;

#[cfg(test)]
impl RvmCheckHost for StandaloneTestHost {
    fn tessellate_libgm_param(&self, _param: &PdmsGeoParam) -> anyhow::Result<Option<PlantMesh>> {
        anyhow::bail!("tessellate_libgm_param unavailable in standalone test host")
    }
    fn default_e3d_version(&self) -> &'static str { "e3d31" }
    fn configured_e3d_version(&self) -> anyhow::Result<Option<String>> { Ok(None) }
    fn rvm_check_section(&self) -> RvmCheckSection { RvmCheckSection::default() }
    fn configured_search_roots(&self) -> Vec<PathBuf> { Vec::new() }
    fn template_dir_from_env(&self) -> anyhow::Result<PathBuf> {
        anyhow::bail!("template_dir_from_env unavailable in standalone test host")
    }
    fn store_is_durable(&self) -> bool { false }
    fn db_option_inner(&self) -> DbOption { DbOption::default() }
    fn attach_store_connected(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async { anyhow::bail!("attach_store_connected unavailable in standalone test host") })
    }
    fn open_tree(&self, _project: &str, _mdb: &str) -> anyhow::Result<Arc<dyn RvmTreeView>> {
        anyhow::bail!("open_tree unavailable in standalone test host")
    }
    fn normalize_path_input(&self, raw: &str) -> PathBuf {
        let trimmed = raw.trim().trim_matches('"');
        #[cfg(windows)]
        let normalized = trimmed.replace('/', "\\");
        #[cfg(not(windows))]
        let normalized = trimmed.to_string();
        PathBuf::from(normalized)
    }
    fn path_key(&self, path: &Path) -> String {
        let mut text = path.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            text = text.to_ascii_lowercase();
            if let Some(rest) = text.strip_prefix("//?/unc/") {
                text = format!("//{rest}");
            } else if let Some(rest) = text.strip_prefix("//?/") {
                text = rest.to_string();
            }
        }
        let trimmed = text.trim_end_matches('/');
        if trimmed.is_empty() {
            text
        } else {
            trimmed.to_string()
        }
    }
    fn logical_components(&self, path: &Path) -> Vec<String> {
        path.to_string_lossy()
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    }
    fn is_absolute_input(&self, raw: &str) -> bool {
        let s = raw.trim().trim_matches('"');
        Path::new(s).is_absolute()
            || s.starts_with("\\\\")
            || s.starts_with("//")
            || (s.len() >= 3
                && s.as_bytes()[0].is_ascii_alphabetic()
                && s.as_bytes()[1] == b':'
                && (s.as_bytes()[2] == b'\\' || s.as_bytes()[2] == b'/'))
    }
    fn collect_db_dirs_in(&self, project_dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
        fn ends_with_db_suffix(path: &Path) -> bool {
            let Some(name) = path.file_name() else {
                return false;
            };
            let name = name.to_string_lossy();
            let Some(prefix) = name.strip_suffix("000") else {
                return false;
            };
            !prefix.ends_with(|ch: char| ch.is_ascii_digit())
        }
        if ends_with_db_suffix(project_dir) && project_dir.is_dir() {
            return Ok(vec![project_dir.to_path_buf()]);
        }
        let mut dirs = Vec::new();
        for entry in std::fs::read_dir(project_dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if !ends_with_db_suffix(&path) {
                continue;
            }
            if entry.file_type().map(|k| k.is_dir()).unwrap_or_else(|_| path.is_dir()) {
                dirs.push(path);
            }
        }
        Ok(dirs)
    }
}
