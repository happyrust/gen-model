use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::case::{Case, watch_list};

const SEED_FORMAT_VERSION: &str = "seed-cache-v3";
const READY_MARKER: &str = "READY";
const DEFAULT_MAX_SEED_ENTRIES: usize = 4;
const STALE_TMP_MAX_AGE: Duration = Duration::from_secs(3600);

pub fn enabled() -> bool {
    match std::env::var("AIOS_REPLAY_SEED_CACHE") {
        Ok(val) => !matches!(val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"),
        Err(_) => true,
    }
}

pub fn startup_cal_equip_enabled() -> bool {
    match std::env::var("AIOS_REPLAY_STARTUP_CAL_EQUIP") {
        Ok(val) => matches!(val.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"),
        Err(_) => false,
    }
}

pub fn cache_root(repo: &Path) -> PathBuf {
    match std::env::var_os("AIOS_REPLAY_SEED_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => repo.join("output/increment-replay/.seed-cache"),
    }
}

fn init_starts(case: &Case) -> Vec<u32> {
    let mut starts = Vec::with_capacity(1 + case.companions.len());
    starts.push(case.start);
    for companion in &case.companions {
        starts.push(companion.start);
    }
    starts
}

fn env_targets_any_session(value: &str, starts: &[u32]) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '*')
        .any(|tok| tok == "*" || starts.iter().any(|s| tok == s.to_string()))
}

fn is_post_init_env_key(key: &str, value: &str, starts: &[u32]) -> bool {
    if matches!(
        key,
        "AIOS_WATCH_POLL_SECS" | "AIOS_WATCH_MIN_SWEEP_GAP_SECS" | "AIOS_WATCH_SETTLE_MS"
    ) {
        return true;
    }
    matches!(
        key,
        "AIOS_TEST_FAIL_DATA_ENDS" | "AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY"
    ) && !env_targets_any_session(value, starts)
}

/// 纯结构判断：仅检查用例是否在 `init` 阶段存在阻塞性测试钩子（不读取环境变量）。
pub fn is_case_structurally_cacheable(case: &Case) -> bool {
    let starts = init_starts(case);
    for (key, value) in &case.service_env {
        if key.starts_with("AIOS_TEST_") && !is_post_init_env_key(key, value, &starts) {
            return false;
        }
    }
    true
}

/// 仅当开关开启且用例结构允许时，才启用起点快照的复用与保存。
pub fn is_case_cacheable(case: &Case) -> bool {
    enabled() && is_case_structurally_cacheable(case)
}

/// 剔除每次随机分配端口的 `v_port` 与 `http_api_addr` 行，使同一份推导配置得出相同指纹。
pub fn normalize_db_option(text: &str) -> String {
    text.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                return true;
            }
            let key = trimmed.split('=').next().unwrap_or("").trim();
            !matches!(key, "v_port" | "http_api_addr")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn fast_sibling_stamp(path: &Path) -> io::Result<String> {
    const EDGE_BYTES: usize = 8192;
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut hasher = Sha256::new();
    hasher.update(len.to_le_bytes());
    if len <= (EDGE_BYTES * 2) as u64 {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf)?;
        hasher.update(&buf);
    } else {
        let mut head = [0u8; EDGE_BYTES];
        file.read_exact(&mut head)?;
        hasher.update(&head);
        file.seek(SeekFrom::End(-(EDGE_BYTES as i64)))?;
        let mut tail = [0u8; EDGE_BYTES];
        file.read_exact(&mut tail)?;
        hasher.update(&tail);
    }
    Ok(format!("{len}:{:x}", hasher.finalize()))
}

fn exe_stamp(path: &Path) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    let mtime = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Ok(format!("{}:{mtime}", meta.len()))
}

fn canonical_or_norm(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn feed(hasher: &mut Sha256, label: &str, value: &str) {
    hasher.update(label.as_bytes());
    hasher.update(b"=");
    hasher.update(value.len().to_le_bytes());
    hasher.update(value.as_bytes());
    hasher.update(b"\n");
}

/// 为一条回放用例的起点状态生成 24 位小写 hex 强指纹键；读取输入失败时返回 `Err` 以便回退冷初始化。
pub fn compute_seed_key(
    case: &Case,
    project_root: &Path,
    work_files: &[(u32, &str, u32, bool, &Path)],
    derived_db_option: &str,
    surreal_scripts_dir: &Path,
    server_exe: &Path,
    surreal_exe: &Path,
) -> io::Result<String> {
    let mut hasher = Sha256::new();
    feed(&mut hasher, "format", SEED_FORMAT_VERSION);
    let root_norm = project_root.to_string_lossy().replace('\\', "/");
    feed(&mut hasher, "project_root", &root_norm);

    match &case.project {
        Some(spec) => {
            feed(&mut hasher, "project.name", &spec.name);
            feed(&mut hasher, "project.code", &spec.code.to_string());
            feed(&mut hasher, "project.mdb", &spec.mdb);
            feed(
                &mut hasher,
                "project.cat",
                &spec.catalogue_project_priority.join(","),
            );
        }
        None => feed(&mut hasher, "project", "<default-ams>"),
    }

    let mut watches = watch_list(case);
    watches.sort_unstable();
    let watches_text = watches
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    feed(&mut hasher, "watch_list", &watches_text);

    let mut files = work_files.to_vec();
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    let mut work_set = BTreeSet::new();
    let mut parent_dirs = BTreeSet::new();
    for (dbnum, db_file, start, non_desi, path) in files {
        let digest = sha256_file(path)?;
        let entry = format!("{dbnum}|{db_file}|{start}|{non_desi}|{digest}");
        feed(&mut hasher, "work_file", &entry);
        work_set.insert(canonical_or_norm(path));
        if let Some(parent) = path.parent() {
            parent_dirs.insert(parent.to_path_buf());
        }
    }

    // 纳入同目录所有非工作库文件的头尾与长度指纹，避免前序用例留在影子根中的库状态造成串扰。
    for dir in parent_dirs {
        let dir_rel = dir
            .strip_prefix(project_root)
            .unwrap_or(&dir)
            .to_string_lossy()
            .replace('\\', "/");
        let mut siblings: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                continue;
            }
            if work_set.contains(&canonical_or_norm(&path)) {
                continue;
            }
            siblings.push((entry.file_name().to_string_lossy().into_owned(), path));
        }
        siblings.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in siblings {
            let stamp = fast_sibling_stamp(&path)?;
            feed(
                &mut hasher,
                "sibling_db_file",
                &format!("{dir_rel}|{name}|{stamp}"),
            );
        }
    }

    feed(
        &mut hasher,
        "db_option",
        &normalize_db_option(derived_db_option),
    );

    let mut scripts: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(surreal_scripts_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            scripts.push((entry.file_name().to_string_lossy().into_owned(), path));
        }
    }
    scripts.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, path) in scripts {
        let digest = sha256_file(&path)?;
        feed(&mut hasher, "surql", &format!("{name}:{digest}"));
    }

    feed(&mut hasher, "server_exe", &exe_stamp(server_exe)?);
    feed(&mut hasher, "surreal_exe", &exe_stamp(surreal_exe)?);
    feed(
        &mut hasher,
        "startup_cal_equip",
        if startup_cal_equip_enabled() { "1" } else { "0" },
    );

    let starts = init_starts(case);
    let init_env: BTreeMap<&str, &str> = case
        .service_env
        .iter()
        .filter(|(k, v)| !is_post_init_env_key(k, v, &starts))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for (k, v) in init_env {
        feed(&mut hasher, "env", &format!("{k}={v}"));
    }

    let hex = format!("{:x}", hasher.finalize());
    Ok(hex[..24].to_string())
}

fn copy_dir_tree(src: &Path, dst: &Path, skip_lock: bool, hardlink_sst: bool) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if skip_lock && name_str.eq_ignore_ascii_case("LOCK") {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_tree(&src_path, &dst_path, skip_lock, hardlink_sst)?;
        } else if file_type.is_file() {
            let is_sst = src_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sst"));
            if hardlink_sst && is_sst {
                if fs::hard_link(&src_path, &dst_path).is_err() {
                    fs::copy(&src_path, &dst_path)?;
                }
            } else {
                fs::copy(&src_path, &dst_path)?;
            }
        }
    }
    Ok(())
}

fn is_accel_tree_file(name: &str) -> bool {
    name.starts_with("accel_tree")
}

fn cleanup_restored_run_dir(run_dir: &Path) {
    let _ = fs::remove_dir_all(run_dir.join("store"));
    let _ = fs::remove_dir_all(run_dir.join("assets"));
    if let Ok(entries) = fs::read_dir(run_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && is_accel_tree_file(&entry.file_name().to_string_lossy()) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// 尝试从 `<cache_root>/<key>` 恢复起点快照到 `run_dir`；任一步缺失或出错时清场回退 `false`。
pub fn restore_seed(cache_root: &Path, key: &str, run_dir: &Path) -> bool {
    let seed_dir = cache_root.join(key);
    if !seed_dir.join(READY_MARKER).is_file() {
        return false;
    }
    let src_store = seed_dir.join("store");
    if !src_store.is_dir() {
        return false;
    }
    let dst_store = run_dir.join("store");
    if dst_store.exists() {
        let _ = fs::remove_dir_all(&dst_store);
    }
    if copy_dir_tree(&src_store, &dst_store, true, true).is_err() {
        cleanup_restored_run_dir(run_dir);
        return false;
    }
    let src_assets = seed_dir.join("assets");
    if src_assets.is_dir() {
        let dst_assets = run_dir.join("assets");
        if dst_assets.exists() {
            let _ = fs::remove_dir_all(&dst_assets);
        }
        if copy_dir_tree(&src_assets, &dst_assets, false, false).is_err() {
            cleanup_restored_run_dir(run_dir);
            return false;
        }
    }
    if let Ok(entries) = fs::read_dir(&seed_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if path.is_file()
                && is_accel_tree_file(&name.to_string_lossy())
                && fs::copy(&path, run_dir.join(&name)).is_err()
            {
                cleanup_restored_run_dir(run_dir);
                return false;
            }
        }
    }
    true
}

fn max_seed_entries() -> usize {
    std::env::var("AIOS_REPLAY_SEED_MAX_ENTRIES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(DEFAULT_MAX_SEED_ENTRIES)
}

/// 淘汰旧起点快照与超过 1 小时的残留临时目录，避免 `.seed-cache` 无限膨胀。
pub fn prune_old_seeds(cache_root: &Path, keep_key: &str, max_entries: usize) {
    let Ok(entries) = fs::read_dir(cache_root) else {
        return;
    };
    let now = SystemTime::now();
    let mut ready_dirs: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp-") || name.contains(".stale-") {
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && now.duration_since(modified).unwrap_or_default() > STALE_TMP_MAX_AGE
            {
                let _ = fs::remove_dir_all(&path);
            }
            continue;
        }
        let marker = path.join(READY_MARKER);
        if let Ok(meta) = fs::metadata(&marker)
            && meta.is_file()
        {
            if name == keep_key {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            ready_dirs.push((modified, name, path));
        }
    }
    ready_dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let keep_others = max_entries.saturating_sub(1);
    for (_, _, old_dir) in ready_dirs.into_iter().skip(keep_others) {
        let _ = fs::remove_dir_all(old_dir);
    }
}

/// 在服务与 SurrealDB 已安全退出后，将 `run_dir` 的起点状态原子保存至 `<cache_root>/<key>`。
pub fn save_seed(cache_root: &Path, key: &str, run_dir: &Path) -> io::Result<()> {
    let seed_dir = cache_root.join(key);
    if seed_dir.join(READY_MARKER).is_file() {
        return Ok(());
    }
    fs::create_dir_all(cache_root)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let tmp_dir = cache_root.join(format!("{key}.tmp-{pid}-{nanos}"));
    let result = (|| -> io::Result<()> {
        fs::create_dir_all(&tmp_dir)?;
        let src_store = run_dir.join("store");
        if !src_store.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing store dir {}", src_store.display()),
            ));
        }
        copy_dir_tree(&src_store, &tmp_dir.join("store"), true, false)?;
        let src_assets = run_dir.join("assets");
        if src_assets.is_dir() {
            copy_dir_tree(&src_assets, &tmp_dir.join("assets"), false, false)?;
        }
        for entry in fs::read_dir(run_dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if path.is_file() && is_accel_tree_file(&name.to_string_lossy()) {
                fs::copy(&path, tmp_dir.join(&name))?;
            }
        }
        fs::write(tmp_dir.join(READY_MARKER), b"ok\n")?;
        if seed_dir.join(READY_MARKER).is_file() {
            return Ok(());
        }
        if seed_dir.exists() && !seed_dir.join(READY_MARKER).is_file() {
            let stale_dir = cache_root.join(format!("{key}.stale-{pid}-{nanos}"));
            if fs::rename(&seed_dir, &stale_dir).is_ok() {
                let _ = fs::remove_dir_all(&stale_dir);
            } else if seed_dir.join(READY_MARKER).is_file() {
                return Ok(());
            }
        }
        match fs::rename(&tmp_dir, &seed_dir) {
            Ok(()) => Ok(()),
            Err(_) if seed_dir.join(READY_MARKER).is_file() => Ok(()),
            Err(err) => Err(err),
        }
    })();
    if result.is_err() || tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }
    if result.is_ok() {
        prune_old_seeds(cache_root, key, max_seed_entries());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_case() -> Case {
        serde_json::from_value(serde_json::json!({
            "name": "sample",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "start": 725,
            "steps": []
        }))
        .expect("sample case")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "increment-replay-seed-cache-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn normalize_db_option_strips_random_ports_only() {
        let raw = "# comment\nproject_path = \"D:/shadow\"\nhttp_api_addr = \"127.0.0.1:41234\"\nv_ip = \"127.0.0.1\"\nv_port = 51234\nwatch_dbnums = [8000]\n";
        let norm = normalize_db_option(raw);
        assert!(norm.contains("project_path = \"D:/shadow\""));
        assert!(norm.contains("watch_dbnums = [8000]"));
        assert!(norm.contains("v_ip = \"127.0.0.1\""));
        assert!(!norm.contains("http_api_addr"));
        assert!(!norm.contains("v_port"));
    }

    #[test]
    fn seed_key_changes_when_file_hash_sibling_or_watch_changes() {
        let dir = temp_dir("key");
        let work_dir = dir.join("AvevaMarineSample/ams000");
        fs::create_dir_all(&work_dir).unwrap();
        let work = work_dir.join("ams8000_0001");
        let sibling = work_dir.join("ams7997_0001");
        let surql_dir = dir.join("surreal");
        fs::create_dir_all(&surql_dir).unwrap();
        fs::write(surql_dir.join("fn.surql"), b"DEFINE FUNCTION fn::a() {};").unwrap();
        let server = dir.join("server.exe");
        let surreal = dir.join("surreal.exe");
        fs::write(&server, b"srv").unwrap();
        fs::write(&surreal, b"sdb").unwrap();
        fs::write(&work, b"v1").unwrap();
        fs::write(&sibling, b"sib-v1").unwrap();

        let mut case_a = sample_case();
        case_a.service_env.insert("AIOS_WATCH_POLL_SECS".into(), "1".into());
        case_a
            .service_env
            .insert("AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY".into(), "727:20000".into());

        let mut case_b = sample_case();
        case_b.name = "another-case".into();
        case_b.service_env.insert("AIOS_WATCH_POLL_SECS".into(), "30".into());

        let files = [(8000u32, "AvevaMarineSample/ams000/ams8000_0001", 725u32, false, work.as_path())];
        let k1 = compute_seed_key(&case_a, &dir, &files, "watch_dbnums = [8000]\nv_port = 1\n", &surql_dir, &server, &surreal).unwrap();
        let k2 = compute_seed_key(&case_b, &dir, &files, "watch_dbnums = [8000]\nv_port = 9999\n", &surql_dir, &server, &surreal).unwrap();
        assert_eq!(k1, k2, "相同起点、配置、非 init 环境变量应共享同一个种子键");

        fs::write(&sibling, b"sib-v2").unwrap();
        let k_sib = compute_seed_key(&case_a, &dir, &files, "watch_dbnums = [8000]\nv_port = 1\n", &surql_dir, &server, &surreal).unwrap();
        assert_ne!(k1, k_sib, "同目录伙伴/兄弟库文件内容变化必须使种子键失效");

        let mut case_reconcile = sample_case();
        case_reconcile.service_env.insert("AIOS_WATCH_RECONCILE_SECS".into(), "5".into());
        let k_rec = compute_seed_key(&case_reconcile, &dir, &files, "watch_dbnums = [8000]\nv_port = 1\n", &surql_dir, &server, &surreal).unwrap();
        assert_ne!(k_sib, k_rec, "AIOS_WATCH_RECONCILE_SECS 影响 init 对账，必须使种子键失效");

        fs::write(&work, b"v2").unwrap();
        let k3 = compute_seed_key(&case_a, &dir, &files, "watch_dbnums = [8000]\nv_port = 1\n", &surql_dir, &server, &surreal).unwrap();
        assert_ne!(k_sib, k3, "工作文件内容变化必须使种子键失效");

        case_b.watch_dbnums = vec![8000, 7997];
        let k4 = compute_seed_key(&case_b, &dir, &files, "watch_dbnums = [8000, 7997]\nv_port = 9999\n", &surql_dir, &server, &surreal).unwrap();
        assert_ne!(k3, k4, "watch_list 变化必须使种子键失效");

        let missing = dir.join("missing.exe");
        assert!(compute_seed_key(&case_a, &dir, &files, "watch_dbnums = [8000]\n", &surql_dir, &missing, &surreal).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_cache_eligibility_skips_init_test_hooks() {
        let mut c = sample_case();
        c.service_env.insert("AIOS_WATCH_POLL_SECS".into(), "1".into());
        c.service_env.insert("AIOS_TEST_FAIL_DATA_ENDS".into(), "8000:726".into());
        c.service_env
            .insert("AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY".into(), "727:20000".into());
        assert!(is_case_structurally_cacheable(&c));

        let mut c_init_delay = sample_case();
        c_init_delay
            .service_env
            .insert("AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH".into(), "8000/725:5000".into());
        assert!(!is_case_structurally_cacheable(&c_init_delay));

        let mut c_init_fail = sample_case();
        c_init_fail
            .service_env
            .insert("AIOS_TEST_FAIL_DATA_ENDS".into(), "8000:725".into());
        assert!(!is_case_structurally_cacheable(&c_init_fail));

        let mut c_wildcard = sample_case();
        c_wildcard
            .service_env
            .insert("AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY".into(), "*:20000".into());
        assert!(!is_case_structurally_cacheable(&c_wildcard));

        let mut c_companion: Case = serde_json::from_value(serde_json::json!({
            "name": "sample-companion",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "start": 725,
            "companions": [
                { "dbnum": 7997, "db_file": "AvevaMarineSample/ams000/ams7997_0001", "start": 443 }
            ],
            "service_env": { "AIOS_TEST_FAIL_DATA_ENDS": "7997:443" },
            "steps": []
        }))
        .expect("companion case");
        assert!(!is_case_structurally_cacheable(&c_companion));
        c_companion
            .service_env
            .insert("AIOS_TEST_FAIL_DATA_ENDS".into(), "7997:444".into());
        assert!(is_case_structurally_cacheable(&c_companion));
    }

    #[test]
    fn seed_cache_prune_keeps_newest_and_current() {
        let dir = temp_dir("prune");
        for name in ["k-old", "k-mid", "k-new", "k-keep"] {
            let sub = dir.join(name);
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join(READY_MARKER), b"ok\n").unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        prune_old_seeds(&dir, "k-keep", 2);
        assert!(dir.join("k-keep").is_dir());
        assert!(dir.join("k-new").is_dir());
        assert!(!dir.join("k-old").exists());
        assert!(!dir.join("k-mid").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_cache_save_and_restore_skips_lock_and_preserves_files() {
        let dir = temp_dir("io");
        let cache = dir.join("cache");
        let run1 = dir.join("run1");
        let run2 = dir.join("run2");
        fs::create_dir_all(run1.join("store/sub")).unwrap();
        fs::create_dir_all(run1.join("assets/mesh")).unwrap();
        fs::create_dir_all(&run2).unwrap();

        fs::write(run1.join("store/LOCK"), b"locked").unwrap();
        fs::write(run1.join("store/000012.sst"), b"sst-bytes").unwrap();
        fs::write(run1.join("store/CURRENT"), b"MANIFEST-000001\n").unwrap();
        fs::write(run1.join("store/sub/extra"), b"nested").unwrap();
        fs::write(run1.join("assets/mesh/a.glb"), b"glb").unwrap();
        fs::write(run1.join("accel_tree.bin"), b"accel").unwrap();

        save_seed(&cache, "abc123", &run1).expect("save seed");
        assert!(cache.join("abc123/READY").is_file());
        assert!(!cache.join("abc123/store/LOCK").exists());

        assert!(restore_seed(&cache, "abc123", &run2));
        assert!(!run2.join("store/LOCK").exists());
        assert_eq!(fs::read(run2.join("store/000012.sst")).unwrap(), b"sst-bytes");
        assert_eq!(fs::read(run2.join("store/CURRENT")).unwrap(), b"MANIFEST-000001\n");
        assert_eq!(fs::read(run2.join("store/sub/extra")).unwrap(), b"nested");
        assert_eq!(fs::read(run2.join("assets/mesh/a.glb")).unwrap(), b"glb");
        assert_eq!(fs::read(run2.join("accel_tree.bin")).unwrap(), b"accel");
        assert!(!restore_seed(&cache, "missing", &run2));

        let _ = fs::remove_dir_all(&dir);
    }
}
