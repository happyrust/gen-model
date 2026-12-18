//! 冻结源：一次收集冻住的「哪个文件、哪一代、哪个会话」，持久化前必须还是它。
//! old-pdms-io 的 `snapshot::SnapshotToken` / `DabaconSnapshot::open_verified*` 的 e3d-io 替身
//! （`docs/plans/2026-09-03-old-pdms-io-retirement-inventory.md` §B，T407「要保留的那一半」）。
//! 1. **稳定文件身份**（Windows `volume serial + file index` / Unix `dev + inode`）——路径没变、
//! 2. **dbnum / 库类型**（第 0 页）——同一路径、同一 inode 上不会变，变了就是另一个库。

use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use anyhow::Context;
use e3d_io::ReadOnlyEngine;
use e3d_io::page::PageId;
use e3d_io::session::{DbView, SessionSelector};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db_file_header::{DbFileHeader, SessionStamp, session_chain};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

/// 捕获时文件持续变化的重试次数（与旧 `SNAPSHOT_CAPTURE_ATTEMPTS` 同值）。
const CAPTURE_ATTEMPTS: usize = 4;
/// 用来判定「同一世代」的文件头样本长度（与旧 `SNAPSHOT_HEADER_PREFIX_LEN` 同值）。
const HEADER_PREFIX_LEN: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
enum StableFileId {
    #[cfg(windows)]
    Windows { volume_serial: u32, file_index: u64 },
    #[cfg(unix)]
    Unix { device: u64, inode: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct PageAddressV1 {
    extent: u16,
    page: u32,
}

impl From<PageId> for PageAddressV1 {
    fn from(value: PageId) -> Self {
        Self { extent: value.ext, page: value.page, }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TargetAnchorV1 {
    session_page: PageAddressV1,
    index_root: PageAddressV1,
    session_page_sha256: String,
    // Original LASTSP and CLAIM words allow us to reconstruct and hash
    // the entire historical page after a save. Old tokens remain readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_links: Option<[u32; 2]>,
    index_root_sha256: String,
}

/// Durable representation stored in `IncrementUpdateAttempt.commit_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCommitTokenV1 {
    version: u8,
    canonical_path: PathBuf,
    file_id: StableFileId,
    dbnum: i32,
    db_type: String,
    target_sesno: u32,
    latest_sesno: u32,
    opened_len: u64,
    header_prefix_hex: String,
    anchor: TargetAnchorV1,
}

impl StableFileId {
    fn from_metadata(metadata: &Metadata) -> anyhow::Result<Self> {
        #[cfg(windows)]
        {
            let volume_serial = metadata
                .volume_serial_number()
                .ok_or_else(|| anyhow::anyhow!("文件元数据缺少 volume serial"))?;
            let file_index = metadata
                .file_index()
                .ok_or_else(|| anyhow::anyhow!("文件元数据缺少 file index"))?;
            return Ok(Self::Windows { volume_serial, file_index, });
        }
        #[cfg(unix)]
        {
            return Ok(Self::Unix { device: metadata.dev(), inode: metadata.ino(), });
        }
        #[allow(unreachable_code)]
        Err(anyhow::anyhow!("当前平台没有 dabacon 稳定文件身份实现"))
    }
}

/// Only a later save of this exact file may take over a read-only window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrozenSourceFault {
    Advanced,
    Replaced,
    Identity,
    Rollback,
    MissingTarget,
    AnchorChanged,
    Unreadable,
}

impl std::fmt::Display for FrozenSourceFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Advanced => "新保存已取代旧快照，session/index anchor 已改变",
            Self::Replaced => "文件身份与冻结 token 不一致",
            Self::Identity => "冻结源库号或类型改变",
            Self::Rollback => "冻结目标会话或长度回退",
            Self::MissingTarget => "当前会话链缺少冻结目标",
            Self::AnchorChanged => "冻结目标的 session/index anchor 已改变",
            Self::Unreadable => "冻结源暂不可读",
        })
    }
}

impl std::error::Error for FrozenSourceFault {}

/// 一次收集冻住的文件世代与目标会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenSource {
    path: PathBuf,
    file_id: StableFileId,
    dbnum: i32,
    db_type: String,
    /// 冻住的目标会话（窗口终点）。
    target_sesno: u32,
    /// 打开那一刻文件自报的最新会话。
    latest_sesno: u32,
    latest_ses_pgno: u32,
    opened_len: u64,
    header_prefix: Vec<u8>,
    anchor: TargetAnchorV1,
}

impl FrozenSource {
    pub fn path(&self) -> &Path { &self.path }

    pub fn dbnum(&self) -> i32 { self.dbnum }

    pub fn db_type(&self) -> &str { &self.db_type }

    /// 冻住的目标会话。
    pub fn target_sesno(&self) -> u32 { self.target_sesno }

    /// 打开那一刻文件自报的最新会话（≥ [`Self::target_sesno`]）。
    pub fn latest_sesno(&self) -> u32 { self.latest_sesno }

    pub fn opened_len(&self) -> u64 { self.opened_len }

    pub fn latest_ses_pgno(&self) -> u32 { self.latest_ses_pgno }

    /// 只给单测拼一个**不指向真实文件**的冻结源：身份字段全零，所有复核类方法对它
    pub fn synthetic(path: impl Into<PathBuf>, dbnum: i32, db_type: &str, target_sesno: u32) -> Self {
        Self {
            path: path.into(),
            #[cfg(windows)]
            file_id: StableFileId::Windows { volume_serial: 0, file_index: 0, },
            #[cfg(unix)]
            file_id: StableFileId::Unix { device: 0, inode: 0, },
            dbnum,
            db_type: db_type.to_string(),
            target_sesno,
            latest_sesno: target_sesno,
            latest_ses_pgno: 0,
            opened_len: 0,
            header_prefix: Vec::new(),
            anchor: TargetAnchorV1 {
                session_page: PageAddressV1 { extent: 0, page: 0 },
                index_root: PageAddressV1 { extent: 0, page: 0 },
                session_page_sha256: String::new(),
                original_links: None,
                index_root_sha256: String::new(),
            },
        }
    }

    /// 打开文件、冻住当前世代与它自报的最新会话。
    pub fn capture(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)
            .map_err(|error| anyhow::anyhow!("打开冻结源 {} 失败: {error}", path.display()))?;
        for _attempt in 0..CAPTURE_ATTEMPTS {
            let before = file.metadata()?;
            let file_id = StableFileId::from_metadata(&before)?;
            let header_prefix = match read_prefix(&mut file) {
                Ok(prefix) => prefix,
                Err(error) => {
                    if file.metadata()?.len() != before.len() {
                        continue;
                    }
                    return Err(error.context("读取冻结 dabacon 文件头失败"));
                }
            };
            let header = DbFileHeader::read(&path);
            let after = file.metadata()?;
            let after_prefix = match read_prefix(&mut file) {
                Ok(prefix) => prefix,
                Err(_) if after.len() != before.len() => continue,
                Err(error) => return Err(error.context("复核冻结 dabacon 文件头失败")),
            };
            if before.len() != after.len() || header_prefix != after_prefix {
                continue;
            }
            let header = header?;
            let anchor = target_anchor(&path, header.latest_session.sesno)?;
            anyhow::ensure!(
                StableFileId::from_metadata(&File::open(&path)?.metadata()?)? == file_id,
                "dabacon 冻结源在捕获 target anchor 时被替换: {}",
                path.display()
            );
            return Ok(Self {
                path,
                file_id,
                dbnum: header.dbnum,
                db_type: header.db_type,
                target_sesno: header.latest_session.sesno,
                latest_sesno: header.latest_session.sesno,
                latest_ses_pgno: header.latest_ses_pgno,
                opened_len: before.len(),
                header_prefix,
                anchor,
            });
        }
        anyhow::bail!(
            "dabacon 冻结源捕获期间文件持续变化，重试 {CAPTURE_ATTEMPTS} 次仍未得到稳定 header/length: {}",
            path.display()
        )
    }

    /// [`capture`] 的进程内缓存版：先按 `(稳定文件身份, 长度, mtime)` 盖戳，戳没变就复用上一次的
    /// 冻结源，戳变了才付一次完整的捕获（开文件、读两遍头、钉 target anchor）。
    pub fn capture_cached(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        #[derive(PartialEq)]
        struct CaptureStamp {
            file_id: StableFileId,
            len: u64,
            modified: Option<std::time::SystemTime>,
        }
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, (CaptureStamp, FrozenSource)>>> =
            OnceLock::new();
        let path = path.as_ref().to_path_buf();
        // 键按 canonicalize 规整（与 `scan_index_cached` 同口径）：同文件异形路径不各攒一份。
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let stamp = {
            let metadata = std::fs::metadata(&path)
                .with_context(|| format!("盖戳冻结源 {} 失败", path.display()))?;
            CaptureStamp {
                file_id: StableFileId::from_metadata(&metadata)?,
                len: metadata.len(),
                modified: metadata.modified().ok(),
            }
        };
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(hit) = cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            if hit.0 == stamp {
                return Ok(hit.1.clone());
            }
        }
        let captured = Self::capture(&path)?;
        cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, (stamp, captured.clone()));
        Ok(captured)
    }

    /// 冻住当前世代、但把目标钉在一个不晚于最新的历史会话上（`DabaconSnapshot::open_at`）。
    pub fn capture_at(path: impl AsRef<Path>, target_sesno: u32) -> anyhow::Result<Self> {
        let mut frozen = Self::capture(path)?;
        frozen.freeze_target(target_sesno)?;
        Ok(frozen)
    }

    fn freeze_target(&mut self, target_sesno: u32) -> anyhow::Result<()> {
        anyhow::ensure!(target_sesno <= self.latest_sesno, "请求冻结会话 {target_sesno} 超过文件权威会话 {}", self.latest_sesno);
        if target_sesno != self.latest_sesno {
            let chain = session_chain(&self.path)?;
            let page = chain
                .iter()
                .find(|stamp| stamp.sesno == target_sesno)
                .ok_or_else(|| anyhow::anyhow!("dabacon 冻结源缺少目标会话 {target_sesno}"))?;
            self.latest_ses_pgno = page.pgno;
        }
        self.target_sesno = target_sesno;
        self.anchor = target_anchor(&self.path, target_sesno)?;
        Ok(())
    }

    /// Serialize the exact source generation used to prepare a durable attempt.
    pub fn commit_token_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(&SourceCommitTokenV1 {
            version: 1,
            canonical_path: std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone()),
            file_id: self.file_id.clone(),
            dbnum: self.dbnum,
            db_type: self.db_type.clone(),
            target_sesno: self.target_sesno,
            latest_sesno: self.latest_sesno,
            opened_len: self.opened_len,
            header_prefix_hex: hex::encode(&self.header_prefix),
            anchor: self.anchor.clone(),
        })?)
    }

    /// Restore a frozen source from a durable attempt. Verification remains a
    pub fn from_commit_token_json(json: &str) -> anyhow::Result<Self> {
        let token: SourceCommitTokenV1 = serde_json::from_str(json)
            .map_err(|error| anyhow::anyhow!("解析冻结源 commit token 失败: {error}"))?;
        anyhow::ensure!(token.version == 1, "不支持冻结源 commit token 版本 {}", token.version);
        let header_prefix = hex::decode(&token.header_prefix_hex)
            .map_err(|error| anyhow::anyhow!("解析冻结源 header prefix 失败: {error}"))?;
        anyhow::ensure!(
            header_prefix.len() <= HEADER_PREFIX_LEN,
            "冻结源 header prefix 长度 {} 超过上限 {HEADER_PREFIX_LEN}",
            header_prefix.len()
        );
        Ok(Self {
            path: token.canonical_path,
            file_id: token.file_id,
            dbnum: token.dbnum,
            db_type: token.db_type,
            target_sesno: token.target_sesno,
            latest_sesno: token.latest_sesno,
            latest_ses_pgno: token.anchor.session_page.page,
            opened_len: token.opened_len,
            header_prefix,
            anchor: token.anchor,
        })
    }

    pub fn matches_path(&self, path: &Path) -> bool {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        canonical == std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone())
    }

    /// 重开同一路径并证明它还是同一世代（`DabaconSnapshot::open_verified`）。
    /// 同文件后来追加的会话可以接受；换文件、dbnum / 类型漂移、会话或长度回退一律拒绝。
    pub fn reopen_verified(&self) -> anyhow::Result<Self> {
        // Most reads are at the current head. Verify both anchor pages without
        // walking every historical session for every generated root.
        let now = Self::capture(&self.path).context(FrozenSourceFault::Unreadable)?;
        anyhow::ensure!(now.file_id == self.file_id, FrozenSourceFault::Replaced);
        anyhow::ensure!(now.dbnum == self.dbnum && now.db_type == self.db_type, FrozenSourceFault::Identity);
        anyhow::ensure!(now.opened_len >= self.opened_len && now.latest_sesno >= self.target_sesno, FrozenSourceFault::Rollback);
        if now.latest_sesno == self.target_sesno {
            anyhow::ensure!(self.anchor.unchanged(&now.anchor), FrozenSourceFault::AnchorChanged);
        } else {
            self.verified_session_chain()?;
        }
        Ok(self.clone())
    }

    /// A successor is always freshly captured and checked, never a relaxed old token.
    pub fn verified_successor(&self) -> anyhow::Result<Self> {
        let next = Self::capture(&self.path).context(FrozenSourceFault::Unreadable)?;
        anyhow::ensure!(next.target_sesno > self.target_sesno, FrozenSourceFault::Rollback);
        self.validate_rebuild_target(&next)?;
        Ok(next)
    }

    /// Rebuild receipts can follow a normal append. A replaced file or an
    /// older head must be reviewed, even if its DBNUM matches.
    pub fn validate_rebuild_target(&self, next: &Self) -> anyhow::Result<()> {
        anyhow::ensure!(self.file_id == next.file_id && self.matches_path(&next.path), FrozenSourceFault::Replaced);
        anyhow::ensure!(self.dbnum == next.dbnum && self.db_type == next.db_type, FrozenSourceFault::Identity);
        anyhow::ensure!(next.opened_len >= self.opened_len && next.target_sesno >= self.target_sesno, FrozenSourceFault::Rollback);
        if self.target_sesno == next.target_sesno {
            anyhow::ensure!(self.anchor.unchanged(&next.anchor), FrozenSourceFault::AnchorChanged);
        }
        let chain = next.verified_session_chain()?;
        anyhow::ensure!(chain.iter().any(|s| s.sesno == self.target_sesno), FrozenSourceFault::MissingTarget);
        if self.target_sesno < next.target_sesno {
            // Normal saves may update the old session's claim/end links, but
            // the old index content and the two page addresses must survive.
            let mut view = DbView::open_at(&next.path, SessionSelector::Exact(self.target_sesno))
                .context(FrozenSourceFault::Unreadable)?;
            let session_page = view.session().page;
            let index_root = view.session().index_root;
            let historical = view_anchor(&mut view, session_page, index_root)?;
            anyhow::ensure!(
                self.anchor.unchanged(&historical)
                    || self.anchor.verified_link_update(&mut view, &historical, next.latest_ses_pgno)?,
                FrozenSourceFault::AnchorChanged
            );
        }
        next.verify_path_identity()
    }

    /// 重开同一世代并把目标收窄到不晚于原冻结点的会话（`DabaconSnapshot::open_verified_at`）。
    pub fn reopen_verified_at(&self, target_sesno: u32) -> anyhow::Result<Self> {
        anyhow::ensure!(
            target_sesno <= self.target_sesno,
            "请求会话 {target_sesno} 超过冻结 token target={}",
            self.target_sesno
        );
        let mut frozen = self.reopen_verified()?;
        frozen.freeze_target(target_sesno)?;
        Ok(frozen)
    }

    /// 路径现在指向的还是当初打开的那个文件（`DabaconSnapshot::verify_path_identity`）。
    pub fn verify_path_identity(&self) -> anyhow::Result<()> {
        let metadata = File::open(&self.path)?.metadata()?;
        let actual = StableFileId::from_metadata(&metadata)?;
        anyhow::ensure!(actual == self.file_id, FrozenSourceFault::Replaced);
        Ok(())
    }

    /// 从同一视图读取描述符、会话链和冻结目标两页。后续追加不进入本批的裁决。
    pub fn verified_session_chain(&self) -> anyhow::Result<Vec<SessionStamp>> {
        self.verify_path_identity()?;
        let mut view = DbView::open(&self.path).context(FrozenSourceFault::Unreadable)?;
        let header = DbFileHeader::from_parts(view.descriptor(), view.session(), self.opened_len);
        anyhow::ensure!(header.dbnum == self.dbnum && header.db_type == self.db_type, FrozenSourceFault::Identity);
        anyhow::ensure!(header.latest_sesno() >= self.target_sesno, FrozenSourceFault::Rollback);
        let mut pages = view.walk_sessions().context(FrozenSourceFault::Unreadable)?;
        let target = pages.iter().find(|page| page.sesno == self.target_sesno)
            .ok_or(FrozenSourceFault::MissingTarget)?;
        let anchor = view_anchor(&mut view, target.page, target.index_root)
            .context(FrozenSourceFault::Unreadable)?;
        let metadata = File::open(&self.path)?.metadata()?;
        anyhow::ensure!(StableFileId::from_metadata(&metadata)? == self.file_id, FrozenSourceFault::Replaced);
        anyhow::ensure!(metadata.len() >= self.opened_len, FrozenSourceFault::Rollback);
        if !self.anchor.unchanged(&anchor) {
            let advanced = header.latest_sesno() > self.target_sesno
                && self.anchor.verified_link_update(&mut view, &anchor, header.latest_ses_pgno)?;
            return Err(if advanced { FrozenSourceFault::Advanced } else { FrozenSourceFault::AnchorChanged }.into());
        }
        pages.reverse();
        Ok(pages.iter().filter(|page| page.sesno <= self.target_sesno)
            .map(SessionStamp::from_page).collect())
    }

    pub fn session_chain(&self) -> anyhow::Result<Vec<SessionStamp>> {
        self.verified_session_chain()
    }

    /// 模型输入文件的身份摘要（ADR-089 D2）：稳定文件 id + dbnum / 库类型 + 目标会话 + 该会话 session page /
    /// index root 两页的 sha256。追加会话、改写文件头（E3D 每次会话对每个打开的库都做，mtime 跟着变）都不改它；
    /// 与 [`Self::commit_token_json`] 的摘要不是一回事：那份还含路径、长度、最新会话、头样本——每次 SAVEWORK /
    pub fn identity_digest(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"gen-model/model-file-identity/v1\0");
        match &self.file_id {
            #[cfg(windows)]
            StableFileId::Windows {
                volume_serial,
                file_index,
            } => {
                digest.update(volume_serial.to_le_bytes());
                digest.update(file_index.to_le_bytes());
            }
            #[cfg(unix)]
            StableFileId::Unix { device, inode } => {
                digest.update(device.to_le_bytes());
                digest.update(inode.to_le_bytes());
            }
        }
        digest.update(self.dbnum.to_le_bytes());
        digest.update(self.db_type.as_bytes());
        digest.update(b"\0");
        digest.update(self.target_sesno.to_le_bytes());
        digest.update(self.anchor.session_page_sha256.as_bytes());
        digest.update(b"\0");
        digest.update(self.anchor.index_root_sha256.as_bytes());
        hex::encode(digest.finalize())
    }

    /// 以冻结目标会话打开只读引擎（索引根按 `target_sesno` 选）。
    pub fn open_engine_at_target(&self) -> anyhow::Result<ReadOnlyEngine> {
        self.verify_path_identity()?;
        ReadOnlyEngine::open_at(&self.path, self.target_sesno).map_err(|error| {
            anyhow::anyhow!("以会话 {} 打开 {} 失败: {error}", self.target_sesno, self.path.display())
        })
    }
}

/// 身份摘要缓存上限：键是 `(稳定文件 id, 会话)`，值 64 字节 hex；满了整个清掉（与 ADR-082 的进程缓存同一脾气），
const IDENTITY_CACHE_CAP: usize = 4096;

fn model_file_identity_cache() -> &'static Mutex<HashMap<(StableFileId, u32), String>> {
    static CACHE: OnceLock<Mutex<HashMap<(StableFileId, u32), String>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub fn remember_model_file_identity(frozen: &FrozenSource) -> String {
    let digest = frozen.identity_digest();
    let cache = model_file_identity_cache();
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.len() >= IDENTITY_CACHE_CAP {
        guard.clear();
    }
    guard.insert((frozen.file_id.clone(), frozen.target_sesno), digest.clone());
    digest
}

/// 按路径与会话取模型输入文件的身份摘要（[`FrozenSource::identity_digest`]，ADR-089 D2），进程内缓存。
/// `session == None` 取文件此刻的最新会话（字典项：会话位固定 0、身份按文件记）。锚是不变量——同一文件世代里一个
/// 已提交会话的 session page / index root 从不改写——所以缓存可以一直留着；键带稳定文件 id，路径被换成另一个文件
pub fn model_file_identity(path: &Path, session: Option<u32>) -> anyhow::Result<String> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("read model input identity {}", path.display()))?;
    let file_id = StableFileId::from_metadata(&metadata)?;
    let session = match session {
        Some(session) => session,
        None => DbFileHeader::read(path)?.latest_session.sesno,
    };
    let cache = model_file_identity_cache();
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(file_id.clone(), session))
    {
        return Ok(hit.clone());
    }
    let frozen = FrozenSource::capture_at(path, session)?;
    anyhow::ensure!(frozen.file_id == file_id, "dabacon 文件 {} 在取身份时被替换", path.display());
    Ok(remember_model_file_identity(&frozen))
}

// Page numbers are big-endian words in an E3D session page. The two
// adjacent extent numbers must stay unchanged, as must every other byte.
const LASTSP: usize = 0x14;
const CLAIM: usize = 0x24;

fn session_links(bytes: &[u8]) -> Option<[u32; 2]> {
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    Some([word(LASTSP)?, word(CLAIM)?])
}

impl TargetAnchorV1 {
    fn same_pages(&self, other: &Self) -> bool {
        self.session_page == other.session_page
            && self.index_root == other.index_root
            && self.index_root_sha256 == other.index_root_sha256
    }

    fn unchanged(&self, other: &Self) -> bool {
        self.same_pages(other) && self.session_page_sha256 == other.session_page_sha256
    }

    fn verified_link_update(&self, view: &mut DbView, now: &Self, head_page: u32) -> anyhow::Result<bool> {
        if !self.same_pages(now) {
            return Ok(false);
        }
        let (Some([end, claim]), Some([new_end, new_claim])) = (self.original_links, now.original_links) else {
            return Ok(false);
        };
        // A finalized session extends into the gap before the next save.
        // A changed CLAIM must point into that extension.
        if end < self.session_page.page || new_end <= end || new_end >= head_page
            || (new_claim != claim && !(end < new_claim && new_claim <= new_end))
        {
            return Ok(false);
        }
        let id = PageId::new(self.session_page.extent, self.session_page.page);
        let mut restored = view.pages_mut().get(id)?.to_vec();
        if session_links(&restored) != now.original_links {
            return Ok(false);
        }
        restored[LASTSP..LASTSP + 4].copy_from_slice(&end.to_be_bytes());
        restored[CLAIM..CLAIM + 4].copy_from_slice(&claim.to_be_bytes());
        Ok(hex::encode(Sha256::digest(&restored)) == self.session_page_sha256)
    }
}

fn target_anchor(path: &Path, target_sesno: u32) -> anyhow::Result<TargetAnchorV1> {
    let mut view =
        DbView::open_at(path, SessionSelector::Exact(target_sesno)).map_err(|error| {
            anyhow::anyhow!("打开 {} 的冻结目标会话 {target_sesno} 失败: {error}", path.display())
        })?;
    let session_page = view.session().page;
    let index_root = view.session().index_root;
    view_anchor(&mut view, session_page, index_root)
}

fn view_anchor(view: &mut DbView, session_page: PageId, index_root: PageId) -> anyhow::Result<TargetAnchorV1> {
    let session_bytes = view.pages_mut().get(session_page)?.to_vec();
    let index_bytes = view.pages_mut().get(index_root)?.to_vec();
    let original_links = session_links(&session_bytes);
    Ok(TargetAnchorV1 {
        session_page: session_page.into(),
        index_root: index_root.into(),
        session_page_sha256: hex::encode(Sha256::digest(&session_bytes)),
        original_links,
        index_root_sha256: hex::encode(Sha256::digest(&index_bytes)),
    })
}

fn read_prefix(file: &mut File) -> anyhow::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))?;
    let mut buffer = vec![0u8; HEADER_PREFIX_LEN];
    file.read_exact(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::{FrozenSource, StableFileId};
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_dir(case: &str) -> PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("gen-model-frozen-source-{case}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put_be(page: &mut [u8], offset: usize, value: u32) {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    fn synthetic_db(dbnum: u32, sesno: u32) -> Vec<u8> {
        const WORDS: u32 = 64;
        const PAGE_BYTES: usize = WORDS as usize * 4;
        let w0 = 0x3f40; // 测试夹具 DBNUM 8000 的首个 extent
        let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
        put_be(&mut pages[0], 0x04, 2);
        put_be(&mut pages[0], 0x08, dbnum);
        put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash("DESI"));
        put_be(&mut pages[0], 0x28, 1);
        put_be(&mut pages[0], 0x2C, 1);
        put_be(&mut pages[0], 0x30, 1);
        put_be(&mut pages[0], 0x34, WORDS);
        put_be(&mut pages[0], 0x38, w0);
        put_be(&mut pages[1], 0x00, 3);
        put_be(&mut pages[1], 0x04, u32::MAX);
        put_be(&mut pages[1], 0x0C, sesno);
        put_be(&mut pages[1], 0x1C, 2);
        put_be(&mut pages[1], 0x20, 1);
        put_be(&mut pages[2], 0x00, 5);
        put_be(&mut pages[3], 0x00, 7);
        pages.concat()
    }

    #[test]
    fn verified_chain_rejects_replacement_truncation_and_anchor_drift() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ams8000_0001");
        let bytes = synthetic_db(8000, 727);
        fs::write(&path, &bytes).unwrap();
        let source = FrozenSource::capture(&path).unwrap();
        assert_eq!(source.verified_session_chain().unwrap().last().unwrap().sesno, 727);
        OpenOptions::new().append(true).open(&path).unwrap().write_all(&[0; 256]).unwrap();
        assert!(source.verified_session_chain().is_ok());
        for offset in [256 + 230, 512 + 224] {
            let mut changed = bytes.clone();
            changed[offset] ^= 1;
            fs::write(&path, &changed).unwrap();
            assert!(source.verified_session_chain().is_err(), "锚点漂移 offset={offset}");
        }
        fs::write(&path, &bytes[..768]).unwrap();
        assert!(source.verified_session_chain().is_err());
        fs::write(&path, synthetic_db(8000, 726)).unwrap();
        assert!(source.verified_session_chain().is_err());
        fs::rename(&path, temp.path().join("old")).unwrap();
        fs::write(&path, bytes).unwrap();
        assert!(source.verified_session_chain().is_err());
    }

    #[test]
    fn stable_identity_accepts_append_to_the_same_file() {
        let dir = temp_dir("append");
        let path = dir.join("append.db");
        File::create(&path).unwrap().write_all(b"before").unwrap();
        let before = StableFileId::from_metadata(&fs::metadata(&path).unwrap()).unwrap();
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"after").unwrap();
        let after = StableFileId::from_metadata(&fs::metadata(&path).unwrap()).unwrap();
        assert_eq!(before, after);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stable_identity_rejects_atomic_path_replacement() {
        let dir = temp_dir("replace");
        let path = dir.join("current.db");
        let replacement = dir.join("replacement.db");
        File::create(&path).unwrap().write_all(b"first").unwrap();
        File::create(&replacement).unwrap().write_all(b"second").unwrap();
        let before = StableFileId::from_metadata(&fs::metadata(&path).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        fs::rename(&replacement, &path).unwrap();
        let after = StableFileId::from_metadata(&fs::metadata(&path).unwrap()).unwrap();
        assert_ne!(before, after);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_commit_token_v1_round_trips_all_frozen_fields() {
        let frozen = FrozenSource::synthetic("fixture.db", 8000, "DESI", 42);
        let json = frozen.commit_token_json().expect("serialize token");
        let restored = FrozenSource::from_commit_token_json(&json).expect("restore token");
        assert_eq!(restored, frozen);
        assert!(json.contains("\"version\":1"));
        assert!(json.contains("\"target_sesno\":42"));
    }

    #[test]
    fn source_commit_token_rejects_unknown_versions() {
        let frozen = FrozenSource::synthetic("fixture.db", 8000, "DESI", 42);
        let json = frozen
            .commit_token_json()
            .expect("serialize token")
            .replacen("\"version\":1", "\"version\":2", 1);
        let error = FrozenSource::from_commit_token_json(&json).expect_err("unknown token versions must fail closed");
        assert!(error.to_string().contains("版本 2"));
    }
    #[test]
    fn replacement_is_distinct_from_a_recoverable_new_save() {
        use super::FrozenSourceFault;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source");
        fs::write(&path, synthetic_db(8000, 727)).unwrap();
        let frozen = FrozenSource::capture(&path).unwrap();
        fs::rename(&path, tmp.path().join("old")).unwrap();
        fs::write(&path, synthetic_db(8000, 728)).unwrap();
        let err = frozen.reopen_verified().unwrap_err();
        assert_eq!(err.downcast_ref::<FrozenSourceFault>(), Some(&FrozenSourceFault::Replaced));
        assert!(frozen.verified_successor().is_err());
    }

}
