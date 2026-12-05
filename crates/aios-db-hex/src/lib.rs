//! E3D \u{5E93}\u{6587}\u{4EF6}\u{4E8C}\u{8FDB}\u{5236} Hex \u{8BCA}\u{65AD}\u{7684}\u{6838}\u{5FC3}\u{903B}\u{8F91}\u{FF08}\u{4E0D}\u{4F9D}\u{8D56} http_api \u{7279}\u{6027}\u{FF0C}console \u{6784}\u{5EFA}\u{540C}\u{6837}\u{53EF}\u{7528}\u{FF09}\u{3002}
//!
//! \u{5185}\u{7F51}\u{73B0}\u{573A}\u{5E38}\u{5E38}\u{53EA}\u{80FD}\u{62CD}\u{7167}\u{3001}\u{4E0D}\u{80FD}\u{5BFC}\u{51FA}\u{6587}\u{4EF6}\u{3002}\u{8FD9}\u{91CC}\u{628A}\u{4E00}\u{6BB5}\u{5B57}\u{8282}\u{6392}\u{6210}\u{4FBF}\u{4E8E}\u{62CD}\u{7167}\u{3001}\u{4FBF}\u{4E8E}\u{6284}\u{56DE}\u{7684}\u{6837}\u{5B50}\u{FF1A}
//!
//! - \u{9876}\u{90E8}\u{4E00}\u{884C}\u{8BCA}\u{65AD}\u{7801}\u{FF08}HX1 db.. e.. p.. @\u{504F}\u{79FB}+\u{957F}\u{5EA6} t=\u{9875}\u{7C7B}\u{578B} s=\u{6458}\u{8981} k=\u{6821}\u{9A8C}\u{FF09}\u{FF0C}\u{4E00}\u{884C}\u{5B57}\u{5C31}\u{80FD}\u{5B9A}\u{4F4D}\u{6587}\u{4EF6}\u{548C}\u{9875}\u{FF1B}
//! - \u{6BCF}\u{884C} 16 \u{5B57}\u{8282}\u{5E26} CRC-8\u{FF0C}\u{7167}\u{7247}\u{6284}\u{56DE}\u{65F6}\u{80FD}\u{9010}\u{884C}\u{53D1}\u{73B0}\u{6284}\u{9519}\u{7684}\u{5B57}\u{FF1B}
//! - \u{53EF}\u{7591}\u{5B57}\u{8282}\u{7ED9}\u{51FA}\u{9AD8}\u{4EAE}\u{533A}\u{95F4}\u{FF0C}\u{9875}\u{5934}\u{5DF2}\u{77E5}\u{5B57}\u{6BB5}\u{9010}\u{4E2A}\u{89E3}\u{7801}\u{FF1B}
//! - parse_transcript \u{628A}\u{6284}\u{56DE}\u{7684}\u{6587}\u{672C}\u{8FD8}\u{539F}\u{6210}\u{5B57}\u{8282}\u{FF0C}\u{4F9B}\u{672C}\u{5730}\u{590D}\u{73B0}\u{FF08}examples/hex_replay.rs\u{FF09}\u{3002}
//!
//! \u{9875}\u{5934}\u{53EA}\u{89E3}\u{7801}\u{672C}\u{4ED3}\u{4E0E} e3d-io \u{5DF2}\u{7ECF}\u{786E}\u{8BA4}\u{8FC7}\u{7684}\u{4F4D}\u{7F6E}\u{FF0C}\u{6BCF}\u{4E2A}\u{5B57}\u{6BB5}\u{90FD}\u{5E26} source\u{FF0C}\u{4E0D}\u{786E}\u{5B9A}\u{7684}\u{5B57}\u{6BB5}\u{4E0D}\u{89E3}\u{3002}

use std::fmt::Write as _;
use std::fs::File;
use std::path::{Path, PathBuf};

use pretty_hex::{HexConfig, config_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn logical_file_name(path: &Path) -> Option<String> {
    path.to_string_lossy()
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .map(str::to_string)
}

pub const DEFAULT_HEX_LENGTH: usize = 512;
pub const MIN_HEX_LENGTH: usize = 16;
pub const MAX_HEX_LENGTH: usize = 4096;
pub const ASSUMED_PAGE_SIZE: u32 = 2048;
const HEADER_PROBE_BYTES: usize = 0x40;
const PAGE_SIZE_WORD_OFFSET: usize = 0x34;
pub const FAILURE_CONTEXT_BYTES: usize = 256;

/// \u{9875} 0 \u{63CF}\u{8FF0}\u{9875}\u{FF08}e3d-io meta::descriptor\u{FF1A}+0x00 \u{4E3A} 0\u{FF09}\u{3002}
pub const PAGE_TYPE_DESCRIPTOR: u32 = 0;
/// \u{4F1A}\u{8BDD}\u{9875}\u{FF08}e3d-io error.rs\u{FF1A}not a session page (type 3)\u{FF09}\u{3002}
pub const PAGE_TYPE_SESSION: u32 = 3;
/// \u{8868} / \u{7D22}\u{5F15}\u{9875}\u{FF08}e3d-io examples/index_layout_probe.rs\u{FF1A}INDEX_PAGE_TYPE = 5\u{FF09}\u{3002}
pub const PAGE_TYPE_TABLE: u32 = 5;
/// \u{6574}\u{5B57} 0xFF\u{FF1A}\u{672A}\u{5199}\u{5165}\u{6216}\u{88AB}\u{8986}\u{76D6}\u{3002}
pub const PAGE_TYPE_UNWRITTEN: u32 = 0xffff_ffff;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorLocation {
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<u64>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HexLine {
    pub offset: u64,
    pub offset_hex: String,
    pub hex: String,
    pub ascii: String,
    /// \u{672C}\u{884C}\u{539F}\u{59CB}\u{5B57}\u{8282}\u{7684} CRC-8\u{FF08}\u{591A}\u{9879}\u{5F0F} 0x07\u{FF0C}\u{521D}\u{503C} 0\u{FF09}\u{FF0C}\u{4E24}\u{4F4D}\u{5C0F}\u{5199}\u{5341}\u{516D}\u{8FDB}\u{5236}\u{3002}
    pub crc8: String,
}

/// \u{4E00}\u{6BB5}\u{503C}\u{5F97}\u{5728}\u{7167}\u{7247}\u{4E0A}\u{4E00}\u{773C}\u{770B}\u{5230}\u{7684}\u{5B57}\u{8282}\u{FF08}\u{6587}\u{4EF6}\u{5185}\u{7EDD}\u{5BF9}\u{504F}\u{79FB}\u{FF09}\u{3002}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HexHighlight {
    pub offset: u64,
    pub len: u32,
    pub why: String,
}

/// \u{9875}\u{5934}\u{91CC}\u{4E00}\u{4E2A}\u{5DF2}\u{786E}\u{8BA4}\u{542B}\u{4E49}\u{7684}\u{5927}\u{7AEF}\u{5B57}\u{3002}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderField {
    /// \u{6587}\u{4EF6}\u{5185}\u{7EDD}\u{5BF9}\u{504F}\u{79FB}\u{3002}
    pub offset: u64,
    /// \u{9875}\u{5185}\u{76F8}\u{5BF9}\u{504F}\u{79FB}\u{FF0C}\u{5F62}\u{5982} +0x1c\u{3002}
    pub rel: String,
    pub name: String,
    pub value: u32,
    pub value_hex: String,
    pub note: Option<String>,
    /// \u{8FD9}\u{4E2A}\u{4F4D}\u{7F6E}\u{7684}\u{542B}\u{4E49}\u{51FA}\u{81EA}\u{54EA}\u{91CC}\u{3002}
    pub source: String,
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
    /// \u{9875}\u{7C7B}\u{578B}\u{7684}\u{4E2D}\u{6587}\u{8BF4}\u{660E}\u{FF1B}\u{5207}\u{7247}\u{4E0D}\u{5728}\u{9875}\u{9996}\u{65F6}\u{4E3A} None\u{3002}
    pub page_kind: Option<String>,
    pub first_words_be: Vec<String>,
    pub slice_sha256: String,
    /// \u{9876}\u{90E8}\u{4E00}\u{884C}\u{8BCA}\u{65AD}\u{7801}\u{FF0C}\u{672B}\u{5C3E} k= \u{662F}\u{5B83}\u{81EA}\u{8EAB}\u{7684} CRC-8\u{3002}
    pub diag_code: String,
    pub highlights: Vec<HexHighlight>,
    pub header_fields: Vec<HeaderField>,
    pub auto_located_from: Option<String>,
    pub error_reason: Option<String>,
    pub lines: Vec<HexLine>,
    pub text: String,
    pub source: HexSource,
    /// 按哪条失败记录打开的（`batch_failure_log` 记录的 `id`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_id: Option<String>,
    /// 这段字节保存的时刻（那条记录的 `at`，RFC 3339）；只有 `Captured` 有。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<String>,
    /// 给人看的一句话，例如那条记录没存字节、给的是当前文件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 这份字节是失败落盘那一刻保存的，还是现在磁盘上的文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HexSource {
    Captured,
    Current,
}

#[derive(Debug, Clone, Default)]
pub struct HexInspectParams {
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<u64>,
    pub length: usize,
    pub reason: Option<String>,
    pub auto_located_from: Option<String>,
    /// \u{9519}\u{8BEF}\u{539F}\u{8BDD}\u{91CC}\u{6307}\u{5411}\u{7684}\u{504F}\u{79FB}\u{FF08}\u{5373}\u{4F7F}\u{663E}\u{793A}\u{8D77}\u{70B9}\u{662F}\u{9875}\u{9996}\u{FF0C}\u{4E5F}\u{8981}\u{628A}\u{5B83}\u{9AD8}\u{4EAE}\u{FF09}\u{3002}
    pub error_offset: Option<u64>,
}

/// CRC-8\u{FF08}\u{591A}\u{9879}\u{5F0F} 0x07\u{FF0C}\u{521D}\u{503C} 0\u{FF0C}\u{4E0D}\u{53CD}\u{5C04}\u{FF09}\u{3002}\u{5BF9} ASCII \u{7684} 123456789 \u{7ED3}\u{679C}\u{662F} 0xF4\u{3002}
pub fn crc8(bytes: &[u8]) -> u8 {
    // crc-catalog 的 CRC_8_SMBUS：poly 0x07, init 0, refin/refout false, xorout 0, check 0xf4。
    const CRC8: crc::Crc<u8> = crc::Crc::<u8>::new(&crc::CRC_8_SMBUS);
    CRC8.checksum(bytes)
}

pub fn parse_offset_param(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("offset \u{4E0D}\u{80FD}\u{4E3A}\u{7A7A}".to_string());
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return Err(format!("offset \u{5341}\u{516D}\u{8FDB}\u{5236}\u{683C}\u{5F0F}\u{975E}\u{6CD5}: {trimmed}"));
        }
        u64::from_str_radix(hex, 16).map_err(|_| format!("offset \u{5341}\u{516D}\u{8FDB}\u{5236}\u{683C}\u{5F0F}\u{975E}\u{6CD5}: {trimmed}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| format!("offset \u{6570}\u{5B57}\u{683C}\u{5F0F}\u{975E}\u{6CD5}: {trimmed}"))
    }
}

/// \u{4ECE}\u{9519}\u{8BEF}\u{539F}\u{8BDD}\u{91CC}\u{81EA}\u{52A8}\u{63D0}\u{53D6}\u{51FA}\u{95EE}\u{9898}\u{7684} extent / \u{7269}\u{7406}\u{9875} / \u{504F}\u{79FB}\u{3002}
///
/// \u{539F}\u{8BDD}\u{91CC}\u{5355}\u{72EC}\u{51FA}\u{73B0}\u{8FC7} extent N\u{FF08}\u{4E0D}\u{7D27}\u{6328}\u{7740} page\u{FF09}\u{65F6}\u{FF0C}\u{540E}\u{9762}\u{51E0}\u{79CD}\u{5B9A}\u{4F4D}\u{90FD}\u{6CBF}\u{7528}\u{8FD9}\u{4E2A} extent\u{FF0C}
/// \u{4E0D}\u{518D}\u{4E00}\u{5F8B}\u{5F53}\u{6210} extent 1\u{3002}
pub fn parse_error_location(reason: &str) -> Option<ErrorLocation> {
    let lower = reason.to_ascii_lowercase();

    // 1. extent <u16> page <u32>\u{FF08}e3d-io::PageId \u{7684}\u{6807}\u{51C6}\u{5C55}\u{793A}\u{FF09}
    if let Some((ext, page)) = find_extent_page(&lower) {
        return Some(ErrorLocation {
            extent: Some(ext),
            page: Some(page),
            offset: None,
            label: format!("extent {ext} page {page}"),
        });
    }

    let extent = find_extent_any(&lower);
    let ext_label = |tail: String| match extent {
        Some(e) if e != 1 => format!("extent {e} {tail}"),
        _ => tail,
    };

    // 2. \u{5355}\u{72EC}\u{7684} page <u32>\u{FF0C}\u{907F}\u{5F00} page type / page size / page count
    if let Some(page) = find_standalone_page(&lower) {
        return Some(ErrorLocation {
            extent: Some(extent.unwrap_or(1)),
            page: Some(page),
            offset: None,
            label: ext_label(format!("page {page}")),
        });
    }

    // 3. offset 0x... / offset <dec> / \u{504F}\u{79FB} 0x...
    if let Some(offset) = find_offset_token(reason, &lower) {
        return Some(ErrorLocation {
            extent: Some(extent.unwrap_or(1)),
            page: None,
            offset: Some(offset),
            label: ext_label(format!("offset 0x{offset:08x}")),
        });
    }

    // 4. \u{6587}\u{4EF6}\u{5934}\u{635F}\u{574F}\u{7C7B}\u{9519}\u{8BEF}\u{FF1A}\u{6587}\u{4EF6}\u{5934}\u{53EA}\u{5728}\u{7B2C}\u{4E00}\u{4E2A} extent \u{7684} page 0\u{3002}
    if lower.contains("header")
        || lower.contains("page_size")
        || reason.contains("\u{6587}\u{4EF6}\u{5934}")
        || reason.contains("SYS \u{6587}\u{4EF6}\u{89E3}\u{6790}\u{5931}\u{8D25}")
        || reason.contains("\u{9875}\u{5927}\u{5C0F}")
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

/// at \u{4E4B}\u{524D}\u{662F}\u{4E0D}\u{662F}\u{8BCD}\u{7684}\u{8FB9}\u{754C}\u{FF08}\u{884C}\u{9996}\u{3001}\u{6216}\u{524D}\u{4E00}\u{4E2A}\u{5B57}\u{8282}\u{4E0D}\u{662F}\u{5B57}\u{6BCD}\u{6570}\u{5B57}\u{4E0B}\u{5212}\u{7EBF}\u{FF09}\u{3002}\u{591A}\u{5B57}\u{8282}\u{5B57}\u{7B26}\u{7684}\u{5C3E}\u{5B57}\u{8282} >= 0x80\u{FF0C}\u{7B97}\u{8FB9}\u{754C}\u{3002}
fn at_word_start(s: &str, at: usize) -> bool {
    at == 0 || {
        let b = s.as_bytes()[at - 1];
        !(b.is_ascii_alphanumeric() || b == b'_')
    }
}

fn find_extent_page(lower: &str) -> Option<(u16, u32)> {
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("extent") {
        let kw_start = search_from + rel;
        let pos = kw_start + "extent".len();
        search_from = pos;
        if !at_word_start(lower, kw_start) {
            continue;
        }
        let Some((ext_val, after_ext)) = parse_leading_u64_after_sep(&lower[pos..], false) else {
            continue;
        };
        let Ok(ext) = u16::try_from(ext_val) else {
            continue;
        };
        if ext == 0 {
            continue;
        }
        let Some(after_page_kw) = after_ext.trim_start().strip_prefix("page") else {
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

fn find_extent_any(lower: &str) -> Option<u16> {
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("extent") {
        let kw_start = search_from + rel;
        let pos = kw_start + "extent".len();
        search_from = pos;
        if !at_word_start(lower, kw_start) {
            continue;
        }
        if let Some((v, _)) = parse_leading_u64_after_sep(&lower[pos..], false)
            && let Ok(ext) = u16::try_from(v)
            && ext != 0
        {
            return Some(ext);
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
        if !at_word_start(lower, kw_start) {
            continue;
        }
        if let Some((page_val, _)) = parse_leading_u64_after_sep(&lower[kw_end..], false)
            && let Ok(page) = u32::try_from(page_val)
        {
            return Some(page);
        }
    }
    None
}

fn find_offset_token(raw: &str, lower: &str) -> Option<u64> {
    for kw in ["offset", "\u{504F}\u{79FB}"] {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let kw_start = search_from + rel;
            let pos = kw_start + kw.len();
            search_from = pos;
            // page_offset 3 / xoffset \u{4E0D}\u{662F}\u{504F}\u{79FB}\u{672C}\u{8EAB}\u{3002}
            if !at_word_start(lower, kw_start) {
                continue;
            }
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
    // \u{53EA}\u{63A5}\u{53D7}\u{7A7A}\u{683C}\u{3001}\u{5192}\u{53F7}\u{3001}\u{7B49}\u{53F7}\u{4F5C}\u{4E3A}\u{5206}\u{9694}\u{7B26}\u{FF0C}\u{907F}\u{514D} page type 3 \u{8BEF}\u{5339}\u{914D}\u{3002}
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
        let n = slice[2..].bytes().take_while(u8::is_ascii_hexdigit).count();
        if n == 0 {
            return None;
        }
        let val = u64::from_str_radix(&slice[2..2 + n], 16).ok()?;
        return Some((val, &slice[2 + n..]));
    }
    let n = slice.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return None;
    }
    let val = slice[..n].parse::<u64>().ok()?;
    Some((val, &slice[n..]))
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

/// \u{6587}\u{4EF6}\u{5934} +0x34 \u{7684}\u{9875}\u{5927}\u{5C0F}\u{5B57}\u{FF08}\u{5355}\u{4F4D}\u{FF1A}4 \u{5B57}\u{8282}\u{5B57}\u{FF09}\u{3002}\u{8FD4}\u{56DE}\u{FF08}\u{539F}\u{503C}\u{FF0C}\u{5408}\u{6CD5}\u{65F6}\u{7684}\u{5B57}\u{8282}\u{6570}\u{FF09}\u{3002}
fn read_header_page_size(file: &File) -> (Option<u32>, Option<u32>) {
    let Ok(hdr) = read_up_to(file, 0, HEADER_PROBE_BYTES) else {
        return (None, None);
    };
    let Some(words) = be32(&hdr, PAGE_SIZE_WORD_OFFSET) else {
        return (None, None);
    };
    (Some(words), valid_page_size_bytes(words))
}

fn valid_page_size_bytes(words: u32) -> Option<u32> {
    words
        .checked_mul(4)
        .filter(|&b| (128..=65_536).contains(&b) && b.is_power_of_two())
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at + 4)
        .map(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]))
}

pub fn resolve_extent_path(primary: &Path, requested_extent: u16) -> PathBuf {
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

/// \u{4EE5} 4 \u{5B57}\u{8282}\u{FF08}Dabacon \u{5927}\u{7AEF}\u{5B57}\u{FF09}\u{4E3A}\u{5355}\u{4F4D}\u{5206}\u{7EC4}\u{683C}\u{5F0F}\u{5316} xxd \u{98CE}\u{683C}\u{5341}\u{516D}\u{8FDB}\u{5236}\u{884C}\u{FF0C}\u{6BCF}\u{884C}\u{5E26} CRC-8\u{3002}
pub fn format_hex_lines(base_offset: u64, bytes: &[u8]) -> Vec<HexLine> {
    // 十六进制与 ASCII 列都交给 pretty-hex：每字节两位小写，4 字节一组、组间两个空格；
    // 不可打印字节（非 0x20..=0x7e）显示为 '.'。width 为 0 表示不带地址前缀、不换行。
    const ROW_HEX: HexConfig = HexConfig {
        title: false,
        ascii: false,
        width: 0,
        group: 4,
        chunk: 1,
        max_bytes: usize::MAX,
        display_offset: 0,
    };
    // 满 16 字节时十六进制列宽：32 位数字 + 12 个单空格 + 3 个双空格；不满的末行用空格补齐。
    const ROW_HEX_WIDTH: usize = 50;

    let mut lines = Vec::with_capacity(bytes.len().div_ceil(16));
    for (row_idx, chunk) in bytes.chunks(16).enumerate() {
        let offset = base_offset + (row_idx as u64) * 16;
        let hex_only = config_hex(&chunk, ROW_HEX);
        // 开 ascii 时输出为「十六进制 + 三个空格 + ASCII」，按十六进制部分的长度切出 ASCII 列。
        let with_ascii = config_hex(&chunk, HexConfig { ascii: true, ..ROW_HEX });
        let ascii = with_ascii.get(hex_only.len() + 3..).unwrap_or_default().to_string();
        let hex = format!("{hex_only:<ROW_HEX_WIDTH$}");
        lines.push(HexLine {
            offset,
            offset_hex: format!("{offset:08x}"),
            hex,
            ascii,
            crc8: format!("{:02x}", crc8(chunk)),
        });
    }
    lines
}

pub fn page_kind_label(page: Option<u32>, page_type: u32) -> String {
    match page_type {
        PAGE_TYPE_DESCRIPTOR if page == Some(0) => "\u{63CF}\u{8FF0}\u{9875}\u{FF08}\u{6587}\u{4EF6}\u{5934}\u{FF0C}page 0\u{FF09}".to_string(),
        PAGE_TYPE_DESCRIPTOR => "\u{5168}\u{96F6}\u{7C7B}\u{578B}\u{5B57}\u{FF08}\u{672A}\u{5199}\u{5165}\u{6216}\u{88AB}\u{6E05}\u{96F6}\u{FF1F}\u{FF09}".to_string(),
        PAGE_TYPE_SESSION => "\u{4F1A}\u{8BDD}\u{9875}\u{FF08}type 3\u{FF09}".to_string(),
        PAGE_TYPE_TABLE => "\u{8868} / \u{7D22}\u{5F15}\u{9875}\u{FF08}type 5\u{FF09}".to_string(),
        PAGE_TYPE_UNWRITTEN => "\u{5168} FF\u{FF08}\u{672A}\u{5199}\u{5165}\u{6216}\u{88AB}\u{8986}\u{76D6}\u{FF09}".to_string(),
        other => format!("\u{672A}\u{77E5}\u{9875}\u{7C7B}\u{578B} {other}"),
    }
}

fn header_field(base: u64, rel: usize, name: &str, value: u32, note: Option<String>, source: &str) -> HeaderField {
    HeaderField {
        offset: base + rel as u64,
        rel: format!("+0x{rel:02x}"),
        name: name.to_string(),
        value,
        value_hex: format!("0x{value:08x}"),
        note,
        source: source.to_string(),
    }
}

/// \u{89E3}\u{7801}\u{9875}\u{9996}\u{5DF2}\u{786E}\u{8BA4}\u{542B}\u{4E49}\u{7684}\u{5B57}\u{3002}\u{5207}\u{7247}\u{4E0D}\u{5728}\u{9875}\u{9996}\u{65F6}\u{4EC0}\u{4E48}\u{4E5F}\u{4E0D}\u{89E3}\u{FF08}\u{4F4D}\u{7F6E}\u{4E0D}\u{5BF9}\u{FF0C}\u{89E3}\u{51FA}\u{6765}\u{53EA}\u{4F1A}\u{8BEF}\u{5BFC}\u{FF09}\u{3002}
pub fn decode_page_header(
    page: Option<u32>,
    base: u64,
    slice: &[u8],
    page_size_bytes: u32,
) -> Vec<HeaderField> {
    if base % u64::from(page_size_bytes) != 0 {
        return Vec::new();
    }
    let Some(ty) = be32(slice, 0) else {
        return Vec::new();
    };
    let mut out = vec![header_field(
        base,
        0x00,
        "page_type",
        ty,
        Some(page_kind_label(page, ty)),
        "e3d-io meta::descriptor / error.rs NotASessionPage",
    )];
    let mut push = |rel: usize, name: &str, note: Option<String>, source: &str| {
        if let Some(v) = be32(slice, rel) {
            out.push(header_field(base, rel, name, v, note, source));
        }
    };
    if page == Some(0) {
        push(0x28, "latest_session_page", None, "data_to_file/modify/modify.rs:585 old_file[40..44]");
        let note = be32(slice, PAGE_SIZE_WORD_OFFSET).map(|w| match valid_page_size_bytes(w) {
            Some(b) => format!("{b} B / \u{9875}"),
            None => "\u{975E}\u{6CD5}\u{FF1A}\u{4E0D}\u{662F} 128..=65536 \u{4E4B}\u{95F4}\u{7684} 2 \u{7684}\u{5E42}\u{5B57}\u{8282}\u{6570}".to_string(),
        });
        push(PAGE_SIZE_WORD_OFFSET, "page_size_words", note, "db_hex_inspect::read_header_page_size");
    } else if ty == PAGE_TYPE_SESSION {
        push(0x04, "prev_session_page", None, "data_to_file/modify/session_page.rs:43");
        push(0x1c, "index_root_page", None, "e3d-io examples/data_table_tree_probe.rs\u{FF08}0x1C\u{FF09}");
        push(0x24, "claim_page", None, "data_to_file/modify/session_page.rs:56 [36..40]");
    }
    out
}

/// \u{7B97}\u{51FA}\u{7167}\u{7247}\u{4E0A}\u{9700}\u{8981}\u{4E00}\u{773C}\u{770B}\u{5230}\u{7684}\u{5B57}\u{8282}\u{533A}\u{95F4}\u{3002}
fn compute_highlights(
    page: Option<u32>,
    start: u64,
    slice: &[u8],
    page_size_bytes: u32,
    page_size_assumed: bool,
    reason: Option<&str>,
    error_offset: Option<u64>,
) -> Vec<HexHighlight> {
    let mut out = Vec::new();
    let aligned = start % u64::from(page_size_bytes) == 0;
    if aligned && let Some(ty) = be32(slice, 0) {
        let wants_session = reason.is_some_and(|r| r.to_ascii_lowercase().contains("not a session page"));
        let err_page = reason.and_then(parse_error_location).and_then(|l| l.page);
        let expects_session =
            wants_session && page != Some(0) && err_page.is_none_or(|p| Some(p) == page);
        let suspicious = ty == PAGE_TYPE_UNWRITTEN
            || (ty == PAGE_TYPE_DESCRIPTOR && page != Some(0))
            || ![PAGE_TYPE_DESCRIPTOR, PAGE_TYPE_SESSION, PAGE_TYPE_TABLE].contains(&ty)
            || (expects_session && ty != PAGE_TYPE_SESSION);
        if suspicious {
            let run = slice.iter().take_while(|&&b| b == 0xff).count();
            if ty == PAGE_TYPE_UNWRITTEN && run > 4 {
                out.push(HexHighlight {
                    offset: start,
                    len: run as u32,
                    why: format!("\u{9875}\u{9996}\u{8D77}\u{8FDE}\u{7EED} {run} \u{5B57}\u{8282} 0xFF\u{FF08}\u{9875}\u{7C7B}\u{578B}\u{5B57} 0xffffffff\u{FF09}"),
                });
            } else {
                out.push(HexHighlight {
                    offset: start,
                    len: 4,
                    why: format!("\u{9875}\u{7C7B}\u{578B}\u{5B57} 0x{ty:08x}\u{FF1A}{}", page_kind_label(page, ty)),
                });
            }
        }
    }
    if start == 0 && page_size_assumed && slice.len() >= PAGE_SIZE_WORD_OFFSET + 4 {
        out.push(HexHighlight {
            offset: PAGE_SIZE_WORD_OFFSET as u64,
            len: 4,
            why: "\u{6587}\u{4EF6}\u{5934} +0x34 \u{9875}\u{5927}\u{5C0F}\u{5B57}\u{975E}\u{6CD5}\u{FF0C}\u{5DF2}\u{6309} 2048 B \u{5047}\u{5B9A}".to_string(),
        });
    }
    let end = start + slice.len() as u64;
    if let Some(o) = error_offset
        && o >= start
        && o < end
    {
        let at = (o & !3).max(start);
        if !out.iter().any(|h| h.offset <= at && at < h.offset + u64::from(h.len)) {
            out.push(HexHighlight {
                offset: at,
                len: 4.min((end - at) as u32),
                why: format!("\u{9519}\u{8BEF}\u{539F}\u{8BDD}\u{6307}\u{5411}\u{7684}\u{504F}\u{79FB} 0x{o:08x}"),
            });
        }
    }
    out
}

/// \u{9876}\u{90E8}\u{90A3}\u{4E00}\u{884C}\u{8BCA}\u{65AD}\u{7801}\u{3002}\u{6284}\u{9519}\u{4EFB}\u{4F55}\u{4E00}\u{4E2A}\u{5B57}\u{FF0C}\u{672B}\u{5C3E} k= \u{90FD}\u{5BF9}\u{4E0D}\u{4E0A}\u{3002}
pub fn build_diag_code(
    dbnum: u32,
    extent: u16,
    page: Option<u32>,
    start: u64,
    len: usize,
    page_type: Option<u32>,
    sha256_hex: &str,
) -> String {
    let page = page.map_or_else(|| "-".to_string(), |p| p.to_string());
    let ty = page_type.map_or_else(|| "-".to_string(), |t| format!("{t:08x}"));
    let sha = sha256_hex.get(..8).unwrap_or(sha256_hex);
    let mut code = format!("HX1 db{dbnum} e{extent} p{page} @{start:08x}+{len:04x} t={ty} s={sha}");
    let k = crc8(code.as_bytes());
    let _ = write!(code, " k={k:02x}");
    code
}

/// \u{6284}\u{56DE}\u{6765}\u{7684}\u{8BCA}\u{65AD}\u{7801}\u{81EA}\u{8EAB}\u{6821}\u{9A8C}\u{5BF9}\u{4E0D}\u{5BF9}\u{FF1B}\u{683C}\u{5F0F}\u{4E0D}\u{5BF9}\u{8FD4}\u{56DE} None\u{3002}
pub fn verify_diag_code(code: &str) -> Option<bool> {
    let (body, k) = code.trim().rsplit_once(" k=")?;
    let k = u8::from_str_radix(k.trim(), 16).ok()?;
    Some(crc8(body.as_bytes()) == k)
}

pub fn inspect_file_hex(
    target_path: &Path,
    dbnum: u32,
    extent: u16,
    req: HexInspectParams,
) -> Result<DbHexDump, String> {
    let requested_length = req.length.clamp(MIN_HEX_LENGTH, MAX_HEX_LENGTH);
    let file = File::open(target_path)
        .map_err(|e| format!("\u{6253}\u{5F00}\u{6570}\u{636E}\u{5E93}\u{6587}\u{4EF6}\u{5931}\u{8D25} {}: {e}", target_path.display()))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("\u{8BFB}\u{53D6}\u{6587}\u{4EF6}\u{5143}\u{6570}\u{636E}\u{5931}\u{8D25} {}: {e}", target_path.display()))?
        .len();

    let (page_size_words, valid_page_size) = read_header_page_size(&file);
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

    // 0 \u{5B57}\u{8282}\u{6587}\u{4EF6}\u{53EA}\u{63A5}\u{53D7}\u{8D77}\u{70B9} 0\u{FF1B}\u{5176}\u{4F59}\u{8D8A}\u{754C}\u{4E00}\u{5F8B}\u{62A5}\u{9519}\u{FF0C}\u{4E0D}\u{56DE}\u{4E00}\u{5F20}\u{7A7A}\u{8868}\u{5192}\u{5145}\u{6210}\u{529F}\u{3002}
    if start_offset >= file_size && !(file_size == 0 && start_offset == 0) {
        return Err(format!(
            "\u{8BF7}\u{6C42}\u{504F}\u{79FB} 0x{start_offset:08x} ({start_offset}) \u{8D85}\u{51FA}\u{6587}\u{4EF6}\u{5927}\u{5C0F} {file_size} B (\u{5171} {page_count} \u{9875})"
        ));
    }

    let to_read = usize::try_from((file_size - start_offset).min(requested_length as u64))
        .unwrap_or(requested_length);
    let slice = if to_read == 0 {
        Vec::new()
    } else {
        read_up_to(&file, start_offset, to_read)
            .map_err(|e| format!("\u{8BFB}\u{53D6}\u{4E8C}\u{8FDB}\u{5236}\u{6570}\u{636E}\u{5931}\u{8D25} {}: {e}", target_path.display()))?
    };

    let actual_length = slice.len();
    let truncated = start_offset + (actual_length as u64) < file_size;
    // \u{9875}\u{53F7}\u{8D85}\u{51FA} u32 \u{65F6}\u{4E0D}\u{622A}\u{65AD}\u{6210}\u{4E00}\u{4E2A}\u{9519}\u{7684}\u{9875}\u{53F7}\u{FF0C}\u{76F4}\u{63A5}\u{4E0D}\u{62A5}\u{3002}
    let computed_page = match req.page.filter(|_| req.offset.is_none()) {
        Some(p) => Some(p),
        None => u32::try_from(start_offset / u64::from(page_size_bytes)).ok(),
    };

    let first_words_be: Vec<String> = slice
        .chunks_exact(4)
        .take(4)
        .map(|w| format!("0x{:08x}", u32::from_be_bytes([w[0], w[1], w[2], w[3]])))
        .collect();

    let page_aligned = start_offset % u64::from(page_size_bytes) == 0;
    let page_type_be = if page_aligned { be32(&slice, 0) } else { None };
    let page_type_hex = page_type_be.map(|v| format!("0x{v:08x}"));
    let page_kind = page_type_be.map(|t| page_kind_label(computed_page, t));

    let mut slice_sha256 = String::with_capacity(64);
    for b in Sha256::digest(&slice) {
        let _ = write!(slice_sha256, "{b:02x}");
    }

    let header_fields = decode_page_header(computed_page, start_offset, &slice, page_size_bytes);
    let highlights = compute_highlights(
        computed_page,
        start_offset,
        &slice,
        page_size_bytes,
        page_size_assumed,
        req.reason.as_deref(),
        req.error_offset,
    );
    let diag_code = build_diag_code(
        dbnum,
        extent,
        computed_page,
        start_offset,
        actual_length,
        page_type_be,
        &slice_sha256,
    );

    let lines = format_hex_lines(start_offset, &slice);
    let file_name = logical_file_name(target_path)
        .unwrap_or_else(|| target_path.display().to_string());
    let file_path = target_path.display().to_string();
    let offset_hex = format!("0x{start_offset:08x}");

    let text = render_text(&RenderInput {
        diag_code: &diag_code,
        dbnum,
        file_name: &file_name,
        file_size,
        extent,
        computed_page,
        page_count,
        page_size_bytes,
        page_size_words,
        page_size_assumed,
        start_offset,
        actual_length,
        slice_sha256: &slice_sha256,
        page_kind: page_kind.as_deref(),
        first_words_be: &first_words_be,
        header_fields: &header_fields,
        highlights: &highlights,
        auto_located_from: req.auto_located_from.as_deref(),
        reason: req.reason.as_deref(),
        lines: &lines,
    });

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
        page_kind,
        first_words_be,
        slice_sha256,
        diag_code,
        highlights,
        header_fields,
        auto_located_from: req.auto_located_from,
        error_reason: req.reason,
        lines,
        text,
        source: HexSource::Current,
        failure_id: None,
        captured_at: None,
        note: None,
    })
}

struct RenderInput<'a> {
    diag_code: &'a str,
    dbnum: u32,
    file_name: &'a str,
    file_size: u64,
    extent: u16,
    computed_page: Option<u32>,
    page_count: u64,
    page_size_bytes: u32,
    page_size_words: Option<u32>,
    page_size_assumed: bool,
    start_offset: u64,
    actual_length: usize,
    slice_sha256: &'a str,
    page_kind: Option<&'a str>,
    first_words_be: &'a [String],
    header_fields: &'a [HeaderField],
    highlights: &'a [HexHighlight],
    auto_located_from: Option<&'a str>,
    reason: Option<&'a str>,
    lines: &'a [HexLine],
}

/// \u{7EAF}\u{6587}\u{672C}\u{7248}\u{672C}\u{FF08}\u{590D}\u{5236}\u{6309}\u{94AE}\u{4E0E} hex_replay \u{7528}\u{7684}\u{5C31}\u{662F}\u{5B83}\u{FF09}\u{3002}
///
/// \u{6570}\u{636E}\u{884C}\u{683C}\u{5F0F}\u{FF1A}\u{504F}\u{79FB}  16 \u{5B57}\u{8282}  |ASCII|  crc8\u{FF1B}\u{4E0E}\u{9AD8}\u{4EAE}\u{533A}\u{95F4}\u{91CD}\u{53E0}\u{7684}\u{884C}\u{672B}\u{5C3E}\u{52A0} " !"\u{3002}
fn render_text(r: &RenderInput<'_>) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{}", r.diag_code);
    let _ = writeln!(
        text,
        "dbnum: {} | file: {} | size: {} B (0x{:x})",
        r.dbnum, r.file_name, r.file_size, r.file_size
    );
    let page_label = r
        .computed_page
        .map_or_else(|| "-".to_string(), |p| format!("{p} / {}", r.page_count));
    let words_label = r
        .page_size_words
        .map_or_else(|| "unreadable".to_string(), |w| format!("{w} words"));
    let assumed_tag = if r.page_size_assumed { " [ASSUMED]" } else { "" };
    let _ = writeln!(
        text,
        "extent: {} | page: {page_label} | page_size: {} B ({words_label}){assumed_tag}",
        r.extent, r.page_size_bytes
    );
    let end_offset = r.start_offset + r.actual_length as u64;
    let _ = writeln!(
        text,
        "range: 0x{:08x}..0x{end_offset:08x} ({} B) | sha256: {}",
        r.start_offset,
        r.actual_length,
        r.slice_sha256.get(..16).unwrap_or(r.slice_sha256)
    );
    if let Some(kind) = r.page_kind {
        let _ = writeln!(text, "page_kind: {kind} | first_words(BE): {}", r.first_words_be.join(" "));
    } else if !r.first_words_be.is_empty() {
        let _ = writeln!(text, "first_words(BE): {}", r.first_words_be.join(" "));
    }
    for f in r.header_fields {
        let note = f.note.as_deref().map(|n| format!("  ({n})")).unwrap_or_default();
        let _ = writeln!(text, "field {} {}: {} = {}{note}", f.rel, f.name, f.value_hex, f.value);
    }
    for h in r.highlights {
        let _ = writeln!(text, "mark 0x{:08x}+{}: {}", h.offset, h.len, h.why);
    }
    if let Some(loc) = r.auto_located_from {
        let _ = writeln!(text, "located_from: {loc}");
    }
    if let Some(reason) = r.reason.filter(|s| !s.trim().is_empty()) {
        let _ = writeln!(text, "error: {reason}");
    }
    let _ = writeln!(text, "{}", "-".repeat(80));
    for line in r.lines {
        let line_end = line.offset + 16;
        let marked = r
            .highlights
            .iter()
            .any(|h| h.offset < line_end && line.offset < h.offset + u64::from(h.len));
        let _ = writeln!(
            text,
            "{}  {}  |{:<16}|  {}{}",
            line.offset_hex,
            line.hex,
            line.ascii,
            line.crc8,
            if marked { " !" } else { "" }
        );
    }
    text
}

/// \u{4F9B} batch_failure_log::to_record \u{5728}\u{5931}\u{8D25}\u{843D}\u{76D8}\u{77AC}\u{95F4}\u{6293}\u{53D6} 256 \u{5B57}\u{8282}\u{539F}\u{59CB}\u{6570}\u{636E}\u{73B0}\u{573A}\u{FF1B}\u{5C3D}\u{529B}\u{800C}\u{4E3A}\u{FF0C}\u{4E0D}\u{629B}\u{9519}\u{3002}
pub fn capture_failure_hex_context(file_path: &str, dbnum: u32, reason: &str) -> Option<Value> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let loc = parse_error_location(reason);
    let extent = loc.as_ref().and_then(|l| l.extent).unwrap_or(1);
    let target = resolve_extent_path(Path::new(trimmed), extent);
    let error_offset = loc.as_ref().and_then(|l| l.offset);
    let dump = inspect_file_hex(
        &target,
        dbnum,
        extent,
        HexInspectParams {
            extent: Some(extent),
            page: loc.as_ref().and_then(|l| l.page),
            offset: error_offset,
            length: FAILURE_CONTEXT_BYTES,
            reason: Some(reason.to_string()),
            auto_located_from: loc.map(|l| l.label),
            error_offset,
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
        "page_kind": dump.page_kind,
        "first_words_be": dump.first_words_be,
        "slice_sha256": dump.slice_sha256,
        "diag_code": dump.diag_code,
        "highlights": dump.highlights,
        "header_fields": dump.header_fields,
        "lines": dump.lines,
    }))
}

/// 把失败记录里的 `hex_context`（[`capture_failure_hex_context`] 存的那段）还原成一份 [`DbHexDump`]，不碰磁盘。
///
/// 记录没有 `hex_context`（老记录、park 记录、失败当时文件读不出）或这一格认不出时为 `None`，调用方改读当前文件。
/// 快照没存的格子按存下的推：`page_count` 由文件大小与页大小算，`page_size_words` 只在页大小不是假定的时候给，
/// `page_type_be` 由 `page_type_hex` 解。存下的就是全部，所以 `truncated = false`、`requested_length = actual_length`。
pub fn captured_dump_from_record(record: &Value) -> Option<DbHexDump> {
    fn text_of(v: &Value, key: &str) -> Option<String> {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    }
    fn list_of<T: serde::de::DeserializeOwned>(v: &Value, key: &str) -> Vec<T> {
        v.get(key)
            .cloned()
            .and_then(|list| serde_json::from_value(list).ok())
            .unwrap_or_default()
    }

    let ctx = record.get("hex_context").filter(|v| v.is_object())?;
    let lines: Vec<HexLine> = serde_json::from_value(ctx.get("lines")?.clone()).ok()?;
    let dbnum = u32::try_from(record.get("dbnum")?.as_u64()?).ok()?;
    let file_size = ctx.get("file_size")?.as_u64()?;
    let start_offset = ctx.get("offset")?.as_u64()?;
    let actual_length = usize::try_from(ctx.get("actual_length")?.as_u64()?).ok()?;

    let extent = ctx
        .get("extent")
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .unwrap_or(1);
    let page = ctx
        .get("page")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    let saved_page_size = ctx
        .get("page_size_bytes")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&b| b > 0);
    let page_size_assumed = saved_page_size.is_none()
        || ctx
            .get("page_size_assumed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
    let page_size_bytes = saved_page_size.unwrap_or(ASSUMED_PAGE_SIZE);
    let page_size_words = (!page_size_assumed).then_some(page_size_bytes / 4);
    let page_count = file_size / u64::from(page_size_bytes);
    let page_type_hex = text_of(ctx, "page_type_hex");
    let page_type_be = page_type_hex
        .as_deref()
        .and_then(|h| h.strip_prefix("0x"))
        .and_then(|h| u32::from_str_radix(h, 16).ok());
    let page_kind = text_of(ctx, "page_kind");
    let first_words_be: Vec<String> = list_of(ctx, "first_words_be");
    let slice_sha256 = text_of(ctx, "slice_sha256").unwrap_or_default();
    let diag_code = text_of(ctx, "diag_code").unwrap_or_default();
    let highlights: Vec<HexHighlight> = list_of(ctx, "highlights");
    let header_fields: Vec<HeaderField> = list_of(ctx, "header_fields");
    let auto_located_from = text_of(ctx, "auto_located_from");
    let file_path = text_of(record, "file_path").unwrap_or_default();
    let file_name = text_of(ctx, "file_name").unwrap_or_else(|| file_path.clone());
    let offset_hex = text_of(ctx, "offset_hex").unwrap_or_else(|| format!("0x{start_offset:08x}"));
    let error_reason = text_of(record, "reason").or_else(|| text_of(record, "last_reason"));
    let captured_at = text_of(record, "at");
    let failure_id = text_of(record, "id");

    // 第一行写明出处：照片上只有这段文字时，也分得清是失败那一刻的字节还是现在的文件。
    // 行首不是 8 位十六进制，parse_transcript 当说明行跳过。
    let mut text = String::from("失败时保存的字节（不是当前文件）");
    if let Some(at) = &captured_at {
        let _ = write!(text, " | captured_at: {at}");
    }
    if let Some(id) = &failure_id {
        let _ = write!(text, " | failure_id: {id}");
    }
    text.push('\n');
    text.push_str(&render_text(&RenderInput {
        diag_code: &diag_code,
        dbnum,
        file_name: &file_name,
        file_size,
        extent,
        computed_page: page,
        page_count,
        page_size_bytes,
        page_size_words,
        page_size_assumed,
        start_offset,
        actual_length,
        slice_sha256: &slice_sha256,
        page_kind: page_kind.as_deref(),
        first_words_be: &first_words_be,
        header_fields: &header_fields,
        highlights: &highlights,
        auto_located_from: auto_located_from.as_deref(),
        reason: error_reason.as_deref(),
        lines: &lines,
    }));

    Some(DbHexDump {
        dbnum,
        file_name,
        file_path,
        file_size,
        extent,
        page,
        page_count,
        page_size_words,
        page_size_bytes,
        page_size_assumed,
        offset: start_offset,
        offset_hex,
        requested_length: actual_length,
        actual_length,
        truncated: false,
        page_type_be,
        page_type_hex,
        page_kind,
        first_words_be,
        slice_sha256,
        diag_code,
        highlights,
        header_fields,
        auto_located_from,
        error_reason,
        lines,
        text,
        source: HexSource::Captured,
        failure_id,
        captured_at,
        note: None,
    })
}

/// \u{76EE}\u{6807}\u{5FC5}\u{987B}\u{662F}\u{5DF2}\u{6388}\u{6743}\u{76D1}\u{63A7}\u{76EE}\u{5F55}\u{5185}\u{7684}\u{5E38}\u{89C4}\u{6587}\u{4EF6}\u{FF1B}\u{8FD4}\u{56DE}\u{89C4}\u{8303}\u{5316}\u{540E}\u{7684}\u{8DEF}\u{5F84}\u{3002}
pub fn verify_path_within_roots(target: &Path, roots: &[PathBuf]) -> Result<PathBuf, String> {
    if roots.is_empty() {
        return Err("\u{6CA1}\u{6709}\u{914D}\u{7F6E}\u{5DF2}\u{6388}\u{6743}\u{7684}\u{6570}\u{636E}\u{5E93}\u{76D1}\u{63A7}\u{76EE}\u{5F55}".to_string());
    }
    let canon = std::fs::canonicalize(target)
        .map_err(|e| format!("\u{65E0}\u{6CD5}\u{8BBF}\u{95EE}\u{76EE}\u{6807}\u{5E93}\u{6587}\u{4EF6} {}: {e}", target.display()))?;
    if !canon.is_file() {
        return Err(format!("\u{76EE}\u{6807}\u{8DEF}\u{5F84}\u{4E0D}\u{662F}\u{5E38}\u{89C4}\u{6587}\u{4EF6}: {}", canon.display()));
    }
    if !roots.iter().any(|root| canon.starts_with(root)) {
        return Err(format!("\u{62D2}\u{7EDD}\u{8BBF}\u{95EE}\u{76D1}\u{63A7}\u{76EE}\u{5F55}\u{4E4B}\u{5916}\u{7684}\u{6587}\u{4EF6}: {}", canon.display()));
    }
    Ok(canon)
}

/// \u{6309}\u{987A}\u{5E8F}\u{6311}\u{7B2C}\u{4E00}\u{4E2A}\u{300C}\u{4ECD}\u{7136}\u{5B58}\u{5728}\u{4E14}\u{5728}\u{76D1}\u{63A7}\u{76EE}\u{5F55}\u{5185}\u{300D}\u{7684}\u{5019}\u{9009}\u{3002}\u{8D26}\u{672C}\u{91CC}\u{7684}\u{65E7}\u{8DEF}\u{5F84}\u{FF08}\u{6587}\u{4EF6}\u{5DF2}\u{642C}\u{8D70}\u{3001}
/// \u{6216}\u{8BB0}\u{5F55}\u{6765}\u{81EA}\u{53E6}\u{4E00}\u{4EFD}\u{914D}\u{7F6E}\u{FF09}\u{4F1A}\u{88AB}\u{8DF3}\u{8FC7}\u{FF0C}\u{800C}\u{4E0D}\u{662F}\u{8BA9}\u{6574}\u{6B21}\u{8BF7}\u{6C42} 404/403\u{3002}
pub fn pick_primary_within_roots(candidates: &[PathBuf], roots: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find_map(|c| verify_path_within_roots(c, roots).ok())
}

/// 从最近记录（最新在前）挑选最适合用于自动定位的报错原话：
/// 优先含可定位页/偏移的 `batch_failure.reason`，不被后写的摘要性 `batch_park` 遮蔽。
pub fn pick_best_failure_reason(records: &[Value]) -> Option<String> {
    let reason_of = |rec: &Value| {
        rec.get("reason")
            .or_else(|| rec.get("last_reason"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let is_failure = |rec: &Value| rec.get("event").and_then(Value::as_str) == Some("batch_failure");

    records
        .iter()
        .filter(|r| is_failure(r))
        .filter_map(reason_of)
        .find(|r| parse_error_location(r).is_some())
        .or_else(|| {
            records
                .iter()
                .filter_map(reason_of)
                .find(|r| parse_error_location(r).is_some())
        })
        .or_else(|| records.iter().filter(|r| is_failure(r)).find_map(reason_of))
        .or_else(|| records.iter().find_map(reason_of))
}

pub fn match_file_name_dbnum(file_name: &str, dbnum: u32) -> bool {
    let stem = match file_name.rsplit_once('_') {
        Some((head, suffix)) if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => file_name,
    };
    let Some(pos) = stem.bytes().position(|b| b.is_ascii_digit()) else {
        return false;
    };
    let (prefix, digits) = stem.split_at(pos);
    !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_alphabetic())
        && digits.parse::<u32>().ok() == Some(dbnum)
}

pub fn find_file_in_roots(roots: &[PathBuf], dbnum: u32, preferred_names: &[String]) -> Option<PathBuf> {
    for name in preferred_names.iter().filter(|n| !n.trim().is_empty()) {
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
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| match_file_name_dbnum(name, dbnum))
            {
                return Some(path);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// \u{7167}\u{7247}\u{6284}\u{56DE}\u{7684}\u{6587}\u{672C} -> \u{5B57}\u{8282}
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TranscriptLine {
    /// \u{6284}\u{56DE}\u{6587}\u{672C}\u{91CC}\u{7684}\u{884C}\u{53F7}\u{FF08}\u{4ECE} 1 \u{5F00}\u{59CB}\u{FF09}\u{3002}
    pub line_no: usize,
    pub offset: u64,
    pub bytes: Vec<u8>,
    /// \u{6284}\u{56DE}\u{7684} CRC-8\u{FF1B}\u{6CA1}\u{6284} CRC \u{5217}\u{65F6}\u{4E3A} None\u{3002}
    pub crc_written: Option<u8>,
    pub crc_actual: u8,
}

impl TranscriptLine {
    /// None = \u{6CA1}\u{6CD5}\u{6821}\u{9A8C}\u{FF08}\u{6CA1}\u{6284} CRC \u{5217}\u{FF09}\u{3002}
    pub fn crc_ok(&self) -> Option<bool> {
        self.crc_written.map(|w| w == self.crc_actual)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Transcript {
    pub diag_code: Option<String>,
    /// \u{8BCA}\u{65AD}\u{7801}\u{81EA}\u{8EAB}\u{6821}\u{9A8C}\u{FF1B}\u{6CA1}\u{6284}\u{8BCA}\u{65AD}\u{7801}\u{6216}\u{683C}\u{5F0F}\u{4E0D}\u{5BF9}\u{4E3A} None\u{3002}
    pub diag_ok: Option<bool>,
    pub lines: Vec<TranscriptLine>,
    /// \u{8BFB}\u{4E0D}\u{61C2}\u{7684}\u{6570}\u{636E}\u{884C}\u{3001}\u{504F}\u{79FB}\u{4E0D}\u{8FDE}\u{7EED}\u{7B49}\u{95EE}\u{9898}\u{FF0C}\u{9010}\u{6761}\u{8BF4}\u{660E}\u{3002}
    pub problems: Vec<String>,
}

impl Transcript {
    pub fn bad_crc_lines(&self) -> Vec<&TranscriptLine> {
        self.lines.iter().filter(|l| l.crc_ok() == Some(false)).collect()
    }

    /// \u{628A}\u{5404}\u{884C}\u{62FC}\u{6210} (\u{8D77}\u{59CB}\u{504F}\u{79FB}, \u{8FDE}\u{7EED}\u{5B57}\u{8282})\u{FF1B}\u{504F}\u{79FB}\u{4E0D}\u{8FDE}\u{7EED}\u{65F6}\u{5728}\u{7B2C}\u{4E00}\u{4E2A}\u{65AD}\u{70B9}\u{5904}\u{622A}\u{6B62}\u{3002}
    pub fn contiguous_bytes(&self) -> Option<(u64, Vec<u8>)> {
        let first = self.lines.first()?;
        let mut out = Vec::new();
        let mut next = first.offset;
        for line in &self.lines {
            if line.offset != next {
                break;
            }
            out.extend_from_slice(&line.bytes);
            next = line.offset + line.bytes.len() as u64;
        }
        Some((first.offset, out))
    }
}

fn is_hex_byte(tok: &str) -> bool {
    tok.len() == 2 && tok.bytes().all(|b| b.is_ascii_hexdigit())
}

/// \u{89E3}\u{6790}\u{4ECE}\u{7167}\u{7247}\u{6284}\u{56DE}\u{FF08}\u{6216}\u{4ECE}\u{590D}\u{5236}\u{6309}\u{94AE}\u{7C98}\u{56DE}\u{FF09}\u{7684}\u{6587}\u{672C}\u{3002}
///
/// \u{5BBD}\u{677E}\u{63A5}\u{53D7}\u{FF1A}\u{5927}\u{5C0F}\u{5199}\u{3001}\u{591A}\u{4F59}\u{7A7A}\u{683C}\u{3001}\u{7701}\u{7565} ASCII \u{5217}\u{4E0E} CRC \u{5217}\u{90FD}\u{884C}\u{FF1B}\u{8868}\u{5934}\u{4E0E}\u{8BF4}\u{660E}\u{884C}\u{539F}\u{6837}\u{8DF3}\u{8FC7}\u{3002}
/// \u{4E00}\u{884C}\u{7B97}\u{6570}\u{636E}\u{884C}\u{7684}\u{6761}\u{4EF6}\u{FF1A}\u{7B2C}\u{4E00}\u{4E2A}\u{8BCD}\u{662F} 8 \u{4F4D}\u{5341}\u{516D}\u{8FDB}\u{5236}\u{504F}\u{79FB}\u{FF0C}\u{540E}\u{9762}\u{8DDF}\u{81F3}\u{5C11}\u{4E00}\u{4E2A}\u{4E24}\u{4F4D}\u{5341}\u{516D}\u{8FDB}\u{5236}\u{5B57}\u{8282}\u{3002}
/// \u{6CA1}\u{6709} ASCII \u{5217}\u{65F6}\u{FF0C}\u{7D27}\u{8DDF} 16 \u{4E2A}\u{5B57}\u{8282}\u{4E4B}\u{540E}\u{7684}\u{7B2C} 17 \u{4E2A}\u{4E24}\u{4F4D}\u{6570}\u{5F53}\u{4F5C} CRC\u{3002}
pub fn parse_transcript(text: &str) -> Transcript {
    let mut t = Transcript::default();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("HX1 ") {
            t.diag_ok = verify_diag_code(line);
            t.diag_code = Some(line.to_string());
            continue;
        }
        // ASCII \u{5217}\u{4EE5}\u{7B2C}\u{4E00}\u{4E2A} | \u{5F00}\u{5934}\u{3001}\u{4EE5}\u{6700}\u{540E}\u{4E00}\u{4E2A} | \u{7ED3}\u{5C3E}\u{FF08}\u{5341}\u{516D}\u{8FDB}\u{5236}\u{90E8}\u{5206}\u{4E0D}\u{542B} |\u{FF0C}CRC \u{4E0E} ! \u{4E5F}\u{4E0D}\u{542B}\u{FF09}\u{3002}
        let (hex_part, tail, stray_pipe) = match (line.find('|'), line.rfind('|')) {
            (Some(open), Some(close)) if close > open => (&line[..open], Some(&line[close + 1..]), false),
            (Some(open), Some(_)) => (&line[..open], None, true),
            _ => (line, None, false),
        };
        let mut toks = hex_part.split_whitespace();
        let Some(off_tok) = toks.next() else { continue };
        if !(8..=16).contains(&off_tok.len()) || !off_tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if stray_pipe {
            t.problems.push(format!("第 {line_no} 行（偏移 {off_tok}）ASCII 栏缺少闭合 |，已跳过本行"));
            continue;
        }
        let offset = u64::from_str_radix(off_tok, 16).expect("checked hex");
        let mut bytes = Vec::with_capacity(16);
        let mut crc_written = None;
        let mut bad_tok = None;
        for tok in toks {
            if is_hex_byte(tok) && bytes.len() < 16 {
                bytes.push(u8::from_str_radix(tok, 16).expect("checked hex"));
            } else if tail.is_none() && bytes.len() == 16 && crc_written.is_none() && is_hex_byte(tok) {
                crc_written = u8::from_str_radix(tok, 16).ok();
            } else if tok != "!" {
                bad_tok = Some(tok.to_string());
                break;
            }
        }
        if let Some(tail) = tail {
            crc_written = tail
                .split_whitespace()
                .find(|tok| is_hex_byte(tok))
                .and_then(|tok| u8::from_str_radix(tok, 16).ok());
        }
        if let Some(tok) = bad_tok {
            t.problems.push(format!("\u{7B2C} {line_no} \u{884C}\u{FF08}\u{504F}\u{79FB} {off_tok}\u{FF09}\u{6709}\u{8BFB}\u{4E0D}\u{61C2}\u{7684}\u{5B57}\u{300C}{tok}\u{300D}"));
            continue;
        }
        if bytes.is_empty() {
            continue;
        }
        if let Some(prev) = t.lines.last() {
            let expected = prev.offset + prev.bytes.len() as u64;
            if offset != expected {
                t.problems.push(format!(
                    "\u{7B2C} {line_no} \u{884C}\u{504F}\u{79FB} {offset:08x} \u{4E0E}\u{4E0A}\u{4E00}\u{884C}\u{63A5}\u{4E0D}\u{4E0A}\u{FF08}\u{5E94}\u{4E3A} {expected:08x}\u{FF09}\u{FF1A}\u{53EF}\u{80FD}\u{6F0F}\u{6284}\u{6216}\u{6284}\u{9519}\u{4E86}\u{504F}\u{79FB}"
                ));
            }
        }
        let crc_actual = crc8(&bytes);
        t.lines.push(TranscriptLine { line_no, offset, bytes, crc_written, crc_actual });
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn params(page: Option<u32>, offset: Option<u64>, length: usize, reason: Option<&str>) -> HexInspectParams {
        HexInspectParams {
            extent: Some(1),
            page,
            offset,
            length,
            reason: reason.map(str::to_string),
            auto_located_from: None,
            error_offset: None,
        }
    }

    fn db_fixture(dir: &Path, name: &str, pages: usize) -> PathBuf {
        let path = dir.join(name);
        let mut data = vec![0u8; pages * 2048];
        data[0x34..0x38].copy_from_slice(&512u32.to_be_bytes());
        std::fs::write(&path, &data).unwrap();
        path
    }

    #[test]
    fn crc8_matches_the_standard_check_value() {
        assert_eq!(crc8(b"123456789"), 0xf4);
        assert_eq!(crc8(&[]), 0);
    }

    #[test]
    fn parse_error_location_handles_e3d_io_messages() {
        let loc = parse_error_location(
            "\u{9996}\u{6B21}\u{6309}\u{9700}\u{521D}\u{59CB}\u{5316}\u{5931}\u{8D25}: \u{904D}\u{5386} ams5100_0001 \u{7684}\u{4F1A}\u{8BDD}\u{94FE}\u{5931}\u{8D25}: extent 1 page 47 is page type 4294967295, not a session page (type 3)",
        )
        .unwrap();
        assert_eq!((loc.extent, loc.page, loc.offset), (Some(1), Some(47), None));

        let loc2 = parse_error_location("extent 2 page 9 is out of range").unwrap();
        assert_eq!((loc2.extent, loc2.page), (Some(2), Some(9)));

        let loc3 = parse_error_location("page type 3 header bad at page 12").unwrap();
        assert_eq!((loc3.extent, loc3.page), (Some(1), Some(12)));

        let loc4 = parse_error_location("bad magic at offset 0x17800").unwrap();
        assert_eq!(loc4.offset, Some(0x17800));

        let loc5 = parse_error_location("SYS \u{6587}\u{4EF6}\u{89E3}\u{6790}\u{5931}\u{8D25}: page_size=0").unwrap();
        assert_eq!((loc5.extent, loc5.page, loc5.offset), (Some(1), Some(0), Some(0)));
    }

    #[test]
    fn a_lone_extent_is_kept_and_keywords_need_a_word_boundary() {
        let loc = parse_error_location("read failed on extent 3: bad record at page 7").unwrap();
        assert_eq!((loc.extent, loc.page), (Some(3), Some(7)));
        assert_eq!(loc.label, "extent 3 page 7");

        let loc2 = parse_error_location("extent 2 corrupt, offset 0x40").unwrap();
        assert_eq!((loc2.extent, loc2.offset), (Some(2), Some(0x40)));

        assert_eq!(parse_error_location("bad page_offset 12"), None);
        assert_eq!(parse_error_location("xoffset 0x10 wrong"), None);
        assert_eq!(parse_error_location("subpage 3 broken"), None);
    }

    #[test]
    fn format_hex_lines_groups_four_byte_words_and_carries_crc() {
        let mut bytes = vec![0xff, 0x00, 0x41, 0x42, 0x43, 0x44, 0x01, 0x02];
        bytes.extend_from_slice(&[0x10, 0x20, 0x30, 0x40, 0x5a, 0x59, 0x58, 0x7f, 0xaa, 0xbb]);
        let lines = format_hex_lines(0x17800, &bytes);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].offset_hex, "00017800");
        assert_eq!(lines[0].hex, "ff 00 41 42  43 44 01 02  10 20 30 40  5a 59 58 7f");
        assert_eq!(lines[0].ascii, "..ABCD... 0@ZYX.");
        assert_eq!(lines[0].crc8, format!("{:02x}", crc8(&bytes[..16])));
        assert_eq!(lines[1].crc8, format!("{:02x}", crc8(&bytes[16..])));
    }

    #[test]
    fn inspect_reads_page_decodes_and_highlights_ff_fill() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5100_0001", 50);
        let mut data = std::fs::read(&primary).unwrap();
        for b in &mut data[47 * 2048..47 * 2048 + 64] {
            *b = 0xff;
        }
        std::fs::write(&primary, &data).unwrap();

        let reason = "extent 1 page 47 is page type 4294967295, not a session page (type 3)";
        let dump = inspect_file_hex(&primary, 5100, 1, params(Some(47), None, 128, Some(reason))).unwrap();
        assert_eq!(dump.page, Some(47));
        assert_eq!(dump.offset_hex, "0x00017800");
        assert_eq!(dump.page_type_hex.as_deref(), Some("0xffffffff"));
        assert_eq!(dump.page_kind.as_deref(), Some("\u{5168} FF\u{FF08}\u{672A}\u{5199}\u{5165}\u{6216}\u{88AB}\u{8986}\u{76D6}\u{FF09}"));
        assert_eq!(dump.highlights.len(), 1, "{:?}", dump.highlights);
        assert_eq!((dump.highlights[0].offset, dump.highlights[0].len), (0x17800, 64));
        assert!(dump.diag_code.starts_with("HX1 db5100 e1 p47 @00017800+0080 t=ffffffff s="), "{}", dump.diag_code);
        assert_eq!(verify_diag_code(&dump.diag_code), Some(true));
        assert!(dump.text.starts_with(&dump.diag_code));
        let data_rows: Vec<&str> = dump.text.lines().filter(|l| l.starts_with("000178")).collect();
        assert_eq!(data_rows.len(), 8);
        assert!(data_rows[..4].iter().all(|l| l.ends_with(" !")), "{data_rows:#?}");
        assert!(!data_rows[4].ends_with(" !"));
    }

    #[test]
    fn inspect_decodes_descriptor_and_session_header_fields() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5100_0001", 4);
        let mut data = std::fs::read(&primary).unwrap();
        data[0x28..0x2c].copy_from_slice(&2u32.to_be_bytes());
        let s = 2 * 2048;
        data[s..s + 4].copy_from_slice(&3u32.to_be_bytes());
        data[s + 4..s + 8].copy_from_slice(&1u32.to_be_bytes());
        data[s + 0x1c..s + 0x20].copy_from_slice(&9u32.to_be_bytes());
        data[s + 0x24..s + 0x28].copy_from_slice(&11u32.to_be_bytes());
        std::fs::write(&primary, &data).unwrap();

        let hdr = inspect_file_hex(&primary, 5100, 1, params(Some(0), None, 64, Some("extent 1 page 47 is not a session page (type 3)"))).unwrap();
        let names: Vec<&str> = hdr.header_fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["page_type", "latest_session_page", "page_size_words"]);
        assert_eq!(hdr.header_fields[1].value, 2);
        assert_eq!(hdr.header_fields[2].note.as_deref(), Some("2048 B / \u{9875}"));
        assert!(hdr.highlights.is_empty(), "valid Page 0 descriptor must not be flagged by another page's session error: {:?}", hdr.highlights);

        let ses = inspect_file_hex(&primary, 5100, 1, params(Some(2), None, 64, None)).unwrap();
        let got: Vec<(&str, u32)> = ses.header_fields.iter().map(|f| (f.name.as_str(), f.value)).collect();
        assert_eq!(got, [("page_type", 3), ("prev_session_page", 1), ("index_root_page", 9), ("claim_page", 11)]);
        assert!(ses.highlights.is_empty(), "{:?}", ses.highlights);

        let mid = inspect_file_hex(&primary, 5100, 1, params(None, Some(s as u64 + 8), 32, None)).unwrap();
        assert!(mid.header_fields.is_empty());
        assert_eq!(mid.page_type_be, None);
    }

    #[test]
    fn bad_header_falls_back_and_marks_the_page_size_word() {
        let tmp = TempDir::new().unwrap();
        let bad = tmp.path().join("ams5101_0001");
        File::create(&bad).unwrap().write_all(&[0x00u8; 4096]).unwrap();
        let d = inspect_file_hex(&bad, 5101, 1, params(Some(0), None, 64, None)).unwrap();
        assert!(d.page_size_assumed);
        assert!(d.highlights.iter().any(|h| h.offset == 0x34 && h.len == 4), "{:?}", d.highlights);
        let p1 = inspect_file_hex(&bad, 5101, 1, params(Some(1), None, 32, None)).unwrap();
        assert_eq!(p1.offset, 2048);
    }

    #[test]
    fn out_of_range_and_zero_byte_files_are_handled() {
        let tmp = TempDir::new().unwrap();
        let empty = tmp.path().join("ams5102_0001");
        std::fs::write(&empty, b"").unwrap();
        let ok = inspect_file_hex(&empty, 5102, 1, params(None, Some(0), 64, None)).unwrap();
        assert_eq!(ok.actual_length, 0);
        assert!(inspect_file_hex(&empty, 5102, 1, params(None, Some(16), 64, None)).is_err());

        let primary = db_fixture(tmp.path(), "ams5103_0001", 2);
        assert!(inspect_file_hex(&primary, 5103, 1, params(Some(2), None, 64, None)).is_err());
    }

    #[test]
    fn error_offset_inside_the_slice_is_highlighted() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5104_0001", 2);
        let mut p = params(Some(1), None, 64, Some("bad magic at offset 0x812"));
        p.error_offset = Some(0x812);
        let d = inspect_file_hex(&primary, 5104, 1, p).unwrap();
        assert!(d.highlights.iter().any(|h| h.offset == 0x810 && h.len == 4), "{:?}", d.highlights);
    }

    #[test]
    fn path_guard_and_primary_pick_skip_stale_or_outside_paths() {
        let tmp = TempDir::new().unwrap();
        let watch = tmp.path().join("watch");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&watch).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let primary = db_fixture(&watch, "ams5100_0001", 2);
        let secret = outside.join("secret.bin");
        std::fs::write(&secret, b"topsecret").unwrap();
        let roots = vec![std::fs::canonicalize(&watch).unwrap()];

        assert!(verify_path_within_roots(&primary, &roots).is_ok());
        assert!(verify_path_within_roots(&secret, &roots).is_err());
        assert_eq!(resolve_extent_path(&primary, 2), watch.join("ams5100_0002"));

        let stale = watch.join("moved_away_5100_0001");
        let picked = pick_primary_within_roots(&[stale, secret, primary.clone()], &roots).unwrap();
        assert_eq!(picked, std::fs::canonicalize(&primary).unwrap());
        let found = find_file_in_roots(&roots, 5100, &[]).unwrap();
        assert_eq!(found.file_name().and_then(|n| n.to_str()), Some("ams5100_0001"));
    }

    #[test]
    fn transcript_round_trips_and_catches_a_miscopied_byte() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5100_0001", 2);
        let d = inspect_file_hex(&primary, 5100, 1, params(Some(0), None, 64, None)).unwrap();

        let t = parse_transcript(&d.text);
        assert_eq!(t.diag_ok, Some(true));
        assert!(t.problems.is_empty(), "{:?}", t.problems);
        assert!(t.bad_crc_lines().is_empty());
        let (start, bytes) = t.contiguous_bytes().unwrap();
        assert_eq!(start, 0);
        assert_eq!(bytes, std::fs::read(&primary).unwrap()[..64].to_vec());

        // \u{6284}\u{9519}\u{4E00}\u{4E2A}\u{5B57}\u{8282}\u{FF1A}+0x34 \u{7684} 00 00 02 00 \u{6284}\u{6210} 00 00 02 08
        let typo = d.text.replacen("00 00 02 00", "00 00 02 08", 1);
        assert_ne!(typo, d.text);
        let bad = parse_transcript(&typo);
        let bad_lines = bad.bad_crc_lines();
        assert_eq!(bad_lines.len(), 1);
        assert_eq!(bad_lines[0].offset, 0x30);

        // \u{53EA}\u{6284}\u{4E86}\u{504F}\u{79FB}\u{3001}\u{5B57}\u{8282}\u{548C} CRC\u{FF08}\u{6CA1}\u{6709} ASCII \u{5217}\u{FF09}\u{4E5F}\u{80FD}\u{6821}\u{9A8C}
        let l = &d.lines[1];
        let bare = format!("{}  {}  {}\n", l.offset_hex, l.hex, l.crc8);
        assert_eq!(parse_transcript(&bare).lines[0].crc_ok(), Some(true));

        // \u{6F0F}\u{6284}\u{4E00}\u{884C}\u{FF1A}\u{504F}\u{79FB}\u{63A5}\u{4E0D}\u{4E0A}\u{8981}\u{62A5}\u{51FA}\u{6765}
        let skipped: String = d.text.lines().filter(|l| !l.starts_with("00000010")).map(|l| format!("{l}\n")).collect();
        assert_eq!(parse_transcript(&skipped).problems.len(), 1);

        let wrong = d.diag_code.replacen("db5100", "db5101", 1);
        assert_eq!(verify_diag_code(&wrong), Some(false));
    }

    const CAPTURED_AT: &str = "2026-12-03T13:09:14.123+08:00";
    const FAILURE_ID: &str = "bf-20261203T130914.123-5100-1";

    fn failure_record(file: &Path, reason: &str, hex_context: Option<Value>) -> Value {
        json!({
            "event": "batch_failure",
            "at": CAPTURED_AT,
            "id": FAILURE_ID,
            "dbnum": 5100,
            "file_path": file.to_string_lossy(),
            "reason": reason,
            "hex_context": hex_context,
        })
    }

    #[test]
    fn a_dump_read_from_disk_says_it_is_the_current_file() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5100_0001", 2);
        let d = inspect_file_hex(&primary, 5100, 1, params(Some(0), None, 64, None)).unwrap();
        assert_eq!(d.source, HexSource::Current);
        let wire = serde_json::to_value(&d).unwrap();
        assert_eq!(wire["source"], "current");
        for absent in ["failure_id", "captured_at", "note"] {
            assert!(wire.get(absent).is_none(), "{absent} 没有值就不该出现: {wire}");
        }
    }

    /// 失败之后文件被改写甚至搬走：按记录还原的仍是失败那一刻的字节，文本抄回来照样能校验、还原。
    #[test]
    fn a_captured_dump_is_rebuilt_from_the_record_without_touching_disk() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5100_0001", 50);
        let mut data = std::fs::read(&primary).unwrap();
        for b in &mut data[47 * 2048..47 * 2048 + 64] {
            *b = 0xff;
        }
        std::fs::write(&primary, &data).unwrap();
        let reason = "extent 1 page 47 is page type 4294967295, not a session page (type 3)";
        let ctx = capture_failure_hex_context(&primary.to_string_lossy(), 5100, reason).unwrap();
        let record = failure_record(&primary, reason, Some(ctx));
        std::fs::remove_file(&primary).unwrap();

        let dump = captured_dump_from_record(&record).expect("captured dump");
        assert_eq!(dump.source, HexSource::Captured);
        assert_eq!(dump.failure_id.as_deref(), Some(FAILURE_ID));
        assert_eq!(dump.captured_at.as_deref(), Some(CAPTURED_AT));
        assert!(dump.note.is_none());
        assert!(!dump.truncated);
        assert_eq!(
            (dump.requested_length, dump.actual_length),
            (FAILURE_CONTEXT_BYTES, FAILURE_CONTEXT_BYTES)
        );
        assert_eq!((dump.dbnum, dump.extent, dump.page), (5100, 1, Some(47)));
        assert_eq!(dump.offset, 47 * 2048);
        assert_eq!(dump.offset_hex, "0x00017800");
        assert_eq!(dump.file_path, primary.to_string_lossy());
        assert_eq!((dump.page_size_bytes, dump.page_size_words, dump.page_count), (2048, Some(512), 50));
        assert_eq!(dump.page_type_be, Some(PAGE_TYPE_UNWRITTEN));
        assert_eq!(dump.error_reason.as_deref(), Some(reason));
        assert_eq!(dump.lines.len(), FAILURE_CONTEXT_BYTES / 16);
        assert_eq!((dump.highlights[0].offset, dump.highlights[0].len), (0x17800, 64));

        let first = dump.text.lines().next().unwrap();
        assert!(
            first.starts_with("失败时保存的字节") && first.contains(CAPTURED_AT) && first.contains(FAILURE_ID),
            "{first}"
        );
        assert_eq!(dump.text.lines().nth(1), Some(dump.diag_code.as_str()));
        let t = parse_transcript(&dump.text);
        assert_eq!(t.diag_ok, Some(true));
        assert!(t.problems.is_empty(), "{:?}", t.problems);
        let (start, bytes) = t.contiguous_bytes().unwrap();
        assert_eq!(start, 47 * 2048);
        assert_eq!(bytes, data[47 * 2048..47 * 2048 + FAILURE_CONTEXT_BYTES].to_vec());

        let wire = serde_json::to_value(&dump).unwrap();
        assert_eq!(wire["source"], "captured");
        assert_eq!(wire["captured_at"], CAPTURED_AT);
        assert!(wire.get("note").is_none());
    }

    #[test]
    fn a_record_without_saved_bytes_gives_no_captured_dump() {
        let file = Path::new("ams5100_0001");
        assert!(captured_dump_from_record(&failure_record(file, "boom", None)).is_none());
        let mut no_key = failure_record(file, "boom", None);
        no_key.as_object_mut().unwrap().remove("hex_context");
        assert!(captured_dump_from_record(&no_key).is_none(), "老记录没有这一格");
        let park = json!({ "event": "batch_park", "id": "bp-1", "dbnum": 5100, "last_reason": "boom" });
        assert!(captured_dump_from_record(&park).is_none());
        let broken = failure_record(file, "boom", Some(json!({ "lines": "不是数组", "file_size": 1, "offset": 0, "actual_length": 0 })));
        assert!(captured_dump_from_record(&broken).is_none(), "认不出的快照不能硬拼一份出来");
    }

    #[test]
    fn explicit_offset_without_error_offset_does_not_create_error_highlight() {
        let tmp = TempDir::new().unwrap();
        let primary = db_fixture(tmp.path(), "ams5105_0001", 3);
        let d = inspect_file_hex(&primary, 5105, 1, params(None, Some(0x200), 64, None)).unwrap();
        assert!(d.highlights.is_empty(), "手动偏移跳转不应误标为错误原话偏移: {:?}", d.highlights);
    }

    #[test]
    fn pick_best_failure_reason_prefers_locatable_batch_failure_over_batch_park() {
        let records = vec![
            json!({
                "event": "batch_park",
                "last_reason": "dbnum=5100 数据批次未完整收口",
            }),
            json!({
                "event": "batch_failure",
                "reason": "extent 1 page 47 is page type 4294967295, not a session page (type 3)",
            }),
        ];
        let picked = pick_best_failure_reason(&records).unwrap();
        assert!(picked.contains("extent 1 page 47"), "{picked}");
    }

    #[test]
    fn parse_transcript_rejects_single_pipe_and_accepts_offsets_above_4gib() {
        let broken = "00017800  ff ff ff ff  ff ff ff ff  ff ff ff ff  ff ff ff ff  |..ab cd\n";
        let t1 = parse_transcript(broken);
        assert!(t1.lines.is_empty());
        assert_eq!(t1.problems.len(), 1);

        let high = "100000010  00 01 02 03  04 05 06 07  08 09 0a 0b  0c 0d 0e 0f  |................|";
        let t2 = parse_transcript(high);
        assert!(t2.problems.is_empty(), "{:?}", t2.problems);
        assert_eq!(t2.lines.len(), 1);
        assert_eq!(t2.lines[0].offset, 0x1_0000_0010);
    }
}
