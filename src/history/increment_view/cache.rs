//! 只存通过源文件复核的未分页结果。小容量队列，锁内仅移动 Arc，不扫描库或复制明细。
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{ViewQuery, ViewReport};

const MAX_TABLES: usize = 8;
const MAX_BYTES: usize = 96 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(120);
pub(super) static VIEWS: ViewCache = ViewCache(Mutex::new(VecDeque::new()));

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CacheKey {
    dbnum: u32,
    a: u32,
    b: u32,
    site: String,
    root_refno: Option<String>,
    by_name: bool,
    by_unit: bool,
    ignore_coordinate_roundoff: bool,
    fingerprint: String,
}

impl CacheKey {
    pub(super) fn new(q: &ViewQuery, a: u32, b: u32, fingerprint: &str) -> Self {
        Self {
            dbnum: q.dbnum,
            a,
            b,
            root_refno: q.root_refno.clone(),
            site: q.site.as_deref().unwrap_or_default().trim().to_owned(),
            by_name: q.by_name,
            by_unit: q.by_unit,
            ignore_coordinate_roundoff: q.ignore_coordinate_roundoff,
            fingerprint: fingerprint.to_owned(),
        }
    }

    pub(super) fn other_unit_mode(&self) -> Self {
        Self {
            by_unit: !self.by_unit,
            ..self.clone()
        }
    }
}

struct Entry {
    key: CacheKey,
    stored: Instant,
    bytes: usize,
    table: Arc<ViewReport>,
}

pub(super) struct ViewCache(Mutex<VecDeque<Entry>>);

fn strings_size(strings: &Vec<String>) -> usize {
    strings.capacity() * size_of::<String>() + strings.iter().map(String::capacity).sum::<usize>()
}

/// 按实际分配容量估算，包含字符串内容和每行变更原因。超限时本次照常返回，不挤走已有表。
fn estimated_bytes(key: &CacheKey, table: &ViewReport) -> usize {
    let mut bytes = size_of::<Entry>()
        + size_of::<ViewReport>()
        + key.site.capacity()
        + key.root_refno.as_ref().map_or(0, String::capacity)
        + table.root_refno.as_ref().map_or(0, String::capacity)
        + key.fingerprint.capacity()
        + table.first_save.as_ref().map_or(0, String::capacity)
        + table.last_save.as_ref().map_or(0, String::capacity)
        + table.noun.as_ref().map_or(0, String::capacity)
        + strings_size(&table.warnings)
        + table.sites.capacity() * size_of::<super::Site>()
        + table.items.capacity() * size_of::<super::Item>();
    for site in &table.sites {
        bytes += site.name.capacity()
            + site.refno.capacity()
            + site.previous_name.as_ref().map_or(0, String::capacity)
            + site.paired_refno.as_ref().map_or(0, String::capacity);
    }
    for row in &table.items {
        bytes += row.name.capacity()
            + row.noun.capacity()
            + row.renamed_from.as_ref().map_or(0, String::capacity)
            + row.renamed_to.as_ref().map_or(0, String::capacity)
            + row.old_refno.as_ref().map_or(0, String::capacity)
            + row.new_refno.as_ref().map_or(0, String::capacity)
            + strings_size(&row.reasons);
    }
    bytes
}

impl ViewCache {
    pub(super) fn get(&self, key: &CacheKey) -> Option<Arc<ViewReport>> {
        let guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .find(|entry| entry.key == *key && entry.stored.elapsed() < TTL)
            .map(|entry| Arc::clone(&entry.table))
    }

    pub(super) fn insert(&self, key: CacheKey, table: Arc<ViewReport>) {
        let bytes = estimated_bytes(&key, &table);
        if bytes > MAX_BYTES {
            return;
        }
        let mut retired = Vec::new();
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = guard.iter().position(|entry| entry.key == key) {
            retired.push(guard.remove(index).unwrap());
        }
        while guard.len() >= MAX_TABLES
            || guard.iter().map(|e| e.bytes).sum::<usize>() + bytes > MAX_BYTES
            || guard
                .front()
                .is_some_and(|entry| entry.stored.elapsed() >= TTL)
        {
            retired.push(guard.pop_front().unwrap());
        }
        guard.push_back(Entry {
            key,
            stored: Instant::now(),
            bytes,
            table,
        });
        drop(guard);
        drop(retired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_keeps_scope_and_coordinates_but_changes_to_sources_or_mode_miss() {
        let mut q = ViewQuery {
            dbnum: 8000,
            site: Some(" /A ".into()),
            by_name: true,
            ..Default::default()
        };
        let key = CacheKey::new(&q, 3, 7, "design-and-catalogue");
        let cache = ViewCache(Mutex::default());
        let table = Arc::new(ViewReport::default());
        cache.insert(key.clone(), table.clone());
        q.cursor = 100;
        q.limit = Some(20);
        q.site = Some("/A".into());
        assert!(Arc::ptr_eq(
            &cache
                .get(&CacheKey::new(&q, 3, 7, "design-and-catalogue"))
                .unwrap(),
            &table
        ));
        q.name_contains = Some("阀".into());
        assert_eq!(key, CacheKey::new(&q, 3, 7, "design-and-catalogue"));
        for changed in [
            CacheKey {
                root_refno: Some("24384/10".into()),
                ..key.clone()
            },
            key.other_unit_mode(),
            CacheKey {
                ignore_coordinate_roundoff: true,
                ..key.clone()
            },
            CacheKey {
                by_name: false,
                ..key.clone()
            },
            CacheKey {
                dbnum: 7997,
                ..key.clone()
            },
            CacheKey {
                site: "/a".into(),
                ..key.clone()
            },
            CacheKey {
                site: "".into(),
                ..key.clone()
            },
            CacheKey::new(&q, 3, 8, "design-and-catalogue"),
            CacheKey::new(&q, 2, 7, "design-and-catalogue"),
            CacheKey::new(&q, 3, 7, "other-catalogue"),
        ] {
            assert!(cache.get(&changed).is_none(), "{changed:?}");
        }
        cache.0.lock().unwrap()[0].stored -= TTL;
        assert!(cache.get(&key).is_none());
    }

    #[test]
    fn replacement_and_eviction_respect_both_bounds() {
        let cache = ViewCache(Mutex::default());
        let key = |n| CacheKey::new(&ViewQuery::default(), 1, n, "f");
        for n in 2..=MAX_TABLES as u32 + 2 {
            cache.insert(key(n), Arc::new(ViewReport::default()));
        }
        assert!(cache.get(&key(2)).is_none());
        cache.insert(
            key(3),
            Arc::new(ViewReport {
                modified: 1,
                ..Default::default()
            }),
        );
        assert_eq!(cache.get(&key(3)).unwrap().modified, 1);
        assert_eq!(cache.0.lock().unwrap().len(), MAX_TABLES);
        cache.0.lock().unwrap()[0].bytes = MAX_BYTES;
        cache.insert(key(20), Arc::new(ViewReport::default()));
        assert!(cache.get(&key(4)).is_none());
        assert!(cache.get(&key(20)).is_some());
    }
}
