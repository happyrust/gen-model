//! 升级的落盘与判定（设计 5.1 路径把关、5.2 逐个文件怎么判、4.4 会话、5.8 布局）。
//!
//! 这一层只管「算什么」，不管 HTTP：`server.rs` 把请求解析好交进来。
//!
//! 落盘布局（`<根>\run\gui\upgrade\`）：
//!
//! ```text
//! blobs\<sha256>                     收齐并核对过的内容（跨会话共用）
//! blobs\<sha256>.part                没收完的
//! blobs\<sha256>.local               正在从盘上别的路径复制过来的（核对过才改名成 <sha256>）
//! sessions\<会话号>\manifest.json    收下的清单原文
//! sessions\<会话号>\state.json       会话状态
//! history.jsonl                      每次升级、换回一行（U2 写）
//! inventory-cache.json               路径、大小、改动时间 → sha256
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use deploy_dash_proto as proto;

/// 一个内容（按 sha256 去重）在磁盘上的状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobState {
    /// 收齐并核对过的字节数（= 清单里的 bytes 时算齐）。
    pub have: u64,
    pub complete: bool,
}

/// 清单里的一条路径过不过关（设计 5.1）。
///
/// 不合格时返回「第几条 + 为什么」，调用方整份拒绝。
pub fn check_rel_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("路径是空的".into());
    }
    if path.len() > 240 {
        return Err(format!("整条超过 240 个字符（{} 个）", path.len()));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err("是绝对路径".into());
    }
    if path.contains('\\') {
        return Err("用的是反斜杠：清单里的路径一律用 / 分隔".into());
    }
    if path.contains(':') {
        return Err("带冒号（盘符或数据流）".into());
    }
    for seg in path.split('/') {
        if seg.is_empty() {
            return Err("有一段是空的（连续的 /）".into());
        }
        if seg == "." || seg == ".." {
            return Err("有 . 或 .. 这一段".into());
        }
        if seg.ends_with(' ') || seg.ends_with('.') {
            return Err("有一段以空格或点结尾".into());
        }
        if seg.chars().any(|c| c.is_control()) {
            return Err("有控制字符".into());
        }
        if seg.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*')) {
            return Err("有 < > \" | ? * 之一".into());
        }
        if is_device_name(seg) {
            return Err(format!("「{seg}」是设备名"));
        }
    }
    let lower = path.to_ascii_lowercase();
    if lower == "stack.toml" {
        return Err("stack.toml 是用户自己的配置，升级不碰".into());
    }
    if lower == "release.json" {
        return Err("release.json 单独处理（换文件之后才放），不进 files".into());
    }
    for dir in ["run/", "logs/", "data/", "work/", "tmp/"] {
        if lower.starts_with(dir) {
            return Err(format!("在 {dir} 下面：这些是运行目录，升级不碰"));
        }
    }
    Ok(())
}

/// 去掉扩展名后是不是 Windows 设备名（不分大小写）。
fn is_device_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0')
}

/// 校验会话号：非空、<= 64 字符、只允许 `[A-Za-z0-9_-]`，拦截 `..`、`\`、`/`、`:`。
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 校验 SHA-256：64 位小写十六进制。
pub fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 整份清单的路径与哈希把关（含 `files`、`release_json.sha256`、`agent.sha256`）。返回第一处不合格（设计 5.1：整份拒绝）。
pub fn check_manifest_paths(manifest: &proto::UpgradeManifest) -> Result<(), String> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for f in &manifest.files {
        check_rel_path(&f.path).map_err(|e| format!("{}：{e}", f.path))?;
        let lower = f.path.to_ascii_lowercase();
        if let Some(prev) = seen.insert(lower, &f.path) {
            return Err(format!("{} 和 {prev} 不分大小写时相同", f.path));
        }
        if !valid_sha256(&f.sha256) {
            return Err(format!("{}：sha256 要是 64 位小写十六进制", f.path));
        }
    }
    if let Some(rj) = &manifest.release_json
        && !valid_sha256(&rj.sha256)
    {
        return Err("release_json.sha256 要是 64 位小写十六进制".into());
    }
    if let Some(a) = &manifest.agent
        && !valid_sha256(&a.sha256)
    {
        return Err("agent.sha256 要是 64 位小写十六进制".into());
    }
    Ok(())
}

/// 判定结果（设计 5.2 那张表）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub add: Vec<String>,
    pub replace: Vec<String>,
    pub delete: Vec<String>,
    /// 本机改过、包也没改它：留着不动。
    pub kept_modified: Vec<String>,
    /// 本机改过、包也改了它：留着本机的，新版另存到 `conflicts\<路径>`。
    pub conflicts: Vec<String>,
    /// 盘上没有（已装清单里有，但文件不在了）。
    pub missing_on_disk: Vec<String>,
}

impl Decision {
    pub fn changed(&self) -> usize {
        self.add.len() + self.replace.len() + self.delete.len()
    }

    pub fn nothing_to_do(&self) -> bool {
        self.changed() == 0
    }
}

/// 照设计 5.2 逐个文件判。
///
/// - `installed`：已装清单（`<根>\release.json` 的 files）。
/// - `new`：来源包的清单。
/// - `disk`：已装清单里每个路径在磁盘上的实际 sha256；文件不在就不放这一项（或放空串）。
/// - `overwrite`：点名要覆盖的「本机改过」的路径。
pub fn decide(
    installed: &[proto::UpgradeFile],
    new: &[proto::UpgradeFile],
    disk: &HashMap<String, Option<String>>,
    overwrite: &[String],
) -> Decision {
    let mut d = Decision::default();
    let old: BTreeMap<&str, &str> = installed.iter().map(|f| (f.path.as_str(), f.sha256.as_str())).collect();
    let fresh: BTreeMap<&str, &str> = new.iter().map(|f| (f.path.as_str(), f.sha256.as_str())).collect();
    let overwrite: std::collections::HashSet<&str> = overwrite.iter().map(|s| s.as_str()).collect();

    for f in new {
        let disk_hash = disk.get(&f.path).cloned().flatten();
        match old.get(f.path.as_str()) {
            // 已装清单里没有它：盘上也没有就是 add；盘上有同内容算相同，不同内容算冲突
            None => match disk_hash {
                None => d.add.push(f.path.clone()),
                Some(h) if h == f.sha256 => {}
                Some(_) => {
                    if overwrite.contains(f.path.as_str()) {
                        d.replace.push(f.path.clone());
                    } else {
                        d.conflicts.push(f.path.clone());
                    }
                }
            },
            Some(old_hash) => match disk_hash {
                None => {
                    // 已装清单里有、盘上没了：当作「本机删了」，放回去
                    d.missing_on_disk.push(f.path.clone());
                    d.add.push(f.path.clone());
                }
                Some(h) if h == f.sha256 => {} // 盘 = 新
                Some(h) if h == *old_hash => {
                    if f.sha256 == *old_hash {
                        // 新旧一样、盘也是它：不动
                    } else {
                        d.replace.push(f.path.clone())
                    }
                }
                Some(_) => {
                    // 盘 ≠ 旧：本机改过
                    if f.sha256 == *old_hash {
                        d.kept_modified.push(f.path.clone());
                    } else if overwrite.contains(f.path.as_str()) {
                        d.replace.push(f.path.clone());
                    } else {
                        d.conflicts.push(f.path.clone());
                    }
                }
            },
        }
    }

    for f in installed {
        if fresh.contains_key(f.path.as_str()) {
            continue;
        }
        // 只在旧清单里：盘 = 旧才删；本机改过就留着
        match disk.get(&f.path).cloned().flatten() {
            Some(h) if h == f.sha256 => d.delete.push(f.path.clone()),
            Some(_) => d.kept_modified.push(f.path.clone()),
            None => {}
        }
    }

    d.add.sort();
    d.replace.sort();
    d.delete.sort();
    d.kept_modified.sort();
    d.conflicts.sort();
    d.missing_on_disk.sort();
    d
}

/// 要不要停服务（设计 5.3）：要换的路径全在 `web/`、`www/` 下面，或者是根下的 `.md` / `.txt`，就不停。
pub fn needs_stop(d: &Decision) -> bool {
    d.add.iter().chain(d.replace.iter()).chain(d.delete.iter()).any(|p| {
        let lower = p.to_ascii_lowercase();
        if lower.starts_with("web/") || lower.starts_with("www/") {
            return false;
        }
        if !lower.contains('/') && (lower.ends_with(".md") || lower.ends_with(".txt")) {
            return false;
        }
        true
    })
}

/// 这次换文件要从内容库里取哪些内容：sha256 → 字节数（设计 4.4「只要缺的」）。
///
/// - 判成 `add` / `replace` 的路径要新内容；`conflicts` 也要（新版另存一份到 `conflicts\<路径>`）。
/// - 盘上已经是新内容的、本机改过而包没改的（`kept_modified`）都不动，用不到内容。
/// - `release.json`：盘上那份不是这个 sha256 才要（`release_json_on_disk` 是盘上那份的 sha256）。
///
/// 代理 exe 不算在这里：它不是换文件用的，自更新时单独从内容库取。
pub fn swap_blobs(manifest: &proto::UpgradeManifest, decision: &Decision, release_json_on_disk: Option<&str>) -> BTreeMap<String, u64> {
    let by_path: HashMap<&str, &proto::UpgradeFile> = manifest.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut out = BTreeMap::new();
    for path in decision.add.iter().chain(&decision.replace).chain(&decision.conflicts) {
        if let Some(f) = by_path.get(path.as_str()) {
            out.insert(f.sha256.clone(), f.bytes);
        }
    }
    if let Some(rj) = &manifest.release_json
        && release_json_on_disk != Some(rj.sha256.as_str())
    {
        out.insert(rj.sha256.clone(), rj.bytes);
    }
    out
}

/// 清单里这次用不到的内容（sha256）：清单里的全部内容，去掉换文件要的（[`swap_blobs`]）和代理 exe。
///
/// 同一份内容只要还有一处要用（别的路径要换、或者它就是代理 exe），就不算用不到。
pub fn unneeded_blobs(manifest: &proto::UpgradeManifest, decision: &Decision, release_json_on_disk: Option<&str>) -> BTreeSet<String> {
    let mut keep = swap_blobs(manifest, decision, release_json_on_disk);
    if let Some(a) = &manifest.agent {
        keep.insert(a.sha256.clone(), a.bytes);
    }
    let mut out = BTreeSet::new();
    for f in &manifest.files {
        if !keep.contains_key(&f.sha256) {
            out.insert(f.sha256.clone());
        }
    }
    if let Some(rj) = &manifest.release_json
        && !keep.contains_key(&rj.sha256)
    {
        out.insert(rj.sha256.clone());
    }
    out
}

/// `<根>\release.json` 这个文件本身的 sha256（没有或读不了就是 `None`）。
pub fn release_json_sha256(root: &Path) -> Option<String> {
    file_sha256(&root.join("release.json")).ok()
}

/// 要的内容盘上别的路径正好有，就在本机复制进内容库，不用再传（设计 4.4：「服务器上任何地方已经有的内容不算缺」）。
///
/// - `need`：要的内容（sha256 → 字节数）；已经在内容库里的跳过。
/// - `disk`：已装清单里每个路径在盘上的实际 sha256（[`disk_hashes`] 的结果，可能来自缓存）。
///
/// 复制完重算一遍 sha256，对不上的不留。返回复制成功的那些 sha256。
pub fn stage_from_disk(root: &Path, need: &BTreeMap<String, u64>, disk: &HashMap<String, Option<String>>) -> Vec<String> {
    // sha256 → 盘上有这份内容的路径（取排在最前的一个，结果和遍历顺序无关）
    let mut found: HashMap<&str, &str> = HashMap::new();
    for (path, sha) in disk {
        if let Some(sha) = sha {
            let slot = found.entry(sha.as_str()).or_insert(path.as_str());
            if path.as_str() < *slot {
                *slot = path.as_str();
            }
        }
    }
    let mut staged = Vec::new();
    for (sha, bytes) in need {
        if !valid_sha256(sha) || blob_len(root, sha) == Some(*bytes) {
            continue;
        }
        let Some(rel) = found.get(sha.as_str()) else { continue };
        let Ok(src) = safe_join(root, rel) else { continue };
        if copy_into_blobs(root, &src, sha, *bytes) {
            staged.push(sha.clone());
        }
    }
    staged
}

/// 把盘上的一个文件复制成内容库里的 `<sha256>`：写到临时文件，字节数和 sha256 都对了才改名就位。
fn copy_into_blobs(root: &Path, src: &Path, sha: &str, bytes: u64) -> bool {
    // 临时文件名按 sha256 起，两处同时复制同一份会互相踩：一次只让一处复制
    static STAGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let dir = blobs_dir(root);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let tmp = dir.join(format!("{sha}.local"));
    let ok = copy_hashing(src, &tmp).is_ok_and(|(n, h)| n == bytes && h == sha) && std::fs::rename(&tmp, dir.join(sha)).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

/// 边复制边算 sha256，返回（字节数, sha256）。
///
/// 自己读写而不用 `std::fs::copy`：那个会把源文件的改动时间和只读属性一起带过来，
/// 而内容库里的文件要和传上来的一个样（改动时间是收到的时刻，清理按它算保留期）。
fn copy_hashing(src: &Path, dst: &Path) -> std::io::Result<(u64, String)> {
    use std::io::{Read, Write};
    let mut from = std::fs::File::open(src)?;
    let mut to = std::fs::File::create(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        to.write_all(&buf[..n])?;
        total += n as u64;
    }
    to.flush()?;
    Ok((total, hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

/// 相对路径能不能安全地拼到根下面（动手前再查一次，设计 5.1 末段：每一级目录不能是联接点）。
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    check_rel_path(rel)?;
    let mut out = root.to_path_buf();
    for seg in rel.split('/') {
        out.push(seg);
    }
    // 再核一遍：拼出来的路径必须真的在根下面（防 Windows 的路径归一化意外）
    let norm_root = normalize(root);
    let norm_out = normalize(&out);
    if !norm_out.starts_with(&norm_root) {
        return Err(format!("{rel}：拼出来不在根下面"));
    }
    Ok(out)
}

/// 逐级检查已存在的目录不是联接点 / 符号链接。
pub fn check_no_reparse(root: &Path, rel: &str) -> Result<(), String> {
    let mut cur = root.to_path_buf();
    for seg in rel.split('/') {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(format!("{}：是符号链接 / 联接点，升级不动手", cur.display()));
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                    if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Err(format!("{}：是联接点，升级不动手", cur.display()));
                    }
                }
            }
            Err(_) => return Ok(()), // 后面还不存在，剩下的不用查
        }
    }
    Ok(())
}

/// 词法归一化（不碰磁盘）：去掉 `.`、处理 `..`。
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 算一个文件的 sha256（小写十六进制）。
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// `<根>\run\gui\upgrade\`
pub fn upgrade_dir(root: &Path) -> PathBuf {
    root.join("run").join("gui").join("upgrade")
}

pub fn blobs_dir(root: &Path) -> PathBuf {
    upgrade_dir(root).join("blobs")
}

pub fn sessions_dir(root: &Path) -> PathBuf {
    upgrade_dir(root).join("sessions")
}

pub fn session_dir(root: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_session_id(id) {
        return Err(format!("会话号不合法（只允许 1–64 个 [A-Za-z0-9_-]）：{id}"));
    }
    Ok(sessions_dir(root).join(id))
}

/// 已装清单（`<根>\release.json` 的 `files`）。读不懂就是 `None`（= 不是发布包装出来的部署）。
pub fn installed_manifest(root: &Path) -> Option<proto::UpgradeManifest> {
    let text = std::fs::read_to_string(root.join("release.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(proto::UpgradeManifest {
        release: Some(proto::UpgradeReleaseId {
            name: value.get("name")?.as_str()?.to_string(),
            version: value.get("version")?.as_str()?.to_string(),
            channel: value.get("channel").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            created_at: value.get("created_at").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        }),
        components: value
            .get("components")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        Some(proto::UpgradeComponent {
                            id: c.get("id")?.as_str()?.to_string(),
                            title: c.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            version: c.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            path: c.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            sha256: c.get("sha256").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            dirty: c.get("dirty").and_then(|v| v.as_bool()).unwrap_or(false),
                            bytes: c.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        files: value
            .get("files")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| {
                        Some(proto::UpgradeFile {
                            path: f.get("path")?.as_str()?.to_string(),
                            bytes: f.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                            sha256: f.get("sha256").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        release_json: None,
        agent: None,
    })
}

/// Unix 上把可执行程序与入口脚本的目标权限设为 `0755`（属主可写，后续升级仍可覆盖）；Windows 上无需处理。
pub fn sync_executable_permission(rel: &str, src: Option<&Path>, dst: &Path) -> std::io::Result<()> {
    #[cfg(not(unix))]
    {
        let _ = (rel, src, dst);
        Ok(())
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let src_exec = src
            .and_then(|p| std::fs::metadata(p).ok())
            .is_some_and(|m| (m.permissions().mode() & 0o111) != 0);
        let rel_norm = rel.trim_start_matches("./").replace('\\', "/");
        let name_exec = rel_norm == "stack.sh" || rel_norm.ends_with(".sh") || rel_norm == "deploy-dash-agent";
        let magic_exec = if src_exec || name_exec {
            false
        } else if let Ok(mut f) = std::fs::File::open(dst) {
            let mut head = [0u8; 4];
            let n = f.read(&mut head).unwrap_or(0);
            (n >= 4 && &head == b"\x7fELF") || (n >= 2 && &head[..2] == b"#!")
        } else {
            false
        };
        if src_exec || name_exec || magic_exec {
            std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }
}

/// 已装清单里每个路径在磁盘上的实际 sha256（`None` = 文件不在）。
///
/// 按「路径、大小、改动时间」缓存：整套约 600 MB，第一次要十几秒，之后只重算变了的。
pub fn disk_hashes(root: &Path, files: &[proto::UpgradeFile]) -> HashMap<String, Option<String>> {
    let cache_path = upgrade_dir(root).join("inventory-cache.json");
    let mut cache: HashMap<String, CacheEntry> = std::fs::read_to_string(&cache_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mut out = HashMap::new();
    let mut dirty = false;
    for f in files {
        let full = match safe_join(root, &f.path) {
            Ok(p) => p,
            Err(_) => {
                out.insert(f.path.clone(), None);
                continue;
            }
        };
        let md = match std::fs::metadata(&full) {
            Ok(m) => m,
            Err(_) => {
                out.insert(f.path.clone(), None);
                if cache.remove(&f.path).is_some() {
                    dirty = true;
                }
                continue;
            }
        };
        let stamp = stamp_of(&md);
        match cache.get(&f.path) {
            Some(e) if e.bytes == md.len() && e.stamp == stamp && !e.sha256.is_empty() => {
                out.insert(f.path.clone(), Some(e.sha256.clone()));
            }
            _ => match file_sha256(&full) {
                Ok(h) => {
                    cache.insert(f.path.clone(), CacheEntry { bytes: md.len(), stamp, sha256: h.clone() });
                    dirty = true;
                    out.insert(f.path.clone(), Some(h));
                }
                Err(_) => {
                    out.insert(f.path.clone(), None);
                }
            },
        }
    }
    if dirty {
        if let Ok(dir) = std::fs::create_dir_all(upgrade_dir(root)) {
            let _ = dir;
        }
        if let Ok(text) = serde_json::to_string(&cache) {
            let _ = std::fs::write(&cache_path, text);
        }
    }
    out
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct CacheEntry {
    bytes: u64,
    stamp: u64,
    sha256: String,
}

fn stamp_of(md: &std::fs::Metadata) -> u64 {
    use std::time::UNIX_EPOCH;
    let m = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    m ^ (md.len().wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// `digest`：把「路径 + 磁盘 sha256」排序拼起来再算 sha256（设计 4.2）。面板拿它判断「和上次看到的一样」。
pub fn digest_of(disk: &HashMap<String, Option<String>>) -> String {
    let mut pairs: Vec<(&str, &str)> = disk.iter().map(|(k, v)| (k.as_str(), v.as_deref().unwrap_or(""))).collect();
    pairs.sort();
    let mut hasher = Sha256::new();
    for (path, hash) in pairs {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 一个会话在磁盘上的样子（`state.json`）。
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SessionState {
    pub id: String,
    pub state: proto::UpgradeSessionState,
    /// 清单原文（`manifest.json` 另存一份，这里留一份方便不读两遍）。
    pub manifest: Option<proto::UpgradeManifest>,
    /// 已收到的内容：sha256 → 字节数。
    pub have: HashMap<String, u64>,
    /// 清单收下时判出来的（预览用）。
    pub plan: Option<proto::UpgradePlan>,
    pub problems: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    /// 清单里这次用不到、所以不收的内容（sha256）：只出现在「盘上已经是这份内容」或「本机改过、包没改」的文件上，
    /// 收清单时照 5.2 判出来（[`unneeded_blobs`]）。老版本写的会话没有这个字段 = 空 = 清单里的全都要。
    #[serde(default)]
    pub not_needed: BTreeSet<String>,
}

impl SessionState {
    pub fn load(root: &Path, id: &str) -> Option<SessionState> {
        let dir = session_dir(root, id).ok()?;
        let text = std::fs::read_to_string(dir.join("state.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let dir = session_dir(root, &self.id).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("state.json.tmp");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, dir.join("state.json"))?;
        Ok(())
    }

    /// 这个会话要收的内容（按 sha256 去重）和字节数：清单里的，去掉这次用不到的（`not_needed`）。
    pub fn wanted(&self) -> BTreeMap<String, u64> {
        let mut out: BTreeMap<String, u64> = BTreeMap::new();
        if let Some(m) = &self.manifest {
            for f in &m.files {
                out.insert(f.sha256.clone(), f.bytes);
            }
            if let Some(rj) = &m.release_json {
                out.insert(rj.sha256.clone(), rj.bytes);
            }
            if let Some(a) = &m.agent {
                out.insert(a.sha256.clone(), a.bytes);
            }
        }
        for sha in &self.not_needed {
            out.remove(sha);
        }
        out
    }

    /// 还缺哪些（`have` 不够的），以及缺多少字节。
    pub fn missing(&self) -> (Vec<proto::UpgradeMissingBlob>, u64) {
        let mut list = Vec::new();
        let mut bytes = 0u64;
        for (sha, want) in self.wanted() {
            let have = self.have.get(&sha).copied().unwrap_or(0).min(want);
            if have < want {
                list.push(proto::UpgradeMissingBlob { sha256: sha, bytes: want, have });
                bytes += want - have;
            }
        }
        (list, bytes)
    }

    /// 内容齐了就把状态推到 `ready`。
    pub fn refresh_ready(&mut self) {
        if self.state == proto::UpgradeSessionState::Open {
            let (missing, _) = self.missing();
            if missing.is_empty() {
                self.state = proto::UpgradeSessionState::Ready;
            }
        }
    }
}

/// 把一块内容写到 `.part`，返回收到的总字节数。
pub fn append_blob(root: &Path, sha: &str, offset: u64, chunk: &[u8]) -> std::io::Result<u64> {
    use std::io::{Seek, SeekFrom, Write};
    if !valid_sha256(sha) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "sha256 不合法"));
    }
    let dir = blobs_dir(root);
    std::fs::create_dir_all(&dir)?;
    let part = dir.join(format!("{sha}.part"));
    let mut f = std::fs::OpenOptions::new().create(true).read(true).write(true).open(&part)?;
    let cur = f.metadata()?.len();
    if offset != cur {
        return Ok(cur); // 调用方据此回 offset_mismatch
    }
    f.seek(SeekFrom::Start(offset))?;
    f.write_all(chunk)?;
    f.flush()?;
    Ok(offset + chunk.len() as u64)
}

/// `.part` 的当前大小。
pub fn blob_part_len(root: &Path, sha: &str) -> u64 {
    if !valid_sha256(sha) {
        return 0;
    }
    std::fs::metadata(blobs_dir(root).join(format!("{sha}.part"))).map(|m| m.len()).unwrap_or(0)
}

/// 收齐后核对 sha256；对了就改名就位，不对就删掉 `.part`。
pub fn finish_blob(root: &Path, sha: &str, expect_bytes: u64) -> Result<bool, String> {
    if !valid_sha256(sha) {
        return Err("sha256 不合法".into());
    }
    let dir = blobs_dir(root);
    let part = dir.join(format!("{sha}.part"));
    let done = dir.join(sha);
    if done.exists() {
        return Ok(true);
    }
    let len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if len != expect_bytes {
        return Ok(false);
    }
    match file_sha256(&part) {
        Ok(h) if h == sha => {
            std::fs::rename(&part, &done).map_err(|e| format!("收齐了但改名失败：{e}"))?;
            Ok(true)
        }
        Ok(_) => {
            let _ = std::fs::remove_file(&part);
            Err("hash_mismatch".into())
        }
        Err(e) => Err(format!("算 sha256 失败：{e}")),
    }
}

/// 内容库里的字节数（已收齐的）。
pub fn blob_len(root: &Path, sha: &str) -> Option<u64> {
    if !valid_sha256(sha) {
        return None;
    }
    std::fs::metadata(blobs_dir(root).join(sha)).ok().map(|m| m.len())
}

/// 升级目录 7 天保留时间（设计 5.8）。
pub const RETENTION: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// 清理超过保留期（7 天）的已结束会话及未被未结束会话引用的内容库文件。
/// 返回（删掉的会话数, 删掉的内容库文件数）。
pub fn gc(root: &Path, retention: std::time::Duration) -> (usize, usize) {
    let mut removed_sessions = 0usize;
    let mut removed_blobs = 0usize;
    let mut live_shas = std::collections::HashSet::new();

    if let Ok(rd) = std::fs::read_dir(sessions_dir(root)) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if !valid_session_id(&id) {
                continue;
            }
            let state_path = path.join("state.json");
            let age_exceeded = std::fs::metadata(&state_path)
                .or_else(|_| std::fs::metadata(&path))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d >= retention);
            match SessionState::load(root, &id) {
                Some(s) => {
                    let ended = matches!(
                        s.state,
                        proto::UpgradeSessionState::Done
                            | proto::UpgradeSessionState::Failed
                            | proto::UpgradeSessionState::Superseded
                            | proto::UpgradeSessionState::Expired
                    );
                    if (ended || age_exceeded) && age_exceeded {
                        if std::fs::remove_dir_all(&path).is_ok() {
                            removed_sessions += 1;
                        }
                    } else {
                        for sha in s.wanted().into_keys() {
                            live_shas.insert(sha);
                        }
                    }
                }
                None => {
                    if age_exceeded && std::fs::remove_dir_all(&path).is_ok() {
                        removed_sessions += 1;
                    }
                }
            }
        }
    }

    if let Ok(rd) = std::fs::read_dir(blobs_dir(root)) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let sha = name.strip_suffix(".part").unwrap_or(&name);
            if live_shas.contains(sha) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d >= retention);
            if old && std::fs::remove_file(&path).is_ok() {
                removed_blobs += 1;
            }
        }
    }

    (removed_sessions, removed_blobs)
}

/// 磁盘剩余空间（根所在的那个盘）。
pub fn disk_free_bytes(root: &Path) -> u64 {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        }
        let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
        wide.push(0);
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
        if ok != 0 { free } else { 0 }
    }
    #[cfg(not(windows))]
    {
        let existing = root.ancestors().find(|p| p.exists()).unwrap_or_else(|| Path::new("/"));
        let Ok(out) = std::process::Command::new("df")
            .args(["-Pk", "--"])
            .arg(existing)
            .stdin(std::process::Stdio::null())
            .output()
        else {
            return 0;
        };
        if !out.status.success() {
            return 0;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(line) = text.lines().nth(1) else { return 0 };
        let Some(avail_kb) = line.split_whitespace().nth(3).and_then(|v| v.parse::<u64>().ok()) else {
            return 0;
        };
        avail_kb.saturating_mul(1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, sha: &str) -> proto::UpgradeFile {
        proto::UpgradeFile { path: path.into(), bytes: 1, sha256: sha.into() }
    }

    fn hex(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn good_paths_pass() {
        for p in ["bin/aios-database.exe", "www/index.html", "stack.ps1", "安装和测试说明.md", "schema/e3d31/x.json", "a/b/c/d.txt"] {
            assert!(check_rel_path(p).is_ok(), "{p} 应当通过");
        }
    }

    #[test]
    fn each_bad_path_is_refused_with_a_reason() {
        let cases = [
            ("", "空"),
            ("/abs/x", "绝对"),
            ("\\x", "绝对"),
            ("C:/x", "冒号"),
            ("a\\b", "反斜杠"),
            ("a//b", "空"),
            ("a/./b", ".."),
            ("../x", ".."),
            ("a/ ", "空格"),
            ("a/b.", "点"),
            ("con", "设备名"),
            ("dir/PRN.txt", "设备名"),
            ("com1", "设备名"),
            ("stack.toml", "用户自己的配置"),
            ("release.json", "单独处理"),
            ("run/x", "运行目录"),
            ("LOGS/a.log", "运行目录"),
            ("data/surreal/1", "运行目录"),
            ("work/backend/DbOption.toml", "运行目录"),
            ("tmp/x", "运行目录"),
            ("a<b", "之一"),
            ("a?b", "之一"),
        ];
        for (p, want) in cases {
            let err = check_rel_path(p).unwrap_err();
            assert!(err.contains(want), "{p:?} 的原因里应当有「{want}」，实际是「{err}」");
        }
        let long = format!("{}/x", "a".repeat(240));
        assert!(check_rel_path(&long).unwrap_err().contains("240"));
        assert!(check_rel_path("a/\u{1}b").unwrap_err().contains("控制字符"));
    }

    #[test]
    fn com0_is_not_a_device_name() {
        assert!(check_rel_path("com0").is_ok());
        assert!(check_rel_path("com10").is_ok());
    }

    #[test]
    fn manifest_rejects_duplicates_and_bad_sha() {
        let m_ok = proto::UpgradeManifest { files: vec![f("a/b", &hex('a'))], ..Default::default() };
        assert!(check_manifest_paths(&m_ok).is_ok());
        let m_dup = proto::UpgradeManifest { files: vec![f("Bin/X", &hex('a')), f("bin/x", &hex('b'))], ..Default::default() };
        let dup = check_manifest_paths(&m_dup).unwrap_err();
        assert!(dup.contains("不分大小写"), "{dup}");
        let m_bad = proto::UpgradeManifest { files: vec![f("a", "ABC")], ..Default::default() };
        let bad = check_manifest_paths(&m_bad).unwrap_err();
        assert!(bad.contains("64 位"), "{bad}");

        let m_bad_rj = proto::UpgradeManifest {
            files: vec![],
            release_json: Some(proto::UpgradeReleaseJson { bytes: 10, sha256: "../evil".into() }),
            ..Default::default()
        };
        assert!(check_manifest_paths(&m_bad_rj).unwrap_err().contains("release_json"));

        let m_bad_agent = proto::UpgradeManifest {
            files: vec![],
            agent: Some(proto::UpgradeAgentExe { kind: "headless".into(), version: "0.1.0".into(), sha256: "BAD".into(), bytes: 10 }),
            ..Default::default()
        };
        assert!(check_manifest_paths(&m_bad_agent).unwrap_err().contains("agent"));
    }

    #[test]
    fn session_id_and_sha256_reject_traversal() {
        assert!(valid_session_id("u20261113-031200-a1b2"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id(&"a".repeat(65)));
        for bad in ["..", "../x", "a/b", "a\\b", "C:x", "a.b"] {
            assert!(!valid_session_id(bad), "{bad:?} 应被拒绝");
            assert!(session_dir(Path::new("D:\\r"), bad).is_err());
        }
        assert!(valid_sha256(&hex('f')));
        assert!(!valid_sha256(&"A".repeat(64)));
        assert!(!valid_sha256("../evil"));
    }

    #[test]
    fn gc_removes_expired_ended_sessions_and_unreferenced_blobs() {
        let dir = std::env::temp_dir().join(format!("upgrade-gc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(blobs_dir(&dir)).unwrap();

        let live_sha = hex('1');
        let dead_sha = hex('2');
        let part_sha = hex('3');
        std::fs::write(blobs_dir(&dir).join(&live_sha), b"live").unwrap();
        std::fs::write(blobs_dir(&dir).join(&dead_sha), b"dead").unwrap();
        std::fs::write(blobs_dir(&dir).join(format!("{part_sha}.part")), b"part").unwrap();

        // 8 天前的时间戳
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 3600);
        for p in [
            blobs_dir(&dir).join(&live_sha),
            blobs_dir(&dir).join(&dead_sha),
            blobs_dir(&dir).join(format!("{part_sha}.part")),
        ] {
            std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(old_time).unwrap();
        }

        let live_sess = SessionState {
            id: "u-live".into(),
            state: proto::UpgradeSessionState::Open,
            manifest: Some(proto::UpgradeManifest { files: vec![f("a", &live_sha)], ..Default::default() }),
            ..Default::default()
        };
        live_sess.save(&dir).unwrap();

        let dead_sess = SessionState {
            id: "u-dead".into(),
            state: proto::UpgradeSessionState::Done,
            ..Default::default()
        };
        dead_sess.save(&dir).unwrap();
        let dead_state = session_dir(&dir, "u-dead").unwrap().join("state.json");
        std::fs::OpenOptions::new().write(true).open(&dead_state).unwrap().set_modified(old_time).unwrap();

        let (rs, rb) = gc(&dir, RETENTION);
        assert_eq!((rs, rb), (1, 2));
        assert!(blobs_dir(&dir).join(&live_sha).exists(), "仍被活跃会话引用的 blob 保留");
        assert!(!blobs_dir(&dir).join(&dead_sha).exists());
        assert!(!blobs_dir(&dir).join(format!("{part_sha}.part")).exists());
        assert!(SessionState::load(&dir, "u-live").is_some());
        assert!(SessionState::load(&dir, "u-dead").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decide_covers_the_design_table() {
        let old = vec![f("same", &hex('1')), f("repl", &hex('2')), f("keepmod", &hex('3')), f("conflict", &hex('4')), f("del", &hex('5')), f("delmod", &hex('6')), f("gone", &hex('7'))];
        let new = vec![
            f("same", &hex('1')),
            f("repl", &hex('a')),
            f("keepmod", &hex('3')),
            f("conflict", &hex('b')),
            f("added", &hex('c')),
            // 新包还带着它，但盘上已经被删了：当作 add，并记进 missing_on_disk
            f("gone", &hex('7')),
        ];
        let mut disk = HashMap::new();
        disk.insert("same".to_string(), Some(hex('1')));
        disk.insert("repl".to_string(), Some(hex('2')));
        disk.insert("keepmod".to_string(), Some(hex('9'))); // 本机改过，包没改
        disk.insert("conflict".to_string(), Some(hex('8'))); // 本机改过，包也改了
        disk.insert("del".to_string(), Some(hex('5')));
        disk.insert("delmod".to_string(), Some(hex('f'))); // 本机改过
        disk.insert("gone".to_string(), None); // 盘上没了

        let d = decide(&old, &new, &disk, &[]);
        assert_eq!(d.replace, vec!["repl"]);
        assert_eq!(d.add, vec!["added", "gone"]);
        assert_eq!(d.delete, vec!["del"]);
        assert_eq!(d.kept_modified, vec!["delmod", "keepmod"]);
        assert_eq!(d.conflicts, vec!["conflict"]);
        assert_eq!(d.missing_on_disk, vec!["gone"]);
        assert_eq!(d.changed(), 4, "repl + added + gone + del");
        assert!(!d.nothing_to_do());

        // 点名覆盖冲突的
        let d2 = decide(&old, &new, &disk, &["conflict".to_string()]);
        assert_eq!(d2.replace, vec!["conflict", "repl"]);
        assert!(d2.conflicts.is_empty());
    }

    #[test]
    fn nothing_to_do_when_identical() {
        let same = vec![f("a", &hex('1'))];
        let mut disk = HashMap::new();
        disk.insert("a".to_string(), Some(hex('1')));
        let d = decide(&same, &same, &disk, &[]);
        assert!(d.nothing_to_do());
        assert_eq!(d.changed(), 0);
    }

    #[test]
    fn stop_rules() {
        let mut d = Decision::default();
        d.replace.push("www/index.html".into());
        d.add.push("README.txt".into());
        assert!(!needs_stop(&d), "只有网页和根下的 md/txt 不用停");

        d.replace.push("bin/aios-database.exe".into());
        assert!(needs_stop(&d), "换了程序就要停");

        let mut only_web = Decision::default();
        only_web.delete.push("web/old.js".into());
        assert!(!needs_stop(&only_web));

        let mut schema = Decision::default();
        schema.add.push("schema/e3d31/x.json".into());
        assert!(needs_stop(&schema), "schema 不在 web/www 下面，要停");
    }

    #[test]
    fn safe_join_stays_under_root() {
        let root = Path::new("C:\\stack");
        assert!(safe_join(root, "bin/x.exe").is_ok());
        assert!(safe_join(root, "../evil").is_err());
        assert!(safe_join(root, "/abs").is_err());
    }

    #[test]
    fn digest_is_order_independent_and_sensitive() {
        let mut a = HashMap::new();
        a.insert("x".to_string(), Some(hex('1')));
        a.insert("y".to_string(), Some(hex('2')));
        let mut b = HashMap::new();
        b.insert("y".to_string(), Some(hex('2')));
        b.insert("x".to_string(), Some(hex('1')));
        assert_eq!(digest_of(&a), digest_of(&b), "排序后拼，和插入顺序无关");

        let mut c = a.clone();
        c.insert("y".to_string(), Some(hex('3')));
        assert_ne!(digest_of(&a), digest_of(&c), "内容变了 digest 就变");

        let mut d = a.clone();
        d.insert("x".to_string(), None);
        assert_ne!(digest_of(&a), digest_of(&d), "文件没了 digest 也变");
    }

    #[test]
    fn missing_counts_only_unfinished_blobs() {
        let mut s = SessionState::default();
        s.manifest = Some(proto::UpgradeManifest {
            files: vec![proto::UpgradeFile { path: "a".into(), bytes: 100, sha256: hex('a') }, proto::UpgradeFile { path: "b".into(), bytes: 50, sha256: hex('b') }],
            ..Default::default()
        });
        s.have.insert(hex('a'), 100);
        let (m, bytes) = s.missing();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].sha256, hex('b'));
        assert_eq!(bytes, 50);
        s.have.insert(hex('b'), 50);
        let (m, bytes) = s.missing();
        assert!(m.is_empty() && bytes == 0);
        s.state = proto::UpgradeSessionState::Open;
        s.refresh_ready();
        assert_eq!(s.state, proto::UpgradeSessionState::Ready);
    }

    #[test]
    fn blob_round_trip_and_hash_check() {
        let dir = std::env::temp_dir().join(format!("upgrade-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let payload = b"hello upgrade";
        let sha = Sha256::digest(payload).iter().map(|b| format!("{b:02x}")).collect::<String>();

        let got = append_blob(&dir, &sha, 0, &payload[..5]).unwrap();
        assert_eq!(got, 5);
        let got = append_blob(&dir, &sha, 5, &payload[5..]).unwrap();
        assert_eq!(got, payload.len() as u64);
        assert!(finish_blob(&dir, &sha, payload.len() as u64).unwrap());
        assert_eq!(blob_len(&dir, &sha), Some(payload.len() as u64));

        // 再传一次同样的内容：已经在库里，直接算完
        assert!(finish_blob(&dir, &sha, payload.len() as u64).unwrap());

        // 内容对不上：.part 被删掉
        let bad = "0".repeat(64);
        append_blob(&dir, &bad, 0, b"wrong").unwrap();
        assert_eq!(finish_blob(&dir, &bad, 5), Err("hash_mismatch".into()));
        assert_eq!(blob_part_len(&dir, &bad), 0, ".part 已经删掉");

        // 偏移不对：回当前大小，不写
        append_blob(&dir, &sha, 0, b"x").unwrap();
        let cur = append_blob(&dir, &sha, 99, b"y").unwrap();
        assert_eq!(cur, 1, "偏移对不上时返回已经收到的字节数（这里刚写进去 1 字节）");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_state_round_trip() {
        let dir = std::env::temp_dir().join(format!("upgrade-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = SessionState {
            id: "u20261113-031200-a1b2".into(),
            state: proto::UpgradeSessionState::Open,
            manifest: Some(proto::UpgradeManifest::default()),
            have: [("aa".repeat(32), 7u64)].into_iter().collect(),
            plan: None,
            problems: vec!["提醒一句".into()],
            created_at: "2026-11-13T03:12:00+08:00".into(),
            updated_at: "2026-11-13T03:12:00+08:00".into(),
            not_needed: [hex('c')].into_iter().collect(),
        };
        s.save(&dir).unwrap();
        let back = SessionState::load(&dir, &s.id).unwrap();
        assert_eq!(back.state, proto::UpgradeSessionState::Open);
        assert_eq!(back.have.values().next(), Some(&7));
        assert_eq!(back.problems, vec!["提醒一句"]);
        assert!(back.not_needed.contains(&hex('c')), "「用不到的内容」也要存下来");
        assert!(SessionState::load(&dir, "nope").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_manifest_reads_release_json() {
        let dir = std::env::temp_dir().join(format!("upgrade-installed-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(installed_manifest(&dir).is_none(), "没有 release.json = 不是发布包");
        std::fs::write(
            dir.join("release.json"),
            r#"{"name":"pkg","version":"v1","channel":"rc","created_at":"2026-11-12T09:37:05+08:00",
                "components":[{"id":"backend","version":"0.1.44","path":"bin/a.exe","sha256":"aa","dirty":true,"bytes":10}],
                "files":[{"path":"bin/a.exe","bytes":10,"sha256":"aa"}]}"#,
        )
        .unwrap();
        let m = installed_manifest(&dir).unwrap();
        assert_eq!(m.release.as_ref().unwrap().version, "v1");
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.components[0].id, "backend");
        assert!(m.components[0].dirty);
        std::fs::write(dir.join("release.json"), "{ not json").unwrap();
        assert!(installed_manifest(&dir).is_none(), "读不懂就当没有");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_hashes_uses_cache_and_notices_missing() {
        let dir = std::env::temp_dir().join(format!("upgrade-disk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin").join("a.exe"), b"content").unwrap();
        let sha = file_sha256(&dir.join("bin").join("a.exe")).unwrap();
        let files = vec![
            proto::UpgradeFile { path: "bin/a.exe".into(), bytes: 7, sha256: sha.clone() },
            proto::UpgradeFile { path: "bin/gone.exe".into(), bytes: 7, sha256: "x".repeat(64) },
        ];
        let h = disk_hashes(&dir, &files);
        assert_eq!(h.get("bin/a.exe"), Some(&Some(sha)));
        assert_eq!(h.get("bin/gone.exe"), Some(&None));
        assert!(upgrade_dir(&dir).join("inventory-cache.json").exists(), "算过就落缓存");
        // 第二次走缓存，结果一样
        let h2 = disk_hashes(&dir, &files);
        assert_eq!(h, h2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fb(path: &str, sha: &str, bytes: u64) -> proto::UpgradeFile {
        proto::UpgradeFile { path: path.into(), bytes, sha256: sha.into() }
    }

    fn agent_exe(sha: &str, bytes: u64) -> proto::UpgradeAgentExe {
        proto::UpgradeAgentExe { kind: "headless".into(), version: "0.1.0".into(), sha256: sha.into(), bytes }
    }

    #[test]
    fn swap_blobs_wants_only_what_this_upgrade_puts_in_place() {
        // 和 decide_covers_the_design_table 同一张表
        let old = vec![f("same", &hex('1')), f("repl", &hex('2')), f("keepmod", &hex('3')), f("conflict", &hex('4')), f("del", &hex('5')), f("gone", &hex('7'))];
        let new = vec![
            fb("same", &hex('1'), 10),
            fb("repl", &hex('a'), 20),
            fb("keepmod", &hex('3'), 30),
            fb("conflict", &hex('b'), 40),
            fb("added", &hex('c'), 50),
            fb("gone", &hex('7'), 60),
        ];
        let mut disk = HashMap::new();
        disk.insert("same".to_string(), Some(hex('1')));
        disk.insert("repl".to_string(), Some(hex('2')));
        disk.insert("keepmod".to_string(), Some(hex('9'))); // 本机改过，包没改
        disk.insert("conflict".to_string(), Some(hex('8'))); // 本机改过，包也改了
        disk.insert("del".to_string(), Some(hex('5')));
        disk.insert("gone".to_string(), None); // 盘上没了
        let d = decide(&old, &new, &disk, &[]);
        let m = proto::UpgradeManifest {
            files: new,
            release_json: Some(proto::UpgradeReleaseJson { bytes: 7, sha256: hex('d') }),
            agent: Some(agent_exe(&hex('e'), 9)),
            ..Default::default()
        };

        // 盘上的 release.json 是另一份：新的要
        let want = swap_blobs(&m, &d, Some(&hex('0')));
        let expect: BTreeMap<String, u64> = [(hex('a'), 20), (hex('b'), 40), (hex('c'), 50), (hex('7'), 60), (hex('d'), 7)].into_iter().collect();
        assert_eq!(want, expect, "只要：换的、冲突另存的、新加的、盘上没了要放回去的、新的 release.json");
        assert!(!want.contains_key(&hex('1')), "盘上已经是这份内容的不要");
        assert!(!want.contains_key(&hex('3')), "本机改过、包没改的不动，也不要内容");
        assert!(!want.contains_key(&hex('e')), "代理 exe 不是换文件用的");

        // 盘上的 release.json 已经是这一份：不要
        assert!(!swap_blobs(&m, &d, Some(&hex('d'))).contains_key(&hex('d')));
        // 盘上没有 release.json：要
        assert!(swap_blobs(&m, &d, None).contains_key(&hex('d')));

        let skip = unneeded_blobs(&m, &d, Some(&hex('d')));
        assert_eq!(skip.into_iter().collect::<Vec<_>>(), vec![hex('1'), hex('3'), hex('d')], "用不到的：没变的、本机改过包没改的、已经一样的 release.json");
    }

    #[test]
    fn a_sha_still_used_somewhere_is_not_unneeded() {
        // 同一份内容：a 盘上已经有（不动），b 是新加的 → 这份内容还是要；
        // x 没变，但代理 exe 正好和它是同一份内容 → 也还要（自更新从内容库取）。
        let old = vec![f("a", &hex('1')), f("x", &hex('2'))];
        let new = vec![f("a", &hex('1')), f("b", &hex('1')), f("x", &hex('2'))];
        let mut disk = HashMap::new();
        disk.insert("a".to_string(), Some(hex('1')));
        disk.insert("x".to_string(), Some(hex('2')));
        let d = decide(&old, &new, &disk, &[]);
        assert_eq!(d.add, vec!["b"]);
        let m = proto::UpgradeManifest { files: new, agent: Some(agent_exe(&hex('2'), 1)), ..Default::default() };
        assert!(unneeded_blobs(&m, &d, None).is_empty());

        // 只升代理的清单：没有文件，代理 exe 照要
        let agent_only = proto::UpgradeManifest { agent: Some(agent_exe(&hex('2'), 1)), ..Default::default() };
        let none = Decision::default();
        assert!(swap_blobs(&agent_only, &none, Some(&hex('0'))).is_empty());
        let s = SessionState { not_needed: unneeded_blobs(&agent_only, &none, Some(&hex('0'))), manifest: Some(agent_only), ..Default::default() };
        assert_eq!(s.wanted().into_keys().collect::<Vec<_>>(), vec![hex('2')]);
    }

    #[test]
    fn wanted_leaves_out_what_is_not_needed_and_old_sessions_want_everything() {
        let m = proto::UpgradeManifest { files: vec![fb("a", &hex('a'), 100), fb("b", &hex('b'), 50)], ..Default::default() };
        let mut s = SessionState { id: "u-skip".into(), manifest: Some(m), ..Default::default() };
        assert_eq!(s.wanted().len(), 2, "没标「用不到」的都要");
        s.not_needed.insert(hex('a'));
        assert_eq!(s.wanted().into_keys().collect::<Vec<_>>(), vec![hex('b')]);
        let (missing, bytes) = s.missing();
        assert_eq!((missing.len(), bytes), (1, 50));
        s.have.insert(hex('b'), 50);
        s.refresh_ready();
        assert_eq!(s.state, proto::UpgradeSessionState::Ready, "要的都齐了就是 ready，用不到的不用等");

        // 老版本写的 state.json 没有 not_needed：读出来是空的 = 全都要
        let dir = std::env::temp_dir().join(format!("upgrade-oldstate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sdir = session_dir(&dir, "u-old").unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(
            sdir.join("state.json"),
            r#"{"id":"u-old","state":"open","manifest":null,"have":{},"plan":null,"problems":[],"created_at":"x","updated_at":"x"}"#,
        )
        .unwrap();
        let old = SessionState::load(&dir, "u-old").expect("老格式要读得出来");
        assert!(old.not_needed.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_from_disk_copies_content_the_disk_already_has() {
        let dir = std::env::temp_dir().join(format!("upgrade-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin").join("a.dll"), b"shared-content").unwrap();
        std::fs::write(dir.join("bin").join("b.dll"), b"other").unwrap();
        let sha = file_sha256(&dir.join("bin").join("a.dll")).unwrap();
        let mut disk = HashMap::new();
        disk.insert("bin/a.dll".to_string(), Some(sha.clone()));
        // 缓存说 bin/b.dll 是 9999…，实际不是：复制完重算对不上，不算数
        disk.insert("bin/b.dll".to_string(), Some(hex('9')));

        let mut need = BTreeMap::new();
        need.insert(sha.clone(), 14u64);
        need.insert(hex('9'), 5u64);
        need.insert(hex('8'), 3u64); // 盘上哪儿都没有
        let staged = stage_from_disk(&dir, &need, &disk);
        assert_eq!(staged, vec![sha.clone()]);
        assert_eq!(blob_len(&dir, &sha), Some(14));
        assert_eq!(std::fs::read(blobs_dir(&dir).join(&sha)).unwrap(), b"shared-content");
        assert!(dir.join("bin").join("a.dll").exists(), "是复制，原文件不动");
        assert_eq!(blob_len(&dir, &hex('9')), None, "对不上的不留");
        assert!(!blobs_dir(&dir).join(format!("{}.local", hex('9'))).exists(), "临时文件也不留");
        // 已经在内容库里的不再复制
        assert!(stage_from_disk(&dir, &need, &disk).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
