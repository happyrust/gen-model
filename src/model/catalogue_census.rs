//! 量一次生成里各 worker 的目录网格缓存之间重复了多少（#550 D2）。
//!
//! 只在 `AIOS_MODEL_CATALOGUE_CENSUS` 写了一个目录时做：这次生成的缓存池放掉之前，逐份列出条目，按键内容
//! 求并集、交集，把摘要写成一份 JSON 放进那个目录，同时记一行日志。不设这个变量就什么都不做。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::PoisonError;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use e3d_model::catalogue::{CatalogueMeshCache, CatalogueMeshTableKind};
use serde_json::{Value, json};

use super::service::CachePool;

pub const CATALOGUE_CENSUS_ENV: &str = "AIOS_MODEL_CATALOGUE_CENSUS";

/// 挂在一次生成上，生成结束（函数返回）时把池子里的缓存清点一遍。
pub(crate) struct CensusOnDrop {
    pool: CachePool,
    dbnum: u32,
    dir: Option<PathBuf>,
    started: Instant,
}

impl CensusOnDrop {
    pub(crate) fn new(pool: &CachePool, dbnum: u32) -> Self {
        let dir = std::env::var_os(CATALOGUE_CENSUS_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self::with_dir(pool, dbnum, dir)
    }

    fn with_dir(pool: &CachePool, dbnum: u32, dir: Option<PathBuf>) -> Self {
        Self {
            pool: pool.clone(),
            dbnum,
            dir,
            started: Instant::now(),
        }
    }
}

impl Drop for CensusOnDrop {
    fn drop(&mut self) {
        let Some(dir) = self.dir.as_deref() else {
            return;
        };
        let run_seconds = self.started.elapsed().as_secs_f64();
        let census_started = Instant::now();
        let mut summary = {
            let caches = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
            summarize(&caches)
        };
        summary["dbnum"] = json!(self.dbnum);
        summary["run_seconds"] = json!(run_seconds);
        summary["census_seconds"] = json!(census_started.elapsed().as_secs_f64());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let path = dir.join(format!("census-{}-{stamp}.json", self.dbnum));
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&path, summary.to_string()));
        log::info!(
            "[catalogue-census] dbnum={} caches={} total_bytes={} union_bytes={} duplicate_bytes={} file={} written={:?}",
            self.dbnum,
            summary["caches"],
            summary["total_bytes"],
            summary["union_bytes"],
            summary["duplicate_bytes"],
            path.display(),
            written,
        );
    }
}

#[derive(Default)]
struct KeyTally {
    copies: usize,
    bytes: usize,
}

/// 各份缓存的条目、字节、命中，以及跨份的并集和重复。`duplicate_bytes` 是「全部份的字节和 − 并集字节」，
/// 也就是所有 worker 共用一份时省下的那部分。
fn summarize(caches: &[CatalogueMeshCache]) -> Value {
    let mut keys: HashMap<(CatalogueMeshTableKind, u64), KeyTally> = HashMap::new();
    let mut per_cache = Vec::with_capacity(caches.len());
    let mut total_bytes = 0usize;
    let mut unevaluated = 0usize;
    for cache in caches {
        let census = cache.census();
        let mut bytes = 0usize;
        for entry in &census {
            let entry_bytes = entry.bytes.unwrap_or_else(|| {
                unevaluated += 1;
                0
            });
            bytes += entry_bytes;
            let tally = keys.entry((entry.table, entry.key_hash)).or_default();
            tally.copies += 1;
            tally.bytes = tally.bytes.max(entry_bytes);
        }
        total_bytes += bytes;
        let stats = cache.stats();
        let extrusion = cache.extrusion_stats();
        let (lock_waits, lock_wait) = cache.lock_wait();
        let lookups = stats.local_mesh_hits + stats.local_mesh_misses + extrusion.hits + extrusion.misses;
        per_cache.push(json!({
            "entries": census.len(),
            "bytes": bytes,
            "catalogue_hits": stats.local_mesh_hits,
            "catalogue_misses": stats.local_mesh_misses,
            "extrusion_hits": extrusion.hits,
            "extrusion_misses": extrusion.misses,
            "lock_waits": lock_waits,
            "lock_wait_seconds": lock_wait.as_secs_f64(),
            "hit_rate": if lookups == 0 { 0.0 } else { (stats.local_mesh_hits + extrusion.hits) as f64 / lookups as f64 },
        }));
    }
    let union_bytes: usize = keys.values().map(|tally| tally.bytes).sum();
    let in_every = keys.values().filter(|tally| tally.copies == caches.len());
    let (in_every_entries, in_every_bytes) =
        in_every.fold((0usize, 0usize), |(n, b), tally| (n + 1, b + tally.bytes));
    let shared = keys.values().filter(|tally| tally.copies >= 2);
    let (shared_entries, shared_bytes) =
        shared.fold((0usize, 0usize), |(n, b), tally| (n + 1, b + tally.bytes));
    let mut copies_histogram = vec![0usize; caches.len() + 1];
    for tally in keys.values() {
        copies_histogram[tally.copies] += 1;
    }
    json!({
        "caches": caches.len(),
        "total_entries": keys.values().map(|tally| tally.copies).sum::<usize>(),
        "total_bytes": total_bytes,
        "unevaluated_entries": unevaluated,
        "union_entries": keys.len(),
        "union_bytes": union_bytes,
        "duplicate_bytes": total_bytes - union_bytes,
        "in_every_cache_entries": in_every_entries,
        "in_every_cache_bytes": in_every_bytes,
        "in_two_or_more_entries": shared_entries,
        "in_two_or_more_bytes": shared_bytes,
        "copies_histogram": copies_histogram,
        "per_cache": per_cache,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_switch_the_pool_is_left_alone_and_nothing_is_written() {
        let pool = CachePool::default();
        pool.lock().unwrap().push(CatalogueMeshCache::default());
        let scratch = std::env::temp_dir().join(format!("census-off-{}", std::process::id()));
        drop(CensusOnDrop::with_dir(&pool, 7997, None));
        assert_eq!(pool.lock().unwrap().len(), 1, "关着时不动池子");
        assert!(!scratch.exists(), "关着时不写文件");
    }

    #[test]
    fn the_pool_starts_empty_unless_the_shared_table_is_switched_on() {
        let off = super::super::service::catalogue_cache_pool_with(false, 16);
        assert!(off.lock().unwrap().is_empty(), "关着时与原来一样：池是空的，worker 各自新建");
        let on = super::super::service::catalogue_cache_pool_with(true, 16);
        assert_eq!(on.lock().unwrap().len(), 16, "开着时每个 worker 预备一份同表句柄");
    }

    #[test]
    fn with_the_switch_an_empty_run_writes_a_zero_summary() {
        let pool = CachePool::default();
        pool.lock().unwrap().extend([CatalogueMeshCache::default(), CatalogueMeshCache::default()]);
        let dir = std::env::temp_dir().join(format!("census-on-{}", std::process::id()));
        drop(CensusOnDrop::with_dir(&pool, 7997, Some(dir.clone())));
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        let summary: Value = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
        assert_eq!(summary["caches"], 2);
        assert_eq!(summary["duplicate_bytes"], 0);
        assert_eq!(pool.lock().unwrap().len(), 2, "清点不取走缓存");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
