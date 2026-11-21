//! 几个 Win32 小调用（手写 extern，不给 windows-sys 加特性：加了会让 tokio 等一串基础包连带重编）。
//! 单实例：按安装根取名的命名互斥量 `Local\AiosDeployDashAgent-<根路径哈希>`（同 `winsys::acquire_single_instance`）。
//! 探 `stack.lock`：看有没有 stack 命令正在起停（用标准库的 `share_mode`，不加 extern）。

use std::path::Path;

use sha2::{Digest, Sha256};

/// 互斥量名字：安装根的完整路径（小写、斜杠统一）取 SHA-256 前 16 个十六进制字。
pub fn instance_mutex_name(root: &Path) -> String {
    let full = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let text = full.display().to_string().replace('/', "\\").trim_start_matches("\\\\?\\").to_lowercase();
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("Local\\AiosDeployDashAgent-{hex}")
}

/// 拿着它就是「这一个」；放掉（drop）就让出来。
pub struct InstanceGuard {
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

// SAFETY：句柄只在 drop 时关一次，不跨线程同时使用。
unsafe impl Send for InstanceGuard {}

/// 拿单实例锁。`Ok(None)` = 已经有一个在跑了。
pub fn acquire_single_instance(name: &str) -> std::io::Result<Option<InstanceGuard>> {
    imp::acquire(name)
}

/// 有没有 stack 命令（up、down、prepare）正在这个站点上起停（规范 045 R1）。
///
/// `stack.ps1` 起停时独占打开 `<站点根>\run\stack.lock`。这里不建文件、不共享地打开它，马上关上：文件不在或者打开得了是
/// `Ok(false)`，被占着是 `Ok(true)`，因为别的原因打不开是 `Err`（调用方写日志，照占着算）。
/// 打开的那一瞬间正好有 stack 命令来拿锁，那个命令会报「另一个 stack 命令在跑」（它只试一次）：只在守护要交任务之前探，
/// 窗口很短，交上的任务自己也要拿这把锁。
pub fn stack_lock_busy(root: &Path) -> Result<bool, String> {
    let path = crate::config::site_paths::stack_lock(root);
    match imp::open_exclusive(&path) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) if imp::is_sharing_violation(&e) => Ok(true),
        Err(e) => Err(format!("探不了 {}：{e}", path.display())),
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;

    use super::InstanceGuard;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attrs: *const c_void, initial_owner: i32, name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;

    pub fn acquire(name: &str) -> std::io::Result<Option<InstanceGuard>> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY：名字是以 0 结尾的 UTF-16；返回的句柄由 InstanceGuard 负责关。
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            let err = GetLastError();
            if handle.is_null() {
                return Err(std::io::Error::from_raw_os_error(err as i32));
            }
            if err == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(InstanceGuard { handle }))
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            // SAFETY：句柄来自 CreateMutexW，只关这一次。
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    /// 不建文件、不和别人共享地打开，马上关上。要带读权限：不读不写的打开不查共享冲突。
    pub fn open_exclusive(path: &Path) -> std::io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(path).map(drop)
    }

    /// ERROR_SHARING_VIOLATION（32）、ERROR_LOCK_VIOLATION（33）：别人开着它。
    pub fn is_sharing_violation(e: &std::io::Error) -> bool {
        matches!(e.raw_os_error(), Some(32 | 33))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    use super::InstanceGuard;

    pub fn acquire(_name: &str) -> std::io::Result<Option<InstanceGuard>> {
        Ok(Some(InstanceGuard {}))
    }

    pub fn open_exclusive(path: &Path) -> std::io::Result<()> {
        std::fs::File::open(path).map(drop)
    }

    pub fn is_sharing_violation(_e: &std::io::Error) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_refused_until_first_is_dropped() {
        let name = format!("Local\\AiosDeployDashAgent-test-{}", std::process::id());
        let first = acquire_single_instance(&name).unwrap();
        assert!(first.is_some());
        assert!(acquire_single_instance(&name).unwrap().is_none(), "第二个应当拿不到");
        drop(first);
        assert!(acquire_single_instance(&name).unwrap().is_some(), "第一个放掉之后能拿到");
    }

    #[test]
    fn stack_lock_is_busy_only_while_someone_holds_it() {
        let root = std::env::temp_dir().join(format!("deploy-agent-stack-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lock = crate::config::site_paths::stack_lock(&root);
        assert_eq!(stack_lock_busy(&root), Ok(false), "文件不在：没有 stack 命令在跑");
        assert!(!lock.exists(), "探的时候不建文件");
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(&lock, "").unwrap();
        assert_eq!(stack_lock_busy(&root), Ok(false), "文件在、没人开着：没占");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&lock).unwrap();
            assert_eq!(stack_lock_busy(&root), Ok(true), "像 stack.ps1 那样独占开着：占着");
            drop(held);
            assert_eq!(stack_lock_busy(&root), Ok(false), "放开以后：没占");

            let odd = root.join("odd");
            std::fs::create_dir_all(crate::config::site_paths::stack_lock(&odd)).unwrap();
            let err = stack_lock_busy(&odd).unwrap_err();
            assert!(err.contains("stack.lock"), "打不开又不是被占：原因带回去，照占着算：{err}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mutex_name_depends_on_root_only() {
        let a = instance_mutex_name(Path::new("D:\\x\\pkg"));
        let b = instance_mutex_name(Path::new("d:/X/PKG"));
        assert_eq!(a, b);
        assert!(a.starts_with("Local\\AiosDeployDashAgent-"));
        assert_eq!(a.len(), "Local\\AiosDeployDashAgent-".len() + 16);
    }
}
