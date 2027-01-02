//! The operator supplies a read-only local inbox, never a browser-specified path.
use super::field;
use crate::{stackcfg, surreal_cbor::Cbor, upgrade_store};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Default, Debug, PartialEq)]
pub(super) struct Manifest {
    src: PathBuf,
    dst: PathBuf,
    pub items: Vec<Item>,
    pub blocked: Vec<String>,
}
#[derive(Debug, PartialEq)]
pub(super) struct Item {
    pub name: String,
    pub size: u64,
    pub reuse: bool,
    hash: [u8; 32],
}

fn text<'a>(row: &'a Cbor, k: &str) -> Option<&'a str> {
    match field(row, k) {
        Some(Cbor::Text(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}
#[derive(Default)]
pub(super) struct References(BTreeMap<String, Option<u64>>, Vec<String>);
impl References {
    pub fn add(&mut self, name: &str, row: &Cbor) {
        if name == "review_attachment" {
            self.record(row, true);
        }
        if name == "review_tasks"
            && let Some(Cbor::Array(files)) = field(row, "attachments")
        {
            for f in files {
                self.record(f, false);
            }
        }
    }
    fn record(&mut self, row: &Cbor, metadata: bool) {
        let url = text(row, "download_url").or_else(|| text(row, "url"));
        let expected = text(row, "file_id")
            .zip(text(row, "file_ext"))
            .map(|(id, ext)| format!("{id}.{}", ext.trim_start_matches('.')));
        let filename = match url {
            Some(url) => url
                .strip_prefix("/files/review_attachments/")
                .or_else(|| url.strip_prefix("/review_attachments/")),
            None => expected.as_deref(),
        };
        let Some(file) = filename.filter(|v| safe_filename(v)) else {
            self.1.push(format!(
                "附件引用无效：{}",
                text(row, "file_id")
                    .or_else(|| text(row, "id"))
                    .filter(|x| safe_id(x))
                    .unwrap_or("路径或扩展名不安全")
            ));
            return;
        };
        if expected.as_deref().is_some_and(|v| v != file) {
            self.1.push(format!("{file}：文件标识与路径不符"));
            return;
        }
        let size = match field(row, if metadata { "file_size" } else { "size" }) {
            Some(Cbor::Int(n)) if *n >= 0 => u64::try_from(*n).ok(),
            None | Some(Cbor::Null) => None,
            _ => {
                self.1.push(format!("{file}：文件大小无效"));
                return;
            }
        };
        let prev = self.0.entry(file.to_string()).or_default();
        if prev.is_some() && size.is_some() && *prev != size {
            self.1.push(format!("{file}：引用大小冲突"));
        }
        if size.is_some() {
            *prev = size;
        }
    }
    pub fn inspect(self, root: &Path) -> Result<Manifest, String> {
        let mut m = Manifest {
            blocked: self.1,
            ..Default::default()
        };
        if self.0.is_empty() {
            return Ok(m);
        }
        m.src = root.join("run/gui/migration-import/review_attachments");
        m.dst = destination(root).ok_or("无法定位新版校审附件目录")?;
        if m.src == m.dst || m.dst.starts_with(&m.src) || m.src.starts_with(&m.dst) {
            return Err("导入区与附件目录重叠".into());
        }
        check_path(&m.src)?;
        check_path(&m.dst)?;
        let mut required = 0u64;
        let mut seen = std::collections::HashSet::new();
        for (name, expected) in self.0 {
            if !seen.insert(name.to_lowercase()) {
                m.blocked.push(format!("{name}：文件名大小写冲突"));
                continue;
            }
            let source = m.src.join(&name);
            let target = m.dst.join(&name);
            let Ok((size, hash)) = digest(&source) else {
                m.blocked
                    .push(format!("{name}：缺失、损坏、过大或路径不安全"));
                continue;
            };
            if expected.is_some_and(|n| n != size) {
                m.blocked.push(format!("{name}：大小与记录不符"));
                continue;
            }
            let reuse = match fs::symlink_metadata(&target) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Ok(_) if digest(&target).ok() == Some((size, hash)) => true,
                _ => {
                    m.blocked.push(format!("{name}：目标同名冲突或不可读"));
                    continue;
                }
            };
            if !reuse {
                required = required.saturating_add(size);
            }
            m.items.push(Item {
                name,
                size,
                reuse,
                hash,
            });
        }
        let parent = m
            .dst
            .ancestors()
            .find(|p| p.is_dir())
            .ok_or("附件目录不可用")?;
        if required > 0
            && upgrade_store::disk_free_bytes(parent) < required.saturating_add(1024 * 1024)
        {
            m.blocked.push("附件目录空间不足或无法核实".into());
        }
        Ok(m)
    }
}

fn destination(root: &Path) -> Option<PathBuf> {
    let stack = stackcfg::read_toml_file(&root.join("stack.toml"))?;
    let be = stack.get("backend").and_then(|v| v.as_table());
    let work = stackcfg::resolve_cfg_path(
        root,
        be.and_then(|t| t.get("work_dir")?.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("work/backend"),
    );
    let env = |key: &str| {
        be?.get("env")?
            .as_table()?
            .iter()
            .find(|(k, _)| {
                if cfg!(windows) {
                    k.eq_ignore_ascii_case(key)
                } else {
                    k.as_str() == key
                }
            })?
            .1
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let config = env("DB_OPTION_FILE")
        .map(|v| stackcfg::resolve_cfg_path(&work, v))
        .unwrap_or_else(|| work.join("DbOption.toml"));
    let opt = stackcfg::read_toml_file(&config)?;
    let dir = opt
        .get("review_attachments")
        .and_then(|s| s.get("dir")?.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("review_attachments");
    let assets = stackcfg::resolve_cfg_path(&work, env("PLANT_ASSET_ROOT").unwrap_or("assets"));
    Some(stackcfg::resolve_cfg_path(&assets, dir))
}
fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() < 230
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
fn safe_filename(s: &str) -> bool {
    let Some((id, ext)) = s.rsplit_once('.') else {
        return false;
    };
    let u = id.to_ascii_uppercase();
    safe_id(id)
        && !matches!(u.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(u.len() == 4
            && (u.starts_with("LPT") || u.starts_with("COM"))
            && u.as_bytes()[3].is_ascii_digit())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "pdf"
                | "gif"
                | "dwg"
                | "dxf"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "csv"
        )
}
fn check_path(p: &Path) -> Result<(), String> {
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("附件路径必须为安全绝对路径".into());
    }
    for ancestor in p.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return Err("附件路径含重解析点".into());
                    }
                }
                if meta.is_symlink() {
                    return Err("附件路径含符号链接".into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err("无法核实附件目录".into()),
        }
    }
    Ok(())
}

fn digest(p: &Path) -> Result<(u64, [u8; 32]), String> {
    check_path(p)?;
    if !fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
        return Err("附件不是普通文件".into());
    }
    let f = fs::File::open(p).map_err(|_| "无法打开附件")?;
    if !f
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= 50 * 1024 * 1024)
    {
        return Err("无效附件".into());
    }
    let mut buf = vec![];
    f.take(50 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "读取附件失败")?;
    let ok = match p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => buf.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => buf.starts_with(b"\xff\xd8\xff"),
        "pdf" => buf[..buf.len().min(1024)].windows(5).any(|v| v == b"%PDF-"),
        "gif" => buf.starts_with(b"GIF8"),
        "doc" | "xls" => buf.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"),
        "docx" | "xlsx" => buf.starts_with(b"PK\x03\x04"),
        "dwg" | "dxf" | "csv" => true,
        _ => false,
    };
    if !ok || buf.is_empty() || buf.len() > 50 * 1024 * 1024 {
        return Err("附件内容不符".into());
    }
    Ok((buf.len() as u64, Sha256::digest(buf).into()))
}

impl Manifest {
    pub fn install(&self, item: &Item) -> Result<(), String> {
        let src = self.src.join(&item.name);
        let dst = self.dst.join(&item.name);
        let expected = (item.size, item.hash);
        if digest(&src)? != expected {
            return Err("源附件已变化".into());
        }
        check_path(&dst)?;
        if item.reuse {
            return if digest(&dst)? == expected {
                Ok(())
            } else {
                Err("复用附件已变化".into())
            };
        }
        fs::create_dir_all(&self.dst).map_err(|_| "无法创建附件目录")?;
        check_path(&dst)?;
        let mut input = fs::File::open(&src)
            .map_err(|_| "无法打开源附件")?
            .take(item.size + 1);
        let mut output =
            fs::File::create_new(&dst).map_err(|_| "无法创建附件，不会覆盖同名文件")?;
        io::copy(&mut input, &mut output)
            .and_then(|_| output.flush())
            .and_then(|_| output.sync_all())
            .map_err(|_| "附件复制失败，需人工核查")?;
        drop(output);
        if digest(&dst)? != expected {
            return Err("复制后附件不一致，需人工核查".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_cannot_escape_or_accept_an_executable() {
        for name in [
            "..",
            "../outside.pdf",
            r"..\outside.pdf",
            "CON.pdf",
            "file:stream.pdf",
            "file.pdf.exe",
            ".pdf",
            "file.html",
        ] {
            assert!(!safe_filename(name), "{name}");
        }
        for name in ["att-1.jpg", "att-9.pdf", "att-task_3.dwg", "att-2.dxf"] {
            assert!(safe_filename(name), "{name}");
        }
    }
}
