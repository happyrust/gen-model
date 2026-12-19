//! 候选库文件头、最新会话号与目录枚举的统一探测模块。
//! 将自动 watcher 与手动扫描原本各自持有的文件头缓存与 `WalkDir` 遍历收拢于此，
//! 统一按归一化路径键索引与协同失效。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use dashmap::DashMap;
use walkdir::WalkDir;

use aios_e3d_record::db_file_header::{self, DbBasicInfo};
use crate::e3d_direct::project_paths::path_key;

pub(crate) const MAX_CACHE_ENTRIES: usize = 8192;

/// 冷读仍能并行，热缓存命中不再每份文件都唤醒一条 blocking 线程。
/// 每组在共享远端 I/O 闸内顺序探测，按输入顺序拼回，保留文件与结果的对应关系。
pub(crate) async fn probe_in_batches<T: Send + 'static, R: Send + 'static>(
    entries: Vec<T>,
    probe: fn(T) -> R,
) -> Vec<R> {
    try_probe_in_batches(entries, probe)
        .await
        .expect("候选文件探测线程异常退出")
}

/// 一个探测线程异常就放弃本轮，避免把缺少部分库的结果当作完整清单。
pub(crate) async fn try_probe_in_batches<T: Send + 'static, R: Send + 'static>(
    entries: Vec<T>,
    probe: fn(T) -> R,
) -> anyhow::Result<Vec<R>> {
    use futures::{StreamExt, TryStreamExt};

    const IN_FLIGHT: usize = 8;
    let batch = entries.len().div_ceil(IN_FLIGHT).clamp(1, 64);
    futures::stream::iter(entries)
        .chunks(batch)
        .map(move |group| {
            crate::e3d_direct::primitives::try_remote_io(move || {
                group.into_iter().map(probe).collect::<Vec<_>>()
            })
        })
        .buffered(IN_FLIGHT)
        .try_concat()
        .await
}

type Stamp = (u64, Option<SystemTime>);

static HEADER_CACHE: LazyLock<DashMap<String, (u64, Option<SystemTime>, Option<DbBasicInfo>)>> =
    LazyLock::new(DashMap::new);

static SESNO_CACHE: LazyLock<DashMap<String, (u64, Option<SystemTime>, u32)>> =
    LazyLock::new(DashMap::new);

pub(crate) struct CandidateHeaderProbe {
    pub(crate) file_size: u64,
    pub(crate) stamp: Option<Stamp>,
    pub(crate) file_modified_at: Option<String>,
    pub(crate) info: Option<DbBasicInfo>,
    pub(crate) warning: Option<String>,
    pub(crate) cache_hit: bool,
}

pub(crate) struct EnumeratedDir {
    pub(crate) dir: PathBuf,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) walk_errors: Vec<String>,
}

/// 同时使指定路径的头文件缓存与会话缓存失效。
pub(crate) fn invalidate(path: &Path) {
    let key = path_key(path);
    HEADER_CACHE.remove(&key);
    SESNO_CACHE.remove(&key);
}

/// 清空全部头文件与会话缓存。
pub(crate) fn clear() {
    HEADER_CACHE.clear();
    SESNO_CACHE.clear();
}

#[cfg(test)]
pub(crate) fn has_cached_header(path: &Path) -> bool {
    HEADER_CACHE.contains_key(&path_key(path))
}

#[cfg(test)]
pub(crate) fn has_cached_sesno(path: &Path) -> bool {
    SESNO_CACHE.contains_key(&path_key(path))
}

fn evict_if_full<V>(map: &DashMap<String, V>, key: &str) {
    if !map.contains_key(key) && map.len() >= MAX_CACHE_ENTRIES {
        map.clear();
    }
}

fn evict_stale_sesno(key: &str, file_size: u64, modified: Option<SystemTime>) {
    let stale = SESNO_CACHE
        .get(key)
        .is_some_and(|hit| hit.0 != file_size || hit.1 != modified);
    if stale {
        SESNO_CACHE.remove(key);
    }
}

fn file_modified_rfc3339(meta: &std::fs::Metadata) -> Option<String> {
    meta.modified().ok().map(|t| {
        let dt: chrono::DateTime<chrono::Utc> = t.into();
        dt.to_rfc3339()
    })
}

/// 写入或淘汰基础头缓存，并在文件戳变化或无效时联动清理会话缓存。
pub(crate) fn record_basic_info(
    path: &Path,
    file_size: u64,
    modified: Option<SystemTime>,
    info: Option<&DbBasicInfo>,
) {
    if file_size > 0
        && let Some(modified) = modified
        && let Some(info) = info
    {
        let key = path_key(path);
        evict_if_full(&HEADER_CACHE, &key);
        HEADER_CACHE.insert(key.clone(), (file_size, Some(modified), Some(info.clone())));
        evict_stale_sesno(&key, file_size, Some(modified));
    } else {
        invalidate(path);
    }
}

/// 带缓存的基础头读取（仅命中合法 `DbBasicInfo`，错戳或坏头时调用 `parse_header` 并刷新）。
pub(crate) fn cached_basic_info_with<F>(
    path: &Path,
    file_size: u64,
    modified: Option<SystemTime>,
    parse_header: F,
) -> Option<DbBasicInfo>
where
    F: FnOnce(&Path) -> Option<DbBasicInfo>,
{
    let key = path_key(path);
    if file_size > 0
        && let Some(modified) = modified
    {
        if let Some(hit) = HEADER_CACHE.get(&key)
            && hit.0 == file_size
            && hit.1 == Some(modified)
            && let Some(info) = &hit.2
        {
            return Some(info.clone());
        }
        let parsed = parse_header(path);
        record_basic_info(path, file_size, Some(modified), parsed.as_ref());
        return parsed;
    }
    invalidate(path);
    parse_header(path)
}

/// 带正负缓存的 60 字节库头探测（供手动扫描与状态预览复用）。
pub(crate) fn probe_header_cached(path: &Path) -> CandidateHeaderProbe {
    let key = path_key(path);
    let metadata = path.metadata().ok();
    if metadata.as_ref().is_some_and(|meta| meta.len() < 60) {
        invalidate(path);
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: None,
            cache_hit: false,
        };
    }
    let stamp = metadata
        .as_ref()
        .map(|meta| (meta.len(), meta.modified().ok()));
    if let Some((len, modified)) = stamp
        && let Some(hit) = HEADER_CACHE.get(&key)
        && hit.0 == len
        && hit.1 == modified
    {
        let file_modified_at = metadata.as_ref().and_then(file_modified_rfc3339);
        return match &hit.2 {
            Some(info) => CandidateHeaderProbe {
                file_size: len,
                stamp,
                file_modified_at,
                info: Some(info.clone()),
                warning: None,
                cache_hit: true,
            },
            None => CandidateHeaderProbe {
                file_size: 0,
                stamp: None,
                file_modified_at: None,
                info: None,
                warning: Some(format!(
                    "跳过头 60 字节不是 dabacon 描述符页的文件 {}",
                    path.display()
                )),
                cache_hit: true,
            },
        };
    }

    let mut header = [0u8; 60];
    let header_result = std::fs::File::open(path).and_then(|mut file| {
        file.read_exact(&mut header)?;
        Ok(())
    });
    if let Err(error) = header_result {
        invalidate(path);
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: Some(format!(
                "跳过无法读取数据库头的文件 {}: {error}",
                path.display()
            )),
            cache_hit: false,
        };
    }
    let Some(info) = DbBasicInfo::from_header_bytes(&header) else {
        if let Some((len, modified)) = stamp {
            evict_if_full(&HEADER_CACHE, &key);
            HEADER_CACHE.insert(key.clone(), (len, modified, None));
            evict_stale_sesno(&key, len, modified);
        } else {
            invalidate(path);
        }
        return CandidateHeaderProbe {
            file_size: 0,
            stamp: None,
            file_modified_at: None,
            info: None,
            warning: Some(format!(
                "跳过头 60 字节不是 dabacon 描述符页的文件 {}",
                path.display()
            )),
            cache_hit: false,
        };
    };
    let file_size = metadata.as_ref().map(|m| m.len()).unwrap_or_default();
    let file_modified_at = metadata.as_ref().and_then(file_modified_rfc3339);
    if let Some((len, modified)) = stamp {
        evict_if_full(&HEADER_CACHE, &key);
        HEADER_CACHE.insert(key.clone(), (len, modified, Some(info.clone())));
        evict_stale_sesno(&key, len, modified);
    }
    CandidateHeaderProbe {
        file_size,
        stamp,
        file_modified_at,
        info: Some(info),
        warning: None,
        cache_hit: false,
    }
}

/// 带文件戳校验的库最新会话号探测。
pub(crate) fn probe_sesno_cached(
    path: &Path,
    hint_stamp: Option<Stamp>,
) -> Result<(u32, bool), String> {
    let key = path_key(path);
    let stamp = hint_stamp.or_else(|| {
        path.metadata()
            .ok()
            .map(|meta| (meta.len(), meta.modified().ok()))
    });
    if let Some((len, modified)) = stamp
        && let Some(hit) = SESNO_CACHE.get(&key)
        && hit.0 == len
        && hit.1 == modified
    {
        return Ok((hit.2, true));
    }
    let fresh_stamp = path
        .metadata()
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
        .or(stamp);
    let sesno = match db_file_header::latest_sesno(path) {
        Ok(sesno) => sesno,
        Err(error) => {
            SESNO_CACHE.remove(&key);
            return Err(format!("{error}"));
        }
    };
    if let Some((len, modified)) = fresh_stamp {
        evict_if_full(&SESNO_CACHE, &key);
        SESNO_CACHE.insert(key, (len, modified, sesno));
    } else {
        SESNO_CACHE.remove(&key);
    }
    Ok((sesno, false))
}

/// 统一枚举一组监控/项目目录，按自定义门控谓词过滤候选文件。
pub(crate) fn enumerate_candidate_dirs_with<F>(
    dirs: &[PathBuf],
    max_depth: usize,
    predicate: F,
) -> Vec<EnumeratedDir>
where
    F: Fn(&Path) -> bool,
{
    dirs.iter()
        .map(|dir| {
            let mut paths = Vec::new();
            let mut walk_errors = Vec::new();
            for entry in WalkDir::new(dir).max_depth(max_depth) {
                let dir_entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        walk_errors.push(format!("{error}"));
                        continue;
                    }
                };
                let file_type = dir_entry.file_type();
                let path = dir_entry.path();
                if file_type.is_dir() || (file_type.is_symlink() && path.is_dir()) {
                    continue;
                }
                if !predicate(path) {
                    continue;
                }
                paths.push(path.to_path_buf());
            }
            EnumeratedDir {
                dir: dir.clone(),
                paths,
                walk_errors,
            }
        })
        .collect()
}

/// 统一枚举一组监控/项目目录，过滤目录与非 AVEVA 库命名文件。
#[cfg(test)]
pub(crate) fn enumerate_candidate_dirs(dirs: &[PathBuf], max_depth: usize) -> Vec<EnumeratedDir> {
    enumerate_candidate_dirs_with(dirs, max_depth, aios_increment::discovery::is_candidate_db_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    #[tokio::test]
    async fn batching_preserves_order_and_per_file_errors_across_pages() {
        fn probe(i: u32) -> Result<u32, u32> {
            if i % 17 == 0 { Err(i) } else { Ok(i) }
        }
        for n in [0, 1, 7, 9, 64, 513, 1025] {
            let input: Vec<_> = (0..n).collect();
            let expected: Vec<_> = input.iter().copied().map(probe).collect();
            assert_eq!(probe_in_batches(input, probe).await, expected);
        }
    }

    #[tokio::test]
    async fn failed_group_does_not_publish_a_partial_scan() {
        let result = try_probe_in_batches((0..1025).collect(), |i| {
            assert_ne!(i, 521, "injected file probe panic");
            i
        })
        .await;
        assert!(result.is_err());
    }

    fn write_synth_db(
        path: &Path,
        dbnum: u32,
        db_type: &str,
        latest_sesno: u32,
        extra_pages: usize,
        mtime: SystemTime,
    ) {
        const WORDS_PER_PAGE: usize = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE * 4;
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 4 + extra_pages];
        let put = |page: &mut [u8], off: usize, v: u32| {
            page[off..off + 4].copy_from_slice(&v.to_be_bytes());
        };
        put(&mut pages[0], 0x04, 2);
        put(&mut pages[0], 0x08, dbnum);
        put(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
        put(&mut pages[0], 0x28, 1);
        put(&mut pages[0], 0x2C, 1);
        put(&mut pages[0], 0x30, 1);
        put(&mut pages[0], 0x34, WORDS_PER_PAGE as u32);
        put(&mut pages[0], 0x38, 1);
        put(&mut pages[1], 0x00, 3);
        put(&mut pages[1], 0x04, u32::MAX);
        put(&mut pages[1], 0x0C, latest_sesno);
        put(&mut pages[1], 0x1C, 2);
        put(&mut pages[1], 0x20, 1);
        let mut f = std::fs::File::create(path).unwrap();
        for page in &pages {
            f.write_all(page).unwrap();
        }
        f.flush().unwrap();
        f.set_modified(mtime).unwrap();
    }

    #[test]
    fn shared_cache_connects_watcher_record_and_manual_probe_and_invalidates_together() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = SystemTime::now();
        let db_path = tmp.path().join("ams8123_0001");
        write_synth_db(&db_path, 8123, "DESI", 12, 0, clock);

        let meta = std::fs::metadata(&db_path).unwrap();
        let seeded = DbBasicInfo {
            db_type: "DESI".into(),
            ses_pgno: 1,
            db_no: 8123,
        };
        record_basic_info(&db_path, meta.len(), meta.modified().ok(), Some(&seeded));

        let hit = probe_header_cached(&db_path);
        assert!(hit.cache_hit, "watcher record_basic_info must warm manual probe_header_cached");
        assert_eq!(hit.info.as_ref().map(|i| i.db_no), Some(8123));

        assert_eq!(probe_sesno_cached(&db_path, hit.stamp), Ok((12, false)));
        assert_eq!(probe_sesno_cached(&db_path, hit.stamp), Ok((12, true)));

        invalidate(&db_path);
        assert!(!has_cached_header(&db_path));
        assert!(!has_cached_sesno(&db_path));

        // 截断为 0 字节时既返回 None 又淘汰两张缓存
        let _ = probe_sesno_cached(&db_path, hit.stamp);
        std::fs::write(&db_path, b"").unwrap();
        let gone = probe_header_cached(&db_path);
        assert!(gone.info.is_none());
        assert!(!has_cached_header(&db_path));
        assert!(!has_cached_sesno(&db_path));
    }

    #[test]
    fn shared_cache_invalidates_stale_sesno_on_mtime_change_and_keeps_negative_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let mut clock = SystemTime::now();
        let db_path = tmp.path().join("ams8124_0001");
        let bad_path = tmp.path().join("ams8125_0001");
        write_synth_db(&db_path, 8124, "DESI", 5, 0, clock);
        {
            let mut bad = std::fs::File::create(&bad_path).unwrap();
            bad.write_all(&[0xFFu8; 64]).unwrap();
            bad.flush().unwrap();
            bad.set_modified(clock).unwrap();
        }

        let p1 = probe_header_cached(&db_path);
        assert_eq!(probe_sesno_cached(&db_path, p1.stamp), Ok((5, false)));

        clock += Duration::from_secs(2);
        write_synth_db(&db_path, 8124, "ISOD", 9, 0, clock);
        let p2 = probe_header_cached(&db_path);
        assert!(!p2.cache_hit);
        assert!(!has_cached_sesno(&db_path), "mtime header refresh must evict stale sesno");

        let bad1 = probe_header_cached(&bad_path);
        assert!(!bad1.cache_hit);
        assert!(bad1.warning.as_deref().is_some_and(|w| w.contains("dabacon")));
        let bad2 = probe_header_cached(&bad_path);
        assert!(bad2.cache_hit);
        assert!(bad2.info.is_none());

        invalidate(&db_path);
        invalidate(&bad_path);
    }

    #[test]
    fn enumerate_candidate_dirs_filters_non_candidates_and_subdirs() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let valid = tmp.path().join("ams8000_0001");
        let copy = tmp.path().join("ams8000_0001 copy");
        let incoming = tmp.path().join("ams8000_0001.incoming");
        std::fs::write(&valid, b"ok").unwrap();
        std::fs::write(&copy, b"copy").unwrap();
        std::fs::write(&incoming, b"tmp").unwrap();
        std::fs::write(sub.join("amssys"), b"sys").unwrap();

        let enumerated = enumerate_candidate_dirs(&[tmp.path().to_path_buf()], 2);
        assert_eq!(enumerated.len(), 1);
        assert!(enumerated[0].walk_errors.is_empty());
        let names: Vec<String> = enumerated[0]
            .paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"ams8000_0001".to_string()));
        assert!(names.contains(&"amssys".to_string()));
        assert!(!names.contains(&"ams8000_0001 copy".to_string()));
        assert!(!names.contains(&"ams8000_0001.incoming".to_string()));
    }
}
