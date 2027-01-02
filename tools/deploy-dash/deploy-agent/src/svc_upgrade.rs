//! 单服务版本探测、版本对比、分块推送暂存、备份替换升级与回滚。
//!
//! 设计目标：
//! 1. 为 `database`、`backend`、`rs_server`、`frontend` 提供统一的本地版本 + SHA-256 探测（带缓存）；
//! 2. 严禁执行 `rs-server.exe --version`（该程序无 `--version`，直接跑会尝试连库启动），改用二进制内嵌串扫描；
//! 3. 支持浏览器分块推送（`PUT /v1/services/upload`）及服务端路径对比（`POST /v1/services/compare-path`）；
//! 4. 升级流程：停服务 → 备份旧版 → 原子替换新文件 → 起服务并做健康检查（失败自动回滚）。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::timefmt;

pub const MAX_STAGE_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_SCAN_FILES: usize = 20_000;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ALL_SERVICES: [&str; 4] = ["database", "backend", "rs_server", "frontend"];

/// 没有能换回去的备份（从没升过，或者那份备份已经换回过一次）。接口据此回 409，不是 400。
#[derive(Debug)]
pub struct NothingToRollback(pub String);

impl std::fmt::Display for NothingToRollback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NothingToRollback {}

/// 要停的服务里有后端，后端却在忙（或者问不到它忙不忙）：一个服务都没停就不做了。
/// 接口据此把任务记成退出码 6、忙的原因放进 `busy_reasons`（同 `down`）。
#[derive(Debug)]
pub struct BackendBusy {
    pub reasons: Vec<String>,
    pub message: String,
}

impl std::fmt::Display for BackendBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BackendBusy {}

/// 是不是符号链接 / 联接点（不跟着走）。
fn is_reparse(p: &Path) -> bool {
    let Ok(md) = fs::symlink_metadata(p) else { return false };
    if md.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// 启动时收拾「换前端目录换到一半」留下的现场。
///
/// 换前端是两步改名（`www` → `.www-old-<pid>`，`.www-new-<pid>` → `www`）。两步之间断电，`www` 就没了。
/// 这里：`www` 不在而有 `.www-old-*`，就把最新的那个改回 `www`；`www` 在的话，把剩下的临时目录删掉。
pub fn recover_interrupted_frontend_swap(root: &Path, mut log: impl FnMut(String)) {
    let mgr = SvcUpgradeManager::new(root.to_path_buf());
    let Ok(target) = mgr.checked_target("frontend") else { return };
    let Some(parent) = target.parent() else { return };
    let Ok(rd) = fs::read_dir(parent) else { return };
    let mut olds: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut news: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let p = entry.path();
        let is_tmp = |prefix: &str| name.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if !p.is_dir() || is_reparse(&p) {
            continue;
        }
        if is_tmp(".www-old-") {
            let at = entry.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            olds.push((at, p));
        } else if is_tmp(".www-new-") {
            news.push(p);
        }
    }
    if !target.exists() {
        olds.sort();
        match olds.pop() {
            Some((_, old)) => match fs::rename(&old, &target) {
                Ok(()) => log(format!("上次换前端目录换到一半就断了：已把 {} 改回 {}", old.display(), target.display())),
                Err(e) => {
                    log(format!("上次换前端目录换到一半就断了，想把 {} 改回 {} 没成：{e}（请手工改名）", old.display(), target.display()));
                    return;
                }
            },
            None => {
                if !news.is_empty() {
                    log(format!("前端目录 {} 不在，旁边只有没换上去的临时目录（不一定完整，没有动）：请重新升级前端", target.display()));
                }
                return;
            }
        }
    }
    for leftover in olds.into_iter().map(|(_, p)| p).chain(news) {
        match fs::remove_dir_all(&leftover) {
            Ok(()) => log(format!("清掉了上次换前端目录剩下的临时目录 {}", leftover.display())),
            Err(e) => log(format!("上次换前端目录剩下的临时目录 {} 没删掉：{e}", leftover.display())),
        }
    }
}

pub fn is_valid_service(name: &str) -> bool {
    ALL_SERVICES.contains(&name)
}

pub fn service_title(name: &str) -> &'static str {
    match name {
        "database" => "数据库",
        "backend" => "后端",
        "rs_server" => "rs-server",
        "frontend" => "前端",
        _ => "未知服务",
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactVersionInfo {
    pub exists: bool,
    pub is_dir: bool,
    pub path: String,
    pub version: String,
    pub build_id: String,
    pub commit: String,
    pub built_at: String,
    pub modified_at: String,
    pub bytes: u64,
    pub file_count: u64,
    pub sha256: String,
    pub short_sha: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionDiff {
    /// `"up_to_date"` | `"update_available"` | `"not_installed"`
    pub status: String,
    pub same_sha256: bool,
    pub version_changed: bool,
    pub build_id_changed: bool,
    pub bytes_delta: i64,
    pub summary: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BackupInfo {
    pub exists: bool,
    pub saved_at: String,
    pub artifact: Option<ArtifactVersionInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceVersionEntry {
    pub service: String,
    pub title: String,
    pub installed: ArtifactVersionInfo,
    pub staged: Option<ArtifactVersionInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<ArtifactVersionInfo>,
    pub diff: Option<VersionDiff>,
    pub backup: BackupInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServicesVersionsResponse {
    pub schema: u32,
    pub agent_version: String,
    pub root: String,
    pub services: Vec<ServiceVersionEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StagedMeta {
    artifact_rel_path: String,
    original_name: String,
    staged_at: String,
    info: ArtifactVersionInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupMeta {
    backup_rel_path: String,
    saved_at: String,
    info: ArtifactVersionInfo,
}

#[derive(Clone)]
struct CachedProbe {
    len: u64,
    mtime_secs: u64,
    info: ArtifactVersionInfo,
}

pub struct SvcUpgradeManager {
    root: PathBuf,
    cache: Mutex<HashMap<PathBuf, CachedProbe>>,
    op_lock: Mutex<()>,
}

impl SvcUpgradeManager {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            cache: Mutex::new(HashMap::new()),
            op_lock: Mutex::new(()),
        }
    }

    pub fn staging_root(&self) -> PathBuf {
        self.root.join("run").join("gui").join("svc-staging")
    }

    pub fn backup_root(&self) -> PathBuf {
        self.root.join("run").join("gui").join("svc-backup")
    }

    fn svc_staging_dir(&self, svc: &str) -> PathBuf {
        self.staging_root().join(svc)
    }

    fn svc_backup_dir(&self, svc: &str) -> PathBuf {
        self.backup_root().join(svc)
    }

    /// 一次升级期间，备份区里原有的那份备份暂放的位置（和各服务的备份目录并排）。
    ///
    /// [`Self::save_backup`] 做新备份时不删原有的那份，挪到这里：升级成了才删；升级没成、旧版本还在位，
    /// 就由 [`Self::put_back_previous_backup`] 挪回原位。
    fn svc_backup_prev_dir(&self, svc: &str) -> PathBuf {
        self.backup_root().join(format!("{svc}.prev"))
    }

    /// 从 stack.toml 读取每个服务的目标相对/绝对路径；读不到则用安装包缺省路径。
    pub fn target_path_for(&self, svc: &str) -> PathBuf {
        let (win_rel, unix_rel) = match svc {
            "database" => ("bin/surreal.exe", "bin/surreal"),
            "backend" => ("bin/aios-database.exe", "bin/aios-database"),
            "rs_server" => ("bin/rs-server.exe", "bin/rs-server"),
            "frontend" => ("www", "www"),
            _ => ("", ""),
        };
        let key = if svc == "frontend" { "root" } else { "exe" };
        for cfg_name in ["stack.toml", "stack.default.toml"] {
            let toml_path = self.root.join(cfg_name);
            if let Ok(text) = fs::read_to_string(&toml_path)
                && let Ok(val) = text.trim_start_matches('\u{feff}').parse::<toml::Value>()
                && let Some(raw) = val.get(svc).and_then(|s| s.get(key)).and_then(|v| v.as_str())
            {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let p = PathBuf::from(trimmed);
                    return if p.is_absolute() { p } else { self.root.join(p) };
                }
            }
        }
        let default_rel = if cfg!(windows) || (!win_rel.is_empty() && self.root.join(win_rel).exists()) {
            win_rel
        } else {
            unix_rel
        };
        self.root.join(default_rel)
    }

    /// 要动手换的目标：必须落在安装根里面。
    ///
    /// `stack.toml` 里的 `exe` / `root` 可以写绝对路径或带 `..`；看版本时照它读没关系，
    /// 但换文件、换回时不能跟着它写到安装根外面去（也不认经联接点绕出去的）。
    pub fn checked_target(&self, svc: &str) -> anyhow::Result<PathBuf> {
        let target = self.target_path_for(svc);
        let outside = || anyhow::anyhow!("{} 的目标路径 {} 不在安装根 {} 里面：不动手（请核对 stack.toml）", service_title(svc), target.display(), self.root.display());
        if target.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(outside());
        }
        let root = fs::canonicalize(&self.root).map_err(|e| anyhow::anyhow!("安装根 {} 解析不了：{e}", self.root.display()))?;
        // 目标可能还不存在：往上找到第一个存在的上级，按它解析后的真实位置判。
        let mut probe: &Path = &target;
        let canon = loop {
            if probe.exists() {
                break fs::canonicalize(probe).map_err(|e| anyhow::anyhow!("{} 解析不了：{e}", probe.display()))?;
            }
            match probe.parent() {
                Some(p) if !p.as_os_str().is_empty() => probe = p,
                _ => return Err(outside()),
            }
        };
        if !canon.starts_with(&root) || (canon == root && probe == target.as_path()) {
            return Err(outside());
        }
        Ok(target)
    }

    fn release_component_hint(&self, svc: &str, sha256: &str) -> Option<(String, String, String, String)> {
        let path = self.root.join("release.json");
        let text = fs::read_to_string(path).ok()?;
        let val: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let want_id = match svc {
            "database" => "database",
            "backend" => "backend",
            "rs_server" => "rs-server",
            "frontend" => "plant3d-web",
            _ => return None,
        };
        let comp = val.get("components")?.as_array()?.iter().find(|c| c.get("id").and_then(|x| x.as_str()) == Some(want_id))?;
        let comp_sha = comp.get("sha256").and_then(|x| x.as_str()).unwrap_or("");
        if !sha256.is_empty() && !comp_sha.is_empty() && !comp_sha.eq_ignore_ascii_case(sha256) {
            return None;
        }
        let version = comp.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let build_id = comp.get("build_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let commit = comp.get("commit").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let built_at = comp.get("built_at").and_then(|x| x.as_str()).unwrap_or("").to_string();
        Some((version, build_id, commit, built_at))
    }

    pub fn probe_installed(&self, svc: &str) -> ArtifactVersionInfo {
        let target = self.target_path_for(svc);
        let mut info = self.probe_path(svc, &target, true);
        if info.exists
            && let Some((ver, bid, commit, built_at)) = self.release_component_hint(svc, &info.sha256)
        {
            if info.version.is_empty() {
                info.version = ver;
            }
            if info.build_id.is_empty() {
                info.build_id = bid;
            }
            if info.commit.is_empty() {
                info.commit = commit;
            }
            if info.built_at.is_empty() {
                info.built_at = built_at;
            }
        }
        info
    }

    pub fn probe_path(&self, svc: &str, path: &Path, use_cache: bool) -> ArtifactVersionInfo {
        if svc == "frontend" {
            return probe_frontend_dir(&self.root, path);
        }
        let Ok(meta) = fs::metadata(path) else {
            return ArtifactVersionInfo {
                exists: false,
                path: rel_or_abs(&self.root, path),
                ..Default::default()
            };
        };
        if !meta.is_file() {
            return ArtifactVersionInfo {
                exists: false,
                path: rel_or_abs(&self.root, path),
                note: "目标不是文件".into(),
                ..Default::default()
            };
        }
        let len = meta.len();
        let mtime_secs = system_time_secs(meta.modified().ok());
        if use_cache && let Ok(guard) = self.cache.lock()
            && let Some(c) = guard.get(path)
            && c.len == len
            && c.mtime_secs == mtime_secs
        {
            return c.info.clone();
        }
        let mut info = probe_binary_file(svc, &self.root, path, len, mtime_secs);
        info.short_sha = short_sha(&info.sha256);
        if use_cache && let Ok(mut guard) = self.cache.lock() {
            guard.insert(path.to_path_buf(), CachedProbe { len, mtime_secs, info: info.clone() });
        }
        info
    }

    fn invalidate_cache(&self, path: &Path) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.remove(path);
        }
    }

    pub fn load_staged(&self, svc: &str) -> Option<ArtifactVersionInfo> {
        let meta_path = self.svc_staging_dir(svc).join("staged.json");
        let text = fs::read_to_string(meta_path).ok()?;
        let meta: StagedMeta = serde_json::from_str(&text).ok()?;
        let artifact = self.svc_staging_dir(svc).join(&meta.artifact_rel_path);
        if !artifact.exists() {
            return None;
        }
        Some(meta.info)
    }

    pub fn load_backup(&self, svc: &str) -> BackupInfo {
        let bdir = self.svc_backup_dir(svc);
        let meta_path = bdir.join("backup.json");
        let Ok(text) = fs::read_to_string(meta_path) else {
            return BackupInfo::default();
        };
        let Ok(meta) = serde_json::from_str::<BackupMeta>(&text) else {
            return BackupInfo::default();
        };
        if !bdir.join(&meta.backup_rel_path).exists() {
            return BackupInfo::default();
        }
        BackupInfo {
            exists: true,
            saved_at: meta.saved_at,
            artifact: Some(meta.info),
        }
    }

    pub fn entry_for(&self, svc: &str) -> ServiceVersionEntry {
        let installed = self.probe_installed(svc);
        let staged = self.load_staged(svc);
        let diff = staged.as_ref().map(|s| compute_diff(&installed, s));
        let backup = self.load_backup(svc);
        ServiceVersionEntry {
            service: svc.to_string(),
            title: service_title(svc).to_string(),
            installed,
            staged,
            candidate: None,
            diff,
            backup,
        }
    }

    pub fn list_all(&self) -> Vec<ServiceVersionEntry> {
        ALL_SERVICES.iter().map(|s| self.entry_for(s)).collect()
    }

    pub fn clear_stage(&self, svc: &str) -> anyhow::Result<()> {
        if !is_valid_service(svc) {
            anyhow::bail!("不支持的服务：{svc}");
        }
        let _guard = self.op_lock.lock().map_err(|_| anyhow::anyhow!("暂存锁异常"))?;
        let dir = self.svc_staging_dir(svc);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// 接收一个上传分块；当 `finalize` 为 true 时解包（若 `.zip`）并探测暂存版本信息。
    #[allow(clippy::too_many_arguments)]
    pub fn upload_chunk(
        &self,
        svc: &str,
        rel_path: &str,
        offset: u64,
        total: Option<u64>,
        reset: bool,
        finalize: bool,
        data: &[u8],
    ) -> anyhow::Result<Option<ServiceVersionEntry>> {
        self.upload_chunk_checked(svc, rel_path, offset, total, reset, finalize, None, data)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upload_chunk_checked(
        &self,
        svc: &str,
        rel_path: &str,
        offset: u64,
        total: Option<u64>,
        reset: bool,
        finalize: bool,
        expected_sha256: Option<&str>,
        data: &[u8],
    ) -> anyhow::Result<Option<ServiceVersionEntry>> {
        if !is_valid_service(svc) {
            anyhow::bail!("不支持的服务：{svc}");
        }
        let total = total.ok_or_else(|| anyhow::anyhow!("缺少 total 参数（文件总字节数）"))?;
        if (total == 0 && svc != "frontend") || total > MAX_STAGE_BYTES {
            anyhow::bail!("total 必须大于 0（前端静态文件除外）且不超过 {} MiB", MAX_STAGE_BYTES / (1024 * 1024));
        }
        if total == 0 && (offset != 0 || !data.is_empty()) {
            anyhow::bail!("0 字节文件的 offset 和分块长度都必须为 0");
        }
        let end = offset.checked_add(data.len() as u64).ok_or_else(|| anyhow::anyhow!("offset + 分块大小溢出"))?;
        if end > total {
            anyhow::bail!("offset ({offset}) + 分块大小 ({}) 超过 total ({total})", data.len());
        }
        if finalize && end != total {
            anyhow::bail!("最后一个分块尚未到达文件末尾（已收 {end} / 总长 {total}）");
        }
        let safe_rel = sanitize_rel_path(rel_path)?;
        let _guard = self.op_lock.lock().map_err(|_| anyhow::anyhow!("暂存锁异常"))?;
        let stage_dir = self.svc_staging_dir(svc);
        if reset && stage_dir.exists() {
            fs::remove_dir_all(&stage_dir)?;
        }
        let raw_dir = stage_dir.join("raw");
        let file_path = raw_dir.join(&safe_rel);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = fs::OpenOptions::new().create(true).read(true).write(true).open(&file_path)?;
        if offset == 0 {
            f.set_len(0)?;
        } else {
            let cur_len = f.metadata()?.len();
            if cur_len != offset {
                anyhow::bail!("分块偏移不连续：当前已收 {cur_len} 字节，收到 offset={offset}");
            }
        }
        if !data.is_empty() {
            f.seek(SeekFrom::Start(offset))?;
            f.write_all(data)?;
        }
        if end == total {
            f.set_len(total)?;
        }
        f.flush()?;
        drop(f);

        if finalize {
            self.finalize_stage(svc, Some(&safe_rel))?;
            let entry = self.entry_for(svc);
            if let Some(want) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
                let got = entry.staged.as_ref().map(|s| s.sha256.as_str()).unwrap_or("");
                if !got.eq_ignore_ascii_case(want) {
                    let _ = fs::remove_file(stage_dir.join("staged.json"));
                    anyhow::bail!("暂存文件 SHA-256 校验不一致：期望 {want}，实际 {got}");
                }
            }
            Ok(Some(entry))
        } else {
            Ok(None)
        }
    }

    /// 暂存完成：如有 `.zip` 则解压，定位目标构件，探测版本与 SHA-256 并写入 `staged.json`。
    fn finalize_stage(&self, svc: &str, hint_rel: Option<&Path>) -> anyhow::Result<()> {
        let stage_dir = self.svc_staging_dir(svc);
        let raw_dir = stage_dir.join("raw");
        if !raw_dir.exists() {
            anyhow::bail!("没有上传内容");
        }
        let files = collect_files_capped(&raw_dir, MAX_SCAN_FILES)?;
        if files.is_empty() {
            anyhow::bail!("暂存区为空");
        }

        let mut search_root = raw_dir.clone();
        let mut orig_name = hint_rel.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();

        // 若上传了单个 .zip / .tar.gz / .tgz 压缩包，解压到 extracted/
        let archive_candidate = if files.len() == 1 && is_supported_archive(&files[0]) {
            Some(files[0].clone())
        } else {
            None
        };
        if let Some(archive_path) = archive_candidate {
            orig_name = archive_path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let extracted = stage_dir.join("extracted");
            if extracted.exists() {
                fs::remove_dir_all(&extracted)?;
            }
            fs::create_dir_all(&extracted)?;
            extract_archive(&archive_path, &extracted)?;
            let _ = collect_files_capped(&extracted, MAX_SCAN_FILES)?;
            search_root = extracted;
        }

        let artifact_abs = locate_staged_artifact(svc, &search_root)?;
        let artifact_rel = artifact_abs
            .strip_prefix(&stage_dir)
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|_| artifact_abs.clone());
        let mut info = self.probe_path(svc, &artifact_abs, false);
        info.path = if orig_name.is_empty() {
            artifact_rel.display().to_string().replace('\\', "/")
        } else {
            orig_name.clone()
        };
        if !info.exists {
            anyhow::bail!("无法识别暂存文件作为 {} 的新版本", service_title(svc));
        }

        let meta = StagedMeta {
            artifact_rel_path: artifact_rel.display().to_string().replace('\\', "/"),
            original_name: orig_name,
            staged_at: timefmt::now_iso(),
            info,
        };
        fs::write(stage_dir.join("staged.json"), serde_json::to_string_pretty(&meta)?)?;
        Ok(())
    }

    /// 对比服务器本地或共享路径：支持传单个文件/目录或整包目录；若 `stage = true` 同时拷贝进暂存区。
    pub fn compare_local_path(&self, svc_opt: Option<&str>, raw_path: &str, stage: bool) -> anyhow::Result<Vec<ServiceVersionEntry>> {
        self.compare_local_path_with_roots(svc_opt, raw_path, stage, &[])
    }

    pub fn compare_local_path_with_roots(
        &self,
        svc_opt: Option<&str>,
        raw_path: &str,
        stage: bool,
        extra_roots: &[PathBuf],
    ) -> anyhow::Result<Vec<ServiceVersionEntry>> {
        let src = PathBuf::from(raw_path.trim());
        if !src.exists() {
            anyhow::bail!("路径不存在：{}", src.display());
        }
        let canon_src = fs::canonicalize(&src).map_err(|e| anyhow::anyhow!("路径无法解析：{}（{e}）", src.display()))?;
        if canon_src.parent().is_none() {
            anyhow::bail!("不允许对盘符根目录进行枚举或对比：{}", src.display());
        }
        let mut allowed_canons = Vec::new();
        for cand_root in std::iter::once(&self.root).chain(extra_roots.iter()) {
            if let Ok(cr) = fs::canonicalize(cand_root)
                && cr.parent().is_some()
            {
                allowed_canons.push(cr);
            }
        }
        if !allowed_canons.iter().any(|ar| canon_src.starts_with(ar)) {
            anyhow::bail!("路径 {} 不在允许的安装根或已配置工程根目录范围内", src.display());
        }
        if canon_src.is_dir() {
            let _ = collect_files_capped(&canon_src, MAX_SCAN_FILES)?;
        }
        let targets: Vec<&str> = match svc_opt {
            Some(s) if is_valid_service(s) => vec![s],
            Some(s) => anyhow::bail!("不支持的服务：{s}"),
            None => ALL_SERVICES.to_vec(),
        };

        let _stage_guard = if stage {
            Some(self.op_lock.lock().map_err(|_| anyhow::anyhow!("暂存锁异常"))?)
        } else {
            None
        };

        let mut out = Vec::with_capacity(targets.len());
        for svc in targets {
            let candidate = if let Some(s) = resolve_candidate_in_path(svc, &canon_src) {
                s
            } else if svc_opt.is_some() {
                anyhow::bail!("在 {} 中找不到 {} 的目标文件", src.display(), service_title(svc));
            } else {
                continue;
            };
            // 候选是目录里面找出来的：它自己可能是指到别处的链接，按解析后的真实位置再判一次。
            let canon_cand = fs::canonicalize(&candidate).map_err(|e| anyhow::anyhow!("路径无法解析：{}（{e}）", candidate.display()))?;
            if !allowed_canons.iter().any(|ar| canon_cand.starts_with(ar)) {
                anyhow::bail!("{} 实际指向 {}，不在允许的安装根或已配置工程根目录范围内", candidate.display(), canon_cand.display());
            }
            if stage {
                self.stage_from_local(svc, &candidate)?;
                out.push(self.entry_for(svc));
            } else {
                let installed = self.probe_installed(svc);
                let mut cand_info = self.probe_path(svc, &candidate, true);
                cand_info.path = candidate.display().to_string();
                let diff = Some(compute_diff(&installed, &cand_info));
                out.push(ServiceVersionEntry {
                    service: svc.to_string(),
                    title: service_title(svc).to_string(),
                    installed,
                    staged: self.load_staged(svc),
                    candidate: Some(cand_info),
                    diff,
                    backup: self.load_backup(svc),
                });
            }
        }
        if out.is_empty() {
            anyhow::bail!("在 {} 中没有找到任何服务的可对比版本文件", src.display());
        }
        Ok(out)
    }

    fn stage_from_local(&self, svc: &str, candidate: &Path) -> anyhow::Result<()> {
        let stage_dir = self.svc_staging_dir(svc);
        if stage_dir.exists() {
            fs::remove_dir_all(&stage_dir)?;
        }
        let raw_dir = stage_dir.join("raw");
        fs::create_dir_all(&raw_dir)?;
        if svc == "frontend" {
            if candidate.is_dir() {
                let dest = raw_dir.join("www");
                copy_dir_no_reparse(candidate, &dest)?;
            } else {
                let name = candidate.file_name().ok_or_else(|| anyhow::anyhow!("无效文件名"))?;
                fs::copy(candidate, raw_dir.join(name))?;
            }
        } else {
            let name = candidate.file_name().ok_or_else(|| anyhow::anyhow!("无效文件名"))?;
            fs::copy(candidate, raw_dir.join(name))?;
        }
        self.finalize_stage(svc, candidate.file_name().map(Path::new))
    }

    /// 执行单服务升级：停服务（含依赖它的上游服务）→ 备份旧版本 → 替换新文件 → 重启并校验健康（失败则自动回滚；健康检查通过后再清理暂存）。
    ///
    /// 没升成、旧版本仍然在位（文件没换成，或者自动换回去了）时，备份区也还原成这次尝试之前的样子：
    /// 原来能回滚到哪一版，之后还是哪一版；原来没有可回滚的，之后也没有。
    ///
    /// 前端的候选版本在停服务之前先看首页：里面没有 `id="app"` 的不升，什么都不动。
    pub fn apply_upgrade<F>(&self, svc: &str, force: bool, auto_start: bool, mut on_log: F) -> anyhow::Result<ServiceVersionEntry>
    where
        F: FnMut(&str),
    {
        if !is_valid_service(svc) {
            anyhow::bail!("不支持的服务：{svc}");
        }
        if svc == "backend" && crate::upgrade_archive::configured(&self.root).map_err(anyhow::Error::msg)? {
            anyhow::bail!("本站已启用历史归档，请使用包含运行库的整包升级或回退");
        }
        let svc_enum = deploy_dash_proto::SvcName::parse(svc).ok_or_else(|| anyhow::anyhow!("不支持的服务：{svc}"))?;
        let _guard = self.op_lock.lock().map_err(|_| anyhow::anyhow!("升级锁异常"))?;

        let stage_dir = self.svc_staging_dir(svc);
        let meta_path = stage_dir.join("staged.json");
        let meta_text = fs::read_to_string(&meta_path).map_err(|_| anyhow::anyhow!("{} 还没有暂存的新版本文件，请先上传/选择版本", service_title(svc)))?;
        let meta: StagedMeta = serde_json::from_str(&meta_text)?;
        let staged_artifact = stage_dir.join(&meta.artifact_rel_path);
        if !staged_artifact.exists() {
            anyhow::bail!("暂存文件不存在：{}", staged_artifact.display());
        }
        // 前端的候选版本先看一眼首页：换上去以后健康检查必然不过的，现在就拒，一个服务都不停、一个文件都不换。
        if svc == "frontend" {
            check_frontend_candidate(&staged_artifact)?;
        }

        let target = self.checked_target(svc)?;
        let title = service_title(svc);
        on_log(&format!("[升级 {title}] 准备从暂存版本 {} ({}) 更新 {}", meta.info.version, meta.info.short_sha, target.display()));

        let has_stack_ps1 = crate::stack_cli::script_of(&self.root).is_file() && self.root.join("stack.toml").is_file();
        let mut stopped_dependents = Vec::new();
        let was_running = if has_stack_ps1 {
            self.ensure_backend_idle(svc_enum, force, &format!("[升级 {title}] 1/4"), &mut on_log)?;
            for &dep in crate::state::dependents(svc_enum) {
                on_log(&format!("[升级 {title}] 1/4 检查并停止上游依赖服务 {}...", dep.title()));
                match self.ps_stop_service(dep.as_str(), force, &mut on_log) {
                    Ok(true) => stopped_dependents.push(dep),
                    Ok(false) => {}
                    Err(e) => {
                        for &prev in stopped_dependents.iter().rev() {
                            let _ = self.ps_start_service(prev.as_str(), &mut on_log);
                        }
                        return Err(e);
                    }
                }
            }
            on_log(&format!("[升级 {title}] 1/4 检查并停止运行中的 {title}..."));
            match self.ps_stop_service(svc, force, &mut on_log) {
                Ok(w) => w,
                Err(e) => {
                    for &prev in stopped_dependents.iter().rev() {
                        let _ = self.ps_start_service(prev.as_str(), &mut on_log);
                    }
                    return Err(e);
                }
            }
        } else {
            on_log(&format!("[升级 {title}] 1/4 离线目录无 {}，跳过停服务步骤", crate::stack_cli::ENTRY_SCRIPT));
            false
        };

        // 2/4 备份当前版本
        on_log(&format!("[升级 {title}] 2/4 备份当前版本..."));
        let installed_before = self.probe_installed(svc);
        let backup_dir = self.svc_backup_dir(svc);
        let has_backup = match self.save_backup(svc, &target, &installed_before, &backup_dir) {
            Ok(saved) => saved,
            Err(e) => {
                // 目标文件还没动：把上面停掉的照原样起回来再报错，不能因为备份没做成就让服务一直停着。
                on_log(&format!("[升级 {title}] 备份失败：{e}（没有升级，目标文件没有动）"));
                if has_stack_ps1 && (!was_running || self.ps_start_service(svc, &mut on_log).is_ok()) {
                    for &dep in stopped_dependents.iter().rev() {
                        let _ = self.ps_start_service(dep.as_str(), &mut on_log);
                    }
                }
                anyhow::bail!("备份当前版本失败：{e}（没有升级，目标文件没有动）");
            }
        };
        if has_backup {
            on_log(&format!("[升级 {title}] 已备份旧版 {} ({}) 到 {}", installed_before.version, installed_before.short_sha, backup_dir.display()));
        }

        // 3/4 替换文件（此时不清理 stage_dir，等健康检查通过再清）
        on_log(&format!("[升级 {title}] 3/4 写入新版本文件到 {}...", target.display()));
        if let Err(e) = replace_artifact(svc, &staged_artifact, &target) {
            on_log(&format!("[升级 {title}] 写入失败：{e}，尝试恢复..."));
            if has_backup {
                // 旧版本确实在位了，才把备份区还原成这次尝试之前的样子：要么照备份换回成功；要么换回也没成、
                // 但目标其实没被碰过（比如文件被占着，新的写不进去，换回同样写不进去），内容和刚做的备份一模一样。
                // 两样都不是的话，这次做的备份是旧版本唯一的一份，原样留着。
                let restored = restore_from_backup(svc, &backup_dir, &target).is_ok();
                self.invalidate_cache(&target);
                if restored || self.target_matches_backup(svc, &backup_dir, &target) {
                    self.put_back_previous_backup(svc, &mut on_log);
                }
            } else {
                let _ = remove_artifact(svc, &target);
            }
            self.invalidate_cache(&target);
            if has_stack_ps1 && was_running {
                if self.ps_start_service(svc, &mut on_log).is_ok() {
                    for &dep in stopped_dependents.iter().rev() {
                        let _ = self.ps_start_service(dep.as_str(), &mut on_log);
                    }
                }
            }
            return Err(e);
        }
        self.invalidate_cache(&target);

        // 4/4 按需启动并校验健康
        if has_stack_ps1 && (auto_start || was_running || !stopped_dependents.is_empty()) {
            on_log(&format!("[升级 {title}] 4/4 启动 {title} 并等待健康检查..."));
            let mut start_err: Option<anyhow::Error> = None;
            if auto_start || was_running {
                if let Err(e) = self.ps_start_service(svc, &mut on_log) {
                    start_err = Some(e);
                }
            }
            let mut started_deps = Vec::new();
            if start_err.is_none() {
                for &dep in stopped_dependents.iter().rev() {
                    on_log(&format!("[升级 {title}] 4/4 恢复启动依赖服务 {}...", dep.title()));
                    if let Err(e) = self.ps_start_service(dep.as_str(), &mut on_log) {
                        start_err = Some(e);
                        break;
                    }
                    started_deps.push(dep);
                }
            }
            if let Some(e) = start_err {
                on_log(&format!("[升级 {title}] 新版本启动/健康检查失败：{e}，正在回退..."));
                for &dep in started_deps.iter().rev() {
                    let _ = self.ps_stop_service(dep.as_str(), true, &mut on_log);
                }
                let _ = self.ps_stop_service(svc, true, &mut on_log);
                if has_backup {
                    if let Err(re) = restore_from_backup(svc, &backup_dir, &target) {
                        // 这次做的备份是旧版本唯一的一份：备份区不动，排除原因后还能用「回滚」把它换回去。
                        anyhow::bail!("新版本启动失败（{e}），且回滚文件也失败：{re}");
                    }
                    self.invalidate_cache(&target);
                    // 旧文件换回去了：这次做的备份和现在装着的是同一版，不留；备份区还原成这次尝试之前的样子。
                    self.put_back_previous_backup(svc, &mut on_log);
                    let restart = (|| -> anyhow::Result<()> {
                        if was_running {
                            self.ps_start_service(svc, &mut on_log)?;
                        }
                        for &dep in stopped_dependents.iter().rev() {
                            self.ps_start_service(dep.as_str(), &mut on_log)?;
                        }
                        Ok(())
                    })();
                    if let Err(re) = restart {
                        anyhow::bail!("新版本启动失败（{e}）；旧版本文件已还原，但服务或上游依赖未恢复（{re}），请检查运行状态");
                    }
                    anyhow::bail!("新版本启动失败（{e}），已自动回滚到上一版本");
                } else {
                    if let Err(de) = remove_artifact(svc, &target) {
                        on_log(&format!("[升级 {title}] 删除失败的新文件警告：{de}"));
                    }
                    self.invalidate_cache(&target);
                    anyhow::bail!("新版本启动失败（{e}），原无旧版备份，已删除刚写入的目标文件");
                }
            }
        } else {
            on_log(&format!("[升级 {title}] 4/4 文件替换完成（服务当前保持停止状态）"));
        }

        if let Err(e) = fs::remove_dir_all(&stage_dir) {
            on_log(&format!("[升级 {title}] 清理暂存目录警告：{e}"));
        }
        // 升级成了：备份区里原有的那份（升级期间挪在一边）到这时才删，现在的备份是刚换下来的这一版。
        if has_backup {
            let prev_dir = self.svc_backup_prev_dir(svc);
            if prev_dir.exists()
                && let Err(e) = fs::remove_dir_all(&prev_dir)
            {
                on_log(&format!("[升级 {title}] 清理上一份备份警告：{e}"));
            }
        }

        let updated_entry = self.entry_for(svc);
        self.sync_installed_release_json(svc, &target, &updated_entry.installed);
        on_log(&format!("[升级 {title}] ✓ 升级完成"));
        Ok(updated_entry)
    }

    /// 回滚到上一版备份。
    pub fn rollback<F>(&self, svc: &str, auto_start: bool, on_log: F) -> anyhow::Result<ServiceVersionEntry>
    where
        F: FnMut(&str),
    {
        self.rollback_with_force(svc, false, auto_start, on_log)
    }

    pub fn rollback_with_force<F>(&self, svc: &str, force: bool, auto_start: bool, mut on_log: F) -> anyhow::Result<ServiceVersionEntry>
    where
        F: FnMut(&str),
    {
        if !is_valid_service(svc) {
            anyhow::bail!("不支持的服务：{svc}");
        }
        if svc == "backend" && crate::upgrade_archive::configured(&self.root).map_err(anyhow::Error::msg)? {
            anyhow::bail!("本站已启用历史归档，请使用包含运行库的整包升级或回退");
        }
        let svc_enum = deploy_dash_proto::SvcName::parse(svc).ok_or_else(|| anyhow::anyhow!("不支持的服务：{svc}"))?;
        let _guard = self.op_lock.lock().map_err(|_| anyhow::anyhow!("回滚锁异常"))?;
        let backup_dir = self.svc_backup_dir(svc);
        if !backup_dir.join("backup.json").is_file() {
            return Err(NothingToRollback(format!("{} 没有可回滚的上一版本备份（没升过，或者那份备份已经换回过一次）", service_title(svc))).into());
        }
        let target = self.checked_target(svc)?;
        let title = service_title(svc);
        let has_stack_ps1 = crate::stack_cli::script_of(&self.root).is_file() && self.root.join("stack.toml").is_file();

        let mut stopped_dependents = Vec::new();
        let was_running = if has_stack_ps1 {
            self.ensure_backend_idle(svc_enum, force, &format!("[回滚 {title}] 1/3"), &mut on_log)?;
            for &dep in crate::state::dependents(svc_enum) {
                on_log(&format!("[回滚 {title}] 1/3 停止上游依赖服务 {}...", dep.title()));
                match self.ps_stop_service(dep.as_str(), force, &mut on_log) {
                    Ok(true) => stopped_dependents.push(dep),
                    Ok(false) => {}
                    Err(e) => {
                        for &prev in stopped_dependents.iter().rev() {
                            let _ = self.ps_start_service(prev.as_str(), &mut on_log);
                        }
                        return Err(e);
                    }
                }
            }
            on_log(&format!("[回滚 {title}] 1/3 停止运行中的 {title}..."));
            match self.ps_stop_service(svc, force, &mut on_log) {
                Ok(w) => w,
                Err(e) => {
                    for &prev in stopped_dependents.iter().rev() {
                        let _ = self.ps_start_service(prev.as_str(), &mut on_log);
                    }
                    return Err(e);
                }
            }
        } else {
            false
        };

        on_log(&format!("[回滚 {title}] 2/3 从备份还原文件到 {}...", target.display()));
        restore_from_backup(svc, &backup_dir, &target)?;
        self.invalidate_cache(&target);
        // 这份备份用掉了：文件已经换回去，再换一次只会把同一份内容再盖一遍。
        // 改个名留着（下次升级备份时整目录会被换掉），`backup.json` 不在 = 没有可换回的。
        if let Err(e) = fs::rename(backup_dir.join("backup.json"), backup_dir.join("backup.consumed.json")) {
            on_log(&format!("[回滚 {title}] 备份标记成「已用过」没成：{e}"));
        }

        if has_stack_ps1 && (auto_start || was_running || !stopped_dependents.is_empty()) {
            if auto_start || was_running {
                on_log(&format!("[回滚 {title}] 3/3 重新启动 {title}..."));
                self.ps_start_service(svc, &mut on_log)?;
            }
            for &dep in stopped_dependents.iter().rev() {
                on_log(&format!("[回滚 {title}] 3/3 恢复启动依赖服务 {}...", dep.title()));
                self.ps_start_service(dep.as_str(), &mut on_log)?;
            }
        }
        let updated_entry = self.entry_for(svc);
        self.sync_installed_release_json(svc, &target, &updated_entry.installed);
        on_log(&format!("[回滚 {title}] ✓ 回滚完成"));
        Ok(updated_entry)
    }

    /// 若安装根存在 `release.json`，单服务升级/回滚后同步更新其中该服务的文件指纹，避免后续整包升级误判本机冲突。
    fn sync_installed_release_json(&self, svc: &str, target: &Path, info: &ArtifactVersionInfo) {
        let rj_path = self.root.join("release.json");
        let Ok(raw) = fs::read_to_string(&rj_path) else { return };
        let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')) else { return };
        let Ok(rel) = target.strip_prefix(&self.root) else { return };
        let rel_unix = rel.display().to_string().replace('\\', "/");
        if rel_unix.is_empty() {
            return;
        }
        let want_comp_id = match svc {
            "database" => "database",
            "backend" => "backend",
            "rs_server" => "rs-server",
            "frontend" => "plant3d-web",
            _ => "",
        };
        if let Some(files_arr) = doc.get_mut("files").and_then(|v| v.as_array_mut()) {
            if svc == "frontend" && target.is_dir() {
                let prefix = format!("{}/", rel_unix.trim_end_matches('/'));
                files_arr.retain(|item| {
                    item.get("path")
                        .and_then(|p| p.as_str())
                        .is_none_or(|p| !p.eq_ignore_ascii_case(&rel_unix) && !p.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()))
                });
                if let Ok(mut disk_files) = collect_files_capped(target, MAX_SCAN_FILES) {
                    disk_files.sort();
                    for fp in disk_files {
                        if let Ok(f_rel) = fp.strip_prefix(&self.root)
                            && let Ok(md) = fs::metadata(&fp)
                            && let Ok(sha) = crate::upgrade_store::file_sha256(&fp)
                        {
                            files_arr.push(serde_json::json!({
                                "path": f_rel.display().to_string().replace('\\', "/"),
                                "bytes": md.len(),
                                "sha256": sha,
                            }));
                        }
                    }
                }
            } else if info.exists && !info.sha256.is_empty() {
                let mut hit = false;
                for item in files_arr.iter_mut() {
                    if item.get("path").and_then(|p| p.as_str()).is_some_and(|p| p.eq_ignore_ascii_case(&rel_unix)) {
                        item["bytes"] = serde_json::json!(info.bytes);
                        item["sha256"] = serde_json::json!(info.sha256);
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    files_arr.push(serde_json::json!({
                        "path": rel_unix,
                        "bytes": info.bytes,
                        "sha256": info.sha256,
                    }));
                }
            }
        }
        if !want_comp_id.is_empty()
            && info.exists
            && !info.sha256.is_empty()
            && let Some(comps) = doc.get_mut("components").and_then(|v| v.as_array_mut())
        {
            for c in comps.iter_mut() {
                if c.get("id").and_then(|x| x.as_str()) == Some(want_comp_id) {
                    c["sha256"] = serde_json::json!(info.sha256);
                    c["bytes"] = serde_json::json!(info.bytes);
                    // 版本几项照新文件扫出来的写，扫不出的清空：留着旧包的值，release_component_hint
                    // 会按刚同步的指纹把它当成新文件的版本。
                    for (key, val) in [
                        ("version", &info.version),
                        ("build_id", &info.build_id),
                        ("commit", &info.commit),
                        ("built_at", &info.built_at),
                    ] {
                        if !val.is_empty() || c.get(key).is_some() {
                            c[key] = serde_json::json!(val);
                        }
                    }
                }
            }
        }
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            let tmp = self.root.join("release.json.svc-sync.tmp");
            if fs::write(&tmp, format!("{text}\n")).is_ok() {
                let _ = fs::rename(&tmp, &rj_path);
            }
        }
    }

    /// 把现在装着的这一版拷进备份区。目标不存在（没有东西可备份）回 `false`，备份区不动。
    ///
    /// 备份区里原有的那份不在这里删，挪到 [`Self::svc_backup_prev_dir`]，去留由这次升级的结局定（见 [`Self::apply_upgrade`]）。
    fn save_backup(&self, svc: &str, target: &Path, info: &ArtifactVersionInfo, backup_dir: &Path) -> anyhow::Result<bool> {
        if !target.exists() {
            return Ok(false);
        }
        let tmp_backup = self.backup_root().join(format!("{svc}.tmp-{}", std::process::id()));
        if tmp_backup.exists() {
            fs::remove_dir_all(&tmp_backup)?;
        }
        fs::create_dir_all(&tmp_backup)?;

        let rel = if svc == "frontend" {
            let dest = tmp_backup.join("www");
            copy_dir_all(target, &dest)?;
            "www".to_string()
        } else {
            let fname = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| format!("{svc}.exe"));
            fs::copy(target, tmp_backup.join(&fname))?;
            fname
        };

        let meta = BackupMeta {
            backup_rel_path: rel,
            saved_at: timefmt::now_iso(),
            info: info.clone(),
        };
        fs::write(tmp_backup.join("backup.json"), serde_json::to_string_pretty(&meta)?)?;

        let prev_dir = self.svc_backup_prev_dir(svc);
        if prev_dir.exists() {
            if backup_dir.exists() {
                // 以前某次升级中途断掉留下的；备份目录里那份比它新，这份不要了。
                fs::remove_dir_all(&prev_dir)?;
            } else {
                // 以前断在「挪开」和「新备份落位」之间：挪开的这份就是当时的备份，先放回原位。
                rename_with_retry(&prev_dir, backup_dir)?;
            }
        }
        if backup_dir.exists() {
            rename_with_retry(backup_dir, &prev_dir)?;
        }
        if let Some(parent) = backup_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Err(e) = rename_with_retry(&tmp_backup, backup_dir) {
            // 新备份没落位：把刚挪开的那份放回去，备份区和动手之前一样。
            if prev_dir.exists() && !backup_dir.exists() {
                let _ = rename_with_retry(&prev_dir, backup_dir);
            }
            return Err(e.into());
        }
        Ok(true)
    }

    /// 目标现在是不是和备份区里的那一版一模一样（两边都现读现算内容指纹，不走缓存、不看时间）。
    fn target_matches_backup(&self, svc: &str, backup_dir: &Path, target: &Path) -> bool {
        let Ok(text) = fs::read_to_string(backup_dir.join("backup.json")) else { return false };
        let Ok(meta) = serde_json::from_str::<BackupMeta>(&text) else { return false };
        let saved = self.probe_path(svc, &backup_dir.join(&meta.backup_rel_path), false);
        let now = self.probe_path(svc, target, false);
        saved.exists && now.exists && saved.bytes == now.bytes && saved.file_count == now.file_count && !saved.sha256.is_empty() && saved.sha256 == now.sha256
    }

    /// 升级没成、旧版本仍然在位（文件没换成，或者已经照备份换回去了）之后，把备份区还原成这次尝试之前的样子。
    ///
    /// 这次尝试做的备份和现在装着的是同一版：留着它，「回滚」就成了原地不动，而用户原来能回到的那一版
    /// （尝试之前备份区里的那份，[`Self::save_backup`] 挪到了 `<svc>.prev`）却没了。所以这次做的那份去掉，原有的放回原位。
    /// 尝试之前没有备份、或者那份已经换回过一次（用掉了），还原以后也还是那样。
    ///
    /// 旧版本没有确实在位时不能调：那时这次做的备份是旧版本唯一的一份。
    /// 这里哪一步不成都只记日志、不改升级的结论，最坏是备份区停在这次尝试做的那一份上。
    fn put_back_previous_backup(&self, svc: &str, on_log: &mut impl FnMut(&str)) {
        let title = service_title(svc);
        let backup_dir = self.svc_backup_dir(svc);
        let prev_dir = self.svc_backup_prev_dir(svc);
        // 这次做的那份先改名挪开、最后再删：在原位删到一半失败的话，会留下一份看着还在、其实不全的备份。
        let discard = self.backup_root().join(format!("{svc}.tmp-{}", std::process::id()));
        if discard.exists() {
            let _ = fs::remove_dir_all(&discard);
        }
        if let Err(e) = rename_with_retry(&backup_dir, &discard) {
            on_log(&format!("[升级 {title}] 整理备份区没成：{e}（备份区里留着的是这次升级前做的那一份）"));
            return;
        }
        if prev_dir.exists() {
            if let Err(e) = rename_with_retry(&prev_dir, &backup_dir) {
                let _ = fs::rename(&discard, &backup_dir);
                on_log(&format!("[升级 {title}] 原有的备份没能放回原位：{e}（备份区里留着的是这次升级前做的那一份）"));
                return;
            }
            if self.load_backup(svc).exists {
                on_log(&format!("[升级 {title}] 备份区还是升级之前的样子：原有的那份备份没有被这次没成的升级盖掉"));
            } else {
                // 放回去的那份已经换回过一次（用掉了）：面板上本来就显示没有备份，这里不能说成有。
                on_log(&format!("[升级 {title}] 备份区还是升级之前的样子：原有的那份备份已经回滚用过，现在仍然没有可以回滚的版本"));
            }
        } else {
            on_log(&format!("[升级 {title}] 备份区还是升级之前的样子：这次做的备份和现在装着的是同一版，不留"));
        }
        if let Err(e) = fs::remove_dir_all(&discard) {
            on_log(&format!("[升级 {title}] 清理这次做的备份警告：{e}"));
        }
    }

    /// 要停的服务里有后端、又没勾强制：先问后端忙不忙，忙（或者问不到）就一个服务都不停，返回 [`BackendBusy`]。
    ///
    /// 问法同停后端那一步（[`Self::ps_stop_service`]）：只问本套在跑的后端，没在跑就不用问。那一步自己还会再问一次：
    /// 这里问完到真去停后端，中间要先停前端、rs-server，后端可能又接了活。
    #[cfg(not(windows))]
    fn ensure_backend_idle(&self, svc: deploy_dash_proto::SvcName, force: bool, tag: &str, on_log: &mut impl FnMut(&str)) -> anyhow::Result<()> {
        use deploy_dash_proto::SvcName;
        if force || (svc != SvcName::Backend && !crate::state::dependents(svc).contains(&SvcName::Backend)) {
            return Ok(());
        }
        on_log(&format!("{tag} 要停后端：先问它忙不忙..."));
        let busy = query_backend_busy(&self.root).map_err(|e| anyhow::anyhow!("问后端忙不忙没问成，一个服务都没停：{e:#}"))?;
        if !busy.known {
            let message = "后端接口没应答，判断不了是否在写东西，一个服务都没停（勾选「若忙则强制停止」再试）".to_string();
            on_log(&format!("{tag} ✗ {message}"));
            return Err(BackendBusy { reasons: Vec::new(), message }.into());
        }
        if !busy.reasons.is_empty() {
            let reasons = busy.reasons;
            let message = format!("后端正在忙，一个服务都没停：{}。等它忙完再试，或者勾选「若忙则强制停止」", reasons.join("；"));
            on_log(&format!("{tag} ✗ {message}"));
            return Err(BackendBusy { reasons, message }.into());
        }
        Ok(())
    }

    #[cfg(windows)]
    fn ensure_backend_idle(&self, svc: deploy_dash_proto::SvcName, force: bool, tag: &str, on_log: &mut impl FnMut(&str)) -> anyhow::Result<()> {
        use deploy_dash_proto::SvcName;
        if force || (svc != SvcName::Backend && !crate::state::dependents(svc).contains(&SvcName::Backend)) {
            return Ok(());
        }
        on_log(&format!("{tag} 要停后端：先问它忙不忙..."));
        let script = ps_quote(&self.root.join("stack.ps1"));
        let cfg = ps_quote(&self.root.join("stack.toml"));
        let body = format!(
            r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    [void](Invoke-Adopt $cfg $state $false @('backend') $true)
    if (-not $state.ContainsKey('backend') -or -not (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
        Write-Output 'BACKEND_BUSY=not_running'
        exit 0
    }}
    $busy = Get-BackendBusy $cfg
    if (-not $busy.Known) {{
        Write-Output 'BACKEND_BUSY=unknown'
        exit 0
    }}
    foreach ($reason in $busy.Reasons) {{ Write-Output ('BACKEND_BUSY_REASON=' + $reason) }}
    if ($busy.Busy) {{ Write-Output 'BACKEND_BUSY=busy' }} else {{ Write-Output 'BACKEND_BUSY=idle' }}
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Write-Output "✗ $($ex.Message)"
    exit $code
}}"#
        );
        let (code, lines) = run_powershell_encoded(&self.root, &body)?;
        let mut answer = None;
        let mut reasons = Vec::new();
        for l in &lines {
            if let Some(r) = l.strip_prefix("BACKEND_BUSY_REASON=") {
                reasons.push(r.to_string());
            } else if let Some(a) = l.strip_prefix("BACKEND_BUSY=") {
                answer = Some(a.to_string());
            } else {
                on_log(l);
            }
        }
        if code != 0 {
            let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
            anyhow::bail!("问后端忙不忙没问成，一个服务都没停：{reason}");
        }
        let message = match answer.as_deref() {
            Some("idle") | Some("not_running") => return Ok(()),
            Some("busy") => format!("后端正在忙，一个服务都没停：{}。等它忙完再试，或者勾选「若忙则强制停止」", reasons.join("；")),
            Some("unknown") => "后端接口没应答，判断不了是否在写东西，一个服务都没停（勾选「若忙则强制停止」再试）".to_string(),
            _ => anyhow::bail!("问后端忙不忙没得到回答，一个服务都没停：{}", lines.last().map(String::as_str).unwrap_or("没有输出")),
        };
        on_log(&format!("{tag} ✗ {message}"));
        Err(BackendBusy { reasons, message }.into())
    }

    #[cfg(not(windows))]
    fn ps_stop_service(&self, svc: &str, force: bool, on_log: &mut impl FnMut(&str)) -> anyhow::Result<bool> {
        let status_run = crate::stack_cli::run(&self.root, &["status", "-Json"], |_| {})?;
        let raw_json = status_run.lines.join("\n");
        let was_running = serde_json::from_str::<serde_json::Value>(&raw_json)
            .ok()
            .and_then(|v| {
                v.get("services")?
                    .as_array()?
                    .iter()
                    .find(|s| s.get("name").and_then(|n| n.as_str()) == Some(svc))
                    .and_then(|s| s.get("state").and_then(|st| st.as_str()))
                    .map(|st| st != "stopped")
            })
            .unwrap_or(false);
        if !was_running {
            return Ok(false);
        }
        let args: &[&str] = if force { &["stop", svc, "-Force"] } else { &["stop", svc] };
        let run = crate::stack_cli::run(&self.root, args, &mut *on_log)?;
        if run.code == 0 {
            return Ok(true);
        }
        if run.code == 6 {
            let mut reasons = Vec::new();
            for line in &run.lines {
                if let Some(r) = line.trim().strip_prefix("· ") {
                    reasons.push(r.trim().to_string());
                }
            }
            let detail = if reasons.is_empty() {
                run.lines.last().cloned().unwrap_or_else(|| "后端正在忙".into())
            } else {
                format!("后端正在忙：{}", reasons.join("；"))
            };
            return Err(BackendBusy { reasons, message: detail }.into());
        }
        let reason = run.lines.last().cloned().unwrap_or_else(|| format!("退出码 {}", run.code));
        anyhow::bail!("停止服务失败：{reason}");
    }

    #[cfg(windows)]
    fn ps_stop_service(&self, svc: &str, force: bool, on_log: &mut impl FnMut(&str)) -> anyhow::Result<bool> {
        let script = ps_quote(&self.root.join("stack.ps1"));
        let cfg = ps_quote(&self.root.join("stack.toml"));
        let force_ps = if force { "$true" } else { "$false" };
        let body = format!(
            r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    $name = '{svc}'
    $forceBusy = {force_ps}
    [void](Invoke-Adopt $cfg $state $true @($name))
    if (-not $state.ContainsKey($name)) {{
        Write-Output "WAS_RUNNING=0"
        exit 0
    }}
    Write-Output "WAS_RUNNING=1"
    if ($name -eq 'backend' -and (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
        $busy = Get-BackendBusy $cfg
        if (-not $busy.Known -and -not $forceBusy) {{ Stop-Stack "后端接口没应答，判断不了是否在写东西（勾选强制停止再试）" 6 }}
        if ($busy.Busy -and -not $forceBusy) {{ Stop-Stack ("后端正在忙：" + ($busy.Reasons -join '；')) 6 }}
    }}
    $record = $state[$name]
    if ($cfg.Guard.ProtectPorts.Count -gt 0) {{ [void](Get-ListenTable -Fresh) }}
    $check = Test-RecordedProcess $cfg $name $record
    if ($check.Unreadable) {{ Stop-Stack ("读不到进程路径：" + $check.Why) 4 }}
    if ($check.Ours) {{
        $kids = @()
        foreach ($kid in (Get-ChildProcs $record.pid $record.startTicks)) {{ $kids += @{{ pid = [int]$kid.ProcessId; ticks = (Get-ProcTicks $kid); name = $kid.Name }} }}
        $graceful = Request-GracefulStop $cfg $name $record $check.Proc
        if (-not $graceful.Exited) {{
            if (-not (Stop-VerifiedProcess $record.pid $record.startTicks)) {{ Stop-Stack "进程未能停止" 4 }}
        }}
        foreach ($kid in $kids) {{
            if ($kid.name -ieq 'conhost.exe') {{ continue }}
            Start-Sleep -Milliseconds 200
            $p = Get-ProcInfo $kid.pid
            if ($null -ne $p -and (Test-SameStart $kid.ticks $p)) {{ [void](Stop-VerifiedProcess $kid.pid $kid.ticks) }}
        }}
        if ($record.wrapperPid -gt 0) {{
            Start-Sleep -Milliseconds 200
            $w = Get-ProcInfo $record.wrapperPid
            if ($null -ne $w -and $w.Name -ieq 'cmd.exe') {{ [void](Stop-VerifiedProcess $record.wrapperPid $record.wrapperTicks) }}
        }}
    }}
    $state.Remove($name)
    Save-StackState $cfg $state
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Write-Output "✗ $($ex.Message)"
    exit $code
}}"#
        );
        let (code, lines) = run_powershell_encoded(&self.root, &body)?;
        let mut was_running = false;
        for l in &lines {
            if l.trim() == "WAS_RUNNING=1" {
                was_running = true;
            } else if l.trim() != "WAS_RUNNING=0" {
                on_log(l);
            }
        }
        if code != 0 {
            let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
            anyhow::bail!("停止服务失败：{reason}");
        }
        // 等系统回收文件锁（最多 5 秒）
        if svc != "frontend" {
            let target = self.target_path_for(svc);
            wait_file_writable(&target, Duration::from_secs(5));
        }
        Ok(was_running)
    }

    #[cfg(not(windows))]
    fn ps_start_service(&self, svc: &str, on_log: &mut impl FnMut(&str)) -> anyhow::Result<()> {
        let run = crate::stack_cli::run(&self.root, &["start", svc], &mut *on_log)?;
        if run.code != 0 {
            let reason = run.lines.last().cloned().unwrap_or_else(|| format!("退出码 {}", run.code));
            anyhow::bail!("启动服务失败：{reason}");
        }
        Ok(())
    }

    #[cfg(windows)]
    fn ps_start_service(&self, svc: &str, on_log: &mut impl FnMut(&str)) -> anyhow::Result<()> {
        let script = ps_quote(&self.root.join("stack.ps1"));
        let cfg = ps_quote(&self.root.join("stack.toml"));
        let body = format!(
            r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    $name = '{svc}'
    if ($name -eq 'database') {{
        Initialize-BackendFiles $cfg
        New-Dir $cfg.Database.DataDir
    }} elseif ($name -eq 'backend') {{
        Initialize-BackendFiles $cfg
        if ((Get-ServiceState $cfg $state 'database').State -ne 'ok') {{ Stop-Stack "数据库未正常运行，无法启动后端" 4 }}
    }} elseif ($name -eq 'rs_server') {{
        if ((Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{ Stop-Stack "后端未正常运行，无法启动 rs-server" 4 }}
        Initialize-RsServerFiles $cfg
    }} elseif ($name -eq 'frontend') {{
        Initialize-FrontendFiles $cfg
    }}
    Start-StackService $cfg $state $name 1 1
    if ($name -eq 'frontend' -and $cfg.Frontend.Kind -eq 'nginx' -and (Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{
        $deadline = (Get-Date).AddSeconds((Get-ServiceTimeout $cfg 'frontend'))
        $ready = $false
        while ((Get-Date) -lt $deadline) {{
            $r = Invoke-StackHttp 'GET' ((Get-FrontendUrl $cfg) + '/') '' 3
            if ($r.Ok -and $r.Body -match 'id="app"') {{ $ready = $true; break }}
            Start-Sleep -Milliseconds 500
        }}
        if (-not $ready) {{ Stop-Stack "前端启动超时" 4 }}
        Say "  ✓ 前端已启动（首页可访问）" 'Green'
    }} else {{
        Wait-ServiceReady $cfg $state $name 1 1
    }}
    if ($name -eq 'rs_server' -and (Get-ServiceState $cfg $state 'backend').State -eq 'ok') {{ Update-PlantUiWebConfig $cfg }}
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Write-Output "✗ $($ex.Message)"
    exit $code
}}"#
        );
        let (code, lines) = run_powershell_encoded(&self.root, &body)?;
        for l in &lines {
            on_log(l);
        }
        if code != 0 {
            let reason = lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
            anyhow::bail!("启动服务失败：{reason}");
        }
        Ok(())
    }
}

pub fn compute_diff(installed: &ArtifactVersionInfo, candidate: &ArtifactVersionInfo) -> VersionDiff {
    if !installed.exists {
        return VersionDiff {
            status: "not_installed".into(),
            same_sha256: false,
            version_changed: true,
            build_id_changed: true,
            bytes_delta: candidate.bytes as i64,
            summary: format!("当前未安装，可部署新版本 {}", non_empty_ver(candidate)),
        };
    }
    let same_sha256 = !installed.sha256.is_empty() && installed.sha256.eq_ignore_ascii_case(&candidate.sha256);
    let version_changed = installed.version != candidate.version;
    let build_id_changed = installed.build_id != candidate.build_id;
    let bytes_delta = candidate.bytes as i64 - installed.bytes as i64;
    if same_sha256 {
        return VersionDiff {
            status: "up_to_date".into(),
            same_sha256: true,
            version_changed: false,
            build_id_changed: false,
            bytes_delta: 0,
            summary: format!("版本与 SHA-256 完全一致（{} · {}），已是最新", non_empty_ver(installed), installed.short_sha),
        };
    }
    let cur_v = non_empty_ver(installed);
    let new_v = non_empty_ver(candidate);
    let summary = if cur_v != new_v {
        format!("检测到版本变化：{} ({}) → {} ({})", cur_v, installed.short_sha, new_v, candidate.short_sha)
    } else {
        format!("版本号同为 {}，但构建/SHA-256 不同（{} → {}），可推送更新", cur_v, installed.short_sha, candidate.short_sha)
    };
    VersionDiff {
        status: "update_available".into(),
        same_sha256: false,
        version_changed,
        build_id_changed,
        bytes_delta,
        summary,
    }
}

fn non_empty_ver(info: &ArtifactVersionInfo) -> &str {
    if !info.build_id.is_empty() {
        &info.build_id
    } else if !info.version.is_empty() {
        &info.version
    } else {
        "未知版本"
    }
}

fn probe_frontend_dir(root: &Path, dir: &Path) -> ArtifactVersionInfo {
    let mut info = ArtifactVersionInfo {
        exists: dir.is_dir(),
        is_dir: true,
        path: rel_or_abs(root, dir),
        ..Default::default()
    };
    if !info.exists {
        return info;
    }
    if let Ok(text) = fs::read_to_string(dir.join("version.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
    {
        info.version = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
        info.commit = v.get("commit").and_then(|x| x.as_str()).unwrap_or("").to_string();
        info.built_at = v.get("buildDate").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if !info.version.is_empty() && !info.commit.is_empty() {
            let short_c: String = info.commit.chars().take(8).collect();
            info.build_id = format!("{} ({})", info.version, short_c);
        }
    }

    let mut files = match collect_files_capped(dir, MAX_SCAN_FILES) {
        Ok(f) => f,
        Err(e) => {
            info.exists = false;
            info.note = format!("{e}");
            return info;
        }
    };
    files.sort();
    let mut total_bytes = 0u64;
    let mut max_mtime = 0u64;
    let mut agg_hasher = Sha256::new();
    let mut buf = [0u8; 65536];

    for fpath in &files {
        let Ok(meta) = fs::metadata(fpath) else { continue };
        let len = meta.len();
        total_bytes += len;
        let mt = system_time_secs(meta.modified().ok());
        if mt > max_mtime {
            max_mtime = mt;
        }
        let rel = fpath.strip_prefix(dir).unwrap_or(fpath).display().to_string().replace('\\', "/");
        let mut fh = Sha256::new();
        if let Ok(mut f) = fs::File::open(fpath) {
            while let Ok(n) = f.read(&mut buf) {
                if n == 0 {
                    break;
                }
                fh.update(&buf[..n]);
            }
        }
        let hex = hex_lower(&fh.finalize());
        agg_hasher.update(format!("{rel}:{len}:{hex}\n").as_bytes());
    }

    let sha = hex_lower(&agg_hasher.finalize());
    info.bytes = total_bytes;
    info.file_count = files.len() as u64;
    info.sha256 = sha.clone();
    info.short_sha = short_sha(&sha);
    info.modified_at = format_unix_iso(max_mtime);
    info
}

fn probe_binary_file(svc: &str, root: &Path, path: &Path, len: u64, mtime_secs: u64) -> ArtifactVersionInfo {
    let mut info = ArtifactVersionInfo {
        exists: true,
        is_dir: false,
        path: rel_or_abs(root, path),
        bytes: len,
        file_count: 1,
        modified_at: format_unix_iso(mtime_secs),
        ..Default::default()
    };

    let mut hasher = Sha256::new();
    let mut tail_overlap: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];

    if let Ok(mut f) = fs::File::open(path) {
        loop {
            match f.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    let mut win = Vec::with_capacity(tail_overlap.len() + n);
                    win.extend_from_slice(&tail_overlap);
                    win.extend_from_slice(&buf[..n]);
                    scan_binary_window(svc, &win, &mut info);
                    let keep = win.len().min(256);
                    tail_overlap.clear();
                    tail_overlap.extend_from_slice(&win[win.len() - keep..]);
                }
            }
        }
    }
    info.sha256 = hex_lower(&hasher.finalize());
    info.short_sha = short_sha(&info.sha256);

    // 严禁执行任何本地或上传二进制；版本完全依靠纯只读字节扫描提取
    if svc == "rs_server" && info.version.is_empty() && !info.commit.is_empty() {
        info.version = format!("rs-server {}", info.commit);
    }
    info
}

const RS_SERVER_VERSION_MARKER: &[u8] = b"rs-server-version=";
const RS_SERVER_COMMIT_MARKER: &[u8] = b"rs-server-commit=";

/// `rs-server-commit=` 之后、以 NUL 收尾的提交号：7–40 位小写十六进制，可带 `-dirty`。
fn terminated_rs_server_commit(rest: &[u8]) -> Option<String> {
    let len = rest.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'-').count();
    if rest.get(len) != Some(&0) {
        return None;
    }
    let s = std::str::from_utf8(&rest[..len]).ok()?;
    let hex = s.strip_suffix("-dirty").unwrap_or(s);
    let ok = (7..=40).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    ok.then(|| s.to_string())
}

fn scan_binary_window(svc: &str, win: &[u8], info: &mut ArtifactVersionInfo) {
    match svc {
        "backend" => {
            // 示例：`...regen0.1.44+g2ed067be0655.1794446005.dirtye3d_model_build_id`（Rust 字符串常量之间无 NUL）
            if info.build_id.is_empty()
                && let Some(pos) = find_bytes(win, b"e3d_model_build_id")
            {
                let start = pos.saturating_sub(128);
                if let Some(bid) = extract_backend_build_id(&win[start..pos]) {
                    info.build_id = bid.clone();
                    if let Some((ver, meta)) = bid.split_once('+') {
                        info.version = ver.to_string();
                        if let Some(commit) = build_meta_commit(meta) {
                            info.commit = commit.to_string();
                        }
                    }
                }
            }
            if info.built_at.is_empty()
                && let Some(pos) = find_bytes(win, b"aios-database ")
            {
                let end = (pos + 96).min(win.len());
                if let Ok(s) = std::str::from_utf8(&win[pos..end])
                    && let Some(line) = s.split('\0').next()
                    && let Some(idx) = line.find("(built ")
                {
                    let inner = &line[idx + 7..];
                    if let Some(close) = inner.find(')') {
                        info.built_at = inner[..close].trim().to_string();
                    }
                    if info.version.is_empty() {
                        let v = line["aios-database ".len()..idx].trim();
                        if v.starts_with("0.") {
                            info.version = v.to_string();
                        }
                    }
                }
            }
        }
        "database" => {
            // `functionsquery2.1.4surrealdb` 或 `2.1.4+20250317.45013fc9`
            if info.version.is_empty()
                && let Some(pos) = find_bytes(win, b"surrealdb")
            {
                let start = pos.saturating_sub(48);
                let slice = &win[start..pos];
                for i in 0..slice.len() {
                    if slice[i..].starts_with(b"2.1.") {
                        let base_len = slice[i..].iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
                        if base_len >= 5 {
                            let mut total_len = base_len;
                            if slice.get(i + base_len) == Some(&b'+') {
                                let meta_len = slice[i + base_len + 1..]
                                    .iter()
                                    .take_while(|b| b.is_ascii_alphanumeric() || **b == b'.' || **b == b'-')
                                    .count();
                                if meta_len > 0 {
                                    total_len += 1 + meta_len;
                                }
                            }
                            if let Ok(ver) = std::str::from_utf8(&slice[i..i + total_len]) {
                                info.version = ver.to_string();
                                break;
                            }
                        }
                    }
                }
            }
        }
        "rs_server" => {
            // 0.2 起 rs-server 在二进制里留 `rs-server-version=<Cargo.toml 的 version>\0`（rs-server 的
            // src/metadata_web/meta.rs）。见到收尾的 NUL 才算：标记跨在两个窗口之间时，前一个窗口里只有半截。
            if info.version.is_empty()
                && let Some(pos) = find_bytes(win, RS_SERVER_VERSION_MARKER)
            {
                let rest = &win[pos + RS_SERVER_VERSION_MARKER.len()..];
                let len = rest
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
                    .count();
                if (5..=64).contains(&len) && rest[0].is_ascii_digit() && rest.get(len) == Some(&0) {
                    info.version = String::from_utf8_lossy(&rest[..len]).into_owned();
                }
            }
            // 打包时给了提交号的，还留 `rs-server-commit=<提交号>\0`。
            if info.commit.is_empty()
                && let Some(pos) = find_bytes(win, RS_SERVER_COMMIT_MARKER)
                && let Some(commit) = terminated_rs_server_commit(&win[pos + RS_SERVER_COMMIT_MARKER.len()..])
            {
                info.build_id = format!("rs-server {commit}");
                info.commit = commit;
            }
            // 更早的版本只有提交号。x86_64 指令常把短 commit 拆进两条 64 位立即数：
            // `48 B9 <8B> 48 89 48 05 48 B9 <8B> 48 89 08`
            if info.commit.is_empty() {
                let mut i = 0;
                while i + 27 <= win.len() {
                    if win[i] == 0x48
                        && win[i + 1] == 0xB9
                        && win[i + 10..i + 16] == [0x48, 0x89, 0x48, 0x05, 0x48, 0xB9]
                        && win[i + 24..i + 27] == [0x48, 0x89, 0x08]
                    {
                        let part2 = &win[i + 2..i + 10];
                        let part1 = &win[i + 16..i + 24];
                        if part1.iter().all(|b| b.is_ascii_graphic()) && part2.iter().all(|b| b.is_ascii_graphic()) {
                            let s = format!("{}{}", String::from_utf8_lossy(&part1[..5]), String::from_utf8_lossy(part2));
                            let hex_part = s.strip_suffix("-dirty").unwrap_or(&s);
                            if (7..=12).contains(&hex_part.len())
                                && hex_part.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            {
                                info.commit = s.clone();
                                info.build_id = format!("rs-server {s}");
                                break;
                            }
                        }
                    }
                    i += 1;
                }
            }
        }
        _ => {}
    }
}

/// `slice` 以后端构建号收尾（后面紧跟 `e3d_model_build_id`，中间可能隔一个 NUL）：`<版本>+<构建元数据>`。
/// 元数据 build.rs 缺省是 `g<提交>.<Unix 秒>[.dirty]`；0.1.49 以前发版脚本打的是 `release.<UTC 时间>.g<提交>[.dirty]`，
/// 补丁脚本打的是 `patch.<UTC 时间>`，这些程序还在用，所以不挑形状。
fn extract_backend_build_id(slice: &[u8]) -> Option<String> {
    let slice = slice.strip_suffix(b"\0").unwrap_or(slice);
    let meta_len = slice.iter().rev().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')).count();
    let plus = slice.len().checked_sub(meta_len + 1)?;
    if meta_len == 0 || slice[plus] != b'+' {
        return None;
    }
    let meta = std::str::from_utf8(&slice[plus + 1..]).ok()?;
    if meta.split('.').any(str::is_empty) {
        return None;
    }
    let ver_len = slice[..plus].iter().rev().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
    let parts: Vec<&str> = std::str::from_utf8(&slice[plus - ver_len..plus]).ok()?.split('.').collect();
    // 前一个常量以数字或点收尾时会粘在版本前面，只取最后三段
    let ver = parts.get(parts.len().checked_sub(3)?..)?;
    if ver.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(format!("{}+{meta}", ver.join(".")))
}

/// 构建元数据里 `g` 打头、后面 7～40 位小写十六进制的那一段就是提交号，不管排在第几段。
fn build_meta_commit(meta: &str) -> Option<&str> {
    meta.split('.').find_map(|id| {
        let hex = id.strip_prefix('g')?;
        ((7..=40).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(hex)
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(8).collect()
}

fn rel_or_abs(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|r| r.display().to_string().replace('\\', "/"))
        .unwrap_or_else(|_| p.display().to_string())
}

fn system_time_secs(t: Option<SystemTime>) -> u64 {
    t.and_then(|x| x.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

fn format_unix_iso(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    let st = UNIX_EPOCH + Duration::from_secs(secs);
    timefmt::iso(st)
}

fn sanitize_rel_path(raw: &str) -> anyhow::Result<PathBuf> {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        anyhow::bail!("文件名不能为空");
    }
    let p = Path::new(&normalized);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') || s.contains('\0') {
                    anyhow::bail!("文件名含非法字符");
                }
                out.push(seg);
            }
            Component::CurDir => {}
            _ => anyhow::bail!("不允许相对父目录或绝对路径：{raw}"),
        }
    }
    if out.as_os_str().is_empty() {
        anyhow::bail!("无效文件名");
    }
    Ok(out)
}

fn collect_files_capped(dir: &Path, max_files: usize) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                if out.len() >= max_files {
                    anyhow::bail!("目录 {} 下文件数超过单次扫描上限（{max_files}）", dir.display());
                }
                out.push(p);
            }
        }
    }
    Ok(out)
}

fn remove_artifact(svc: &str, target: &Path) -> anyhow::Result<()> {
    if !target.exists() {
        return Ok(());
    }
    if svc == "frontend" {
        fs::remove_dir_all(target)?;
    } else {
        fs::remove_file(target)?;
    }
    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_all(&sp, &dp)?;
        } else {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

/// 从服务器上别的目录往暂存区拷：遇到符号链接 / 联接点就停，不跟着走到允许范围外面去。
fn copy_dir_no_reparse(src: &Path, dst: &Path) -> anyhow::Result<()> {
    if is_reparse(src) {
        anyhow::bail!("{} 是符号链接 / 联接点，不拷", src.display());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if is_reparse(&sp) {
            anyhow::bail!("{} 是符号链接 / 联接点，不拷", sp.display());
        }
        if sp.is_dir() {
            copy_dir_no_reparse(&sp, &dp)?;
        } else {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

fn replace_artifact(svc: &str, staged: &Path, target: &Path) -> anyhow::Result<()> {
    if svc == "frontend" {
        let parent = target.parent().ok_or_else(|| anyhow::anyhow!("前端目录路径无效"))?;
        fs::create_dir_all(parent)?;
        let temp_new = parent.join(format!(".www-new-{}", std::process::id()));
        if temp_new.exists() {
            fs::remove_dir_all(&temp_new)?;
        }
        copy_dir_all(staged, &temp_new)?;
        let temp_old = parent.join(format!(".www-old-{}", std::process::id()));
        if temp_old.exists() {
            let _ = fs::remove_dir_all(&temp_old);
        }
        if target.exists() {
            fs::rename(target, &temp_old)?;
        }
        if let Err(e) = fs::rename(&temp_new, target) {
            if temp_old.exists() && !target.exists() {
                let _ = fs::rename(&temp_old, target);
            }
            anyhow::bail!("替换前端目录失败：{e}");
        }
        if temp_old.exists() {
            let _ = fs::remove_dir_all(&temp_old);
        }
        return Ok(());
    }

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_target = target.with_extension("exe.new");
    if tmp_target.exists() {
        let _ = fs::remove_file(&tmp_target);
    }
    fs::copy(staged, &tmp_target)?;
    // 重试 rename（Windows 上进程刚退出可能短暂占用句柄）
    let mut last_err = None;
    for _ in 0..15 {
        match fs::rename(&tmp_target, target) {
            Ok(()) => {
                crate::upgrade_store::sync_executable_permission(svc, Some(staged), target)?;
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
    let _ = fs::remove_file(&tmp_target);
    Err(anyhow::anyhow!("覆盖目标程序 {} 失败：{}", target.display(), last_err.map(|e| e.to_string()).unwrap_or_default()))
}

/// 改名，失败了隔一小会儿再试几次：Windows 上目录里的文件刚被读过、拷过，句柄可能还没放干净，这时给目录改名会被拒。
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if tries >= 4 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn restore_from_backup(svc: &str, backup_dir: &Path, target: &Path) -> anyhow::Result<()> {
    let meta_text = fs::read_to_string(backup_dir.join("backup.json"))?;
    let meta: BackupMeta = serde_json::from_str(&meta_text)?;
    let src = backup_dir.join(&meta.backup_rel_path);
    if !src.exists() {
        anyhow::bail!("备份文件缺失：{}", src.display());
    }
    replace_artifact(svc, &src, target)
}

/// 前端候选版本的首页（`index.html`）里要有 `id="app"`（不分大小写），没有就不让升。
///
/// 判据和升完以后的健康检查是同一个：`stack.ps1` 的 `Test-ServiceHealth` 取前端首页，应答里没有 `id="app"` 就算没起好，
/// 而首页的应答就是这个文件原样发出去的。所以这里不过的，换上去以后必然等到启动超时、再自动换回，服务白停一回；
/// 在这里先拒掉，一个服务都不用停。
fn check_frontend_candidate(dir: &Path) -> anyhow::Result<()> {
    const MOUNT: &[u8] = b"id=\"app\"";
    let index = dir.join("index.html");
    let bytes = fs::read(&index).map_err(|e| anyhow::anyhow!("候选版本的首页 {} 读不了：{e}（没有升级，服务没有停，文件没有动）", index.display()))?;
    if !bytes.windows(MOUNT.len()).any(|w| w.eq_ignore_ascii_case(MOUNT)) {
        anyhow::bail!("候选版本的首页（index.html）不是前端首页（里面没有 id=\"app\"）：没有升级，服务没有停，文件没有动");
    }
    Ok(())
}

fn locate_staged_artifact(svc: &str, search_root: &Path) -> anyhow::Result<PathBuf> {
    if svc == "frontend" {
        if search_root.join("index.html").is_file() {
            return Ok(search_root.to_path_buf());
        }
        if search_root.join("www").join("index.html").is_file() {
            return Ok(search_root.join("www"));
        }
        if search_root.join("dist").join("index.html").is_file() {
            return Ok(search_root.join("dist"));
        }
        for f in collect_files_capped(search_root, MAX_SCAN_FILES)? {
            if f.file_name().is_some_and(|n| n.eq_ignore_ascii_case("index.html"))
                && let Some(p) = f.parent()
            {
                return Ok(p.to_path_buf());
            }
        }
        anyhow::bail!("上传的前端包中没有找到 index.html");
    }

    let (expected_win, expected_unix) = match svc {
        "database" => ("surreal.exe", "surreal"),
        "backend" => ("aios-database.exe", "aios-database"),
        "rs_server" => ("rs-server.exe", "rs-server"),
        _ => ("", ""),
    };
    let all_files = collect_files_capped(search_root, MAX_SCAN_FILES)?;
    if let Some(exact) = all_files.iter().find(|p| {
        p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(expected_win) || n.eq_ignore_ascii_case(expected_unix))
    }) {
        return Ok(exact.clone());
    }
    let exes: Vec<PathBuf> = all_files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
        .cloned()
        .collect();
    if exes.len() == 1 {
        return Ok(exes[0].clone());
    }
    #[cfg(not(windows))]
    if all_files.len() == 1 {
        return Ok(all_files[0].clone());
    }
    let want_label = if cfg!(windows) { expected_win } else { expected_unix };
    anyhow::bail!("上传内容中没有找到 {}（共发现 {} 个候选文件）", want_label, all_files.len())
}

fn resolve_candidate_in_path(svc: &str, src: &Path) -> Option<PathBuf> {
    if src.is_file() {
        return Some(src.to_path_buf());
    }
    if !src.is_dir() {
        return None;
    }
    if svc == "frontend" {
        if src.join("index.html").is_file() {
            return Some(src.to_path_buf());
        }
        if src.join("www").join("index.html").is_file() {
            return Some(src.join("www"));
        }
        if src.join("dist").join("index.html").is_file() {
            return Some(src.join("dist"));
        }
        return None;
    }
    let candidates: &[&str] = match svc {
        "database" => &["surreal", "surreal.exe"],
        "backend" => &["aios-database", "aios-database.exe"],
        "rs_server" => &["rs-server", "rs-server.exe"],
        _ => return None,
    };
    for name in candidates {
        for rel in [*name, &format!("bin/{name}")] {
            let p = src.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn is_supported_archive(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.ends_with(".zip") || name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

fn verify_no_symlinks_recursive(dir: &Path) -> anyhow::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            anyhow::bail!("压缩包内不允许包含符号链接：{}", entry.path().display());
        }
        if ft.is_dir() {
            verify_no_symlinks_recursive(&entry.path())?;
        }
    }
    Ok(())
}

fn extract_archive(archive_path: &Path, dst: &Path) -> anyhow::Result<()> {
    let name = archive_path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let tar_bin = if cfg!(windows) {
            std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
                .join("System32\\tar.exe")
        } else {
            PathBuf::from("tar")
        };
        let mut cmd = Command::new(&tar_bin);
        cmd.arg("-xzf").arg(archive_path);
        #[cfg(not(windows))]
        cmd.args(["--no-same-owner", "--no-same-permissions"]);
        cmd.arg("-C").arg(dst).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let out = cmd.output().map_err(|e| anyhow::anyhow!("启动 tar 解压失败：{e}"))?;
        if !out.status.success() {
            let err = crate::token::decode_console(&out.stderr);
            anyhow::bail!("解压 tar.gz 失败（退出码 {:?}）：{}", out.status.code(), err.trim());
        }
        verify_no_symlinks_recursive(dst)?;
        return Ok(());
    }
    extract_zip(archive_path, dst)?;
    verify_no_symlinks_recursive(dst)
}

#[cfg(windows)]
fn extract_zip(zip_path: &Path, dst: &Path) -> anyhow::Result<()> {
    let z = ps_quote(zip_path);
    let d = ps_quote(dst);
    let script = format!(
        "Add-Type -AssemblyName System.IO.Compression.FileSystem\n[System.IO.Compression.ZipFile]::ExtractToDirectory('{z}', '{d}')\n"
    );
    let (code, lines) = run_powershell_encoded(dst, &script)?;
    if code != 0 {
        anyhow::bail!("解压 zip 失败（退出码 {code}）：{}", lines.join(" | "));
    }
    Ok(())
}

#[cfg(not(windows))]
fn extract_zip(zip_path: &Path, dst: &Path) -> anyhow::Result<()> {
    let out = Command::new("unzip")
        .arg("-q")
        .arg(zip_path)
        .arg("-d")
        .arg(dst)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| anyhow::anyhow!("启动 unzip 解压失败：{e}（Linux 推荐使用 .tar.gz 压缩包）"))?;
    if !out.status.success() {
        anyhow::bail!("解压 zip 失败（退出码 {:?}）：{}", out.status.code(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn wait_file_writable(path: &Path, timeout: Duration) {
    if !path.is_file() {
        return;
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if fs::OpenOptions::new().write(true).open(path).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ps_quote(p: &Path) -> String {
    p.display().to_string().replace('\'', "''")
}

#[cfg(not(windows))]
pub(crate) fn query_backend_busy(root: &Path) -> anyhow::Result<crate::stack_cli::BusyCheck> {
    let script = root.join("stack.sh");
    let cfg = root.join("stack.toml");
    if !script.is_file() || !cfg.is_file() {
        anyhow::bail!("缺少 stack.sh 或 stack.toml");
    }
    let snippet = r#"
set -e
source "$1" __lib
load_config "$2"
if ! { state_has backend && record_is_ours backend; } && ! adopt_service backend false; then
    echo "BACKEND_BUSY=not_running"
    exit 0
fi
backend_busy
if [[ "$BUSY_KNOWN" != true ]]; then
    echo "BACKEND_BUSY=unknown"
    exit 0
fi
if http_get "$BACKEND_URL/api/v1/health" 5 && is_json "$HTTP_BODY"; then
    if [[ "$(printf '%s' "$HTTP_BODY" | "$JQ" -r '.storage_version | if type == "object" and .stored == null then "1" else "0" end' 2>/dev/null)" == "1" ]]; then
        echo "BACKEND_BUSY_NORECORD=1"
    fi
fi
if [[ -n "$BUSY_REASONS" ]]; then
    while IFS= read -r r; do [[ -n "$r" ]] && echo "BACKEND_BUSY_REASON=$r"; done <<<"$BUSY_REASONS"
    echo "BACKEND_BUSY=busy"
else
    echo "BACKEND_BUSY=idle"
fi
"#;
    let out = Command::new("bash")
        .args(["-c", snippet, "stack-busy-probe"])
        .arg(&script)
        .arg(&cfg)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()?;
    let code = out.status.code().unwrap_or(1);
    let mut lines = Vec::new();
    push_trimmed_lines(&mut lines, &String::from_utf8_lossy(&out.stdout));
    push_trimmed_lines(&mut lines, &String::from_utf8_lossy(&out.stderr));
    parse_backend_busy_lines(code, &lines)
}

/// 问一次后端忙不忙，和 `stack down` 停后端之前问的是同一句（包里 `stack.ps1` 的 `Get-BackendBusy`）。
///
/// 问法照 `down`：先把在跑的本套后端认领回来，只问本套在跑的后端。只在这一次运行里当它是本套的：不占运行目录锁、
/// 不写状态文件，和别的 stack 命令撞上也不会被拒。起不了 PowerShell、脚本报错、没得到回答都是 `Err`。
#[cfg(windows)]
pub(crate) fn query_backend_busy(root: &Path) -> anyhow::Result<crate::stack_cli::BusyCheck> {
    let script = ps_quote(&root.join("stack.ps1"));
    let cfg = ps_quote(&root.join("stack.toml"));
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{ [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding -ArgumentList $false }} catch {{ }}
try {{
    $cfg = Get-StackConfig '{cfg}'
    $state = Read-StackState $cfg
    [void](Invoke-Adopt $cfg $state $false @('backend') $true)
    if (-not $state.ContainsKey('backend') -or -not (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
        Write-Output 'BACKEND_BUSY=not_running'
        exit 0
    }}
    $busy = Get-BackendBusy $cfg
    if (-not $busy.Known) {{
        Write-Output 'BACKEND_BUSY=unknown'
        exit 0
    }}
    foreach ($reason in $busy.Reasons) {{ Write-Output ('BACKEND_BUSY_REASON=' + $reason) }}
    if ($busy.NoRecord) {{ Write-Output 'BACKEND_BUSY_NORECORD=1' }}
    if ($busy.Busy) {{ Write-Output 'BACKEND_BUSY=busy' }} else {{ Write-Output 'BACKEND_BUSY=idle' }}
    exit 0
}} catch {{
    Write-Output "✗ $($_.Exception.Message)"
    exit 1
}}"#
    );
    let (code, lines) = run_powershell_encoded(root, &body)?;
    parse_backend_busy_lines(code, &lines)
}

fn parse_backend_busy_lines(code: i32, lines: &[String]) -> anyhow::Result<crate::stack_cli::BusyCheck> {
    let mut answer = None;
    let mut out = crate::stack_cli::BusyCheck::default();
    for l in lines {
        if let Some(r) = l.strip_prefix("BACKEND_BUSY_REASON=") {
            out.reasons.push(r.to_string());
        } else if l == "BACKEND_BUSY_NORECORD=1" {
            out.no_record = true;
        } else if let Some(a) = l.strip_prefix("BACKEND_BUSY=") {
            answer = Some(a.to_string());
        }
    }
    let said = || lines.last().cloned().unwrap_or_else(|| format!("退出码 {code}"));
    if code != 0 {
        anyhow::bail!("{}", said());
    }
    match answer.as_deref() {
        Some("busy") => out.known = true,
        Some("idle") | Some("not_running") => out = crate::stack_cli::BusyCheck { known: true, ..Default::default() },
        Some("unknown") => out = crate::stack_cli::BusyCheck::default(),
        _ => anyhow::bail!("没得到回答：{}", said()),
    }
    Ok(out)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn encode_base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_powershell_encoded(cwd: &Path, script: &str) -> anyhow::Result<(i32, Vec<String>)> {
    let script = format!("$ProgressPreference = 'SilentlyContinue'\n{script}");
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = encode_base64(&utf16);
    let ps = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
        .join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let mut c = Command::new(&ps);
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded])
        .current_dir(cwd)
        .env_remove("PSModulePath")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    let out = c.output()?;
    let code = out.status.code().unwrap_or(1);
    let stdout = crate::token::decode_console(&out.stdout);
    let stderr = crate::token::decode_console(&out.stderr);
    let mut lines = Vec::new();
    push_trimmed_lines(&mut lines, &stdout);
    match stderr.find("#< CLIXML") {
        Some(at) => {
            push_trimmed_lines(&mut lines, &stderr[..at]);
            push_trimmed_lines(&mut lines, &clixml_error_text(&stderr[at..]));
        }
        None => push_trimmed_lines(&mut lines, &stderr),
    }
    Ok((code, lines))
}

fn push_trimmed_lines(lines: &mut Vec<String>, text: &str) {
    for l in text.lines() {
        let t = l.trim();
        if !t.is_empty() {
            lines.push(t.to_string());
        }
    }
}

/// 用 `-EncodedCommand` 起的 powershell.exe 在输出被重定向时，把错误、信息（Write-Host）等几路记录
/// 序列化成 CLIXML 写进 stderr（`#< CLIXML` 打头）。信息记录和 stdout 里的行重复，还带着本机的
/// 账号名和机器名，只取错误记录的文字。
fn clixml_error_text(clixml: &str) -> String {
    const OPEN: &str = "<S S=\"Error\">";
    let mut text = String::new();
    let mut rest = clixml;
    while let Some(start) = rest.find(OPEN) {
        let body = &rest[start + OPEN.len()..];
        let Some(end) = body.find("</S>") else { break };
        text.push_str(&decode_clixml_string(&body[..end]));
        rest = &body[end + "</S>".len()..];
    }
    text
}

/// 先还原 XML 实体，再还原 PowerShell 的 `_xHHHH_` 转义（换行写成 `_x000D__x000A_`）。
fn decode_clixml_string(s: &str) -> String {
    let s = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("_x")
            && s.as_bytes().get(i + 6) == Some(&b'_')
            && let Some(hex) = s.get(i + 2..i + 6)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        {
            out.push(ch);
            i += 7;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("svc-upgrade-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn upload_compare_upgrade_and_rollback_single_binary_and_frontend() {
        let root = fresh_dir("cycle");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("www")).unwrap();

        // 构造初始版本（旧版，模拟无 NUL 分隔的紧邻常量串）
        let old_be = b"MZ-dummy-aios-database 0.1.44 (built 2026-11-12 09:13:25 +08:00)model_scope_regen0.1.44+g1111111.100e3d_model_build_id";
        fs::write(root.join("bin/aios-database.exe"), old_be).unwrap();
        fs::write(root.join("www/index.html"), "<div id=\"app\">v1</div>").unwrap();
        fs::write(root.join("www/version.json"), r#"{"version":"0.2.10","commit":"aaaa1111"}"#).unwrap();

        let mgr = SvcUpgradeManager::new(root.clone());
        let list = mgr.list_all();
        assert_eq!(list.len(), 4);
        let be = list.iter().find(|s| s.service == "backend").unwrap();
        assert!(be.installed.exists);
        assert_eq!(be.installed.version, "0.1.44");
        assert_eq!(be.installed.build_id, "0.1.44+g1111111.100");

        // 上传同一个 backend 二进制，应该对比出 up_to_date
        let entry_same = mgr.upload_chunk("backend", "aios-database.exe", 0, Some(old_be.len() as u64), true, true, old_be).unwrap().unwrap();
        assert_eq!(entry_same.diff.as_ref().unwrap().status, "up_to_date");

        // 分两块上传新版本 backend
        let new_be = b"MZ-dummy-aios-database 0.1.45 (built 2026-11-13 12:00:00 +08:00)\00.1.45+g2222222.200\0e3d_model_build_id";
        let mid = new_be.len() / 2;
        assert!(mgr.upload_chunk("backend", "aios-database.exe", 0, Some(new_be.len() as u64), true, false, &new_be[..mid]).unwrap().is_none());
        let entry_new = mgr.upload_chunk("backend", "aios-database.exe", mid as u64, Some(new_be.len() as u64), false, true, &new_be[mid..]).unwrap().unwrap();
        assert_eq!(entry_new.diff.as_ref().unwrap().status, "update_available");
        assert_eq!(entry_new.staged.as_ref().unwrap().version, "0.1.45");

        // 执行升级（无 stack.ps1 时只做备份+原子替换）
        let mut logs = Vec::new();
        let upgraded = mgr.apply_upgrade("backend", false, false, |l| logs.push(l.to_string())).unwrap();
        assert_eq!(upgraded.installed.version, "0.1.45");
        assert!(upgraded.backup.exists);
        assert_eq!(upgraded.backup.artifact.as_ref().unwrap().version, "0.1.44");

        // 回滚回 0.1.44
        let rolled = mgr.rollback("backend", false, |l| logs.push(l.to_string())).unwrap();
        assert_eq!(rolled.installed.version, "0.1.44");

        // 上传前端多文件并升级
        let idx_bytes = b"<div id=\"app\">v2</div>";
        let ver_bytes = br#"{"version":"0.2.11","commit":"bbbb2222"}"#;
        mgr.upload_chunk("frontend", "index.html", 0, Some(idx_bytes.len() as u64), true, false, idx_bytes).unwrap();
        let fe_staged = mgr.upload_chunk("frontend", "version.json", 0, Some(ver_bytes.len() as u64), false, true, ver_bytes).unwrap().unwrap();
        assert_eq!(fe_staged.diff.as_ref().unwrap().status, "update_available");
        let fe_up = mgr.apply_upgrade("frontend", false, false, |l| logs.push(l.to_string())).unwrap();
        assert_eq!(fe_up.installed.version, "0.2.11");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn target_path_strips_bom_and_upload_rejects_sparse_or_oversize() {
        let root = fresh_dir("bom-sparse");
        fs::write(root.join("stack.toml"), "\u{feff}[backend]\nexe = \"custom/my-be.exe\"\n").unwrap();
        let mgr = SvcUpgradeManager::new(root.clone());
        assert_eq!(mgr.target_path_for("backend"), root.join("custom/my-be.exe"));

        assert!(mgr.upload_chunk("backend", "a.exe", 0, None, true, true, b"x").is_err(), "缺少 total 必须拒绝");
        assert!(mgr.upload_chunk("backend", "a.exe", 0, Some(0), true, true, b"").is_err(), "total=0 必须拒绝");
        assert!(mgr.upload_chunk("backend", "a.exe", 0, Some(MAX_STAGE_BYTES + 1), true, false, b"x").is_err(), "超过 MAX_STAGE_BYTES 必须拒绝");
        assert!(mgr.upload_chunk("backend", "a.exe", 10, Some(5), true, false, b"x").is_err(), "offset+len > total 必须拒绝");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compare_path_uses_candidate_when_unstaged_and_blocks_outside_or_drive_root() {
        let root = fresh_dir("cmp-sec");
        let outside = fresh_dir("cmp-outside");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("pkg/bin")).unwrap();
        let old_be = b"MZ-aios-database 0.1.44 (built 2026-11-12 +08:00)";
        let new_be = b"MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)";
        fs::write(root.join("bin/aios-database.exe"), old_be).unwrap();
        fs::write(root.join("pkg/bin/aios-database.exe"), new_be).unwrap();
        fs::write(outside.join("aios-database.exe"), new_be).unwrap();

        let mgr = SvcUpgradeManager::new(root.clone());
        // stage: false 时不能污染 staged，应填入 candidate
        let res = mgr.compare_local_path(Some("backend"), &root.join("pkg").display().to_string(), false).unwrap();
        assert_eq!(res.len(), 1);
        assert!(res[0].staged.is_none(), "stage=false 不得填入 staged");
        assert!(res[0].candidate.as_ref().is_some_and(|c| c.version == "0.1.45"));

        // 越界路径与盘符根目录必须拒绝
        assert!(mgr.compare_local_path(Some("backend"), &outside.display().to_string(), false).is_err());
        #[cfg(windows)]
        assert!(mgr.compare_local_path(Some("backend"), "C:\\", false).is_err());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(windows)]
    #[test]
    fn apply_upgrade_handles_dependents_keeps_stage_on_fail_and_deletes_unbacked_new_target() {
        let root = fresh_dir("deps-fail");
        fs::create_dir_all(root.join("bin")).unwrap();
        // 目标 rs-server.exe 原本不存在（has_backup == false），且有假 stack.ps1 让启动失败
        fs::write(root.join("stack.toml"), "[database]\n[backend]\n[rs_server]\n[frontend]\n").unwrap();
        let fake_ps1 = r#"param([string]$Mode = '')
function Get-StackConfig($p) { return @{ Root = (Split-Path $p -Parent); RunDir = (Join-Path (Split-Path $p -Parent) 'run'); LogsDir = (Join-Path (Split-Path $p -Parent) 'logs'); Guard = @{ ProtectPorts = @() }; Database = @{ DataDir = (Join-Path (Split-Path $p -Parent) 'data') }; Frontend = @{ Kind = 'static' } } }
function New-Dir($d) { [IO.Directory]::CreateDirectory($d) | Out-Null }
function Enter-StackLock($c) {}
function Read-StackState($c) { return @{} }
function Invoke-Adopt($c, $s, $a, $n) { return $null }
function Get-ServiceState($c, $s, $n) { return @{ State = 'ok' } }
function Initialize-RsServerFiles($c) {}
function Start-StackService($c, $s, $n, $a, $b) { throw 'boom start fail' }
function Wait-ServiceReady($c, $s, $n, $a, $b) {}
function Update-PlantUiWebConfig($c) {}
function Say($m, $c) { Write-Output $m }
function Stop-Stack($m, $c) { throw $m }
"#;
        fs::write(root.join("stack.ps1"), fake_ps1).unwrap();

        let mgr = SvcUpgradeManager::new(root.clone());
        let rs_bytes = b"MZ-dummy-rs-server";
        mgr.upload_chunk("rs_server", "rs-server.exe", 0, Some(rs_bytes.len() as u64), true, true, rs_bytes).unwrap();
        let err = mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap_err().to_string();
        assert!(err.contains("原无旧版备份"), "{err}");
        assert!(!root.join("bin/rs-server.exe").exists(), "无备份启动失败后应删除新写入的文件");
        assert!(mgr.load_staged("rs_server").is_some(), "启动失败后不得清理 stage_dir");

        // 再测 database 升级时先停 dependents（frontend, rs_server, backend）再停 database，启动时反序恢复
        let root2 = fresh_dir("deps-order");
        fs::create_dir_all(root2.join("bin")).unwrap();
        let db_old = b"MZ-functionsquery2.1.3surrealdb";
        let db_new = b"MZ-functionsquery2.1.4+20250317.45013fc9surrealdb";
        fs::write(root2.join("bin/surreal.exe"), db_old).unwrap();
        fs::write(root2.join("stack.toml"), "[database]\n[backend]\n[rs_server]\n[frontend]\n").unwrap();
        let fake_ps1_ok = r#"param([string]$Mode = '')
$script:RootDir = Split-Path $MyInvocation.MyCommand.Path -Parent
function Get-StackConfig($p) { return @{ Root = $script:RootDir; RunDir = (Join-Path $script:RootDir 'run'); LogsDir = (Join-Path $script:RootDir 'logs'); Guard = @{ ProtectPorts = @() }; Database = @{ DataDir = (Join-Path $script:RootDir 'data') }; Frontend = @{ Kind = 'static' } } }
function New-Dir($d) { [IO.Directory]::CreateDirectory($d) | Out-Null }
function Enter-StackLock($c) {}
function Save-StackState($c, $s) {}
function Read-StackState($c) { return @{ frontend = @{ pid = 0 }; rs_server = @{ pid = 0 }; backend = @{ pid = 0 }; database = @{ pid = 0 } } }
function Invoke-Adopt($c, $s, $a, $n) { return $null }
function Test-RecordedProcess($c, $n, $r) { return @{ Unreadable = $false; Ours = $false } }
function Get-ServiceState($c, $s, $n) { return @{ State = 'ok' } }
function Initialize-BackendFiles($c) {}
function Initialize-RsServerFiles($c) {}
function Initialize-FrontendFiles($c) {}
function Start-StackService($c, $s, $n, $a, $b) { [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), "start:$n`n") }
function Wait-ServiceReady($c, $s, $n, $a, $b) {}
function Update-PlantUiWebConfig($c) {}
function Say($m, $c) { Write-Output $m }
function Stop-Stack($m, $c) { throw $m }
"#;
        // 把 stop 也记入 seq.log：在 Read-StackState 返回存在并走 Ours=false 删除之前先写 stop:<name>
        // （只记要写回状态文件的认领：停之前问后端忙不忙也会认领一次，只读、不算停）
        let fake_ps1_stop = fake_ps1_ok.replace("function Invoke-Adopt($c, $s, $a, $n) { return $null }", "function Invoke-Adopt($c, $s, $a, $n) { if ($a) { [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), \"stop:$($n[0])`n\") }; return $null }");
        fs::write(root2.join("stack.ps1"), fake_ps1_stop).unwrap();
        let mgr2 = SvcUpgradeManager::new(root2.clone());
        mgr2.upload_chunk("database", "surreal.exe", 0, Some(db_new.len() as u64), true, true, db_new).unwrap();
        let res = mgr2.apply_upgrade("database", false, true, |_| {}).unwrap();
        assert_eq!(res.installed.version, "2.1.4+20250317.45013fc9");
        assert!(mgr2.load_staged("database").is_none(), "成功后才清理 stage_dir");
        let seq_log = fs::read_to_string(root2.join("seq.log")).unwrap();
        let seq: Vec<&str> = seq_log.lines().collect();
        assert_eq!(
            seq,
            vec![
                "stop:frontend",
                "stop:rs_server",
                "stop:backend",
                "stop:database",
                "start:database",
                "start:backend",
                "start:rs_server",
                "start:frontend",
            ],
            "应当先按 dependents 停上游，升级后反序恢复：{seq:?}"
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[cfg(windows)]
    #[test]
    fn busy_query_gets_the_answer_down_would_get() {
        use crate::stack_cli::BusyCheck;
        let root = fresh_dir("busy-query");
        fs::write(root.join("stack.toml"), "[backend]\n").unwrap();
        // 假 stack.ps1 库：busy.txt 在 = 后端在忙（一行一个原因，UTF-8），noanswer.txt 在 = 接口没应答，
        // norecord.txt 在 = 库里的版本记录还没写上，notours.txt 在 = 记着的后端不是本套的。
        // 问一句不该占运行目录锁、不该写状态文件：那两样一碰就报错。
        let fake_ps1 = r#"param([string]$Mode = '')
$script:RootDir = Split-Path $MyInvocation.MyCommand.Path -Parent
function Get-StackConfig($p) { return @{ Root = $script:RootDir } }
function Enter-StackLock($c) { throw 'asked while holding the run-dir lock' }
function Read-StackState($c) { return @{ backend = @{ pid = 1 } } }
function Invoke-Adopt($c, $s, $persist, $names, $quiet) { if ($persist) { throw 'asked to persist the state file' } }
function Test-RecordedProcess($c, $n, $r) { return @{ Ours = -not (Test-Path (Join-Path $script:RootDir 'notours.txt')) } }
function Get-BackendBusy($c) {
    $noRecord = Test-Path (Join-Path $script:RootDir 'norecord.txt')
    if (Test-Path (Join-Path $script:RootDir 'noanswer.txt')) { return @{ Known = $false; Busy = $false; Reasons = @(); NoRecord = $false } }
    $busy = Join-Path $script:RootDir 'busy.txt'
    if (Test-Path $busy) { return @{ Known = $true; Busy = $true; Reasons = @(Get-Content -Encoding UTF8 $busy); NoRecord = $noRecord } }
    return @{ Known = $true; Busy = $false; Reasons = @(); NoRecord = $noRecord }
}
"#;
        fs::write(root.join("stack.ps1"), fake_ps1).unwrap();
        let ask = || query_backend_busy(&root).unwrap();

        assert_eq!(ask(), BusyCheck { known: true, ..Default::default() }, "不忙");
        let queued = "队列里排着、还没跑：库 7352（model_only，design）";
        fs::write(root.join("busy.txt"), format!("{queued}\n")).unwrap();
        let b = ask();
        assert_eq!(b.reasons, vec![queued.to_string()], "中文原话要原样回来：判「只剩排着的」靠它的开头");
        assert!(b.known && b.only_queued() && !b.no_record, "{b:?}");
        fs::write(root.join("norecord.txt"), "").unwrap();
        assert!(ask().no_record);
        fs::write(root.join("notours.txt"), "").unwrap();
        assert_eq!(ask(), BusyCheck { known: true, ..Default::default() }, "本套的后端没在跑：down 不问它，这里也当不忙");
        fs::remove_file(root.join("notours.txt")).unwrap();
        fs::write(root.join("noanswer.txt"), "").unwrap();
        assert_eq!(ask(), BusyCheck::default(), "没应答：判断不了");
        // 脚本自己出错是 Err，调用方照老办法走
        fs::write(root.join("stack.ps1"), "throw 'broken lib'\r\n").unwrap();
        assert!(query_backend_busy(&root).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn busy_backend_refuses_before_any_service_is_stopped() {
        let root = fresh_dir("busy-gate");
        fs::create_dir_all(root.join("bin")).unwrap();
        let old_be = b"MZ-aios-database 0.1.44 (built 2026-11-12 +08:00)";
        let new_be = b"MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)";
        let db_new = b"MZ-functionsquery2.1.4+20250317.45013fc9surrealdb";
        let rs_new = b"MZ-dummy-rs-server";
        fs::write(root.join("bin/aios-database.exe"), old_be).unwrap();
        fs::write(root.join("bin/surreal.exe"), b"MZ-functionsquery2.1.3surrealdb").unwrap();
        fs::write(root.join("stack.toml"), "[database]\n[backend]\n[rs_server]\n[frontend]\n").unwrap();
        // 四个服务都在跑、都是本套的。busy.txt 在 = 后端在忙（一行一个原因），noanswer.txt 在 = 后端接口没应答，
        // stopfail.txt 里写的服务停不下来。seq.log 记真正的停和起。
        let fake_ps1 = r#"param([string]$Mode = '')
$script:RootDir = Split-Path $MyInvocation.MyCommand.Path -Parent
function Get-StackConfig($p) { return @{ Root = $script:RootDir; RunDir = (Join-Path $script:RootDir 'run'); LogsDir = (Join-Path $script:RootDir 'logs'); Guard = @{ ProtectPorts = @() }; Database = @{ DataDir = (Join-Path $script:RootDir 'data') }; Frontend = @{ Kind = 'static' } } }
function New-Dir($d) { [IO.Directory]::CreateDirectory($d) | Out-Null }
function Enter-StackLock($c) {}
function Save-StackState($c, $s) {}
function Read-StackState($c) { return @{ frontend = @{ pid = 0 }; rs_server = @{ pid = 0 }; backend = @{ pid = 0 }; database = @{ pid = 0 } } }
function Invoke-Adopt($c, $s, $a, $n) { return $null }
function Test-RecordedProcess($c, $n, $r) { return @{ Unreadable = $false; Ours = $true; Proc = $null } }
function Get-ChildProcs($p, $t) { return @() }
function Request-GracefulStop($c, $n, $r, $p) {
    $fail = Join-Path $script:RootDir 'stopfail.txt'
    if ((Test-Path $fail) -and ((Get-Content $fail) -contains $n)) { throw "cannot stop $n" }
    [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), "stop:$n`n")
    return @{ Exited = $true }
}
function Get-BackendBusy($c) {
    if (Test-Path (Join-Path $script:RootDir 'noanswer.txt')) { return @{ Known = $false; Busy = $false; Reasons = @() } }
    $busy = Join-Path $script:RootDir 'busy.txt'
    if (Test-Path $busy) { return @{ Known = $true; Busy = $true; Reasons = @(Get-Content $busy) } }
    return @{ Known = $true; Busy = $false; Reasons = @() }
}
function Get-ServiceState($c, $s, $n) { return @{ State = 'ok' } }
function Initialize-BackendFiles($c) {}
function Initialize-RsServerFiles($c) {}
function Initialize-FrontendFiles($c) {}
function Start-StackService($c, $s, $n, $a, $b) { [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), "start:$n`n") }
function Wait-ServiceReady($c, $s, $n, $a, $b) {}
function Update-PlantUiWebConfig($c) {}
function Say($m, $c) { Write-Output $m }
function Stop-Stack($m, $c) { $ex = New-Object System.Exception -ArgumentList $m; $ex.Data['StackExitCode'] = $c; throw $ex }
"#;
        fs::write(root.join("stack.ps1"), fake_ps1).unwrap();
        let mgr = SvcUpgradeManager::new(root.clone());
        let seq = || fs::read_to_string(root.join("seq.log")).unwrap_or_default();
        let busy_err = |e: anyhow::Error| e.downcast::<BackendBusy>().unwrap_or_else(|e| panic!("应当是后端在忙：{e}"));
        let all_down_up = "stop:frontend\nstop:rs_server\nstop:backend\nstart:backend\nstart:rs_server\nstart:frontend\n";

        // 后端在忙：升后端、升数据库（上游里有后端）都一个服务不停就拒
        fs::write(root.join("busy.txt"), "queue running: dbnum 5101\nqueue waiting: dbnum 7997\n").unwrap();
        mgr.upload_chunk("backend", "aios-database.exe", 0, Some(new_be.len() as u64), true, true, new_be).unwrap();
        let mut logs = Vec::new();
        let b = busy_err(mgr.apply_upgrade("backend", false, true, |l| logs.push(l.to_string())).unwrap_err());
        assert_eq!(b.reasons, vec!["queue running: dbnum 5101", "queue waiting: dbnum 7997"]);
        assert!(b.message.contains("一个服务都没停：queue running: dbnum 5101；queue waiting: dbnum 7997"), "{}", b.message);
        assert!(logs.iter().any(|l| l.contains("✗ 后端正在忙")), "{logs:?}");
        assert_eq!(seq(), "", "后端在忙：前端、rs-server 不该先白停");
        assert_eq!(fs::read(root.join("bin/aios-database.exe")).unwrap(), old_be);
        assert!(mgr.load_staged("backend").is_some(), "没升，暂存留着");
        mgr.upload_chunk("database", "surreal.exe", 0, Some(db_new.len() as u64), true, true, db_new).unwrap();
        busy_err(mgr.apply_upgrade("database", false, true, |_| {}).unwrap_err());
        assert_eq!(seq(), "");

        // 不停后端的升级不用问
        mgr.upload_chunk("rs_server", "rs-server.exe", 0, Some(rs_new.len() as u64), true, true, rs_new).unwrap();
        mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap();
        assert_eq!(seq(), "stop:rs_server\nstart:rs_server\n");
        fs::remove_file(root.join("seq.log")).unwrap();

        // 勾了强制：不问，照常按上游先停、反序起
        let up = mgr.apply_upgrade("backend", true, false, |_| {}).unwrap();
        assert_eq!(up.installed.version, "0.1.45");
        assert_eq!(seq(), all_down_up);
        fs::remove_file(root.join("seq.log")).unwrap();

        // 回滚同样先问；拒了的话备份不算用掉
        let b = busy_err(mgr.rollback("backend", false, |_| {}).unwrap_err());
        assert_eq!(b.reasons.len(), 2);
        assert_eq!(seq(), "");
        assert!(mgr.load_backup("backend").exists);

        // 问不到忙不忙也不停
        fs::remove_file(root.join("busy.txt")).unwrap();
        fs::write(root.join("noanswer.txt"), "").unwrap();
        let b = busy_err(mgr.rollback("backend", false, |_| {}).unwrap_err());
        assert!(b.reasons.is_empty() && b.message.contains("没应答"), "{}", b.message);
        assert_eq!(seq(), "");
        fs::remove_file(root.join("noanswer.txt")).unwrap();

        // 不忙但后端停不下来：回滚把已经停了的上游起回来
        fs::write(root.join("stopfail.txt"), "backend\n").unwrap();
        let e = mgr.rollback("backend", false, |_| {}).unwrap_err().to_string();
        assert!(e.contains("停止服务失败") && e.contains("cannot stop backend"), "{e}");
        assert_eq!(seq(), "stop:frontend\nstop:rs_server\nstart:rs_server\nstart:frontend\n");
        assert!(mgr.load_backup("backend").exists);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_uses_the_backup_once() {
        let root = fresh_dir("rb-once");
        fs::create_dir_all(root.join("bin")).unwrap();
        let old_be = b"MZ-aios-database 0.1.44 (built 2026-11-12 +08:00)";
        let new_be = b"MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)";
        fs::write(root.join("bin/aios-database.exe"), old_be).unwrap();
        let mgr = SvcUpgradeManager::new(root.clone());

        let never = mgr.rollback("backend", false, |_| {}).unwrap_err();
        assert!(never.downcast_ref::<NothingToRollback>().is_some(), "没升过：{never}");

        mgr.upload_chunk("backend", "aios-database.exe", 0, Some(new_be.len() as u64), true, true, new_be).unwrap();
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        assert!(mgr.load_backup("backend").exists);

        let rolled = mgr.rollback("backend", false, |_| {}).unwrap();
        assert_eq!(rolled.installed.version, "0.1.44");
        assert!(!rolled.backup.exists, "换回以后这份备份就用掉了");

        // 中间有人把目标改了：第二次换回不能再拿同一份备份盖上去。
        fs::write(root.join("bin/aios-database.exe"), b"MZ-touched-by-hand").unwrap();
        let again = mgr.rollback("backend", false, |_| {}).unwrap_err();
        assert!(again.downcast_ref::<NothingToRollback>().is_some(), "第二次换回要拒：{again}");
        assert_eq!(fs::read(root.join("bin/aios-database.exe")).unwrap(), b"MZ-touched-by-hand", "目标没被再盖一遍");
        let _ = fs::remove_dir_all(&root);
    }

    /// 备份区里现在有哪些条目（名字，排好序）。升级不管成没成，收拾完都应当只剩各服务自己的那个目录。
    fn backup_area_names(mgr: &SvcUpgradeManager) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(mgr.backup_root()).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        names.sort();
        names
    }

    /// 四个服务都在跑、都是本套的假 stack.ps1：真正的停和起记进 seq.log；
    /// 装着的 rs-server.exe 里带 BAD 字样时 rs-server 起不来（当作推了个坏包）。
    #[cfg(windows)]
    fn write_fake_running_stack(root: &Path) {
        fs::write(root.join("stack.toml"), "[database]\n[backend]\n[rs_server]\n[frontend]\n").unwrap();
        let fake_ps1 = r#"param([string]$Mode = '')
$script:RootDir = Split-Path $MyInvocation.MyCommand.Path -Parent
function Get-StackConfig($p) { return @{ Root = $script:RootDir; RunDir = (Join-Path $script:RootDir 'run'); LogsDir = (Join-Path $script:RootDir 'logs'); Guard = @{ ProtectPorts = @() }; Database = @{ DataDir = (Join-Path $script:RootDir 'data') }; Frontend = @{ Kind = 'static' } } }
function New-Dir($d) { [IO.Directory]::CreateDirectory($d) | Out-Null }
function Enter-StackLock($c) {}
function Save-StackState($c, $s) {}
function Read-StackState($c) { return @{ frontend = @{ pid = 0 }; rs_server = @{ pid = 0 }; backend = @{ pid = 0 }; database = @{ pid = 0 } } }
function Invoke-Adopt($c, $s, $a, $n) { return $null }
function Test-RecordedProcess($c, $n, $r) { return @{ Unreadable = $false; Ours = $true; Proc = $null } }
function Get-ChildProcs($p, $t) { return @() }
function Request-GracefulStop($c, $n, $r, $p) { [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), "stop:$n`n"); return @{ Exited = $true } }
function Get-BackendBusy($c) { return @{ Known = $true; Busy = $false; Reasons = @() } }
function Get-ServiceState($c, $s, $n) { return @{ State = 'ok' } }
function Initialize-BackendFiles($c) {}
function Initialize-RsServerFiles($c) {}
function Initialize-FrontendFiles($c) {}
function Start-StackService($c, $s, $n, $a, $b) {
    $exe = Join-Path $script:RootDir 'bin\rs-server.exe'
    if ($n -eq 'rs_server' -and (Test-Path $exe) -and [IO.File]::ReadAllText($exe).Contains('BAD')) { throw 'boom start fail' }
    [IO.File]::AppendAllText((Join-Path $script:RootDir 'seq.log'), "start:$n`n")
}
function Wait-ServiceReady($c, $s, $n, $a, $b) {}
function Update-PlantUiWebConfig($c) {}
function Say($m, $c) { Write-Output $m }
function Stop-Stack($m, $c) { $ex = New-Object System.Exception -ArgumentList $m; $ex.Data['StackExitCode'] = $c; throw $ex }
"#;
        fs::write(root.join("stack.ps1"), fake_ps1).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn failed_old_service_restart_reports_files_only() {
        let root = fresh_dir("rb-files-not-running");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/rs-server.exe"), b"MZ-rs-server BAD old").unwrap();
        write_fake_running_stack(&root);
        let mgr = SvcUpgradeManager::new(root.clone());
        let bad = b"MZ-rs-server BAD new";
        mgr.upload_chunk("rs_server", "rs-server.exe", 0, Some(bad.len() as u64), true, true, bad).unwrap();
        let message = mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap_err().to_string();
        assert!(message.contains("旧版本文件已还原") && message.contains("未恢复"), "{message}");
        assert!(!message.contains("已自动回滚到上一版本"));
        assert_eq!(fs::read(root.join("bin/rs-server.exe")).unwrap(), b"MZ-rs-server BAD old");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_write_leaves_the_backup_as_it_was() {
        // 没有 stack.ps1：只做备份和换文件。在 <目标>.new 的位置放一个目录，新文件就写不进去（换回同样写不进去，目标原封不动）。
        let root = fresh_dir("keep-backup-write");
        fs::create_dir_all(root.join("bin")).unwrap();
        let exe = root.join("bin/aios-database.exe");
        let ver = |n: u32| format!("MZ-aios-database 0.1.{n} (built 2026-11-12 +08:00)").into_bytes();
        fs::write(&exe, ver(44)).unwrap();
        let mgr = SvcUpgradeManager::new(root.clone());
        let stage = |n: u32| {
            let bytes = ver(n);
            mgr.upload_chunk("backend", "aios-database.exe", 0, Some(bytes.len() as u64), true, true, &bytes).unwrap();
        };
        let backup_dir = mgr.backup_root().join("backend");
        let backup_file = backup_dir.join("aios-database.exe");
        let prev_dir = mgr.backup_root().join("backend.prev");
        let block = root.join("bin/aios-database.exe.new");

        // 连着成功两次：备份区始终只有一份，是刚换下来的那一版。
        stage(45);
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        stage(46);
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        assert_eq!(fs::read(&backup_file).unwrap(), ver(45));
        assert_eq!(backup_area_names(&mgr), ["backend"], "成功以后不留更早的那份");

        // 新文件写不进去：装着的还是 0.1.46，能回滚到的还是 0.1.45，不是和装着的一样的 0.1.46。
        stage(47);
        fs::create_dir_all(&block).unwrap();
        let mut logs = Vec::new();
        mgr.apply_upgrade("backend", false, false, |l| logs.push(l.to_string())).unwrap_err();
        assert_eq!(fs::read(&exe).unwrap(), ver(46));
        assert_eq!(fs::read(&backup_file).unwrap(), ver(45), "失败的升级不能把原有的备份盖成当前这一版：{logs:?}");
        assert_eq!(mgr.load_backup("backend").artifact.unwrap().version, "0.1.45");
        assert_eq!(backup_area_names(&mgr), ["backend"], "挪在一边的和这次做的都收拾掉了");
        assert!(mgr.load_staged("backend").is_some(), "没升成，暂存留着");

        // 留下来的那份照常能用：换回 0.1.45，用掉。
        fs::remove_dir(&block).unwrap();
        let rolled = mgr.rollback("backend", false, |_| {}).unwrap();
        assert_eq!(rolled.installed.version, "0.1.45");
        assert!(!rolled.backup.exists);

        // 备份用掉以后再失败一次：仍然没有可回滚的版本，不会多出一份和装着的一样的「备份」。
        fs::create_dir_all(&block).unwrap();
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap_err();
        assert_eq!(fs::read(&exe).unwrap(), ver(45));
        assert!(!mgr.load_backup("backend").exists);
        assert_eq!(backup_area_names(&mgr), ["backend"]);

        // 以前某次升级中途断掉、留下了挪在一边的那份：下次升级不拿它当备份，清掉。
        fs::remove_dir(&block).unwrap();
        fs::create_dir_all(&prev_dir).unwrap();
        fs::write(prev_dir.join("leftover.bin"), b"stale").unwrap();
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), ver(47));
        assert_eq!(fs::read(&backup_file).unwrap(), ver(45));
        assert_eq!(backup_area_names(&mgr), ["backend"]);

        // 断在「旧备份挪开了、新备份还没落位」：备份目录不在，挪开的那份就是当时的备份，要认回来。
        fs::rename(&backup_dir, &prev_dir).unwrap();
        stage(48);
        fs::create_dir_all(&block).unwrap();
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap_err();
        assert_eq!(fs::read(&exe).unwrap(), ver(47));
        assert_eq!(mgr.load_backup("backend").artifact.unwrap().version, "0.1.45");
        assert_eq!(backup_area_names(&mgr), ["backend"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn failed_start_leaves_the_backup_as_it_was() {
        let root = fresh_dir("keep-backup-start");
        fs::create_dir_all(root.join("bin")).unwrap();
        let exe = root.join("bin/rs-server.exe");
        fs::write(&exe, b"MZ-rs-server one").unwrap();
        write_fake_running_stack(&root);
        let mgr = SvcUpgradeManager::new(root.clone());
        let stage = |bytes: &[u8]| {
            mgr.upload_chunk("rs_server", "rs-server.exe", 0, Some(bytes.len() as u64), true, true, bytes).unwrap();
        };
        let backup_file = mgr.backup_root().join("rs_server").join("rs-server.exe");

        // 原来没有备份，推了一个起不来的包：自动换回，之后仍然没有可回滚的版本（这次做的那份和装着的是同一版，不留）。
        stage(b"MZ-rs-server BAD one");
        let err = mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap_err().to_string();
        assert!(err.contains("已自动回滚到上一版本"), "{err}");
        assert_eq!(fs::read(&exe).unwrap(), b"MZ-rs-server one");
        assert!(!mgr.load_backup("rs_server").exists, "原来没有备份，失败以后也不该多出一份");
        assert!(backup_area_names(&mgr).is_empty(), "{:?}", backup_area_names(&mgr));
        assert_eq!(fs::read_to_string(root.join("seq.log")).unwrap(), "stop:rs_server\nstop:rs_server\nstart:rs_server\n", "换回以后旧版本起回来了");

        // 正常升一次：备份是换下来的那一版。
        stage(b"MZ-rs-server two");
        mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap();
        assert_eq!(fs::read(&backup_file).unwrap(), b"MZ-rs-server one");

        // 再推一个起不来的包：装着的换回 two，能回滚到的还是 one，不是和装着的一样的 two。
        stage(b"MZ-rs-server BAD two");
        let mut logs = Vec::new();
        let err = mgr.apply_upgrade("rs_server", false, true, |l| logs.push(l.to_string())).unwrap_err().to_string();
        assert!(err.contains("已自动回滚到上一版本"), "{err}");
        assert_eq!(fs::read(&exe).unwrap(), b"MZ-rs-server two");
        assert_eq!(fs::read(&backup_file).unwrap(), b"MZ-rs-server one", "失败的升级不能把原有的备份盖成当前这一版：{logs:?}");
        assert!(mgr.load_backup("rs_server").exists);
        assert_eq!(backup_area_names(&mgr), ["rs_server"], "挪在一边的和这次做的都收拾掉了");
        assert!(mgr.load_staged("rs_server").is_some(), "没升成，暂存留着");
        assert!(logs.iter().any(|l| l.contains("原有的那份备份没有被这次没成的升级盖掉")), "{logs:?}");

        // 回滚一次把备份用掉，再推一个起不来的包：装着的换回 one；备份区还是用掉了的那一份，仍然不能回滚，日志也不说成有备份。
        mgr.rollback("rs_server", true, |_| {}).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"MZ-rs-server one");
        assert!(!mgr.load_backup("rs_server").exists, "回滚把备份用掉了");
        stage(b"MZ-rs-server BAD three");
        let mut logs = Vec::new();
        let err = mgr.apply_upgrade("rs_server", false, true, |l| logs.push(l.to_string())).unwrap_err().to_string();
        assert!(err.contains("已自动回滚到上一版本"), "{err}");
        assert_eq!(fs::read(&exe).unwrap(), b"MZ-rs-server one");
        assert!(!mgr.load_backup("rs_server").exists, "用掉的备份不能因为一次没成的升级又变成能回滚：{logs:?}");
        assert_eq!(backup_area_names(&mgr), ["rs_server"], "备份区还是只有用掉了的那一份");
        assert!(logs.iter().any(|l| l.contains("已经回滚用过")), "{logs:?}");
        assert!(!logs.iter().any(|l| l.contains("没有被这次没成的升级盖掉")), "{logs:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn failed_backup_step_starts_what_it_stopped() {
        let root = fresh_dir("backup-step-fail");
        fs::create_dir_all(root.join("bin")).unwrap();
        let exe = root.join("bin/rs-server.exe");
        fs::write(&exe, b"MZ-rs-server one").unwrap();
        write_fake_running_stack(&root);
        let mgr = SvcUpgradeManager::new(root.clone());
        let new_rs = b"MZ-rs-server two";
        mgr.upload_chunk("rs_server", "rs-server.exe", 0, Some(new_rs.len() as u64), true, true, new_rs).unwrap();
        // 备份区的位置被一个文件占了：备份做不成。
        fs::create_dir_all(root.join("run/gui")).unwrap();
        fs::write(mgr.backup_root(), b"not a directory").unwrap();

        let err = mgr.apply_upgrade("rs_server", false, true, |_| {}).unwrap_err().to_string();
        assert!(err.contains("备份当前版本失败") && err.contains("目标文件没有动"), "{err}");
        assert_eq!(fs::read(&exe).unwrap(), b"MZ-rs-server one");
        assert_eq!(fs::read_to_string(root.join("seq.log")).unwrap(), "stop:rs_server\nstart:rs_server\n", "备份没做成，刚停掉的服务要起回来");
        assert!(mgr.load_staged("rs_server").is_some(), "没升，暂存留着");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn frontend_candidate_without_mount_point_is_refused_before_anything_stops() {
        let root = fresh_dir("fe-precheck");
        fs::create_dir_all(root.join("www")).unwrap();
        fs::write(root.join("www/index.html"), "<div id=\"app\">v1</div>").unwrap();
        fs::write(root.join("www/version.json"), r#"{"version":"0.2.10","commit":"aaaa1111"}"#).unwrap();
        write_fake_running_stack(&root);
        let mgr = SvcUpgradeManager::new(root.clone());
        let stage = |index: &[u8], version: &str| {
            let ver = format!(r#"{{"version":"{version}","commit":"bbbb2222"}}"#).into_bytes();
            mgr.upload_chunk("frontend", "index.html", 0, Some(index.len() as u64), true, false, index).unwrap();
            mgr.upload_chunk("frontend", "version.json", 0, Some(ver.len() as u64), false, true, &ver).unwrap();
        };

        // 首页里没有 id="app"：换上去以后健康检查必然不过。现在就拒：前端没停，文件、备份区都没动，暂存留着。
        stage(b"<html><body>under maintenance</body></html>", "0.2.11");
        let mut logs = Vec::new();
        let err = mgr.apply_upgrade("frontend", false, true, |l| logs.push(l.to_string())).unwrap_err().to_string();
        assert!(err.contains("id=\"app\"") && err.contains("服务没有停"), "{err}");
        assert!(!root.join("seq.log").exists(), "一个服务都不该停：{:?}", fs::read_to_string(root.join("seq.log")));
        assert!(logs.is_empty(), "还没动手就拒了：{logs:?}");
        assert_eq!(fs::read_to_string(root.join("www/index.html")).unwrap(), "<div id=\"app\">v1</div>");
        assert!(!mgr.load_backup("frontend").exists);
        assert!(backup_area_names(&mgr).is_empty(), "{:?}", backup_area_names(&mgr));
        assert!(mgr.load_staged("frontend").is_some(), "没升，暂存留着");

        // 大小写不同也算有（健康检查不分大小写）：照常停、换、起。
        stage(b"<DIV ID=\"APP\">v2</DIV>", "0.2.12");
        let up = mgr.apply_upgrade("frontend", false, true, |_| {}).unwrap();
        assert_eq!(up.installed.version, "0.2.12");
        assert_eq!(fs::read_to_string(root.join("www/index.html")).unwrap(), "<DIV ID=\"APP\">v2</DIV>");
        assert_eq!(fs::read_to_string(root.join("seq.log")).unwrap(), "stop:frontend\nstart:frontend\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn upgrade_refuses_a_target_outside_the_install_root() {
        let root = fresh_dir("tgt-root");
        let outside = fresh_dir("tgt-outside");
        fs::create_dir_all(root.join("bin")).unwrap();
        let victim = outside.join("victim.exe");
        fs::write(&victim, b"do-not-touch").unwrap();
        let new_be = b"MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)";
        let mgr = SvcUpgradeManager::new(root.clone());

        // 绝对路径指到根外
        let abs = victim.display().to_string().replace('\\', "\\\\");
        fs::write(root.join("stack.toml"), format!("[backend]\nexe = \"{abs}\"\n")).unwrap();
        mgr.upload_chunk("backend", "aios-database.exe", 0, Some(new_be.len() as u64), true, true, new_be).unwrap();
        let e = mgr.apply_upgrade("backend", false, false, |_| {}).unwrap_err().to_string();
        assert!(e.contains("不在安装根"), "{e}");
        assert_eq!(fs::read(&victim).unwrap(), b"do-not-touch");
        assert!(mgr.checked_target("backend").is_err());

        // 相对路径带 ..
        let name = outside.file_name().unwrap().to_string_lossy().into_owned();
        fs::write(root.join("stack.toml"), format!("[backend]\nexe = \"../{name}/victim.exe\"\n")).unwrap();
        let e = mgr.apply_upgrade("backend", false, false, |_| {}).unwrap_err().to_string();
        assert!(e.contains("不在安装根"), "{e}");
        assert_eq!(fs::read(&victim).unwrap(), b"do-not-touch");

        // 目标就是安装根本身（frontend root = "."）也不行
        fs::write(root.join("stack.toml"), "[frontend]\nroot = \".\"\n").unwrap();
        assert!(mgr.checked_target("frontend").is_err());

        // 根里面的正常路径照常（文件还不存在也行）
        fs::write(root.join("stack.toml"), "[backend]\nexe = \"custom/sub/my-be.exe\"\n").unwrap();
        assert_eq!(mgr.checked_target("backend").unwrap(), root.join("custom/sub/my-be.exe"));
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        assert_eq!(fs::read(root.join("custom/sub/my-be.exe")).unwrap(), new_be);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let st = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(st.success(), "建联接点失败：{} -> {}", link.display(), target.display());
    }

    #[cfg(windows)]
    #[test]
    fn compare_and_stage_do_not_follow_junctions_out_of_the_allowed_roots() {
        let root = fresh_dir("junc-root");
        let outside = fresh_dir("junc-outside");
        fs::create_dir_all(outside.join("bin")).unwrap();
        fs::write(outside.join("bin/aios-database.exe"), b"MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)").unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let mgr = SvcUpgradeManager::new(root.clone());

        // 包目录里的 bin 是个联接点，指到根外：候选文件实际在根外，对比和暂存都要拒。
        fs::create_dir_all(root.join("pkg")).unwrap();
        junction(&root.join("pkg").join("bin"), &outside.join("bin"));
        let pkg = root.join("pkg").display().to_string();
        assert!(mgr.compare_local_path(Some("backend"), &pkg, false).is_err(), "对比不能读根外的文件");
        assert!(mgr.compare_local_path(Some("backend"), &pkg, true).is_err());
        assert!(mgr.load_staged("backend").is_none(), "根外的文件不能进暂存区");

        // 前端目录本身在根里，里面夹着一个指到根外的联接点：暂存时不跟着拷。
        fs::create_dir_all(root.join("web/www")).unwrap();
        fs::write(root.join("web/www/index.html"), "<div id=\"app\">v2</div>").unwrap();
        junction(&root.join("web").join("www").join("leak"), &outside);
        let e = mgr.compare_local_path(Some("frontend"), &root.join("web").display().to_string(), true).unwrap_err().to_string();
        assert!(e.contains("联接点"), "{e}");
        assert!(mgr.load_staged("frontend").is_none());
        assert!(!mgr.svc_staging_dir("frontend").join("raw/www/leak/secret.txt").exists(), "根外的文件没被拷进来");

        // 先拆联接点再删目录，免得顺着删到根外。
        let _ = fs::remove_dir(root.join("pkg").join("bin"));
        let _ = fs::remove_dir(root.join("web").join("www").join("leak"));
        let _ = fs::remove_dir_all(&root);
        assert!(outside.join("secret.txt").is_file());
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn interrupted_frontend_swap_is_put_back_on_startup() {
        // 两步改名之间断电：www 没了，旧的在 .www-old-<pid>，新的在 .www-new-<pid>。
        let root = fresh_dir("fe-swap");
        fs::create_dir_all(root.join(".www-old-4321")).unwrap();
        fs::write(root.join(".www-old-4321/index.html"), "old").unwrap();
        fs::create_dir_all(root.join(".www-new-4321")).unwrap();
        fs::write(root.join(".www-new-4321/index.html"), "new").unwrap();
        fs::create_dir_all(root.join(".www-old-notapid")).unwrap();
        let mut lines = Vec::new();
        recover_interrupted_frontend_swap(&root, |l| lines.push(l));
        assert_eq!(fs::read_to_string(root.join("www/index.html")).unwrap(), "old", "旧目录改回来了：{lines:?}");
        assert!(!root.join(".www-old-4321").exists() && !root.join(".www-new-4321").exists(), "临时目录收拾掉了");
        assert!(root.join(".www-old-notapid").is_dir(), "不是我们起的名字不碰");
        assert!(lines.iter().any(|l| l.contains("改回")), "{lines:?}");

        // 正常的现场：什么都不做、什么都不说。
        let mut quiet = Vec::new();
        recover_interrupted_frontend_swap(&root, |l| quiet.push(l));
        assert!(quiet.is_empty(), "{quiet:?}");
        assert_eq!(fs::read_to_string(root.join("www/index.html")).unwrap(), "old");

        // www 不在、只剩没换上去的新目录：不知道完不完整，不动它，只说一声。
        let root2 = fresh_dir("fe-swap-new-only");
        fs::create_dir_all(root2.join(".www-new-77")).unwrap();
        let mut warn = Vec::new();
        recover_interrupted_frontend_swap(&root2, |l| warn.push(l));
        assert!(!root2.join("www").exists() && root2.join(".www-new-77").is_dir());
        assert_eq!(warn.len(), 1, "{warn:?}");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn scans_rs_server_inline_commit_pattern() {
        let mut fake = vec![0u8; 32];
        // False-positive earlier constant "COMP_LOCATION" in the same instruction shape must be ignored.
        fake.extend_from_slice(&[
            0x48, 0xB9, b'L', b'O', b'C', b'A', b'T', b'I', b'O', b'N',
            0x48, 0x89, 0x48, 0x05,
            0x48, 0xB9, b'C', b'O', b'M', b'P', b'_', b'L', b'O', b'C',
            0x48, 0x89, 0x08,
        ]);
        fake.extend_from_slice(&[0u8; 32]);
        // 48 B9 "f7-dirty" 48 89 48 05 48 B9 "c0b2af7-" 48 89 08
        let pattern: &[u8] = &[
            0x48, 0xB9, b'f', b'7', b'-', b'd', b'i', b'r', b't', b'y',
            0x48, 0x89, 0x48, 0x05,
            0x48, 0xB9, b'c', b'0', b'b', b'2', b'a', b'f', b'7', b'-',
            0x48, 0x89, 0x08,
        ];
        fake.extend_from_slice(pattern);
        let mut info = ArtifactVersionInfo::default();
        scan_binary_window("rs_server", &fake, &mut info);
        assert_eq!(info.commit, "c0b2af7-dirty");
        assert_eq!(info.build_id, "rs-server c0b2af7-dirty");
    }

    #[test]
    fn scans_rs_server_version_marker_only_when_terminated() {
        let mut fake = vec![0u8; 16];
        fake.extend_from_slice(b"rs-server-version=0.2.0\0");
        fake.extend_from_slice(&[0u8; 16]);
        let mut info = ArtifactVersionInfo::default();
        scan_binary_window("rs_server", &fake, &mut info);
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.build_id, "");

        let mut cut = ArtifactVersionInfo::default();
        scan_binary_window("rs_server", b"\0\0rs-server-version=0.2", &mut cut);
        assert_eq!(cut.version, "", "窗口在标记中间截断时不认，留给下一个窗口");

        let root = fresh_dir("svc-rs-marker");
        let mgr = SvcUpgradeManager::new(root.clone());
        let mut bin = vec![0u8; 64 * 1024 - 10];
        bin.extend_from_slice(b"rs-server-version=0.2.0-rc.1\0");
        bin.extend_from_slice(&[0u8; 100]);
        let exe = root.join("rs-server.exe");
        fs::write(&exe, &bin).unwrap();
        let info = mgr.probe_path("rs_server", &exe, false);
        assert_eq!(info.version, "0.2.0-rc.1", "标记跨在两个 64 KB 块之间也要认出");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_rs_server_commit_marker_only_when_terminated() {
        let mut fake = vec![0u8; 16];
        fake.extend_from_slice(b"rs-server-version=0.2.1\0rs-server-commit=40555b1c2d3e\0");
        fake.extend_from_slice(&[0u8; 16]);
        let mut info = ArtifactVersionInfo::default();
        scan_binary_window("rs_server", &fake, &mut info);
        assert_eq!(info.version, "0.2.1");
        assert_eq!(info.commit, "40555b1c2d3e");
        assert_eq!(info.build_id, "rs-server 40555b1c2d3e");

        let mut dirty = ArtifactVersionInfo::default();
        scan_binary_window("rs_server", b"\0rs-server-commit=cf373fc-dirty\0", &mut dirty);
        assert_eq!(dirty.commit, "cf373fc-dirty");

        let rejected: [&[u8]; 4] = [
            b"\0rs-server-commit=\0",
            b"\0rs-server-commit=cf373",
            b"\0rs-server-commit=CF373FC\0",
            b"\0rs-server-commit=cf373fc-wip\0",
        ];
        for win in rejected {
            let mut info = ArtifactVersionInfo::default();
            scan_binary_window("rs_server", win, &mut info);
            assert_eq!(info.commit, "", "{}", String::from_utf8_lossy(win));
            assert_eq!(info.build_id, "", "{}", String::from_utf8_lossy(win));
        }

        let root = fresh_dir("svc-rs-commit-marker");
        let mgr = SvcUpgradeManager::new(root.clone());
        let mut bin = vec![0u8; 64 * 1024 - 8];
        bin.extend_from_slice(b"rs-server-commit=40555b1\0");
        bin.extend_from_slice(&[0u8; 100]);
        let exe = root.join("rs-server.exe");
        fs::write(&exe, &bin).unwrap();
        let info = mgr.probe_path("rs_server", &exe, false);
        assert_eq!(info.commit, "40555b1", "标记跨在两个 64 KB 块之间也要认出");
        assert_eq!(info.build_id, "rs-server 40555b1");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_backend_build_id_in_every_shape_the_scripts_wrote() {
        // 前两条的字节照抄 AMS 那两份 0.1.49 后端（e61bc35e、6dda1df9）
        let cases: [(&[u8], &str, &str, &str); 5] = [
            (
                b"dbnum_consistencymodel_scope_regen0.1.49+g8df956e00cee.1795086598.dirtye3d_model_build_id0.1.0@gee984ad3ccf2",
                "0.1.49",
                "0.1.49+g8df956e00cee.1795086598.dirty",
                "8df956e00cee",
            ),
            (
                b"dbnum_consistencymodel_scope_regen0.1.49+release.20261119105018.g8df956e00cee.dirtye3d_model_build_id0.1.0@gee984ad3ccf2",
                "0.1.49",
                "0.1.49+release.20261119105018.g8df956e00cee.dirty",
                "8df956e00cee",
            ),
            (b"model_scope_regen0.1.48+patch.20261118093000e3d_model_build_id", "0.1.48", "0.1.48+patch.20261118093000", ""),
            (b"(built 2026-11-13 12:00:00 +08:00)\x000.1.45+g2222222.200\x00e3d_model_build_id", "0.1.45", "0.1.45+g2222222.200", "2222222"),
            (b"model_scope_regen2.0.1.44+g1111111.100e3d_model_build_id", "0.1.44", "0.1.44+g1111111.100", "1111111"),
        ];
        for (win, version, build_id, commit) in cases {
            let mut info = ArtifactVersionInfo::default();
            scan_binary_window("backend", win, &mut info);
            let what = String::from_utf8_lossy(win);
            assert_eq!(info.version, version, "{what}");
            assert_eq!(info.build_id, build_id, "{what}");
            assert_eq!(info.commit, commit, "{what}");
        }

        let rejected: [&[u8]; 4] = [
            b"model_scope_regen0.1.49e3d_model_build_id",
            b"model_scope_regen1.49+g8df956e00cee.1795086598e3d_model_build_id",
            b"model_scope_regen0.1.49+g8df956e00cee..dirtye3d_model_build_id",
            b"model_scope_regen0.1.49+e3d_model_build_id",
        ];
        for win in rejected {
            let mut info = ArtifactVersionInfo::default();
            scan_binary_window("backend", win, &mut info);
            assert_eq!((info.version.as_str(), info.build_id.as_str()), ("", ""), "{}", String::from_utf8_lossy(win));
        }
    }

    #[test]
    fn clixml_stderr_keeps_only_error_text() {
        let stderr = concat!(
            "#< CLIXML\r\n<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\">",
            "<Obj S=\"information\" RefId=\"0\"><TN RefId=\"0\"><T>System.Management.Automation.InformationRecord</T></TN>",
            "<ToString>stopping rs-server</ToString><Props><S N=\"User\">PC\\someone</S><S N=\"Computer\">PC</S></Props></Obj>",
            "<S S=\"Error\">Stop-Process : &lt;pid 42&gt; not found_x000D__x000A_</S>",
            "<S S=\"Error\">    + CategoryInfo : ObjectNotFound_x000D__x000A_</S></Objs>",
        );
        let text = clixml_error_text(stderr);
        assert_eq!(text, "Stop-Process : <pid 42> not found\r\n    + CategoryInfo : ObjectNotFound\r\n");
        let mut lines = Vec::new();
        push_trimmed_lines(&mut lines, &text);
        assert_eq!(lines, ["Stop-Process : <pid 42> not found", "+ CategoryInfo : ObjectNotFound"]);
        assert_eq!(decode_clixml_string("a_x0009_b_x00zz_c &amp;lt;"), "a\tb_x00zz_c &lt;");
    }

    #[cfg(windows)]
    #[test]
    fn powershell_runner_drops_serialized_stderr_records() {
        let dir = fresh_dir("svc-ps-clixml");
        let (code, lines) = run_powershell_encoded(
            &dir,
            "Write-Host 'host line'; Write-Output 'out line'; Write-Progress -Activity 'busy' -Status 'x'; Write-Error 'boom' -ErrorAction Continue; exit 3",
        )
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(code, 3);
        assert_eq!(lines.iter().filter(|l| *l == "host line").count(), 1, "{lines:?}");
        assert!(lines.iter().any(|l| l == "out line"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("boom")), "{lines:?}");
        assert!(
            !lines.iter().any(|l| l.contains("CLIXML") || l.contains("<Obj") || l.contains("_x000D_")),
            "{lines:?}"
        );
    }

    #[test]
    fn upload_chunk_supports_zero_byte_rejects_gaps_checks_sha_and_syncs_release_json() {
        let root = fresh_dir("svc-upload-checks");
        let mgr = SvcUpgradeManager::new(root.clone());

        // 1. 前端目录含 0 字节文件不报错
        mgr.upload_chunk("frontend", "www/.gitkeep", 0, Some(0), true, false, b"").unwrap();
        let entry_fe = mgr
            .upload_chunk("frontend", "www/index.html", 0, Some(11), false, true, b"<h1>hi</h1>")
            .unwrap()
            .unwrap();
        assert!(entry_fe.staged.is_some());

        // 2. 分块偏移不连续（漏块）直接拦截
        mgr.upload_chunk("backend", "aios-database.exe", 0, Some(10), true, false, b"1234").unwrap();
        let gap_err = mgr
            .upload_chunk("backend", "aios-database.exe", 6, Some(10), false, true, b"7890")
            .unwrap_err()
            .to_string();
        assert!(gap_err.contains("不连续"), "{gap_err}");

        // 3. expected_sha256 不一致拦截，一致放行，且升级后同步更新 release.json
        let bad_sha = mgr.upload_chunk_checked("backend", "aios-database.exe", 0, Some(6), true, true, Some(&"0".repeat(64)), b"newbin");
        assert!(bad_sha.is_err());

        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/aios-database.exe"), b"oldbin").unwrap();
        let old_sha = crate::upgrade_store::file_sha256(&root.join("bin/aios-database.exe")).unwrap();
        fs::write(
            root.join("release.json"),
            serde_json::json!({
                "name": "pkg",
                "version": "v1",
                "channel": "rc",
                "created_at": "2026-11-17T00:00:00Z",
                "components": [{"id": "backend", "title": "后端", "version": "0.1.0", "path": "bin/aios-database.exe", "sha256": old_sha, "bytes": 6}],
                "files": [{"path": "bin/aios-database.exe", "bytes": 6, "sha256": old_sha}]
            })
            .to_string(),
        )
        .unwrap();

        let new_bytes = b"newbin-v2";
        let want_sha = crate::upgrade_apply::sha256_hex(new_bytes);
        mgr.upload_chunk_checked("backend", "aios-database.exe", 0, Some(new_bytes.len() as u64), true, true, Some(&want_sha), new_bytes)
            .unwrap();
        mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();

        let disk = crate::upgrade_store::installed_manifest(&root).unwrap();
        let f_entry = disk.files.iter().find(|f| f.path == "bin/aios-database.exe").unwrap();
        assert_eq!(f_entry.sha256, want_sha, "单服务升级后同步更新 release.json，防后续整包判冲突");
        let rel: serde_json::Value = serde_json::from_slice(&fs::read(root.join("release.json")).unwrap()).unwrap();
        let comp = &rel["components"][0];
        assert_eq!(comp["sha256"], want_sha.as_str());
        assert_eq!(comp["version"], "", "新文件扫不出版本时清掉旧包的版本号，不然按指纹仍报 0.1.0");
        assert!(comp.get("commit").is_none(), "原来没有的键不凭空加空值");
        assert_eq!(mgr.probe_installed("backend").version, "");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tar_gz_single_service_archive_extracts_and_applies_upgrade_and_rollback() {
        let root = fresh_dir("tar-gz-upg");
        fs::create_dir_all(root.join("bin")).unwrap();
        let old_bin = b"\x7fELF\x02\x01\x01\x00aios-database 0.1.56 (built 2026-11-29 12:00:00 +08:00)\00.1.56+g1111111.100\0";
        let target_rel = if cfg!(windows) { "bin/aios-database.exe" } else { "bin/aios-database" };
        fs::write(root.join(target_rel), old_bin).unwrap();

        let pack_src = fresh_dir("tar-gz-src");
        fs::create_dir_all(pack_src.join("bin")).unwrap();
        let new_bin_name = if cfg!(windows) { "aios-database.exe" } else { "aios-database" };
        let new_bin = b"\x7fELF\x02\x01\x01\x00aios-database 0.1.57 (built 2026-11-30 12:00:00 +08:00)\00.1.57+g2222222.200\0";
        fs::write(pack_src.join("bin").join(new_bin_name), new_bin).unwrap();
        let tar_path = pack_src.join("backend-0.1.57.tar.gz");
        let tar_exe = if cfg!(windows) {
            std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows")).join("System32\\tar.exe")
        } else {
            PathBuf::from("tar")
        };
        let status = Command::new(tar_exe).args(["-czf"]).arg(&tar_path).arg("-C").arg(&pack_src).arg("bin").status().unwrap();
        assert!(status.success(), "本地 tar 打包测试夹具应成功");
        let tar_bytes = fs::read(&tar_path).unwrap();

        let mgr = SvcUpgradeManager::new(root.clone());
        let staged = mgr
            .upload_chunk("backend", "backend-0.1.57.tar.gz", 0, Some(tar_bytes.len() as u64), true, true, &tar_bytes)
            .unwrap()
            .unwrap();
        assert_eq!(staged.staged.as_ref().unwrap().version, "0.1.57");
        let applied = mgr.apply_upgrade("backend", false, false, |_| {}).unwrap();
        assert_eq!(applied.installed.version, "0.1.57");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(root.join(target_rel)).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "升级后的 Linux 二进制必须保留可执行权限: {mode:o}");
        }
        let rolled = mgr.rollback("backend", false, |_| {}).unwrap();
        assert_eq!(rolled.installed.version, "0.1.56");
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&pack_src);
    }
}
