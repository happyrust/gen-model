//! MBD 标注包的有界内存缓存（按 `meta.source_version.databases` 校验新鲜度）。
//!
//! 缓存键为 `(subject_refno, annotation_type, rules_fingerprint)`；命中时用当前 `DbSet` 核对
//! 缓存包 `meta.source_version` 记录的每一个库（设计库 + 目录库）的 `sesno` 与 `is_current()`。
//! 任一库会话推进或文件正在写入时自动淘汰重算，避免多对象重复打开或同一归属对象的子构件反复求解。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use plant_mbd::{AnnotationType, MbdV2PipeData};

/// 全局 MBD 缓存默认容量上限（条数）。
pub const DEFAULT_MBD_CACHE_CAPACITY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MbdCacheKey {
    pub subject_refno: RefNo,
    pub annotation_type: AnnotationType,
    pub rules_fingerprint: u64,
}

#[derive(Default)]
struct CacheState {
    map: HashMap<MbdCacheKey, Arc<MbdV2PipeData>>,
    order: VecDeque<MbdCacheKey>,
}

pub struct MbdPackageCache {
    capacity: usize,
    state: Mutex<CacheState>,
}

impl MbdPackageCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(CacheState::default()),
        }
    }

    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<MbdPackageCache> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::new(DEFAULT_MBD_CACHE_CAPACITY))
    }

    /// 核对某个 `dbnum` 在当前 `DbSet` 上是否仍处于 `expected_sesno` 且文件未变更。
    pub fn db_is_fresh(set: &DbSet, dbnum: u32, expected_sesno: u32) -> bool {
        let Ok(meta) = set.metadata(dbnum) else {
            return false;
        };
        meta.source.sesno == expected_sesno && meta.source.is_current().unwrap_or(false)
    }

    /// 查缓存并校验 `meta.source_version` 中全部依赖库的新鲜度；命中时回填 `input_refno`。
    /// 锁外执行 `is_db_fresh` 回调，避免文件 I/O 阻塞其它请求。
    pub fn get_if_fresh<F>(
        &self,
        key: &MbdCacheKey,
        input_refno: &str,
        mut is_db_fresh: F,
    ) -> Option<MbdV2PipeData>
    where
        F: FnMut(u32, u32) -> bool,
    {
        if self.capacity == 0 {
            return None;
        }
        let candidate = {
            let guard = self.state.lock().ok()?;
            guard.map.get(key).cloned()
        }?;

        let fresh = is_package_fresh(&candidate, &mut is_db_fresh);
        if !fresh {
            if let Ok(mut guard) = self.state.lock()
                && guard
                    .map
                    .get(key)
                    .is_some_and(|current| Arc::ptr_eq(current, &candidate))
            {
                guard.map.remove(key);
                guard.order.retain(|item| item != key);
            }
            return None;
        }

        if let Ok(mut guard) = self.state.lock()
            && guard.map.contains_key(key)
        {
            guard.order.retain(|item| item != key);
            guard.order.push_back(*key);
        }

        let mut cloned = (*candidate).clone();
        cloned.input_refno = input_refno.to_string();
        Some(cloned)
    }

    /// 写入缓存：只缓存带有 `meta.source_version` 的数据包；超容量时按 LRU 淘汰最久未用项。
    pub fn insert(&self, key: MbdCacheKey, mut data: MbdV2PipeData) {
        if self.capacity == 0 || data.meta.source_version.is_none() {
            return;
        }
        // 缓存模板统一以归属 refno 占位，命中时再按请求回填 `input_refno`。
        data.input_refno = data.branch_refno.clone();
        let entry = Arc::new(data);

        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        guard.map.insert(key, entry);
        guard.order.retain(|item| item != &key);
        guard.order.push_back(key);
        while guard.map.len() > self.capacity {
            let Some(oldest) = guard.order.pop_front() else {
                break;
            };
            guard.map.remove(&oldest);
        }
    }

    pub fn len(&self) -> usize {
        self.state.lock().map(|guard| guard.map.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.map.clear();
            guard.order.clear();
        }
    }
}

fn is_package_fresh<F>(data: &MbdV2PipeData, is_db_fresh: &mut F) -> bool
where
    F: FnMut(u32, u32) -> bool,
{
    let Some(version) = data.meta.source_version.as_ref() else {
        return false;
    };
    let mut checked = HashSet::new();
    if !is_db_fresh(version.dbnum, version.sesno) {
        return false;
    }
    checked.insert(version.dbnum);
    for database in &version.databases {
        if !checked.insert(database.dbnum) {
            // 主库若也在 `databases` 里出现，要求 sesno 与主版本号一致。
            if database.dbnum == version.dbnum && database.sesno != version.sesno {
                return false;
            }
            continue;
        }
        if !is_db_fresh(database.dbnum, database.sesno) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use plant_mbd::{MbdV2SourceDatabase, MbdV2SourceVersion};

    fn r(word0: u32, word1: u32) -> RefNo {
        RefNo { word0, word1 }
    }

    fn sample_package(subject: &str, dbnum: u32, sesno: u32, cata_sesno: u32) -> MbdV2PipeData {
        let mut data = MbdV2PipeData::empty(subject, subject);
        data.annotation_type = Some(AnnotationType::Em4Pipe);
        data.meta.source_version = Some(MbdV2SourceVersion {
            dbnum,
            sesno,
            databases: vec![
                MbdV2SourceDatabase {
                    dbnum,
                    sesno,
                    db_type: "DESI".to_string(),
                },
                MbdV2SourceDatabase {
                    dbnum: 7001,
                    sesno: cata_sesno,
                    db_type: "CATA".to_string(),
                },
            ],
        });
        data
    }

    #[test]
    fn hit_rewrites_input_refno_and_checks_all_dependency_databases() {
        let cache = MbdPackageCache::new(4);
        let key = MbdCacheKey {
            subject_refno: r(24381, 145018),
            annotation_type: AnnotationType::Em4Pipe,
            rules_fingerprint: 42,
        };
        cache.insert(key, sample_package("24381_145018", 7999, 100, 12));

        let hit = cache
            .get_if_fresh(&key, "24381/999999", |db, sesno| match db {
                7999 => sesno == 100,
                7001 => sesno == 12,
                _ => false,
            })
            .expect("fresh cache hit");
        assert_eq!(hit.input_refno, "24381/999999");
        assert_eq!(hit.branch_refno, "24381_145018");
        assert_eq!(cache.len(), 1);

        // 目录库会话推进时自动淘汰。
        let stale = cache.get_if_fresh(&key, "24381_145018", |db, sesno| match db {
            7999 => sesno == 100,
            7001 => sesno == 13,
            _ => false,
        });
        assert!(stale.is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn evicts_least_recently_used_entry_when_capacity_exceeded() {
        let cache = MbdPackageCache::new(2);
        let k1 = MbdCacheKey {
            subject_refno: r(1, 1),
            annotation_type: AnnotationType::Em4Equi,
            rules_fingerprint: 1,
        };
        let k2 = MbdCacheKey {
            subject_refno: r(1, 2),
            annotation_type: AnnotationType::Em4Equi,
            rules_fingerprint: 1,
        };
        let k3 = MbdCacheKey {
            subject_refno: r(1, 3),
            annotation_type: AnnotationType::Em4Equi,
            rules_fingerprint: 1,
        };

        cache.insert(k1, sample_package("1_1", 1, 10, 5));
        cache.insert(k2, sample_package("1_2", 1, 10, 5));
        // 访问 k1 使其成为最近使用，插入 k3 应淘汰 k2。
        assert!(cache.get_if_fresh(&k1, "1_1", |_, _| true).is_some());
        cache.insert(k3, sample_package("1_3", 1, 10, 5));

        assert_eq!(cache.len(), 2);
        assert!(cache.get_if_fresh(&k1, "1_1", |_, _| true).is_some());
        assert!(cache.get_if_fresh(&k2, "1_2", |_, _| true).is_none());
        assert!(cache.get_if_fresh(&k3, "1_3", |_, _| true).is_some());
    }

    #[test]
    fn packages_without_source_version_are_never_cached() {
        let cache = MbdPackageCache::new(4);
        let key = MbdCacheKey {
            subject_refno: r(2, 1),
            annotation_type: AnnotationType::Civil,
            rules_fingerprint: 7,
        };
        cache.insert(key, MbdV2PipeData::empty("2_1", "2_1"));
        assert!(cache.is_empty());
    }
}
