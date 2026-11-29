//! `GET /v1/fs/probe`：只探「在不在 / 是不是目录 / 读不读得了」。不列目录、不回文件名和大小。
//! 读不读得了：目录用 `FILE_FLAG_BACKUP_SEMANTICS` 以读权限打开句柄（要的是「列目录」权限，但不真去列），文件就以读打开。
//! 支持本地绝对路径和网络共享 UNC 路径（`\\服务器\共享\...`、`//服务器/共享/...`，并兼容误贴成双反斜杠的 `\\\\服务器\\共享\\...`）；
//! 不收设备路径（`\\?\`、`\\.\`）。

use std::path::Path;

/// 探的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub exists: bool,
    pub is_dir: bool,
    pub readable: bool,
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

fn starts_with_double_sep(s: &str) -> bool {
    let mut chars = s.chars();
    matches!((chars.next(), chars.next()), (Some(a), Some(b)) if is_sep(a) && is_sep(b))
}

/// 规范化路径：
/// - 普通本地路径原样去首尾空白；
/// - 网络共享路径（`\\srv\share\sub`、`//srv/share/sub`，或从 JSON/TOML 误贴的双反斜杠 `\\\\srv\\share\\sub`）
///   统一规范成 `\\srv\share\sub`；设备路径（首段为 `?` 或 `.`）不做改写，留给 [`check_and_normalize_path`] 拦截。
pub fn normalize_path(path: &str) -> String {
    let s = path.trim();
    if !starts_with_double_sep(s) {
        return s.to_string();
    }
    let parts: Vec<&str> = s.trim_start_matches(is_sep).split(is_sep).filter(|seg| !seg.is_empty()).collect();
    if matches!(parts.first().copied(), Some("?" | ".")) || parts.len() < 2 {
        return s.to_string();
    }
    format!("\\\\{}", parts.join("\\"))
}

/// 路径合不合规矩；合规矩返回规范化后的路径，不合规矩回原因。
pub fn check_and_normalize_path(path: &str) -> Result<String, String> {
    let s = path.trim();
    if s.is_empty() {
        return Err("path 不能是空的".into());
    }
    if s.len() > 1024 {
        return Err("path 太长".into());
    }
    if s.chars().any(|c| c.is_control()) {
        return Err("path 里有控制字符".into());
    }
    if starts_with_double_sep(s) {
        let parts: Vec<&str> = s.trim_start_matches(is_sep).split(is_sep).filter(|seg| !seg.is_empty()).collect();
        if matches!(parts.first().copied(), Some("?" | ".")) {
            return Err("不探设备路径（\\\\?\\、\\\\.\\）".into());
        }
        if parts.len() < 2 || matches!(parts[0], "." | "..") || matches!(parts[1], "." | "..") {
            return Err("网络路径格式不对，请写成 \\\\服务器\\共享名\\子目录".into());
        }
        return Ok(format!("\\\\{}", parts.join("\\")));
    }
    if !Path::new(s).is_absolute() {
        return Err("要写完整路径，例如 D:\\AVEVA\\Projects 或 \\\\服务器\\共享\\E3D".into());
    }
    Ok(s.to_string())
}

/// 路径合不合规矩；不合规矩回原因。
pub fn check_path(path: &str) -> Result<(), String> {
    check_and_normalize_path(path).map(|_| ())
}

pub fn probe(path: &str) -> Probe {
    let norm = normalize_path(path);
    let p = Path::new(&norm);
    match std::fs::metadata(p) {
        Ok(m) => Probe { exists: true, is_dir: m.is_dir(), readable: can_open(p, m.is_dir()) },
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Probe { exists: true, is_dir: false, readable: false },
        Err(_) => Probe { exists: false, is_dir: false, readable: false },
    }
}

#[cfg(windows)]
fn can_open(p: &Path, is_dir: bool) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    if is_dir {
        o.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    o.open(p).is_ok()
}

#[cfg(not(windows))]
fn can_open(p: &Path, is_dir: bool) -> bool {
    if is_dir { std::fs::read_dir(p).is_ok() } else { std::fs::File::open(p).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_dir_file_and_missing() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "x").unwrap();
        assert_eq!(probe(&dir.display().to_string()), Probe { exists: true, is_dir: true, readable: true });
        assert_eq!(probe(&f.display().to_string()), Probe { exists: true, is_dir: false, readable: true });
        assert_eq!(probe(&dir.join("没有").display().to_string()), Probe { exists: false, is_dir: false, readable: false });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepts_unc_and_refuses_device_relative_and_control_chars() {
        assert_eq!(check_and_normalize_path("\\\\server\\share").unwrap(), "\\\\server\\share");
        assert_eq!(check_and_normalize_path("//server/share/sub").unwrap(), "\\\\server\\share\\sub");
        assert_eq!(
            check_and_normalize_path("\\\\10.30.230.8\\projects$\\E3D2.1").unwrap(),
            "\\\\10.30.230.8\\projects$\\E3D2.1"
        );
        assert_eq!(
            check_and_normalize_path("\\\\\\\\10.30.230.8\\\\projects$\\\\E3D2.1").unwrap(),
            "\\\\10.30.230.8\\projects$\\E3D2.1"
        );
        assert!(check_path("\\\\").is_err());
        assert!(check_path("\\\\server").is_err());
        assert!(check_path("\\\\server\\").is_err());
        assert!(check_path("//server/").is_err());
        assert!(check_path("\\\\?\\C:\\x").is_err());
        assert!(check_path("\\\\.\\COM1").is_err());
        assert!(check_path("//?/C:/x").is_err());
        assert!(check_path("\\\\?\\UNC\\server\\share").is_err());
        assert!(check_path("\\\\\\\\?\\\\C:\\\\x").is_err());
        assert!(check_path("relative\\dir").is_err());
        assert!(check_path("C:x").is_err());
        assert!(check_path("C:\\a\nb").is_err());
        assert!(check_path("").is_err());
        #[cfg(windows)]
        assert!(check_path("D:\\AVEVA\\Projects").is_ok());
        #[cfg(not(windows))]
        assert!(check_path("/opt/aveva/projects").is_ok());
    }
}
