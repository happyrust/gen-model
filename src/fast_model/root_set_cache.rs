//! In-memory and persisted cache of per-(dbnum, file, session) delivery unit root sets.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};

use crate::fast_model::source_inputs::SourceIndex;
use crate::model_domain::generation_root::{
    GenerationRoot, GenerationRootKind, refno_from_e3d, refno_to_e3d,
};

struct CachedRootSet {
    sesno: u32,
    unit_types: Vec<String>,
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    index_digest: u64,
    roots: Arc<Vec<GenerationRoot>>,
}

const ROOT_SET_CACHE_PER_FILE_CAP: usize = 4;
const ROOT_SET_CACHE_DISK_FORMAT_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedCachedRoot {
    w0: u32,
    w1: u32,
    noun: String,
    name: String,
    is_delivery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedRootSetEnvelope {
    format_version: u32,
    dbnum: u32,
    file_name: String,
    min_file_len: u64,
    sesno: u32,
    unit_types: Vec<String>,
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    index_digest: u64,
    roots: Vec<PersistedCachedRoot>,
}

fn source_index_digest(index: &SourceIndex) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    let mix_u32 = |h: &mut u64, v: u32| {
        for b in v.to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    let mix_usize = |h: &mut u64, v: usize| {
        for b in (v as u64).to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    mix_u32(&mut hash, index.dbnum);
    for &b in index.db_type.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    mix_usize(&mut hash, index.roots.len());
    for root in &index.roots {
        mix_u32(&mut hash, root.word0);
        mix_u32(&mut hash, root.word1);
    }
    mix_usize(&mut hash, index.owners.len());
    for (&(k0, k1), owner) in index.owners.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, owner.word0);
        mix_u32(&mut hash, owner.word1);
        mix_u32(
            &mut hash,
            index.noun_hashes.get(&(k0, k1)).copied().unwrap_or(0),
        );
    }
    mix_usize(&mut hash, index.locations.len());
    for (&(k0, k1), &(page_no, offset_words)) in index.locations.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, page_no);
        mix_u32(&mut hash, offset_words);
    }
    hash
}

static ROOT_SET_CACHE: OnceLock<Mutex<HashMap<(u32, PathBuf), VecDeque<CachedRootSet>>>> =
    OnceLock::new();

fn root_set_cache() -> &'static Mutex<HashMap<(u32, PathBuf), VecDeque<CachedRootSet>>> {
    ROOT_SET_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn root_set_file_key(file: &Path) -> PathBuf {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf())
}

fn root_set_file_name(file: &Path) -> String {
    file.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

fn root_set_file_len(file: &Path) -> u64 {
    std::fs::metadata(file).map(|m| m.len()).unwrap_or(0)
}

fn runtime_root_set_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AIOS_ROOT_SET_CACHE_DIR") {
        let trimmed = dir.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    if cfg!(test) {
        return None;
    }
    let exe_is_server = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().starts_with("aios-database"))
        })
        .unwrap_or(false);
    if !exe_is_server {
        return None;
    }
    Some(PathBuf::from("assets").join("root_set_cache"))
}

#[cfg(test)]
pub(crate) fn root_set_disk_path(dir: &Path, dbnum: u32, sesno: u32) -> PathBuf {
    dir.join(format!("db_{dbnum}_s{sesno}.json"))
}

#[cfg(not(test))]
fn root_set_disk_path(dir: &Path, dbnum: u32, sesno: u32) -> PathBuf {
    dir.join(format!("db_{dbnum}_s{sesno}.json"))
}

pub(crate) fn load_persisted_root_set_from_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
) -> Option<Arc<Vec<GenerationRoot>>> {
    let path = root_set_disk_path(dir, dbnum, sesno);
    let raw = std::fs::read(&path).ok()?;
    let env: PersistedRootSetEnvelope = serde_json::from_slice(&raw).ok()?;
    let file_len = root_set_file_len(file);
    let index_digest = source_index_digest(index);
    if env.format_version != ROOT_SET_CACHE_DISK_FORMAT_VERSION
        || env.dbnum != dbnum
        || env.sesno != sesno
        || env.file_name != root_set_file_name(file)
        || (env.min_file_len > 0 && file_len < env.min_file_len)
        || env.unit_types != unit_types
        || env.owners_len != index.owners.len()
        || env.worl_roots != worl_keys(index)
        || env.index_digest != index_digest
    {
        return None;
    }
    let roots = env
        .roots
        .into_iter()
        .map(|r| GenerationRoot {
            root: refno_from_e3d(RefNo::new(r.w0, r.w1)),
            noun: r.noun,
            name: r.name,
            kind: if r.is_delivery {
                GenerationRootKind::DeliveryUnit
            } else {
                GenerationRootKind::Normal
            },
        })
        .collect();
    Some(Arc::new(roots))
}

pub(crate) fn save_persisted_root_set_in_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: &[GenerationRoot],
) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let env = PersistedRootSetEnvelope {
        format_version: ROOT_SET_CACHE_DISK_FORMAT_VERSION,
        dbnum,
        file_name: root_set_file_name(file),
        min_file_len: root_set_file_len(file),
        sesno,
        unit_types: unit_types.to_vec(),
        owners_len: index.owners.len(),
        worl_roots: worl_keys(index),
        index_digest: source_index_digest(index),
        roots: roots
            .iter()
            .map(|r| {
                let e = refno_to_e3d(r.root);
                PersistedCachedRoot {
                    w0: e.word0,
                    w1: e.word1,
                    noun: r.noun.clone(),
                    name: r.name.clone(),
                    is_delivery: matches!(r.kind, GenerationRootKind::DeliveryUnit),
                }
            })
            .collect(),
    };
    let Ok(bytes) = serde_json::to_vec(&env) else {
        return;
    };
    let dst = root_set_disk_path(dir, dbnum, sesno);
    static ROOT_SET_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = ROOT_SET_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("db_{dbnum}_s{sesno}.tmp-{}-{seq}", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() {
        if std::fs::rename(&tmp, &dst).is_err() {
            let _ = std::fs::remove_file(&dst);
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
    let _ = std::fs::remove_file(&tmp);

    let prefix = format!("db_{dbnum}_s");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ses_files: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(&prefix)?.strip_suffix(".json")?;
            let s = rest.parse::<u32>().ok()?;
            Some((s, e.path()))
        })
        .collect();
    if ses_files.len() > ROOT_SET_CACHE_PER_FILE_CAP {
        ses_files.sort_by_key(|(s, _)| *s);
        let to_drop = ses_files.len() - ROOT_SET_CACHE_PER_FILE_CAP;
        for (_, old_path) in ses_files.into_iter().take(to_drop) {
            if old_path != dst {
                let _ = std::fs::remove_file(old_path);
            }
        }
    }
}

pub(crate) fn root_set_reuse_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_REUSE").is_none_or(|value| value != "0")
}

pub(crate) fn root_enumeration_parity_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_PARITY")
        .map(|value| value != "0")
        .unwrap_or_else(|| cfg!(debug_assertions))
}

fn refno_key(refno: RefNo) -> (u32, u32) {
    (refno.word0, refno.word1)
}

fn worl_keys(index: &SourceIndex) -> Vec<(u32, u32)> {
    index.roots.iter().map(|refno| refno_key(*refno)).collect()
}

fn push_cached_root_set_in_mem(dbnum: u32, file: &Path, entry: CachedRootSet) {
    let mut cache = root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ring = cache.entry((dbnum, root_set_file_key(file))).or_default();
    ring.retain(|existing| !(existing.sesno == entry.sesno && existing.unit_types == entry.unit_types));
    ring.push_back(entry);
    while ring.len() > ROOT_SET_CACHE_PER_FILE_CAP {
        ring.pop_front();
    }
}

pub(crate) fn cached_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
) -> Option<Arc<Vec<GenerationRoot>>> {
    if !root_set_reuse_enabled() {
        return None;
    }
    let owners_len = index.owners.len();
    let worl = worl_keys(index);
    let index_digest = source_index_digest(index);
    {
        let cache = root_set_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ring) = cache.get(&(dbnum, root_set_file_key(file))) {
            if let Some(hit) = ring.iter().rev().find(|cached| {
                cached.sesno == sesno
                    && cached.unit_types == unit_types
                    && cached.owners_len == owners_len
                    && cached.worl_roots == worl
                    && cached.index_digest == index_digest
            }) {
                return Some(hit.roots.clone());
            }
        }
    }
    if let Some(dir) = runtime_root_set_cache_dir() {
        if let Some(roots) =
            load_persisted_root_set_from_dir(&dir, dbnum, file, sesno, unit_types, index)
        {
            push_cached_root_set_in_mem(
                dbnum,
                file,
                CachedRootSet {
                    sesno,
                    unit_types: unit_types.to_vec(),
                    owners_len,
                    worl_roots: worl,
                    index_digest,
                    roots: roots.clone(),
                },
            );
            return Some(roots);
        }
    }
    None
}

pub(crate) fn remember_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: Arc<Vec<GenerationRoot>>,
) {
    if !root_set_reuse_enabled() {
        return;
    }
    let index_digest = source_index_digest(index);
    push_cached_root_set_in_mem(
        dbnum,
        file,
        CachedRootSet {
            sesno,
            unit_types: unit_types.to_vec(),
            owners_len: index.owners.len(),
            worl_roots: worl_keys(index),
            index_digest,
            roots: roots.clone(),
        },
    );
    if let Some(dir) = runtime_root_set_cache_dir() {
        save_persisted_root_set_in_dir(&dir, dbnum, file, sesno, unit_types, index, &roots);
    }
}
