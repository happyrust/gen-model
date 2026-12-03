//! `/api/v1/db-hex` 与失败批次二进制 Hex 诊断辅助（支持内网无法导出文件时拍照或复制排查）。
//!
//! 只读、严格限定字节长度（16..=4096）与白名单监控目录内的 E3D 库文件：
//! 不接受来自查询参数的裸路径，避免任意文件读取。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aios_core::SUL_DB;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{ApiError, AppState};
use crate::data_interface::dbnum_state::DbnumState;
use crate::data_interface::{batch_failure_log, essential_data, project_paths};

pub(crate) const DEFAULT_HEX_LENGTH: usize = 512;
pub(crate) const MIN_HEX_LENGTH: usize = 16;
pub(crate) const MAX_HEX_LENGTH: usize = 4096;
const ASSUMED_PAGE_SIZE: u32 = 2048;
const HEADER_PROBE_BYTES: usize = 0x40;
const PAGE_SIZE_WORD_OFFSET: usize = 0x34;
const FAILURE_CONTEXT_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorLocation {
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<u64>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HexLine {
    pub offset: u64,
    pub offset_hex: String,
    pub hex: String,
    pub ascii: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DbHexDump {
    pub dbnum: u32,
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub extent: u16,
    pub page: Option<u32>,
    pub page_count: u64,
    pub page_size_words: Option<u32>,
    pub page_size_bytes: u32,
    pub page_size_assumed: bool,
    pub offset: u64,
    pub offset_hex: String,
    pub requested_length: usize,
    pub actual_length: usize,
    pub truncated: bool,
    pub page_type_be: Option<u32>,
    pub page_type_hex: Option<String>,
    pub first_words_be: Vec<String>,
    pub slice_sha256: String,
    pub auto_located_from: Option<String>,
    pub error_reason: Option<String>,
    pub lines: Vec<HexLine>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct HexInspectParams {
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<u64>,
    pub length: usize,
    pub reason: Option<String>,
    pub auto_located_from: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DbHexQuery {
    pub dbnum: u32,
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<String>,
    pub length: Option<usize>,
    pub reason: Option<String>,
}

pub(crate) fn parse_offset_param(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("offset 不能为空".to_string());
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return Err(format!("offset 十六进制格式非法: {trimmed}"));
        }
        u64::from_str_radix(hex, 16).map_err(|_| format!("offset 十六进制格式非法: {trimmed}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| format!("offset 数字格式非法: {trimmed}"))
    }
}

/// 从错误原话里自动提取出问题的物理页 / extent / 偏移位置。
pub(crate) fn parse_error_location(reason: &str) -> Option<ErrorLocation> {
    let lower = reason.to_ascii_lowercase();

    // 1. "extent <u16> page <u32>"（如 e3d-io::PageId 的标准展示）
    if let Some((ext, page)) = find_extent_page(&lower) {
        return Some(ErrorLocation {
            extent: Some(ext),
            page: Some(page),
            offset: None,
            label: format!("extent {ext} page {page}"),
        });
    }

    // 2. 单独的 "page <u32>"，避开 "page type" / "page size" / "page count"
    if let Some(page) = find_standalone_page(&lower) {
        return Some(ErrorLocation {
            extent: Some(1),
            page: Some(page),
            offset: None,
            label: format!("page {page}"),
        });
    }

    // 3. "offset 0x..." 或 "offset <dec>" 或 "偏移 0x..."
    if let Some(offset) = find_offset_token(reason, &lower) {
        return Some(ErrorLocation {
            extent: Some(1),
            page: None,
            offset: Some(offset),
            label: format!("offset 0x{offset:08x}"),
        });
    }

    // 4. 文件头损坏类错误，直接落到 page 0（文件头）
    if lower.contains("header")
        || lower.contains("page_size")
        || reason.contains("文件头")
        || reason.contains("SYS 文件解析失败")
        || reason.contains("页大小")
    {
        return Some(ErrorLocation {
            extent: Some(1),
            page: Some(0),
            offset: Some(0),
            label: "header (page 0)".to_string(),
        });
    }

    None
}

fn find_extent_page(lower: &str) -> Option<(u16, u32)> {
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("extent") {
        let pos = search_from + rel + "extent".len();
        search_from = pos;
        let rest = &lower[pos..];
        let Some((ext_val, after_ext)) = parse_leading_u64_after_sep(rest, false) else {
            continue;
        };
        let Ok(ext) = u16::try_from(ext_val) else {
            continue;
        };
        if ext == 0 {
            continue;
        }
        let after_ext_trimmed = after_ext.trim_start();
        let Some(after_page_kw) = after_ext_trimmed.strip_prefix("page") else {
            continue;
        };
        if let Some((page_val, _)) = parse_leading_u64_after_sep(after_page_kw, false)
            && let Ok(page) = u32::try_from(page_val)
        {
            return Some((ext, page));
        }
    }
    None
}

fn find_standalone_page(lower: &str) -> Option<u32> {
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("page") {
        let kw_start = search_from + rel;
        let kw_end = kw_start + "page".len();
        search_from = kw_end;
        let prev_ok = kw_start == 0
            || !lower.as_bytes()[kw_start - 1].is_ascii_alphanumeric()
                && lower.as_bytes()[kw_start - 1] != b'_';
        if !prev_ok {
            continue;
        }
        let rest = &lower[kw_end..];
        if let Some((page_val, _)) = parse_leading_u64_after_sep(rest, false)
            && let Ok(page) = u32::try_from(page_val)
        {
            return Some(page);
        }
    }
    None
}

fn find_offset_token(raw: &str, lower: &str) -> Option<u64> {
    for kw in ["offset", "偏移"] {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let pos = search_from + rel + kw.len();
            search_from = pos;
            if let Some(rest) = raw.get(pos..)
                && let Some((val, _)) = parse_leading_u64_after_sep(rest, true)
            {
                return Some(val);
            }
        }
    }
    None
}

fn parse_leading_u64_after_sep(input: &str, allow_hex: bool) -> Option<(u64, &str)> {
    let bytes = input.as_bytes();
    let mut i = 0;
    // 只接受空格、冒号、等号作为分隔符，避免 "page type 3" 误匹配。
    let mut saw_sep = false;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b':' | b'=') {
        saw_sep = true;
        i += 1;
    }
    if !saw_sep || i >= bytes.len() {
        return None;
    }
    let slice = &input[i..];
    if allow_hex && (slice.starts_with("0x") || slice.starts_with("0X")) {
        let digits: String = slice[2..]
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if digits.is_empty() {
            return None;
        }
        let val = u64::from_str_radix(&digits, 16).ok()?;
        return Some((val, &slice[2 + digits.len()..]));
    }
    let digits: String = slice.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let val = digits.parse::<u64>().ok()?;
    Some((val, &slice[digits.len()..]))
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

fn read_up_to(file: &File, offset: u64, max_len: usize) -> std::io::Result<Vec<u8>> {
    let mut out = vec![0u8; max_len];
    let mut filled = 0usize;
    while filled < max_len {
        match read_at(file, &mut out[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    out.truncate(filled);
    Ok(out)
}

fn read_header_page_size(path: &Path) -> (Option<u32>, Option<u32>) {
    let Ok(file) = File::open(path) else {
        return (None, None);
    };
    let Ok(hdr) = read_up_to(&file, 0, HEADER_PROBE_BYTES) else {
        return (None, None);
    };
    if hdr.len() < PAGE_SIZE_WORD_OFFSET + 4 {
        return (None, None);
    }
    let words = u32::from_be_bytes(
        hdr[PAGE_SIZE_WORD_OFFSET..PAGE_SIZE_WORD_OFFSET + 4]
            .try_into()
            .expect("4-byte slice"),
    );
    let valid_bytes = words
        .checked_mul(4)
        .filter(|&b| (128..=65_536).contains(&b) && b.is_power_of_two());
    (Some(words), valid_bytes)
}

pub(crate) fn resolve_extent_path(primary: &Path, requested_extent: u16) -> PathBuf {
    let name = primary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if let Some((stem, suffix)) = name.rsplit_once('_')
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        if let Ok(primary_ext) = suffix.parse::<u16>()
            && requested_extent == primary_ext
        {
            return primary.to_path_buf();
        }
        let target_name = format!("{stem}_{requested_extent:0width$}", width = suffix.len());
        return primary
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(target_name);
    }
    if requested_extent <= 1 {
        return primary.to_path_buf();
    }
    primary
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("{name}_{requested_extent:04}"))
}

/// 以 4 字节（Dabacon 大端字）为单位分组格式化 xxd 风格十六进制行。
pub(crate) fn format_hex_lines(base_offset: u64, bytes: &[u8]) -> Vec<HexLine> {
    let mut lines = Vec::with_capacity(bytes.len().div_ceil(16));
    for (row_idx, chunk) in bytes.chunks(16).enumerate() {
        let offset = base_offset + (row_idx as u64) * 16;
        let mut hex = String::with_capacity(50);
        for i in 0..16 {
            if i > 0 {
                if i % 4 == 0 {
                    hex.push_str("  ");
                } else {
                    hex.push(' ');
                }
            }
            if let Some(b) = chunk.get(i) {
                use std::fmt::Write;
                let _ = write!(hex, "{b:02x}");
            } else {
                hex.push_str("  ");
            }
        }
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..=0x7e).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        lines.push(HexLine {
            offset,
            offset_hex: format!("{offset:08x}"),
            hex,
            ascii,
        });
    }
    lines
}

pub(crate) fn inspect_file_hex(
    target_path: &Path,
    dbnum: u32,
    extent: u16,
    req: HexInspectParams,
) -> Result<DbHexDump, String> {
    let requested_length = req.length.clamp(MIN_HEX_LENGTH, MAX_HEX_LENGTH);
    let file = File::open(target_path)
        .map_err(|e| format!("打开数据库文件失败 {}: {e}", target_path.display()))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("读取文件元数据失败 {}: {e}", target_path.display()))?
        .len();

    let (page_size_words, valid_page_size) = read_header_page_size(target_path);
    let page_size_assumed = valid_page_size.is_none();
    let page_size_bytes = valid_page_size.unwrap_or(ASSUMED_PAGE_SIZE);
    let page_count = file_size / u64::from(page_size_bytes);

    let start_offset = if let Some(offset) = req.offset {
        offset
    } else if let Some(page) = req.page {
        u64::from(page) * u64::from(page_size_bytes)
    } else {
        0
    };

    if file_size > 0 && start_offset >= file_size {
        return Err(format!(
            "请求偏移 0x{start_offset:08x} ({start_offset}) 超出文件大小 {file_size} B (共 {page_count} 页)"
        ));
    }

    let to_read = if file_size == 0 {
        0
    } else {
        usize::try_from((file_size - start_offset).min(requested_length as u64))
            .unwrap_or(requested_length)
    };
    let slice = if to_read == 0 {
        Vec::new()
    } else {
        read_up_to(&file, start_offset, to_read)
            .map_err(|e| format!("读取二进制数据失败 {}: {e}", target_path.display()))?
    };

    let actual_length = slice.len();
    let truncated = start_offset + (actual_length as u64) < file_size;
    let computed_page = if actual_length > 0 || file_size == 0 {
        Some(
            req.page
                .filter(|_| req.offset.is_none())
                .unwrap_or_else(|| (start_offset / u64::from(page_size_bytes)) as u32),
        )
    } else {
        None
    };

    let first_words_be: Vec<String> = slice
        .chunks_exact(4)
        .take(4)
        .map(|w| {
            let val = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
            format!("0x{val:08x}")
        })
        .collect();

    let page_aligned = start_offset % u64::from(page_size_bytes) == 0;
    let page_type_be = if page_aligned && slice.len() >= 4 {
        Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    } else {
        None
    };
    let page_type_hex = page_type_be.map(|v| format!("0x{v:08x}"));

    let digest = Sha256::digest(&slice);
    let mut slice_sha256 = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(slice_sha256, "{b:02x}");
    }

    let lines = format_hex_lines(start_offset, &slice);
    let file_name = project_paths::logical_file_name(target_path)
        .unwrap_or_else(|| target_path.display().to_string());
    let file_path = target_path.display().to_string();
    let offset_hex = format!("0x{start_offset:08x}");

    let mut text = String::new();
    use std::fmt::Write;
    let _ = writeln!(text, "=== E3D Binary Hex Diagnostic ===");
    let _ = writeln!(
        text,
        "dbnum: {dbnum} | file: {file_name} | size: {file_size} B (0x{file_size:x})"
    );
    let page_label = computed_page
        .map(|p| format!("{p} / {page_count}"))
        .unwrap_or_else(|| "-".to_string());
    let words_label = page_size_words
        .map(|w| format!("{w} words"))
        .unwrap_or_else(|| "unreadable".to_string());
    let assumed_tag = if page_size_assumed { " [ASSUMED]" } else { "" };
    let _ = writeln!(
        text,
        "extent: {extent} | page: {page_label} | page_size: {page_size_bytes} B ({words_label}){assumed_tag}"
    );
    let end_offset = start_offset + actual_length as u64;
    let _ = writeln!(
        text,
        "range: 0x{start_offset:08x}..0x{end_offset:08x} ({actual_length} B) | sha256: {}",
        &slice_sha256[..16]
    );
    if let Some(pt) = page_type_be {
        let _ = writeln!(
            text,
            "page_type(BE): 0x{pt:08x} ({pt}) | first_words: {}",
            first_words_be.join(" ")
        );
    } else if !first_words_be.is_empty() {
        let _ = writeln!(text, "first_words(BE): {}", first_words_be.join(" "));
    }
    if let Some(loc) = req.auto_located_from.as_deref() {
        let _ = writeln!(text, "located_from: {loc}");
    }
    if let Some(reason) = req.reason.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = writeln!(text, "error: {reason}");
    }
    let _ = writeln!(
        text,
        "--------------------------------------------------------------------------------"
    );
    for line in &lines {
        let _ = writeln!(text, "{}  {}  |{}|", line.offset_hex, line.hex, line.ascii);
    }

    Ok(DbHexDump {
        dbnum,
        file_name,
        file_path,
        file_size,
        extent,
        page: computed_page,
        page_count,
        page_size_words,
        page_size_bytes,
        page_size_assumed,
        offset: start_offset,
        offset_hex,
        requested_length,
        actual_length,
        truncated,
        page_type_be,
        page_type_hex,
        first_words_be,
        slice_sha256,
        auto_located_from: req.auto_located_from,
        error_reason: req.reason,
        lines,
        text,
    })
}

/// 供 `batch_failure_log::to_record` 在失败落盘瞬间抓取 256 字节原始数据现场；尽力而为，不抛错。
pub(crate) fn capture_failure_hex_context(file_path: &str, reason: &str) -> Option<Value> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let primary = Path::new(trimmed);
    let loc = parse_error_location(reason);
    let extent = loc.as_ref().and_then(|l| l.extent).unwrap_or(1);
    let target = resolve_extent_path(primary, extent);
    let dump = inspect_file_hex(
        &target,
        0,
        extent,
        HexInspectParams {
            extent: Some(extent),
            page: loc.as_ref().and_then(|l| l.page),
            offset: loc.as_ref().and_then(|l| l.offset),
            length: FAILURE_CONTEXT_BYTES,
            reason: None,
            auto_located_from: loc.map(|l| l.label),
        },
    )
    .ok()?;

    Some(json!({
        "file_name": dump.file_name,
        "file_size": dump.file_size,
        "extent": dump.extent,
        "page": dump.page,
        "page_size_bytes": dump.page_size_bytes,
        "page_size_assumed": dump.page_size_assumed,
        "offset": dump.offset,
        "offset_hex": dump.offset_hex,
        "actual_length": dump.actual_length,
        "auto_located_from": dump.auto_located_from,
        "page_type_hex": dump.page_type_hex,
        "first_words_be": dump.first_words_be,
        "slice_sha256": dump.slice_sha256,
        "lines": dump.lines,
    }))
}

fn allowed_watch_roots(state: &AppState) -> Vec<PathBuf> {
    let mut dirs = project_paths::discovered_watch_dirs();
    if dirs.is_empty() {
        dirs = project_paths::plan_watch_dirs(&state.mgr.db_option).dirs();
    } else {
        for planned in project_paths::plan_watch_dirs(&state.mgr.db_option).dirs() {
            if !dirs.contains(&planned) {
                dirs.push(planned);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        if let Ok(canon) = std::fs::canonicalize(&dir)
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    out
}

pub(crate) fn verify_path_within_roots(target: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    if roots.is_empty() {
        return Err("没有配置已授权的数据库监控目录".to_string());
    }
    let canon = std::fs::canonicalize(target)
        .map_err(|e| format!("无法访问目标库文件 {}: {e}", target.display()))?;
    if !canon.is_file() {
        return Err(format!("目标路径不是常规文件: {}", canon.display()));
    }
    if !roots.iter().any(|root| canon.starts_with(root)) {
        return Err(format!("拒绝访问监控目录之外的文件: {}", canon.display()));
    }
    Ok(canon)
}

fn match_file_name_dbnum(file_name: &str, dbnum: u32) -> bool {
    let stem = file_name
        .rsplit_once('_')
        .map(|(head, suffix)| {
            if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                head
            } else {
                file_name
            }
        })
        .unwrap_or(file_name);
    let digits_start = stem.bytes().position(|b| b.is_ascii_digit());
    let Some(pos) = digits_start else {
        return false;
    };
    let (prefix, digits) = stem.split_at(pos);
    !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_alphabetic())
        && digits.parse::<u32>().ok() == Some(dbnum)
}

fn find_file_in_roots(roots: &[PathBuf], dbnum: u32, preferred_names: &[String]) -> Option<PathBuf> {
    for name in preferred_names {
        if name.trim().is_empty() {
            continue;
        }
        for root in roots {
            let candidate = root.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if match_file_name_dbnum(name, dbnum) {
                return Some(path);
            }
        }
    }
    None
}

async fn resolve_primary_and_reason(
    state: &AppState,
    roots: &[PathBuf],
    dbnum: u32,
) -> (Option<PathBuf>, Option<String>) {
    let recent = batch_failure_log::recent(
        &["batch_failure", "batch_park"],
        Some(&state.identity.project),
        Some(dbnum),
        5,
    );
    let mut found_path: Option<PathBuf> = None;
    let mut found_reason: Option<String> = None;
    if let Some(records) = recent.get("records").and_then(|v| v.as_array()) {
        for rec in records {
            if found_reason.is_none()
                && let Some(r) = rec
                    .get("reason")
                    .or_else(|| rec.get("last_reason"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            {
                found_reason = Some(r.to_string());
            }
            if found_path.is_none()
                && let Some(fp) = rec
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            {
                found_path = Some(PathBuf::from(fp));
            }
        }
    }

    let mut preferred_names = Vec::new();
    let ess = essential_data::health();
    if let Some(libs) = ess.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            if lib.get("dbnum").and_then(|v| v.as_u64()) == Some(u64::from(dbnum)) {
                if let Some(file) = lib.get("file").and_then(|v| v.as_str())
                    && !file.trim().is_empty()
                {
                    preferred_names.push(file.to_string());
                }
                if found_reason.is_none()
                    && let Some(reason) = lib.get("reason").and_then(|v| v.as_str())
                    && !reason.trim().is_empty()
                {
                    found_reason = Some(reason.to_string());
                }
            }
        }
    }

    if found_path.is_none()
        && let Ok(Ok(states)) =
            tokio::time::timeout(Duration::from_secs(3), DbnumState::list_registered_on(&SUL_DB)).await
    {
        for st in states {
            if st.dbnum == dbnum && !st.file_path.trim().is_empty() {
                found_path = Some(PathBuf::from(st.file_path));
                break;
            }
        }
    }

    if found_path.is_none() {
        found_path = find_file_in_roots(roots, dbnum, &preferred_names);
    }
    (found_path, found_reason)
}

/// `GET /api/v1/db-hex?dbnum=&extent=&page=&offset=&length=&reason=`
pub async fn db_hex(
    State(state): State<AppState>,
    Query(query): Query<DbHexQuery>,
) -> Result<Json<DbHexDump>, ApiError> {
    if query.dbnum == 0 {
        return Err(ApiError::bad_request("dbnum 必须为正整数"));
    }
    if query.extent == Some(0) {
        return Err(ApiError::bad_request("extent 必须大于或等于 1"));
    }
    let explicit_offset = match query.offset.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(parse_offset_param(raw).map_err(ApiError::bad_request)?)
        }
        _ => None,
    };

    let roots = allowed_watch_roots(&state);
    if roots.is_empty() {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "forbidden",
            "没有已配置的数据库监控目录，无法定位库文件",
        ));
    }

    let (primary_path, fallback_reason) =
        resolve_primary_and_reason(&state, &roots, query.dbnum).await;
    let Some(primary_path) = primary_path else {
        return Err(ApiError::not_found(format!(
            "未在监控目录与失败账本中找到 dbnum={} 对应的数据库文件",
            query.dbnum
        )));
    };

    let effective_reason = query
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_reason);

    let auto_loc = if query.extent.is_none() && query.page.is_none() && explicit_offset.is_none() {
        effective_reason.as_deref().and_then(parse_error_location)
    } else {
        None
    };

    let target_extent = query
        .extent
        .or_else(|| auto_loc.as_ref().and_then(|l| l.extent))
        .unwrap_or(1);
    let target_page = query
        .page
        .or_else(|| auto_loc.as_ref().and_then(|l| l.page));
    let target_offset = explicit_offset.or_else(|| auto_loc.as_ref().and_then(|l| l.offset));
    let auto_located_from = auto_loc.map(|l| l.label);

    let candidate_path = resolve_extent_path(&primary_path, target_extent);
    let target_canon = if candidate_path.exists() {
        verify_path_within_roots(&candidate_path, &roots).map_err(|msg| {
            let status = if msg.starts_with("拒绝访问") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::NOT_FOUND
            };
            ApiError::coded(status, "forbidden_or_missing", msg)
        })?
    } else {
        return Err(ApiError::not_found(format!(
            "extent {target_extent} 对应文件不存在: {}",
            candidate_path.display()
        )));
    };

    let length = query.length.unwrap_or(DEFAULT_HEX_LENGTH);
    let dbnum = query.dbnum;
    let dump = tokio::task::spawn_blocking(move || {
        inspect_file_hex(
            &target_canon,
            dbnum,
            target_extent,
            HexInspectParams {
                extent: Some(target_extent),
                page: target_page,
                offset: target_offset,
                length,
                reason: effective_reason,
                auto_located_from,
            },
        )
    })
    .await
    .map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("{e}")))?
    .map_err(ApiError::bad_request)?;

    Ok(Json(dump))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn parse_error_location_handles_e3d_io_messages() {
        let loc = parse_error_location(
            "首次按需初始化失败: 遍历 ams5100_0001 的会话链失败: extent 1 page 47 is page type 4294967295, not a session page (type 3)",
        )
        .unwrap();
        assert_eq!(loc.extent, Some(1));
        assert_eq!(loc.page, Some(47));
        assert_eq!(loc.offset, None);

        let loc2 = parse_error_location("extent 2 page 9 is out of range").unwrap();
        assert_eq!(loc2.extent, Some(2));
        assert_eq!(loc2.page, Some(9));

        // 避开 "page type 3" 的误命中，精准取 claim page 12
        let loc3 = parse_error_location("page type 3 header bad at page 12").unwrap();
        assert_eq!(loc3.extent, Some(1));
        assert_eq!(loc3.page, Some(12));

        let loc4 = parse_error_location("bad magic at offset 0x17800").unwrap();
        assert_eq!(loc4.offset, Some(0x17800));

        let loc5 = parse_error_location("SYS 文件解析失败: page_size=0").unwrap();
        assert_eq!(loc5.extent, Some(1));
        assert_eq!(loc5.page, Some(0));
        assert_eq!(loc5.offset, Some(0));
    }

    #[test]
    fn format_hex_lines_groups_four_byte_dabacon_words() {
        let mut bytes = vec![0xff, 0x00, 0x41, 0x42, 0x43, 0x44, 0x01, 0x02];
        bytes.extend_from_slice(&[0x10, 0x20, 0x30, 0x40, 0x5a, 0x59, 0x58, 0x7f, 0xaa, 0xbb]);
        let lines = format_hex_lines(0x17800, &bytes);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].offset_hex, "00017800");
        assert_eq!(
            lines[0].hex,
            "ff 00 41 42  43 44 01 02  10 20 30 40  5a 59 58 7f"
        );
        assert_eq!(lines[0].ascii, "..ABCD... 0@ZYX.");
        assert_eq!(lines[1].offset_hex, "00017810");
        assert!(lines[1].hex.starts_with("aa bb"));
        assert_eq!(lines[1].ascii, "..");
    }

    #[test]
    fn inspect_file_hex_reads_page_and_fallback_header_and_guards_roots() {
        let tmp = TempDir::new().unwrap();
        let watch = tmp.path().join("watch");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let primary = watch.join("ams5100_0001");
        let mut data = vec![0u8; 50 * 2048];
        // +0x34 = 512 words (2048 B page)
        data[0x34..0x38].copy_from_slice(&512u32.to_be_bytes());
        // Corrupt page 47 (0x17800) with 0xFF
        let p47 = 47 * 2048;
        for b in &mut data[p47..p47 + 64] {
            *b = 0xFF;
        }
        std::fs::write(&primary, &data).unwrap();

        let dump = inspect_file_hex(
            &primary,
            5100,
            1,
            HexInspectParams {
                extent: Some(1),
                page: Some(47),
                offset: None,
                length: 64,
                reason: Some("extent 1 page 47 is page type 4294967295".into()),
                auto_located_from: Some("extent 1 page 47".into()),
            },
        )
        .unwrap();
        assert_eq!(dump.page, Some(47));
        assert_eq!(dump.page_size_bytes, 2048);
        assert!(!dump.page_size_assumed);
        assert_eq!(dump.offset, 0x17800);
        assert_eq!(dump.offset_hex, "0x00017800");
        assert_eq!(dump.page_type_hex.as_deref(), Some("0xffffffff"));
        assert!(dump.lines[0].hex.starts_with("ff ff ff ff"));
        assert!(dump.text.contains("00017800  ff ff ff ff"));

        // Sibling _0002 resolution
        let ext2 = resolve_extent_path(&primary, 2);
        assert_eq!(ext2, watch.join("ams5100_0002"));

        // Corrupted header falls back to ASSUMED_PAGE_SIZE (2048)
        let bad_hdr = watch.join("ams5101_0001");
        let mut f = File::create(&bad_hdr).unwrap();
        f.write_all(&vec![0xFFu8; 4096]).unwrap();
        let bad_dump = inspect_file_hex(
            &bad_hdr,
            5101,
            1,
            HexInspectParams {
                extent: Some(1),
                page: Some(1),
                offset: None,
                length: 32,
                reason: None,
                auto_located_from: None,
            },
        )
        .unwrap();
        assert!(bad_dump.page_size_assumed);
        assert_eq!(bad_dump.page_size_bytes, 2048);
        assert_eq!(bad_dump.offset, 2048);

        // Path guard rejects outside files
        let secret = outside.join("secret.bin");
        std::fs::write(&secret, b"topsecret").unwrap();
        let watch_canon = std::fs::canonicalize(&watch).unwrap();
        assert!(verify_path_within_roots(&primary, &[watch_canon.clone()]).is_ok());
        assert!(verify_path_within_roots(&secret, &[watch_canon]).is_err());
    }
}
