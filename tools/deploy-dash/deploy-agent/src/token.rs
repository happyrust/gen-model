//! 令牌（设计第 6 节、R1 / R8）：每台服务器一个共享令牌。
//!
//! - 第一次起来时生成：32 字节随机数（操作系统的随机源），base64url 不带 `=`，写 `<根>\run\gui\agent.token`。
//! - 文件 ACL 只给当前账户：先建空文件、把它的权限表整个换成「不继承、只有当前账户一条完全控制」
//!   （`SetNamedSecurityInfoW`；文件上原来直接写着的别人的权限也一并换掉），再写内容、改名就位——
//!   令牌落盘的那一刻文件已经只有本账户能读。
//! - 代理内存里只留令牌的 SHA-256，比较用常量时间（`subtle`）。令牌文件换了（`rotate-token`）就重读。
//! - 令牌不进日志、不进审计、`Debug` 里打成 `••••`。

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// 令牌明文（只在生成、写文件、`show-token` 时出现）。
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn generate() -> anyhow::Result<Token> {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes).map_err(|e| anyhow::anyhow!("取不到随机数：{e}"))?;
        Ok(Token(base64url(&bytes)))
    }

    /// 只给单测、工具用：拿一段现成的文字当令牌。
    pub fn from_text(text: &str) -> Token {
        Token(text.trim().to_string())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn hash(&self) -> TokenHash {
        TokenHash::of(&self.0)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(••••)")
    }
}

/// 令牌的 SHA-256。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn of(text: &str) -> TokenHash {
        TokenHash(Sha256::digest(text.trim().as_bytes()).into())
    }

    /// 常量时间比较：先把对方给的也做一次 SHA-256，再逐字节比，耗时和对不对、对到第几位都无关。
    pub fn matches(&self, presented: &str) -> bool {
        let other = TokenHash::of(presented);
        bool::from(self.0.ct_eq(&other.0))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 常量时间比对用户名和密码（先各自 SHA-256 再逐字节比）。
pub fn verify_credentials(expected_user: &str, expected_pass: &str, user: &str, pass: &str) -> bool {
    let eu: [u8; 32] = Sha256::digest(expected_user.trim().as_bytes()).into();
    let pu: [u8; 32] = Sha256::digest(user.trim().as_bytes()).into();
    let ep: [u8; 32] = Sha256::digest(expected_pass.as_bytes()).into();
    let pp: [u8; 32] = Sha256::digest(pass.as_bytes()).into();
    bool::from(eu.ct_eq(&pu) & ep.ct_eq(&pp))
}

/// 签发短期会话令牌：`sess1.<过期时间戳>.<用户名base64url>.<HMAC-SHA256>`。
pub fn issue_session_token(secret: &TokenHash, username: &str, now_unix: u64, ttl_secs: u64) -> String {
    let exp = now_unix.saturating_add(ttl_secs);
    let user_b64 = base64url(username.as_bytes());
    let payload = format!("sess1.{exp}.{user_b64}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("32-byte key");
    mac.update(payload.as_bytes());
    let sig = base64url(&mac.finalize().into_bytes());
    format!("{payload}.{sig}")
}

/// 验签会话令牌：未过期且签名一致时返回用户名。
pub fn verify_session_token(secret: &TokenHash, token: &str, now_unix: u64) -> Option<String> {
    let rest = token.trim().strip_prefix("sess1.")?;
    let (exp_s, rest) = rest.split_once('.')?;
    let (user_b64, sig_b64) = rest.split_once('.')?;
    if sig_b64.contains('.') {
        return None;
    }
    let exp: u64 = exp_s.parse().ok()?;
    if now_unix > exp {
        return None;
    }
    let payload = format!("sess1.{exp_s}.{user_b64}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(payload.as_bytes());
    let expected_sig = mac.finalize().into_bytes();
    let got_sig = base64url_decode(sig_b64)?;
    if got_sig.len() != expected_sig.len() || !bool::from(got_sig.ct_eq(&expected_sig)) {
        return None;
    }
    let user_bytes = base64url_decode(user_b64)?;
    String::from_utf8(user_bytes).ok().filter(|u| !u.is_empty())
}

pub fn base64url_decode(raw: &str) -> Option<Vec<u8>> {
    let clean = raw.trim().trim_end_matches('=');
    if clean.is_empty() || clean.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in clean.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash(••••)")
    }
}

/// base64url，不带 `=`。
pub fn base64url(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

/// 读令牌文件（去掉首尾空白）。
pub fn read(path: &Path) -> std::io::Result<Token> {
    let text = std::fs::read_to_string(path)?;
    let t = text.trim();
    if t.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "令牌文件是空的"));
    }
    Ok(Token(t.to_string()))
}

/// 有就读，没有就生成一个写进去。返回（令牌，是不是新生成的，ACL 的说明）。
pub fn ensure(path: &Path, protect: bool) -> anyhow::Result<(Token, bool, String)> {
    match read(path) {
        Ok(t) => Ok((t, false, String::new())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let t = Token::generate()?;
            let note = write(path, &t, protect)?;
            Ok((t, true, note))
        }
        Err(e) => Err(anyhow::anyhow!("读不了令牌文件 {}：{e}", path.display())),
    }
}

/// 写令牌文件：建空的临时文件 → 设 ACL → 写内容 → 改名盖过旧的。返回 ACL 的说明（设不上时是原因）。
pub fn write(path: &Path, token: &Token, protect: bool) -> anyhow::Result<String> {
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("令牌文件路径没有上级目录"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = tmp_path(path);
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, b"")?;
    let note = if protect {
        match protect_file(&tmp) {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(anyhow::anyhow!("没能把令牌文件设成只有当前账户能读：{e:#}"));
            }
        }
    } else {
        "没有设 ACL（单测）".to_string()
    };
    std::fs::write(&tmp, format!("{}\r\n", token.expose()))?;
    std::fs::rename(&tmp, path)?;
    Ok(note)
}

/// 写受保护的文本/JSON 文件（临时文件 → 设 ACL → 写内容 → 改名替换）。
pub fn write_protected_bytes(path: &Path, content: &[u8], protect: bool) -> anyhow::Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow::anyhow!("路径没有上级目录"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = tmp_path(path);
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, b"")?;
    if protect {
        if let Err(e) = protect_file(&tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow::anyhow!("没能把文件设成只有当前账户能读：{e:#}"));
        }
    }
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 换一个新令牌（`rotate-token`）。在跑的代理看到文件变了会重读，旧令牌立刻失效。
pub fn rotate(path: &Path, protect: bool) -> anyhow::Result<Token> {
    let t = Token::generate()?;
    write(path, &t, protect)?;
    Ok(t)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".new");
    path.with_file_name(name)
}

/// 定位 `SystemRoot\System32` 下的系统工具，避免依赖 PATH 劫持。
fn sys32(exe: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
        .join("System32")
        .join(exe)
}

/// 当前账户的 SID（`whoami /user /fo csv /nh` 的第二列），拿不到就是 None。
pub fn current_user_sid() -> Option<String> {
    let mut cmd = Command::new(sys32("whoami.exe"));
    cmd.args(["/user", "/fo", "csv", "/nh"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| !l.trim().is_empty())?;
    let sid = line.rsplit(',').next()?.trim().trim_matches('"').to_string();
    sid.starts_with("S-1-").then_some(sid)
}

/// `icacls` 的参数：去掉继承来的权限，只给 `account` 完全控制。`account` 是 SID 时前面加 `*`。
/// 只在拿不到当前账户的 SID 时用（见 `protect_file`）：文件上直接写着的别人的权限，它去不掉。
pub fn icacls_args(path: &Path, account: &str) -> Vec<String> {
    let who = if account.starts_with("S-1-") { format!("*{account}") } else { account.to_string() };
    vec![path.display().to_string(), "/inheritance:r".into(), "/grant:r".into(), format!("{who}:(F)")]
}

/// 是不是 SID 的文字写法：`S-1-` 后面只有数字和单个的 `-`。要拼进 SDDL 的账户先过这一关，别的字符一律不收。
#[cfg(windows)]
fn is_sid_text(text: &str) -> bool {
    text.strip_prefix("S-1-").is_some_and(|rest| rest.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())))
}

/// 把文件的权限表（DACL）整个换成「不继承、只有 `sid` 一条完全控制」。
/// 原来的条目不管是继承来的还是直接写在文件上的，一条都不留。
#[cfg(windows)]
fn replace_acl(path: &Path, sid: &str) -> anyhow::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl: *const u16, revision: u32, sd: *mut *mut c_void, size: *mut u32) -> i32;
        fn GetSecurityDescriptorDacl(sd: *const c_void, present: *mut i32, dacl: *mut *mut c_void, defaulted: *mut i32) -> i32;
        fn SetNamedSecurityInfoW(name: *const u16, object_type: u32, info: u32, owner: *const c_void, group: *const c_void, dacl: *const c_void, sacl: *const c_void) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    if !is_sid_text(sid) {
        anyhow::bail!("{sid:?} 不是 SID 的写法");
    }
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        anyhow::bail!("路径里有 NUL 字符");
    }
    name.push(0);
    // SDDL：`D:P` 是权限表不继承，`(A;;FA;;;<SID>)` 是给这个 SID 完全控制；就这一条。
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})").encode_utf16().chain(std::iter::once(0)).collect();

    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: sddl 以 NUL 结尾，调用期间一直有效；sd 是局部变量的地址。
    let converted = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) };
    if converted == 0 || sd.is_null() {
        anyhow::bail!("生成安全描述符没成：{}", std::io::Error::last_os_error());
    }
    let (mut present, mut defaulted) = (0i32, 0i32);
    let mut dacl: *mut c_void = std::ptr::null_mut();
    // SAFETY: sd 是上一步刚拿到的描述符；三个出参都是局部变量的地址。
    let got = unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
    let result = if got == 0 {
        Err(anyhow::anyhow!("从安全描述符里取权限表没成：{}", std::io::Error::last_os_error()))
    } else if present == 0 || dacl.is_null() {
        Err(anyhow::anyhow!("安全描述符里没有权限表"))
    } else {
        // SAFETY: name 以 NUL 结尾，调用期间一直有效；dacl 指在 sd 里面，sd 这时还没释放。
        let code = unsafe { SetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, std::ptr::null(), std::ptr::null(), dacl, std::ptr::null()) };
        if code == 0 { Ok(()) } else { Err(anyhow::anyhow!("换文件的权限表没成：{}", std::io::Error::from_raw_os_error(code as i32))) }
    };
    // SAFETY: sd 是转换那一步分配的，只在这里释放一次；之后不再用 dacl。
    unsafe {
        LocalFree(sd);
    }
    result
}

/// 把文件的 ACL 设成只有当前账户（设计写的是 `:R`；这里给 `(F)`，代理要能改写、换令牌）。
///
/// 做法是把权限表整个换掉（`replace_acl`），不在原来的上面增减。`icacls /inheritance:r /grant:r` 只去掉继承来的条目，
/// 文件上直接写着的别人的权限会留下：上级目录不往下传权限时，新建的文件自带系统给的几条直接权限
/// （SYSTEM、登录会话），收紧完还在。
/// 拿不到当前账户的 SID 时退回 `icacls` 加账户名；这时直接写着的条目去不掉，返回的说明里照实写。
pub fn protect_file(path: &Path) -> anyhow::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        return Ok("权限只给当前账户（0600）".to_string());
    }
    #[cfg(not(unix))]
    {
        #[cfg(windows)]
        {
            if let Some(sid) = current_user_sid() {
                replace_acl(path, &sid)?;
                return Ok(format!("ACL 只给当前账户（{sid}）"));
            }
        }
        let account = std::env::var("USERNAME")
            .ok()
            .map(|user| match std::env::var("USERDOMAIN") {
                Ok(d) if !d.is_empty() => format!("{d}\\{user}"),
                _ => user,
            })
            .ok_or_else(|| anyhow::anyhow!("认不出当前账户"))?;
        let mut cmd = Command::new(sys32("icacls.exe"));
        cmd.args(icacls_args(path, &account));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output()?;
        if !out.status.success() {
            anyhow::bail!("icacls 退出码 {:?}：{}", out.status.code(), decode_console(&out.stdout).trim());
        }
        Ok(format!("ACL 给了当前账户（{account}）、去掉了继承来的权限；没拿到账户的 SID，文件上直接写着的别人的权限（如果有）去不掉"))
    }
}

/// 控制台程序的输出：先当 UTF-8，不是就按系统代码页（CP936 / GBK 与 ACP）解码。
pub fn decode_console(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        if let Some(s) = decode_codepage(bytes, 936).or_else(|| decode_codepage(bytes, 0)) {
            return s;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn decode_codepage(bytes: &[u8], code_page: u32) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let Ok(len) = i32::try_from(bytes.len()) else { return None };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(code_page: u32, flags: u32, mb: *const u8, cb_mb: i32, wc: *mut u16, cch_wc: i32) -> i32;
    }
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
    let flags = if code_page == 936 { MB_ERR_INVALID_CHARS } else { 0 };
    // SAFETY: 仅按 bytes 长度只读转换为 UTF-16。
    let needed = unsafe { MultiByteToWideChar(code_page, flags, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe { MultiByteToWideChar(code_page, flags, bytes.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(String::from_utf16_lossy(&wide))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_known_values() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn generated_tokens_are_long_and_different() {
        let a = Token::generate().unwrap();
        let b = Token::generate().unwrap();
        assert_eq!(a.expose().len(), 43);
        assert_ne!(a, b);
        assert_eq!(format!("{a:?}"), "Token(••••)");
    }

    #[test]
    fn hash_matches_only_the_same_token() {
        let h = Token::from_text("fake-token-for-tests").hash();
        assert!(h.matches("fake-token-for-tests"));
        assert!(h.matches("  fake-token-for-tests\r\n"));
        assert!(!h.matches("fake-token-for-tests2"));
        assert!(!h.matches(""));
    }

    #[test]
    fn icacls_args_use_sid_star_syntax() {
        let a = icacls_args(Path::new("D:\\r\\run\\gui\\agent.token"), "S-1-5-21-1-2-3-1001");
        assert_eq!(a, vec!["D:\\r\\run\\gui\\agent.token", "/inheritance:r", "/grant:r", "*S-1-5-21-1-2-3-1001:(F)"]);
        let b = icacls_args(Path::new("x"), "PC\\user");
        assert_eq!(b[3], "PC\\user:(F)");
    }

    #[test]
    fn ensure_creates_once_then_reads_back_and_rotate_changes_it() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("run").join("gui").join("agent.token");
        let (t1, created, _) = ensure(&path, false).unwrap();
        assert!(created);
        let (t2, created, _) = ensure(&path, false).unwrap();
        assert!(!created);
        assert_eq!(t1, t2);
        let t3 = rotate(&path, false).unwrap();
        assert_ne!(t1, t3);
        assert_eq!(read(&path).unwrap(), t3);
        assert!(!tmp_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 真设一次 ACL（只动临时目录里自己建的文件），再用 PowerShell 的 Get-Acl 核对：不继承、只剩一条。
    #[cfg(windows)]
    #[test]
    fn token_file_acl_is_current_account_only() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("agent.token");
        let t = Token::from_text("fake-token-for-acl-test");
        write(&path, &t, true).unwrap();
        // 脚本里不用双引号：Rust 给参数加的 \" 转义经 powershell.exe 的命令行解析后不可靠
        let script = format!(
            "$a = Get-Acl -LiteralPath '{}'; Write-Output $a.AreAccessRulesProtected; Write-Output $a.Access.Count",
            path.display().to_string().replace('\'', "''")
        );
        // 单测常在 pwsh 7 底下跑：它的 PSModulePath 会让 Windows PowerShell 去加载 7 的模块而失败
        let out = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &script]).env_remove("PSModulePath").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(text, "True 1", "ACL 应当不继承、只有一条：{text}；各条是谁：{}；{}", acl_of(&path), String::from_utf8_lossy(&out.stderr));
        assert_eq!(read(&path).unwrap(), t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 用 PowerShell 的 Get-Acl 读回一个文件的 ACL：是不是不继承、有几条、各是谁（SID）。
    #[cfg(windows)]
    fn acl_of(path: &Path) -> String {
        // 脚本里不用双引号、拿掉 PSModulePath，原因同上一条测试
        let script = format!(
            "$a = Get-Acl -LiteralPath '{}'; $r = @($a.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])); Write-Output $a.AreAccessRulesProtected; Write-Output $r.Count; foreach ($x in $r) {{ Write-Output $x.IdentityReference.Value }}",
            path.display().to_string().replace('\'', "''")
        );
        let out = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &script]).env_remove("PSModulePath").output().unwrap();
        assert!(out.status.success(), "Get-Acl 没跑成：{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// 文件上直接写着别人的权限（不是继承来的）：收紧以后也只剩当前账户一条。
    /// `icacls /inheritance:r /grant:r` 只去掉继承来的条目，直接写着的去不掉。
    #[cfg(windows)]
    #[test]
    fn protect_file_drops_entries_written_on_the_file_itself() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-acl-direct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.token.new");
        std::fs::write(&path, b"").unwrap();
        // 给「所有人」「本机用户组」各直接写一条读权限；用固定的 SID，不靠账户名和系统语言
        for who in ["*S-1-1-0:(R)", "*S-1-5-32-545:(R)"] {
            let out = Command::new(sys32("icacls.exe")).arg(&path).args(["/grant", who]).output().unwrap();
            assert!(out.status.success(), "icacls /grant {who}：{}", decode_console(&out.stdout).trim());
        }
        let before = acl_of(&path);
        assert!(before.contains("S-1-1-0"), "先得真有直接写上去的条目：{before}");
        protect_file(&path).unwrap();
        let me = current_user_sid().unwrap();
        assert_eq!(acl_of(&path), format!("True 1 {me}"), "收紧之前是：{before}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 上级目录不往下传权限时，新建的文件带着系统默认给的几条直接权限（SYSTEM、登录会话、本账户）。
    /// 写完令牌文件同样只剩当前账户一条。
    #[cfg(windows)]
    #[test]
    fn token_file_acl_is_exact_in_a_folder_that_passes_nothing_down() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-acl-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let me = current_user_sid().unwrap();
        // 目录自己不继承，只给当前账户一条「仅此文件夹」的完全控制：里面新建的文件什么也继承不到
        let out = Command::new(sys32("icacls.exe")).arg(&dir).args(["/inheritance:r", "/grant:r", &format!("*{me}:(F)")]).output().unwrap();
        assert!(out.status.success(), "icacls：{}", decode_console(&out.stdout).trim());
        let path = dir.join("agent.token");
        let t = Token::from_text("fake-token-for-acl-test");
        write(&path, &t, true).unwrap();
        assert_eq!(acl_of(&path), format!("True 1 {me}"));
        assert_eq!(read(&path).unwrap(), t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 账户要拼进 SDDL：只认 `S-1-` 加数字和单个的 `-`，括号、分号、空白一律进不来。
    #[cfg(windows)]
    #[test]
    fn sid_text_is_digits_and_dashes_only() {
        for good in ["S-1-1-0", "S-1-5-18", "S-1-5-21-1-2-3-1001"] {
            assert!(is_sid_text(good), "{good:?}");
        }
        for bad in ["", "S-1-", "S-1-5-", "S-1--5", "s-1-5-18", " S-1-5-18", "S-1-5-18 ", "S-1-5-18;", "S-1-5-18)(A;;FA;;;WD", "*S-1-5-18", "PC\\user", "WD"] {
            assert!(!is_sid_text(bad), "{bad:?}");
        }
    }

    /// 不是 SID 写法的账户到不了系统接口：报错，文件的权限原样不动。系统接口报错（文件不存在）也是报错，不当成设好了。
    #[cfg(windows)]
    #[test]
    fn replace_acl_refuses_a_non_sid_and_reports_system_errors() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-acl-refuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.token.new");
        std::fs::write(&path, b"").unwrap();
        let before = acl_of(&path);
        // 不拦的话拼出来是 D:P(A;;FA;;;S-1-1-0)(A;;FA;;;S-1-5-32-545)：所有人、本机用户组都拿到完全控制
        let err = replace_acl(&path, "S-1-1-0)(A;;FA;;;S-1-5-32-545").unwrap_err();
        assert!(format!("{err:#}").contains("不是 SID"), "{err:#}");
        assert_eq!(acl_of(&path), before);
        let me = current_user_sid().unwrap();
        assert!(replace_acl(&dir.join("no-such-file"), &me).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn decode_console_handles_utf8_and_cp936() {
        assert_eq!(decode_console("正常UTF8".as_bytes()), "正常UTF8");
        // GBK/CP936 "测试" = B2 E2 CA D4
        assert_eq!(decode_console(&[0xB2, 0xE2, 0xCA, 0xD4]), "测试");
    }

    #[test]
    fn session_token_issue_verify_and_credentials() {
        assert!(verify_credentials("admin", "admin", " admin ", "admin"));
        assert!(!verify_credentials("admin", "admin", "admin", "wrong"));
        assert!(!verify_credentials("admin", "admin", "user", "admin"));

        let secret = TokenHash::of("server-secret-key");
        let tok = issue_session_token(&secret, "admin", 1000, 3600);
        assert_eq!(verify_session_token(&secret, &tok, 1000).as_deref(), Some("admin"));
        assert_eq!(verify_session_token(&secret, &tok, 4600).as_deref(), Some("admin"));
        assert_eq!(verify_session_token(&secret, &tok, 4601), None);

        let wrong_secret = TokenHash::of("other-secret");
        assert_eq!(verify_session_token(&wrong_secret, &tok, 1000), None);
        assert_eq!(verify_session_token(&secret, &(tok + "x"), 1000), None);
    }
}
