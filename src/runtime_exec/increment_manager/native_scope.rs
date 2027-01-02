//! 原生通知只缩短已知本地目录的发现时间。轮询与整面对账独立保留。
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::watch_helpers::{
    DEFAULT_WATCH_MIN_SWEEP_GAP_SECS, parse_native_events_flag, remote_io, watched_dir_key_set,
};
use crate::e3d_direct::project_paths::path_key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativePolicy {
    Local,
    All,
    Off,
}

impl NativePolicy {
    pub(super) fn parse(raw: Option<&str>) -> Self {
        match raw {
            None => Self::Local,
            Some(value) if value.trim().eq_ignore_ascii_case("auto") => Self::Local,
            Some(_) if parse_native_events_flag(raw) => Self::All,
            _ => Self::Off,
        }
    }

    /// 路径只在初次挂载和重挂时归类。显式开关不需要磁盘探测。
    pub(super) async fn targets(self, dirs: &[PathBuf]) -> Vec<PathBuf> {
        match self {
            Self::Off => vec![],
            Self::All => dirs.to_vec(),
            Self::Local => {
                let mut candidates = dirs.to_vec();
                remote_io(move || {
                    let local = local_directory_filter();
                    candidates.retain(|dir| local(dir));
                    candidates
                })
                .await
            }
        }
    }
}

// Windows 的盘符可能来自映射共享，目录联接还可能指向别的卷。
// 先判断盘符，再检查最终落点，遇到 UNC、设备路径或解析错误均保留轮询。
#[cfg(windows)]
fn local_directory_filter() -> impl Fn(&Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

    fn fixed_drive(path: &Path) -> bool {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return false;
        };
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: root 是以 NUL 结尾的 UTF-16 盘符根路径，调用期间一直有效。
        unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
    }

    |path| {
        std::path::absolute(path).is_ok_and(|p| fixed_drive(&p))
            && path
                .canonicalize()
                .is_ok_and(|p| fixed_drive(&p) && p.is_dir())
    }
}

/// mountinfo 的前三列是挂载号、父挂载号与设备号。挂载点可能不是 UTF-8。
#[cfg(any(target_os = "linux", test))]
fn local_linux_device(row: &[u8]) -> Option<(u32, u32)> {
    let mut fields = row.split(|&byte| byte == b' ');
    let device = std::str::from_utf8(fields.nth(2)?).ok()?;
    let (major, minor) = device.split_once(':')?;
    // 跳过根、挂载点、挂载选项，再跳过任意数量的可选字段。
    fields.nth(2)?;
    fields.find(|field| *field == b"-")?;
    match fields.next()? {
        b"ext2" | b"ext3" | b"ext4" | b"xfs" | b"btrfs" | b"f2fs" | b"tmpfs" => {
            Some((major.parse().ok()?, minor.parse().ok()?))
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn local_directory_filter() -> impl Fn(&Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    // 不对挂载的 NFS/CIFS 调 statfs。只读本进程的挂载表，按设备号核对目录，
    // 因而 bind mount 和符号链接都使用实际文件系统。未知类型不猜。
    let mounts = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    let devices: HashSet<_> = mounts
        .split(|&byte| byte == b'\n')
        .filter_map(local_linux_device)
        .map(|(major, minor)| libc::makedev(major, minor))
        .collect();
    move |path| {
        path.metadata()
            .is_ok_and(|m| m.is_dir() && devices.contains(&m.dev()))
    }
}

#[test]
fn linux_mounts_only_accept_known_local_filesystems() {
    for fs in ["ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "tmpfs"] {
        let row = format!("36 25 259:312 /data /mnt rw shared:1 - {fs} volume rw");
        assert_eq!(local_linux_device(row.as_bytes()), Some((259, 312)));
    }
    for fs in [
        "cifs",
        "smb3",
        "nfs",
        "nfs4",
        "9p",
        "fuse.sshfs",
        "overlay",
        "unknown",
    ] {
        let row = format!("36 25 0:80 / /mnt rw - {fs} source rw");
        assert_eq!(local_linux_device(row.as_bytes()), None);
    }
    assert_eq!(
        local_linux_device(b"36 25 0:80 / /\xff rw - tmpfs tmpfs rw"),
        Some((0, 80))
    );
    for row in [
        "",
        "36 25 2:3 - ext4",
        "36 25 bad:3 / / rw - xfs",
        "36 25 8:2 / / rw ext4",
    ] {
        assert_eq!(local_linux_device(row.as_bytes()), None);
    }
}

#[cfg(target_os = "macos")]
fn local_directory_filter() -> impl Fn(&Path) -> bool {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    |path| {
        if !path.is_dir() {
            return false;
        }
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mut info = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: statfs follows links. The NUL-terminated path and writable
        // output live through this call, and the output is read only on success.
        unsafe {
            libc::statfs(path.as_ptr(), info.as_mut_ptr()) == 0
                && info.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn local_directory_filter() -> impl Fn(&Path) -> bool {
    |_| false
}

/// 共享目录沿用 5 秒保护。只有整批变化都在自动选中的本地目录下才走 1 秒。
pub(super) struct SweepPacing {
    override_gap: Option<Duration>,
    local_dirs: HashSet<String>,
}

impl SweepPacing {
    pub(super) fn new(policy: NativePolicy, dirs: &[PathBuf], override_secs: Option<u64>) -> Self {
        Self {
            override_gap: override_secs.map(Duration::from_secs),
            local_dirs: if policy == NativePolicy::Local {
                watched_dir_key_set(dirs)
            } else {
                HashSet::new()
            },
        }
    }

    pub(super) fn gap(&self, pending: &super::WatchPendingNotes) -> Duration {
        if let Some(value) = self.override_gap {
            return value;
        }
        if !pending.rescan
            && !pending.paths.is_empty()
            && pending.paths.iter().all(|path| {
                path.parent()
                    .is_some_and(|dir| self.local_dirs.contains(&path_key(dir)))
            })
        {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(DEFAULT_WATCH_MIN_SWEEP_GAP_SECS)
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_local_watcher_uses_the_destination_volume() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("project");
    let actual = dir.path().join("ams000");
    std::fs::create_dir(&actual).unwrap();
    std::os::unix::fs::symlink(&actual, &link).unwrap();
    let local = local_directory_filter();
    assert!(local(&actual) && local(&link));
    let file = actual.join("ams8000_0001");
    std::fs::write(&file, b"header").unwrap();
    assert!(!local(&file));
    assert!(!local(&dir.path().join("missing")));
}
