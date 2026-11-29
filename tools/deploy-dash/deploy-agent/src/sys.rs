//! 几个 Win32 小调用（手写 extern，不给 windows-sys 加特性：加了会让 tokio 等一串基础包连带重编）。
//! 单实例：按安装根取名的两个命名互斥量 `Global\AiosDeployDashAgent-<根路径哈希>` 和 `Local\…`，一次拿两把（规范 045 P12；做法同 `winsys::acquire_single_instance`）；会话 0 里两个名字是同一个对象，只拿 Global。
//! 探 `stack.lock`：看有没有 stack 命令正在起停（用标准库的 `share_mode`，不加 extern）。
//! 开机自启：当前账户名（`GetUserNameExW`），盘符是不是映射的网络盘（`GetDriveTypeW`）。

use std::path::Path;

use sha2::{Digest, Sha256};

/// 一个安装根的单实例锁名字，两个用同一个哈希。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceNames {
    /// `Global\…`：整台机器一个。开机时起在会话 0 的代理和登录后起的代理靠它互相看得见。
    pub global: String,
    /// `Local\…`：只在本会话里有效。老代理只认这个名字，升级交接时新老两个代理靠它互相认得。
    pub local: String,
}

/// 互斥量名字：安装根的完整路径（小写、斜杠统一）取 SHA-256 前 16 个十六进制字，Global、Local 各一个。
pub fn instance_mutex_names(root: &Path) -> InstanceNames {
    let full = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let text = full.display().to_string().replace('/', "\\").trim_start_matches("\\\\?\\").to_lowercase();
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    InstanceNames { global: format!("Global\\AiosDeployDashAgent-{hex}"), local: format!("Local\\AiosDeployDashAgent-{hex}") }
}

#[cfg(test)]
impl InstanceNames {
    /// 单测用的一对名字：带标签和进程号，不和真代理、别的测试撞。
    pub(crate) fn for_test(tag: &str) -> Self {
        let pid = std::process::id();
        Self { global: format!("Global\\AiosDeployDashAgent-test-{tag}-{pid}"), local: format!("Local\\AiosDeployDashAgent-test-{tag}-{pid}") }
    }
}

/// 拿着它就是「这一个」；放掉（drop）就让出来。
pub struct InstanceGuard {
    /// Global、Local 两个；建不了 Global 时只有 Local；会话 0 里只有 Global。
    #[cfg(windows)]
    handles: Vec<*mut std::ffi::c_void>,
    /// Unix 上用临时目录下的 flock 文件句柄保持单实例锁，drop 时自动释放。
    #[cfg(not(windows))]
    _locks: Vec<std::fs::File>,
    note: Option<String>,
}

// SAFETY：句柄只在 drop 时各关一次，不跨线程同时使用。
unsafe impl Send for InstanceGuard {}

impl InstanceGuard {
    /// 建不了 Global、只拿了 Local 时的那句话，给调用方写进日志；两个都拿到了是 `None`。
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }
}

/// 拿单实例锁：先 Global 后 Local，拿不全就都放。`Ok(None)` = 已经有一个在跑了（不管在哪个会话；老代理只占 Local，也算）。
/// 建 Global 时出的不是「被占」的错：只拿 Local、照常起，原因在 [`InstanceGuard::note`]。
/// 会话 0（开机时任务计划起的）里 `Local\` 就是全局名字空间，Local 和 Global 是同一个互斥量：拿到 Global 就不再建 Local。
pub fn acquire_single_instance(names: &InstanceNames) -> std::io::Result<Option<InstanceGuard>> {
    imp::acquire(names)
}

/// 有没有 stack 命令（up、down、prepare）正在这个站点上起停（规范 045 R1）。
///
/// `stack.ps1` 起停时独占打开 `<站点根>\run\stack.lock`。这里不建文件、不共享地打开它，马上关上：文件不在或者打开得了是
/// `Ok(false)`，被占着是 `Ok(true)`，因为别的原因打不开是 `Err`（调用方写日志，照占着算）。
/// 打开的那一瞬间正好有 stack 命令来拿锁，那个命令会报「另一个 stack 命令在跑」（它只试一次）：只在守护要交任务之前探，
/// 窗口很短，交上的任务自己也要拿这把锁。
///
/// 别的系统上 `stack.sh` 拿的是这个文件上的 flock，探法是试着拿同一把锁，回答的含义一样。
pub fn stack_lock_busy(root: &Path) -> Result<bool, String> {
    let path = crate::config::site_paths::stack_lock(root);
    match imp::open_exclusive(&path) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) if imp::is_sharing_violation(&e) => Ok(true),
        Err(e) => Err(format!("探不了 {}：{e}", path.display())),
    }
}

/// 当前账户的「域\用户名」（`GetUserNameExW` 的 NameSamCompatible）；拿不到时退到环境变量 USERDOMAIN、USERNAME。
pub fn current_user() -> Option<String> {
    imp::current_user().or_else(|| {
        let name = std::env::var("USERNAME").ok().filter(|s| !s.is_empty())?;
        Some(match std::env::var("USERDOMAIN").ok().filter(|s| !s.is_empty()) {
            Some(domain) => format!("{domain}\\{name}"),
            None => name,
        })
    })
}

/// 这个盘符是不是映射的网络盘（`GetDriveTypeW` 是 DRIVE_REMOTE）。盘符映射跟着登录会话走：开机时没人登录，就没有它。
pub fn is_network_drive(letter: char) -> bool {
    imp::is_network_drive(letter)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;

    use super::{InstanceGuard, InstanceNames};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attrs: *const c_void, initial_owner: i32, name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }

    #[link(name = "secur32")]
    unsafe extern "system" {
        fn GetUserNameExW(format: i32, name: *mut u16, size: *mut u32) -> u8;
    }

    const NAME_SAM_COMPATIBLE: i32 = 2;
    const DRIVE_REMOTE: u32 = 4;

    pub fn current_user() -> Option<String> {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY：缓冲区和长度对得上；成功时 len 是不带结尾 0 的字数。
        if unsafe { GetUserNameExW(NAME_SAM_COMPATIBLE, buf.as_mut_ptr(), &mut len) } == 0 {
            return None;
        }
        buf.get(..len as usize).filter(|s| !s.is_empty()).map(String::from_utf16_lossy)
    }

    pub fn is_network_drive(letter: char) -> bool {
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY：以 0 结尾的 UTF-16。
        unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
    }

    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    /// 一个名字拿得怎么样。
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Take {
        Mine,
        /// 别人占着。
        Taken,
        /// 建不了，系统错误码。
        Failed(u32),
    }

    /// `CreateMutexW` 回来以后怎么算：已经有了（183）是别人占着；被拒绝访问（5）也是——别的权限级别的进程建的，
    /// 打不开正说明已经有人建了它。
    pub(super) fn classify(created: bool, err: u32) -> Take {
        match (created, err) {
            (true, ERROR_ALREADY_EXISTS) | (false, ERROR_ACCESS_DENIED) => Take::Taken,
            (true, _) => Take::Mine,
            (false, e) => Take::Failed(e),
        }
    }

    /// 建一个命名互斥量；不是自己的就马上关掉，只有 `Take::Mine` 带句柄。
    fn open(name: &str) -> (Take, *mut c_void) {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY：名字是以 0 结尾的 UTF-16；句柄要么在这里关掉，要么交给 InstanceGuard。
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            let take = classify(!handle.is_null(), GetLastError());
            if take != Take::Mine && !handle.is_null() {
                CloseHandle(handle);
                return (take, std::ptr::null_mut());
            }
            (take, handle)
        }
    }

    /// 本进程在不在会话 0。问不到时当不在，照登录会话的做法两把都拿。
    fn in_session_zero() -> bool {
        let mut session = u32::MAX;
        // SAFETY：本进程号和一个 u32 的地址。
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session) != 0 && session == 0 }
    }

    pub fn acquire(names: &InstanceNames) -> std::io::Result<Option<InstanceGuard>> {
        let mut guard = InstanceGuard { handles: Vec::with_capacity(2), note: None };
        match open(&names.global) {
            (Take::Mine, h) => guard.handles.push(h),
            (Take::Taken, _) => return Ok(None),
            (Take::Failed(e), _) => {
                let why = std::io::Error::from_raw_os_error(e as i32);
                guard.note = Some(format!("建不了跨会话的单实例互斥量 {}（{why}）：只用本会话的 {}，别的登录会话里起的代理认不出来", names.global, names.local));
            }
        }
        // 会话 0 里 Local 就是刚拿到的 Global：再建一次会回 183，把自己当成「已经有一个在跑」
        if !guard.handles.is_empty() && in_session_zero() {
            return Ok(Some(guard));
        }
        // 下面不成时 guard 跟着 drop，已经拿到的 Global 一起放掉
        match open(&names.local) {
            (Take::Mine, h) => {
                guard.handles.push(h);
                Ok(Some(guard))
            }
            (Take::Taken, _) => Ok(None),
            (Take::Failed(e), _) => Err(std::io::Error::from_raw_os_error(e as i32)),
        }
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            for handle in self.handles.drain(..) {
                // SAFETY：句柄来自 CreateMutexW，每个只关这一次。
                unsafe {
                    CloseHandle(handle);
                }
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
    use std::path::{Path, PathBuf};

    use super::{InstanceGuard, InstanceNames};

    fn lock_path(name: &str) -> PathBuf {
        let sanitized: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
            .collect();
        std::env::temp_dir().join(format!("{sanitized}.lock"))
    }

    fn try_lock_name(name: &str) -> std::io::Result<Option<std::fs::File>> {
        let path = lock_path(name);
        let file = match std::fs::OpenOptions::new().create(true).read(true).write(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => std::fs::File::open(&path)?,
            Err(e) => return Err(e),
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    pub fn acquire(names: &InstanceNames) -> std::io::Result<Option<InstanceGuard>> {
        let mut locks = Vec::with_capacity(2);
        match try_lock_name(&names.global)? {
            Some(f) => locks.push(f),
            None => return Ok(None),
        }
        if names.local != names.global {
            match try_lock_name(&names.local)? {
                Some(f) => locks.push(f),
                None => return Ok(None),
            }
        }
        Ok(Some(InstanceGuard { _locks: locks, note: None }))
    }

    /// `stack.sh` 起停时在这个文件上拿着一把独占的 flock。这里只读打开、试着拿同一把锁，拿到马上放掉；
    /// 别人拿着的时候回 WouldBlock。
    pub fn open_exclusive(path: &Path) -> std::io::Result<()> {
        let file = std::fs::File::open(path)?;
        file.try_lock().map_err(std::io::Error::from)?;
        let _ = file.unlock();
        Ok(())
    }

    pub fn is_sharing_violation(e: &std::io::Error) -> bool {
        e.kind() == std::io::ErrorKind::WouldBlock
    }

    pub fn current_user() -> Option<String> {
        std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .ok()
            .filter(|s| !s.is_empty())
    }

    pub fn is_network_drive(_letter: char) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_root_is_refused_until_the_first_is_dropped() {
        let root = std::env::temp_dir().join(format!("deploy-agent-instance-{}", std::process::id()));
        let first = acquire_single_instance(&instance_mutex_names(&root)).unwrap();
        assert!(first.as_ref().is_some_and(|g| g.note().is_none()), "Global、Local 都拿到");
        assert!(acquire_single_instance(&instance_mutex_names(&root)).unwrap().is_none(), "同一个根第二次拿不到");
        drop(first);
        assert!(acquire_single_instance(&instance_mutex_names(&root)).unwrap().is_some(), "第一个放掉之后能拿到");
    }

    #[test]
    fn an_old_agent_holding_only_local_keeps_the_new_one_out() {
        // 老代理只占 Local：配一个不相干的 Global 名字凑成一对来模拟
        let names = InstanceNames::for_test("old");
        let old = InstanceNames { global: format!("{}-old", names.global), local: names.local.clone() };
        let old_agent = acquire_single_instance(&old).unwrap().unwrap();
        assert!(acquire_single_instance(&names).unwrap().is_none(), "老代理占着 Local：拿不到");
        drop(old_agent);
        assert!(acquire_single_instance(&names).unwrap().is_some(), "拿不全时 Global 已经放了：老代理一走就拿得到");
    }

    #[test]
    fn an_agent_holding_global_from_another_session_keeps_this_one_out() {
        // 别的会话里的代理：Global 是同一个，它的 Local 在它自己的会话里，这边看不见
        let names = InstanceNames::for_test("global");
        let other = InstanceNames { global: names.global.clone(), local: format!("{}-other-session", names.local) };
        let _other = acquire_single_instance(&other).unwrap().unwrap();
        assert!(acquire_single_instance(&names).unwrap().is_none(), "Global 被占着：拿不到");
    }

    #[cfg(windows)]
    #[test]
    fn access_denied_counts_as_taken() {
        use imp::{Take, classify};
        assert_eq!(classify(true, 0), Take::Mine);
        assert_eq!(classify(true, 183), Take::Taken, "已经有了");
        assert_eq!(classify(false, 5), Take::Taken, "别的权限级别的进程建的，打不开也算有人在跑");
        assert_eq!(classify(false, 3), Take::Failed(3));
    }

    #[cfg(windows)]
    #[test]
    fn a_global_name_that_cannot_be_created_falls_back_to_local() {
        let names = InstanceNames::for_test("fallback");
        // 名字里多一级不存在的目录：CreateMutexW 报路径不对，不是被占
        let broken = InstanceNames { global: format!("{}\\missing\\x", names.global), local: names.local.clone() };
        let g = acquire_single_instance(&broken).unwrap().expect("建不了 Global：只用 Local，照常起");
        let note = g.note().expect("原因要交给调用方写日志");
        assert!(note.contains(&broken.global) && note.contains(&broken.local), "{note}");
        assert!(acquire_single_instance(&broken).unwrap().is_none(), "只剩 Local 也照样挡住第二个");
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
        #[cfg(not(windows))]
        {
            let held = std::fs::File::open(&lock).unwrap();
            held.lock().unwrap();
            assert_eq!(stack_lock_busy(&root), Ok(true), "像 stack.sh 那样拿着 flock：占着");
            drop(held);
            assert_eq!(stack_lock_busy(&root), Ok(false), "放开以后：没占");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn current_user_has_a_domain_and_the_system_drive_is_local() {
        assert!(current_user().is_some_and(|u| u.contains('\\')), "「域\\用户名」");
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(!is_network_drive(system.chars().next().unwrap()), "{system}");
    }

    #[test]
    fn mutex_names_depend_on_root_only() {
        let a = instance_mutex_names(Path::new("D:\\x\\pkg"));
        let b = instance_mutex_names(Path::new("d:/X/PKG"));
        assert_eq!(a, b);
        assert!(a.global.starts_with("Global\\AiosDeployDashAgent-"));
        assert_eq!(a.global.len(), "Global\\AiosDeployDashAgent-".len() + 16);
        assert_eq!(a.local, a.global.replacen("Global\\", "Local\\", 1), "同一个哈希；Local 是老代理认的那个名字");
    }
}
