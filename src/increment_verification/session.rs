//! Only the verification path accepts a proven append to an old DESI session.
//! The regular increment and recovery guards keep their exact anchor semantics.
use super::*;
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

const PAGE: usize = 2048;
const END: usize = 0x14;
const CLAIM: usize = 0x24;
const HEAD: usize = 0x28;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SessionSeal {
    end: u32,
    claim: u32,
    // The descriptor's allocation counters change on append. Preserve the
    // descriptor when the committed session was head, never expose it via HTTP.
    header: Option<String>,
}

fn page(f: &FrozenSource, n: u32) -> Result<[u8; PAGE]> {
    let mut bytes = [0; PAGE];
    let mut file = File::open(f.path())?;
    file.seek(SeekFrom::Start(u64::from(n) * PAGE as u64))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn word(bytes: &[u8; PAGE], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn target(f: &FrozenSource) -> Result<Value> {
    let token: Value = serde_json::from_str(&f.commit_token_json()?)?;
    let anchor = &token["anchor"];
    ensure!(
        anchor["session_page"]["extent"] == 1 && anchor["index_root"]["extent"] == 1,
        "仅支持单文件库"
    );
    Ok(anchor.clone())
}
pub(super) fn anchor(f: &FrozenSource) -> Result<Value> {
    Ok(json!([
        f.dbnum(),
        f.db_type(),
        f.target_sesno(),
        target(f)?
    ]))
}

impl SessionSeal {
    pub(super) fn capture(f: &FrozenSource) -> Result<Self> {
        let anchor = target(f)?;
        f.verify_path_identity()?;
        let n = u32::try_from(
            anchor["session_page"]["page"]
                .as_u64()
                .context("缺少会话页")?,
        )?;
        let bytes = page(f, n)?;
        ensure!(
            digest(bytes) == anchor["session_page_sha256"],
            "取证时会话页已改变"
        );
        let header = if f.latest_sesno() == f.target_sesno() {
            let h = page(f, 0)?;
            ensure!(word(&h, HEAD) == n, "取证时文件头已变化");
            Some(hex::encode(h))
        } else {
            None
        };
        let end = word(&bytes, END);
        ensure!(
            n <= end && (u64::from(end) + 1) * PAGE as u64 <= f.opened_len(),
            "会话页边界无效"
        );
        f.verify_path_identity()?;
        Ok(Self {
            end,
            claim: word(&bytes, CLAIM),
            header,
        })
    }
    pub(super) fn snapshot_len(&self) -> u64 {
        (u64::from(self.end) + 1) * PAGE as u64
    }

    fn restore(&self, bytes: &mut [u8; PAGE]) {
        bytes[END..END + 4].copy_from_slice(&self.end.to_be_bytes());
        bytes[CLAIM..CLAIM + 4].copy_from_slice(&self.claim.to_be_bytes());
    }
}

/// E3D can update END_PGNO and CLAIM_PGNO in a previous session when
/// appending. Accept only a later head of the same file and identical index
/// anchor, and require the original *whole-page* hash after restoring both
/// words in memory. Never write to the source.
pub(super) fn reopen(original: &FrozenSource, seal: Option<&SessionSeal>) -> Result<FrozenSource> {
    let error = match original.reopen_verified() {
        Ok(f) => return Ok(f),
        Err(error) => error,
    };
    let Some(seal) = seal else { return Err(error) };
    original.verify_path_identity()?;
    let current = FrozenSource::capture_at(original.path(), original.target_sesno())?;
    ensure!(
        current.latest_sesno() > original.target_sesno()
            && current.opened_len() >= original.opened_len()
            && current.dbnum() == original.dbnum()
            && current.db_type() == original.db_type(),
        "原库版本已经改变"
    );
    let old = target(original)?;
    let new = target(&current)?;
    ensure!(
        old["session_page"] == new["session_page"]
            && old["index_root"] == new["index_root"]
            && old["index_root_sha256"] == new["index_root_sha256"],
        "原会话索引已变化"
    );
    let mut raw = page(&current, current.latest_ses_pgno())?;
    ensure!(
        digest(raw) == new["session_page_sha256"],
        "复核时会话页已变化"
    );
    seal.restore(&mut raw);
    ensure!(
        digest(raw) == old["session_page_sha256"],
        "原会话页内容已变化"
    );
    original.verify_path_identity()?;
    current.verify_path_identity()?;
    Ok(current)
}

/// Retain the original token and descriptor as a pair. A later head is
/// admissible only if the old page and index can still be proven identical.
pub(super) fn pin_commit(
    source: &FrozenSource,
    seal: Option<SessionSeal>,
    end: u32,
) -> Result<(FrozenSource, Option<SessionSeal>)> {
    if end == source.target_sesno() && seal.is_some() {
        reopen(source, seal.as_ref())?;
        return Ok((source.clone(), seal));
    }
    let committed = source.reopen_verified_at(end)?;
    let seal = SessionSeal::capture(&committed).ok();
    Ok((committed, seal))
}

/// Create a private file whose head is exactly the submitted session.
pub(super) fn snapshot(
    f: &FrozenSource,
    destination: &Path,
    seal: Option<&SessionSeal>,
) -> Result<()> {
    let seal = match seal {
        Some(seal) => seal,
        None => &SessionSeal::capture(f)?,
    };
    // An append may have rewritten the original END/CLAIM words. Only use the
    // revalidated view to locate the page. The copy must still match the old seal.
    let verified = reopen(f, Some(seal))?;
    let stamp = verified
        .session_chain()?
        .into_iter()
        .find(|s| s.sesno == f.target_sesno())
        .context("目标版本不存在")?;
    let mut src = File::open(verified.path())?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let len = seal.snapshot_len();
    ensure!(
        len <= src.metadata()?.len() && stamp.pgno <= seal.end && stamp.index_root_pgno <= seal.end,
        "快照边界无效"
    );
    ensure!(
        std::io::copy(&mut (&mut src).take(len), &mut out)? == len,
        "快照复制不完整"
    );
    if let Some(header) = &seal.header {
        let bytes = hex::decode(header)?;
        ensure!(bytes.len() == PAGE, "文件头长度无效");
        out.seek(SeekFrom::Start(0))?;
        out.write_all(&bytes)?;
    }
    out.seek(SeekFrom::Start(HEAD as u64))?;
    out.write_all(&stamp.pgno.to_be_bytes())?;
    let mut raw = page(f, stamp.pgno)?;
    seal.restore(&mut raw);
    out.seek(SeekFrom::Start(u64::from(stamp.pgno) * PAGE as u64))?;
    out.write_all(&raw)?;
    out.sync_all()?;
    drop(out);
    let copied = FrozenSource::capture(destination)?;
    ensure!(anchor(&copied)? == anchor(f)?, "独立会话与提交不一致");
    f.verify_path_identity()?;
    Ok(())
}
