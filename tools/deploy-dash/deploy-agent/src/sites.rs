//! 一台机器上的多个站点：名字和文件夹名的规则、登记表、占用表、已有的站点改配置时的对照，以及新建站点时动磁盘的那几步（规范 042）。
//!
//! 这里不碰网络，也不管接口和任务（那些在 `server.rs`，都建在这上面）。写的只有两处：登记表，和正在新建的那个站点自己的文件夹；
//! 读的还有各站点自己的 `stack.toml`，以及安装根的发布清单和清单里列的程序文件。
//!
//! - **默认站点**就是安装根，不进登记表。它的名字随时取自它自己的 `[project] name`，还没配置时是空的。
//!   所以现有的安装不需要做任何迁移。
//! - **其它站点**放在 `<安装根>\sites\<文件夹名>\`，登记在 `<安装根>\sites\sites.toml`。
//! - 站点的名字就是工程名：一台机器上不许重名（不分大小写），工程代号也不许重复。

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use deploy_dash_proto as proto;
use proto::SvcName;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::site_paths;
use crate::stackcfg;
use crate::upgrade_store;

/// 安装根下放其它站点的文件夹。
pub const SITES_DIR: &str = "sites";
/// 登记表的文件名（在 `sites\` 里）。
pub const REGISTRY_FILE: &str = "sites.toml";
/// 登记表的格式版本。读到更新的版本就报错，不去猜，更不去覆盖。
pub const REGISTRY_VERSION: u32 = 1;
/// 站点名字（= 工程名）最多这么多个字符。
pub const MAX_NAME_CHARS: usize = 64;
/// 站点文件夹的完整路径要短于这么多个字符（和安装文件夹自己的要求一样）。
pub const MAX_SITE_PATH_CHARS: usize = 180;
/// 建议端口时，整组每次往后挪这么多。
pub const PORT_STEP: u16 = 100;
/// 正在新建、还没建完的站点文件夹里的标记文件。文件夹一建出来就放，登记完才删。
/// 清理靠它确认「这个文件夹是新建任务建的、还没建完」：没有它的文件夹一概不删。
pub const CREATING_MARKER: &str = ".site-creating";
/// 新建站点时，除了要拷的那份程序之外还要留出的空闲（配置、日志、任务记录要地方）。
pub const NEW_SITE_DISK_MARGIN: u64 = 256 * 1024 * 1024;

const REGISTRY_HEADER: &str = "# 这台机器上除安装根以外的站点。由部署面板的代理维护，不要手改。\n";

/// `<安装根>\sites\`。
pub fn sites_dir(install_root: &Path) -> PathBuf {
    install_root.join(SITES_DIR)
}

/// `<安装根>\sites\sites.toml`。
pub fn registry_path(install_root: &Path) -> PathBuf {
    sites_dir(install_root).join(REGISTRY_FILE)
}

/// `<安装根>\sites\<文件夹名>\`：一个非默认站点的根目录。
pub fn site_root(install_root: &Path, dir: &str) -> PathBuf {
    sites_dir(install_root).join(dir)
}

/// 一个站点装的程序版本：它自己那份 `release.json` 里的 `version`（每个站点有自己的一份程序）。
/// 没有这个文件（不是发布包装出来的）、读不懂、没写版本，都是空串。
pub fn installed_version(site_root: &Path) -> String {
    #[derive(Deserialize)]
    struct Release {
        #[serde(default)]
        version: String,
    }
    let Ok(text) = std::fs::read_to_string(site_root.join("release.json")) else {
        return String::new();
    };
    serde_json::from_str::<Release>(text.trim_start_matches('\u{feff}')).map(|r| r.version.trim().to_string()).unwrap_or_default()
}

// ───────────────────────── 拒绝的理由 ─────────────────────────

/// 站点这一层会拒绝的各种情况。接口层按它定状态码和错误码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteError {
    /// 名字不合法：空的、太长、带不许有的字符，或者推不出文件夹名。
    NameInvalid(String),
    /// 已经有同名的站点（不分大小写）。`name` 是已有的那个的写法。
    NameTaken { name: String },
    /// 工程代号已经被别的站点用了。`by` 是那个站点的叫法。
    CodeTaken { code: String, by: String },
    /// 推出来的文件夹已经在了，或者已经登记给别的站点。`dir` 是 `sites\` 下的那一段。
    DirExists { dir: String },
    /// 站点文件夹的完整路径太长。
    PathTooLong { len: usize },
    /// 端口冲突，逐条列出。
    Ports(Vec<PortConflict>),
    /// 登记表读不了、读不懂、写不进去。
    Registry(String),
    /// 安装根不是一份能照着拷的程序：没有读得懂的 `release.json`、清单不合规矩，或者清单里列的文件不在。
    NotManaged(String),
    /// 磁盘空闲不够拷一份程序再加余量。单位是字节。
    DiskFull { need: u64, free: u64 },
    /// 新建时动磁盘出了错：建不了文件夹、放不进标记。
    Create(String),
    /// 这个站点的工程名不许改：站点的名字就是工程名，建好之后就定了。`name` 是它现在的工程名。
    NameReadOnly { name: String },
}

impl fmt::Display for SiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SiteError::NameInvalid(msg) | SiteError::Registry(msg) | SiteError::NotManaged(msg) | SiteError::Create(msg) => f.write_str(msg),
            SiteError::DiskFull { need, free } => {
                const MB: u64 = 1024 * 1024;
                write!(f, "磁盘空间不够：新站点要拷一份程序，连余量要 {} MB，现在只剩 {} MB", need.div_ceil(MB), free / MB)
            }
            SiteError::NameTaken { name } => write!(f, "已经有叫「{name}」的站点（名字不分大小写）"),
            SiteError::CodeTaken { code, by } => write!(f, "工程代号 {code} 已经被{by}用了"),
            SiteError::NameReadOnly { name } => {
                write!(f, "这个站点的工程名是「{name}」，建好之后不能改（站点的名字就是工程名）。要用别的工程，请新建一个站点")
            }
            SiteError::DirExists { dir } => write!(f, "文件夹已经在了：{SITES_DIR}\\{dir}。不复用、不覆盖：换个名字，或者先把它挪走"),
            SiteError::PathTooLong { len } => {
                write!(f, "站点文件夹的完整路径有 {len} 个字符，要短于 {MAX_SITE_PATH_CHARS} 个：换个短一点的名字，或者把安装文件夹挪到短一点的路径下")
            }
            SiteError::Ports(list) => {
                for (i, c) in list.iter().enumerate() {
                    if i > 0 {
                        f.write_str("；")?;
                    }
                    write!(f, "{c}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SiteError {}

/// 一个站点在提示里怎么叫。
pub fn site_title(name: &str, is_default: bool) -> String {
    match (name.trim().is_empty(), is_default) {
        (false, _) => format!("站点「{}」", name.trim()),
        (true, true) => "默认站点（还没配置）".to_string(),
        (true, false) => "一个还没有名字的站点".to_string(),
    }
}

// ───────────────────────── 名字和文件夹名 ─────────────────────────

/// 收拾一个站点名字：去掉首尾空白；空的、太长的、带引号、斜杠、控制字符的不收。
///
/// 站点的名字就是工程名，会写进 `stack.toml` 的 `[project] name`，不许有的字符和那边一致（[`stackcfg::check_project`]）。
pub fn clean_name(raw: &str) -> Result<String, SiteError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(SiteError::NameInvalid("名字不能是空的".into()));
    }
    let n = name.chars().count();
    if n > MAX_NAME_CHARS {
        return Err(SiteError::NameInvalid(format!("名字太长：{n} 个字符，最多 {MAX_NAME_CHARS} 个")));
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '"' | '\\' | '/')) {
        return Err(SiteError::NameInvalid("名字里不能有引号、斜杠和控制字符".into()));
    }
    Ok(name.to_string())
}

/// 比较名字用的键：去掉首尾空白，转小写。两个名字的键相同就算同名。
pub fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 两个名字算不算同一个（不分大小写，不管首尾空白）。
pub fn same_name(a: &str, b: &str) -> bool {
    name_key(a) == name_key(b)
}

/// Windows 的保留设备名（不分大小写）。`base` 是文件夹名里第一个点之前的部分：带不带扩展名都算保留。
fn is_reserved_device(base: &str) -> bool {
    let b = base.trim_end_matches([' ', '.']).to_ascii_uppercase();
    if matches!(b.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    ["COM", "LPT"].iter().any(|prefix| {
        let Some(rest) = b.strip_prefix(prefix) else { return false };
        let mut chars = rest.chars();
        matches!((chars.next(), chars.next()), (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None))
    })
}

/// 站点名字推出来的文件夹名（`sites\` 下的一段）。
///
/// 中文和空格留着；Windows 文件夹名里不能有的字符（`< > : " / \ | ? *` 和控制字符）以及百分号换成 `_`；
/// 去掉结尾的点和空格；撞上 Windows 保留设备名的在名字后面加 `_`；什么都不剩就拒绝。
///
/// 两个不同的名字可能推出同一个文件夹名（比如 `A:B` 和 `A_B`）：由 [`plan_new_site`] 挡住后来的那个，不复用、不覆盖。
pub fn site_dir_name(name: &str) -> Result<String, SiteError> {
    let mut out: String = name
        .trim()
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '%') { '_' } else { c })
        .collect();
    while out.ends_with(['.', ' ']) {
        out.pop();
    }
    if out.is_empty() {
        return Err(SiteError::NameInvalid("这个名字推不出文件夹名：去掉结尾的点和空格之后什么都不剩".into()));
    }
    let base_len = out.find('.').unwrap_or(out.len());
    if is_reserved_device(&out[..base_len]) {
        out.insert(base_len, '_');
    }
    Ok(out)
}

/// 路径有多少个字符，按 Windows 的算法（UTF-16 的码元数）。
pub fn path_chars(path: &Path) -> usize {
    path.to_string_lossy().encode_utf16().count()
}

/// 站点文件夹的完整路径要短于 [`MAX_SITE_PATH_CHARS`]。
pub fn check_site_path(path: &Path) -> Result<(), SiteError> {
    let len = path_chars(path);
    if len >= MAX_SITE_PATH_CHARS { Err(SiteError::PathTooLong { len }) } else { Ok(()) }
}

// ───────────────────────── 登记表 ─────────────────────────

/// 登记表里的一条：一个非默认站点。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteEntry {
    /// 站点名字（= 创建时的工程名）。
    pub name: String,
    /// `sites\` 下的文件夹名，只能是一段名字。
    pub dir: String,
    /// 创建时间（ISO 8601）。
    #[serde(default)]
    pub created_at: String,
    /// 创建时拷过去的程序版本。
    #[serde(default)]
    pub created_version: String,
}

/// 登记表：这台机器上除安装根以外的站点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default = "registry_version")]
    pub version: u32,
    #[serde(default, rename = "site", skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<SiteEntry>,
}

fn registry_version() -> u32 {
    REGISTRY_VERSION
}

impl Default for Registry {
    fn default() -> Self {
        Registry { version: REGISTRY_VERSION, sites: Vec::new() }
    }
}

/// 一份登记表站不站得住：版本认得、没有重名、没有两个站点用同一个文件夹、文件夹名只是 `sites\` 下的一段。
///
/// 文件夹名要和 [`site_dir_name`] 推出来的形状一致。手改过的登记表要是指到了别处（带斜杠、`..`），整份不收，
/// 否则代理会把别的目录当成站点来管。
fn validate(reg: &Registry) -> Result<(), String> {
    if reg.version == 0 || reg.version > REGISTRY_VERSION {
        return Err(format!("格式版本是 {}，本代理只认 {REGISTRY_VERSION}", reg.version));
    }
    let mut names = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    for e in &reg.sites {
        if e.name.trim().is_empty() || e.name != e.name.trim() || e.name.chars().any(|c| c.is_control()) {
            return Err(format!("里有一个站点的名字不对：{:?}", e.name));
        }
        if site_dir_name(&e.dir).ok().as_deref() != Some(e.dir.as_str()) {
            return Err(format!("里站点「{}」的文件夹名不对：{:?}", e.name, e.dir));
        }
        if !names.insert(name_key(&e.name)) {
            return Err(format!("里有重名的站点：{}", e.name));
        }
        if !dirs.insert(e.dir.to_lowercase()) {
            return Err(format!("里有两个站点用同一个文件夹：{}", e.dir));
        }
    }
    Ok(())
}

/// 读登记表。文件不在 = 没有其它站点。
///
/// 文件在却读不了、读不懂、格式比本代理新、内容自相矛盾，一律报错，不当成空表：当成空表的话，下一次写入会把已有的登记冲掉。
pub fn load_registry(install_root: &Path) -> Result<Registry, SiteError> {
    let path = registry_path(install_root);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Registry::default()),
        Err(e) => return Err(SiteError::Registry(format!("读不了站点登记表 {}：{e}", path.display()))),
    };
    let reg: Registry = toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| SiteError::Registry(format!("站点登记表 {} 读不懂：{e}", path.display())))?;
    validate(&reg).map_err(|msg| SiteError::Registry(format!("站点登记表 {} {msg}", path.display())))?;
    Ok(reg)
}

/// 写登记表：先写同目录的临时文件，落盘后再替换掉正式的那份。中途出事，正式的那份要么是旧的，要么是新的。
///
/// 不加锁：调用方保证同一时刻只有一处在改登记表（新建站点是一个任务，任务一次只跑一个）。
pub fn save_registry(install_root: &Path, reg: &Registry) -> Result<(), SiteError> {
    let path = registry_path(install_root);
    validate(reg).map_err(|msg| SiteError::Registry(format!("不写站点登记表：要写的内容{msg}")))?;
    let body = toml::to_string(reg).map_err(|e| SiteError::Registry(format!("生成不了站点登记表：{e}")))?;
    let text = format!("{REGISTRY_HEADER}{body}");
    let tmp = path.with_extension("toml.tmp");
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        std::fs::create_dir_all(sites_dir(install_root))?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        SiteError::Registry(format!("写不进站点登记表 {}：{e}", path.display()))
    })
}

/// 往登记表里加一条：先读（读不懂就停在这里，什么都不写），查重，再写。返回写进去之后的整份登记表。
pub fn register_site(install_root: &Path, entry: SiteEntry) -> Result<Registry, SiteError> {
    let mut reg = load_registry(install_root)?;
    if let Some(old) = reg.sites.iter().find(|s| same_name(&s.name, &entry.name)) {
        return Err(SiteError::NameTaken { name: old.name.clone() });
    }
    if let Some(old) = reg.sites.iter().find(|s| s.dir.to_lowercase() == entry.dir.to_lowercase()) {
        return Err(SiteError::DirExists { dir: old.dir.clone() });
    }
    reg.sites.push(entry);
    save_registry(install_root, &reg)?;
    Ok(reg)
}

// ───────────────────────── 占用表 ─────────────────────────

/// 一个站点占着的东西：名字、工程代号、四个端口、它配置里的受保护端口。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiteClaim {
    /// 站点名字；默认站点还没配置时是空的。
    pub name: String,
    pub is_default: bool,
    /// 工程代号；没填是空的。
    pub code: String,
    /// 四个服务的端口，顺序同 `SvcName::ALL`。没启用的服务也算占着：以后启用时不该撞上别人。
    pub ports: [u16; 4],
    /// 这个站点配置里的受保护端口（`[guard] protect_ports`）。
    pub protect_ports: Vec<u16>,
}

fn read_table(path: &Path) -> Option<toml::Table> {
    std::fs::read_to_string(path).ok()?.trim_start_matches('\u{feff}').parse::<toml::Table>().ok()
}

fn text_of(v: Option<&toml::Value>) -> String {
    match v {
        Some(toml::Value::String(s)) => s.trim().to_string(),
        Some(toml::Value::Integer(i)) => i.to_string(),
        _ => String::new(),
    }
}

/// 从一个站点的根目录读它占着什么。
///
/// - 名字和工程代号只看它自己的 `stack.toml`（没有就是还没配置，空着）。
/// - 端口：有 `stack.toml` 看它，没写的服务用缺省端口（和读配置摘要时同一个算法）；没有就看包里带的
///   `stack.default.toml`，因为配置时会照它生成。
/// - 受保护端口：两份合起来（写端口时也是这么查的）。
pub fn read_claim(site_root: &Path, is_default: bool) -> SiteClaim {
    let stack_toml = site_paths::stack_toml(site_root);
    let own = read_table(&stack_toml);
    let packaged = read_table(&stack_toml.with_file_name("stack.default.toml"));
    claim_from(own.as_ref(), packaged.as_ref(), is_default)
}

fn claim_from(own: Option<&toml::Table>, packaged: Option<&toml::Table>, is_default: bool) -> SiteClaim {
    let project = own.and_then(|t| t.get("project"));
    let mut ports = stackcfg::DEFAULT_PORTS;
    for (slot, svc) in ports.iter_mut().zip(SvcName::ALL) {
        let port = own
            .or(packaged)
            .and_then(|t| t.get(svc.as_str()))
            .and_then(|s| s.get("port"))
            .and_then(|v| v.as_integer())
            .and_then(|p| u16::try_from(p).ok());
        if let Some(p) = port {
            *slot = p;
        }
    }
    let mut protect_ports: Vec<u16> = Vec::new();
    for t in [own, packaged].into_iter().flatten() {
        let list = t.get("guard").and_then(|g| g.get("protect_ports")).and_then(|p| p.as_array());
        for p in list.into_iter().flatten().filter_map(|x| x.as_integer()).filter_map(|x| u16::try_from(x).ok()) {
            if !protect_ports.contains(&p) {
                protect_ports.push(p);
            }
        }
    }
    SiteClaim {
        name: text_of(project.and_then(|p| p.get("name"))),
        is_default,
        code: text_of(project.and_then(|p| p.get("code"))),
        ports,
        protect_ports,
    }
}

/// 一个端口被谁占着。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortOwner {
    /// 端口写的是 0。
    Zero,
    /// 这一组里另一个服务也用这个端口。
    SameSet { svc: SvcName },
    /// 代理自己在听的端口。
    Agent,
    /// 别的站点的某个服务。
    Site { site: String, is_default: bool, svc: SvcName },
    /// 某个站点配置里的受保护端口。
    Protected { site: String, is_default: bool },
    /// 不在占用表里，但现在正被这台机器上别的程序占着。只有新建站点前的校验会报这一种。
    Busy,
}

/// 一条端口冲突：哪个服务想用哪个端口，撞上了谁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortConflict {
    pub svc: SvcName,
    pub port: u16,
    pub with: PortOwner,
}

/// 服务的名字写进句子里：拉丁字母的名字（rs-server）和汉字之间空一格，和表单上的标签（「rs-server 端口」）一样；
/// 汉字的名字（数据库、后端、前端）照旧贴着写。`lead` 是句首的写法（只在后面空一格），不然两边都空。
fn svc_word(svc: SvcName, lead: bool) -> String {
    let title = svc.title();
    match (title.is_ascii(), lead) {
        (false, _) => title.to_string(),
        (true, true) => format!("{title} "),
        (true, false) => format!(" {title} "),
    }
}

impl fmt::Display for PortConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (svc, port) = (svc_word(self.svc, true), self.port);
        match &self.with {
            PortOwner::Zero => write!(f, "{svc}端口不能是 0"),
            PortOwner::SameSet { svc: other } => write!(f, "{svc}和{}的端口不能重复（{port}）", svc_word(*other, false)),
            PortOwner::Agent => write!(f, "{svc}端口 {port} 是代理自己在听的端口"),
            PortOwner::Site { site, is_default, svc: other } => write!(f, "{svc}端口 {port} 已经是{}的{}端口", site_title(site, *is_default), svc_word(*other, false)),
            PortOwner::Protected { site, is_default } => write!(f, "{svc}端口 {port} 在{}的受保护端口名单里", site_title(site, *is_default)),
            PortOwner::Busy => write!(f, "{svc}端口 {port} 现在正被别的程序占着"),
        }
    }
}

/// 两个工程代号算不算同一个：去掉空白后一样，或者都是数字且数值一样（`007` 和 `7`）。空的和谁都不同。
pub fn same_code(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || matches!((a.parse::<u64>(), b.parse::<u64>()), (Ok(x), Ok(y)) if x == y)
}

/// 占用表：这台机器上各站点占着的名字、工程代号、端口，加上代理自己的端口。
///
/// 下面几个查询都有一个 `me`：正在改自己配置的那个站点在 `sites` 里的下标，它自己占着的不算冲突；新建站点时给 `None`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Occupancy {
    /// 代理自己在听的端口；0 = 不知道，不查。
    pub agent_port: u16,
    pub sites: Vec<SiteClaim>,
}

/// 现读各站点的配置，凑出占用表。默认站点排第一个。
///
/// 登记了但文件夹不在的站点不进表：它起不来，占不了端口；它的名字仍然由登记表挡着（见 [`plan_new_site`]）。
pub fn occupancy(install_root: &Path, reg: &Registry, agent_port: u16) -> Occupancy {
    occupancy_for(install_root, reg, agent_port, None).0
}

/// 同 [`occupancy`]，另外指出「我」是表里的哪一条：一个已有的站点改自己的配置时用，它自己占着的不算冲突。
///
/// `me` 是那个站点登记的名字，默认站点给 `None`。返回的下标交给各个查询的 `me`；那个站点不在表里
/// （登记表里没有它，或者它的文件夹不在了）是 `None`。
pub fn occupancy_for(install_root: &Path, reg: &Registry, agent_port: u16, me: Option<&str>) -> (Occupancy, Option<usize>) {
    let mut sites = vec![read_claim(install_root, true)];
    let mut mine = me.is_none().then_some(0);
    for e in &reg.sites {
        let root = site_root(install_root, &e.dir);
        if root.is_dir() {
            let mut claim = read_claim(&root, false);
            if claim.name.is_empty() {
                claim.name = e.name.clone();
            }
            if mine.is_none() && me.is_some_and(|name| same_name(&e.name, name)) {
                mine = Some(sites.len());
            }
            sites.push(claim);
        }
    }
    (Occupancy { agent_port, sites }, mine)
}

/// 新建站点时对照的占用表：盘上的，加上默认站点实际跑着的样子，再加上别的站点正在写、还没落到盘上的。
fn occupancy_with(install_root: &Path, reg: &Registry, agent_port: u16, default_seen: Option<&SeenSite>, pending: &[SiteClaim]) -> Occupancy {
    let mut occ = occupancy(install_root, reg, agent_port);
    if let Some(seen) = default_seen {
        occ.note_default_seen(seen);
    }
    for claim in pending {
        occ.note_pending(claim.clone());
    }
    occ
}

/// 一个站点最近一次采到的状态里的工程名、工程代号和四个端口（顺序同 `SvcName::ALL`）。状态里没有的，字串是空的、端口是 0。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenSite {
    pub name: String,
    pub code: String,
    pub ports: [u16; 4],
}

impl Occupancy {
    /// 默认站点在 `sites` 里的下标。
    pub fn default_index(&self) -> Option<usize> {
        self.sites.iter().position(|s| s.is_default)
    }

    /// 把默认站点「现在实际跑着的样子」也算进占用表。`seen` 取自代理最近一次采到的状态。
    ///
    /// 平时它和盘上的配置一样，什么都不加。不一样有两种情况：配置改了、服务还没照新配置重起（旧的还占着）；
    /// 模拟数据（工程名、代号、端口只在状态里，盘上没有）。这时两边的都算默认站点占着：盘上没写的名字、代号用状态里的补上，
    /// 状态里另有的再记一条。带站点的路径认默认站点时也是状态优先，所以新站点不能和状态里的名字重。
    ///
    /// 新建站点、别的站点改自己的配置时用。默认站点改自己的配置时不要加：多记的那一条会被当成别的站点。
    pub fn note_default_seen(&mut self, seen: &SeenSite) {
        let Some(i) = self.default_index() else { return };
        let (name, code) = (seen.name.trim(), seen.code.trim());
        let on_disk = &mut self.sites[i];
        if on_disk.name.is_empty() {
            on_disk.name = name.to_string();
        }
        if on_disk.code.is_empty() {
            on_disk.code = code.to_string();
        }
        let same = (name.is_empty() || same_name(&on_disk.name, name))
            && (code.is_empty() || same_code(&on_disk.code, code))
            && seen.ports.iter().all(|p| *p == 0 || on_disk.ports.contains(p));
        if same {
            return;
        }
        let title = if name.is_empty() { on_disk.name.clone() } else { name.to_string() };
        self.sites.push(SiteClaim { name: title, is_default: true, code: code.to_string(), ports: seen.ports, protect_ports: Vec::new() });
    }

    /// 把一条还没落到盘上的占用也算进来：别的站点正在保存的工程名和工程代号（任务收下了，配置还没写完），
    /// 或者正在新建、还没登记的站点的名字、代号和端口。没有的项留空（端口留 0）：空的不占东西。
    ///
    /// 加在表尾，前面各条的下标不变。「我」自己正在写的不要加。
    pub fn note_pending(&mut self, claim: SiteClaim) {
        self.sites.push(claim);
    }

    /// 叫这个名字的站点在 `sites` 里的下标（不分大小写）。
    pub fn index_of(&self, name: &str) -> Option<usize> {
        let key = name_key(name);
        if key.is_empty() {
            return None;
        }
        self.sites.iter().position(|s| name_key(&s.name) == key)
    }

    /// 这个名字被谁占了（不分大小写）。空名字谁也不占。
    pub fn name_owner(&self, name: &str, me: Option<usize>) -> Option<&SiteClaim> {
        let key = name_key(name);
        if key.is_empty() {
            return None;
        }
        self.sites.iter().enumerate().find(|(i, s)| Some(*i) != me && name_key(&s.name) == key).map(|(_, s)| s)
    }

    /// 这个工程代号被谁占了。没填代号不算重复。
    pub fn code_owner(&self, code: &str, me: Option<usize>) -> Option<&SiteClaim> {
        self.sites.iter().enumerate().find(|(i, s)| Some(*i) != me && same_code(&s.code, code)).map(|(_, s)| s)
    }

    /// 别的站点里哪个服务在用这个端口（`me` 自己的不算）。
    fn site_using(&self, port: u16, me: Option<usize>) -> Option<(&SiteClaim, SvcName)> {
        self.sites.iter().enumerate().filter(|(k, _)| Some(*k) != me).find_map(|(_, s)| s.ports.iter().position(|p| *p == port).map(|j| (s, SvcName::ALL[j])))
    }

    /// 这组端口（顺序同 `SvcName::ALL`）和谁冲突。每个服务最多报一条，先报最要紧的：
    /// 写了 0、和这一组里前面的服务重复、代理的端口、别的站点的服务端口、受保护端口。
    ///
    /// `me` 自己现在占着的端口不算冲突；别的站点把 `me` 的端口列为受保护，是在保护 `me`，也不算。
    /// `me` 自己的受保护名单照样不许占。
    pub fn port_conflicts(&self, ports: [u16; 4], me: Option<usize>) -> Vec<PortConflict> {
        let mine: &[u16] = me.and_then(|i| self.sites.get(i)).map(|s| s.ports.as_slice()).unwrap_or(&[]);
        let mut out = Vec::new();
        for (i, (svc, port)) in SvcName::ALL.into_iter().zip(ports).enumerate() {
            let with = if port == 0 {
                Some(PortOwner::Zero)
            } else if let Some(j) = (0..i).find(|j| ports[*j] == port) {
                Some(PortOwner::SameSet { svc: SvcName::ALL[j] })
            } else if port == self.agent_port {
                Some(PortOwner::Agent)
            } else if let Some((s, other)) = self.site_using(port, me) {
                Some(PortOwner::Site { site: s.name.clone(), is_default: s.is_default, svc: other })
            } else {
                self.sites
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| Some(*k) == me || !mine.contains(&port))
                    .find(|(_, s)| s.protect_ports.contains(&port))
                    .map(|(_, s)| PortOwner::Protected { site: s.name.clone(), is_default: s.is_default })
            };
            if let Some(with) = with {
                out.push(PortConflict { svc, port, with });
            }
        }
        out
    }

    /// 这组端口里撞上别的站点服务端口的那几条（`me` 自己的不算；写了 0 的不看）。只查这一种，
    /// 别的几种见 [`Occupancy::port_conflicts`]。
    pub fn site_port_conflicts(&self, ports: [u16; 4], me: Option<usize>) -> Vec<PortConflict> {
        let mut out = Vec::new();
        for (svc, port) in SvcName::ALL.into_iter().zip(ports) {
            if let Some((s, other)) = (port != 0).then(|| self.site_using(port, me)).flatten() {
                out.push(PortConflict { svc, port, with: PortOwner::Site { site: s.name.clone(), is_default: s.is_default, svc: other } });
            }
        }
        out
    }

    /// 建议一组空闲端口：从缺省的四个端口起，整组每次加 [`PORT_STEP`]，直到四个都不在占用表里、`is_free` 也都说空着。
    ///
    /// `is_free` 由调用方给（比如试着绑一下，看系统里有没有别的程序在听），这里不碰网络。找不到返回 `None`。
    pub fn suggest_ports(&self, is_free: impl Fn(u16) -> bool) -> Option<[u16; 4]> {
        for k in 0u32.. {
            let mut set = [0u16; 4];
            for (slot, base) in set.iter_mut().zip(stackcfg::DEFAULT_PORTS) {
                *slot = u16::try_from(u32::from(base) + k * u32::from(PORT_STEP)).ok()?;
            }
            if self.port_conflicts(set, None).is_empty() && set.iter().all(|p| is_free(*p)) {
                return Some(set);
            }
        }
        None
    }
}

// ───────────────────────── 已有的站点改自己的配置 ─────────────────────────

/// 一个已有的站点要改服务端口：新的一组端口不能撞上别的站点的服务端口（含正在新建、还没登记的站点要的）。
///
/// 这里只拦这一种。端口写了 0、组内重复、撞了代理的端口、在这个站点自己的受保护名单里，写配置的那一头本来就拦
/// （[`stackcfg::update_services_toml_with_agent_port`]），不重复。别的站点的受保护名单不拦：那份名单是让那个站点
/// 别去碰别人的端口，里面多半就有这个站点用过的。
pub fn check_ports_change(occ: &Occupancy, me: Option<usize>, ports: [u16; 4]) -> Result<(), SiteError> {
    let hits = occ.site_port_conflicts(ports, me);
    if hits.is_empty() { Ok(()) } else { Err(SiteError::Ports(hits)) }
}

/// 一个已有的站点要改工程参数：新的工程名、工程代号不能和别的站点重。
///
/// `me` 是它在占用表里的下标（[`occupancy_for`]），`me_name` 是它登记的名字（默认站点给 `None`）。
/// 重名和新建时一样看两处：占用表（别的站点现在的工程名、正在写的工程名）和登记表（别的站点登记的名字，含文件夹丢了的）。
/// 空的工程名、空的工程代号不查。
pub fn check_project_change(reg: &Registry, occ: &Occupancy, me: Option<usize>, me_name: Option<&str>, name: &str, code: &str) -> Result<(), SiteError> {
    if let Some(owner) = occ.name_owner(name, me) {
        return Err(SiteError::NameTaken { name: owner.name.clone() });
    }
    let key = name_key(name);
    let mut registered = reg.sites.iter().filter(|s| !me_name.is_some_and(|mine| same_name(&s.name, mine)));
    if let Some(old) = registered.find(|s| !key.is_empty() && name_key(&s.name) == key) {
        return Err(SiteError::NameTaken { name: old.name.clone() });
    }
    if let Some(owner) = occ.code_owner(code, me) {
        return Err(SiteError::CodeTaken { code: code.trim().to_string(), by: site_title(&owner.name, owner.is_default) });
    }
    Ok(())
}

/// 一个站点的工程名还能不能改。站点的名字就是工程名，建好之后不许改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameLock {
    /// 能改：默认站点还没配置，或者工程名还是发布包带的那个样例名。
    Open,
    /// 不能改：要写进去的工程名只能是 `keep` 里的一个（去掉首尾空白后一字不差）。第一个是它现在的工程名。
    Locked { keep: Vec<String> },
}

/// 看盘上的内容，判断一个站点的工程名锁没锁：它现在的工程名读它自己的 `stack.toml`，规矩见 [`name_lock_for`]。只读。
pub fn name_lock(site_root: &Path, registered: Option<&str>) -> NameLock {
    name_lock_for(&project_name_in(&site_paths::stack_toml(site_root)), site_root, registered)
}

/// 判断一个站点的工程名锁没锁。`current` 是它现在的工程名（没有是空串），由调用方给：真实的站点读它自己的
/// `stack.toml`（[`name_lock`]）；模拟的站点不读也不写那个文件，工程名只在它的状态里。只读。
///
/// - 登记的站点（`registered` 是它登记的名字）一律锁：它的名字在新建时就定了。认两个写法：它现在的工程名，
///   和登记的名字（平时这两个是一样的）。
/// - 默认站点（`registered` 是 `None`）：没有工程名（还没配置）不锁；工程名还是发布包里 `stack.default.toml`
///   带的那个样例名也不锁——首次配置先写服务端口，那一步照缺省配置生成 `stack.toml`，样例工程名跟着进来，
///   这时还没填过自己的工程名；其余情况锁。缺省配置读不到、或者里面没有样例名时，有工程名就锁。
pub fn name_lock_for(current: &str, site_root: &Path, registered: Option<&str>) -> NameLock {
    let current = current.trim();
    match registered {
        Some(registered) => {
            let mut keep: Vec<String> = Vec::new();
            for name in [current, registered.trim()] {
                if !name.is_empty() && !keep.iter().any(|k| k == name) {
                    keep.push(name.to_string());
                }
            }
            NameLock::Locked { keep }
        }
        None if current.is_empty() => NameLock::Open,
        None => {
            let sample = project_name_in(&site_paths::stack_toml(site_root).with_file_name("stack.default.toml"));
            if !sample.is_empty() && sample == current { NameLock::Open } else { NameLock::Locked { keep: vec![current.to_string()] } }
        }
    }
}

/// 一份配置里的 `[project] name`（去掉首尾空白）；文件读不到、读不懂、没有这一项，都是空串。
fn project_name_in(path: &Path) -> String {
    read_table(path).map(|t| text_of(t.get("project").and_then(|p| p.get("name")))).unwrap_or_default()
}

/// 照锁查一个要写进去的工程名。
pub fn check_name_lock(lock: &NameLock, new_name: &str) -> Result<(), SiteError> {
    match lock {
        NameLock::Open => Ok(()),
        NameLock::Locked { keep } if keep.iter().any(|k| k == new_name.trim()) => Ok(()),
        NameLock::Locked { keep } => Err(SiteError::NameReadOnly { name: keep.first().cloned().unwrap_or_default() }),
    }
}

// ───────────────────────── 新建前的名字这一关 ─────────────────────────

/// 一个新站点叫什么、放哪。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSitePlan {
    /// 收拾好的名字。
    pub name: String,
    /// `sites\` 下的文件夹名。
    pub dir: String,
    /// 站点根目录的完整路径。
    pub root: PathBuf,
}

/// 新建站点前的名字这一关：名字合法、没有重名、文件夹名推得出、文件夹没登记给别人、路径不过长、磁盘上还没有这个文件夹。
///
/// 重名看两处：占用表（各站点现在的工程名，含默认站点）和登记表（含文件夹丢了的站点）。
/// 只读磁盘，什么都不写。
pub fn plan_new_site(install_root: &Path, reg: &Registry, occ: &Occupancy, raw_name: &str) -> Result<NewSitePlan, SiteError> {
    let name = clean_name(raw_name)?;
    if let Some(owner) = occ.name_owner(&name, None) {
        return Err(SiteError::NameTaken { name: owner.name.clone() });
    }
    if let Some(old) = reg.sites.iter().find(|s| same_name(&s.name, &name)) {
        return Err(SiteError::NameTaken { name: old.name.clone() });
    }
    let dir = site_dir_name(&name)?;
    if let Some(old) = reg.sites.iter().find(|s| s.dir.to_lowercase() == dir.to_lowercase()) {
        return Err(SiteError::DirExists { dir: old.dir.clone() });
    }
    let root = site_root(install_root, &dir);
    check_site_path(&root)?;
    if std::fs::symlink_metadata(&root).is_ok() {
        return Err(SiteError::DirExists { dir });
    }
    Ok(NewSitePlan { name, dir, root })
}

// ───────────────────────── 新建站点：先查，什么都不写 ─────────────────────────

/// 要拷的一个文件（安装根发布清单里的一条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyItem {
    /// 相对安装根的路径，用 `/` 分隔。
    pub path: String,
    /// 发布清单里记的哈希。磁盘上的那份可能不一样（比如单独升级过的服务程序）：照样拷，拷完说一声。
    pub sha256: String,
    /// 磁盘上现在的大小。
    pub bytes: u64,
}

/// 新建站点要拷的东西：安装根的 `release.json` 里列出的文件，加上 `release.json` 本身。
///
/// 清单之外的（配置、数据、日志、运行记录）不在里面：`stack.toml` 和运行目录进不了发布清单
/// （[`upgrade_store::check_rel_path`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyPlan {
    /// 清单里列的文件，按清单的顺序。不含 `release.json`。
    pub files: Vec<CopyItem>,
    /// 合计字节数，按磁盘上现在的大小算，含 `release.json`。
    pub bytes: u64,
    /// 这份程序的版本（`release.json` 的 `version`）。
    pub version: String,
}

impl CopyPlan {
    /// 一共要拷几个文件（含 `release.json`）。
    pub fn total(&self) -> usize {
        self.files.len() + 1
    }
}

/// 安装根这份程序能不能照着拷一份：读它的发布清单，逐个看清单里的文件在不在。只读。
///
/// 没有读得懂的 `release.json`（不是发布包装出来的部署，比如开发环境）、清单不合规矩、清单里列的文件不在磁盘上、
/// 清单里没有缺省配置，都不许新建：照着拷出来的会是一份不完整的程序。
pub fn load_copy_plan(install_root: &Path) -> Result<CopyPlan, SiteError> {
    let refuse = |why: String| SiteError::NotManaged(format!("不能新建站点：{why}"));
    let Some(manifest) = upgrade_store::installed_manifest(install_root) else {
        return Err(refuse("安装文件夹里没有读得懂的 release.json（这份部署不是发布包装出来的），没法知道一份程序是哪些文件".into()));
    };
    if manifest.files.is_empty() {
        return Err(refuse("release.json 里一个文件都没列".into()));
    }
    upgrade_store::check_manifest_paths(&manifest).map_err(|e| refuse(format!("release.json 里有不合规矩的一条（{e}）")))?;
    let mut files = Vec::with_capacity(manifest.files.len());
    let mut bytes = 0u64;
    let mut has_default_config = false;
    for f in &manifest.files {
        let lower = f.path.to_ascii_lowercase();
        if lower == CREATING_MARKER || lower.strip_prefix(SITES_DIR).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
            return Err(refuse(format!("release.json 里列的 {} 落在多站点自己用的位置上", f.path)));
        }
        has_default_config |= lower == "stack.default.toml";
        let src = upgrade_store::safe_join(install_root, &f.path).map_err(|e| refuse(format!("release.json 里有不合规矩的一条（{e}）")))?;
        let len = match std::fs::symlink_metadata(&src) {
            Ok(md) if md.is_file() => md.len(),
            _ => {
                return Err(refuse(format!(
                    "release.json 里列的 {} 不在磁盘上（或者不是普通文件），这份程序不完整。先把它补齐（重新升级一次），再新建站点",
                    f.path
                )));
            }
        };
        bytes = bytes.saturating_add(len);
        files.push(CopyItem { path: f.path.clone(), sha256: f.sha256.clone(), bytes: len });
    }
    if !has_default_config {
        return Err(refuse("release.json 里没有列 stack.default.toml，新站点的配置要照它生成".into()));
    }
    let release_json = std::fs::metadata(install_root.join("release.json")).map(|m| m.len()).unwrap_or(0);
    let version = manifest.release.map(|r| r.version.trim().to_string()).unwrap_or_default();
    Ok(CopyPlan { files, bytes: bytes.saturating_add(release_json), version })
}

/// 新建请求里和「占不占」有关的几样。
#[derive(Debug, Clone, Copy)]
pub struct NewSiteAsk<'a> {
    /// 站点名字（= 工程名），还没收拾过的。
    pub name: &'a str,
    /// 工程代号。
    pub code: &'a str,
    /// 四个端口，顺序同 `SvcName::ALL`。
    pub ports: [u16; 4],
}

/// 校验过了之后手里有的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSiteCheck {
    /// 新站点叫什么、放哪。
    pub plan: NewSitePlan,
    /// 要拷的文件。
    pub copy: CopyPlan,
    /// 校验那一刻的占用表（新站点不在里面）。
    pub occupancy: Occupancy,
    /// 要有这么多空闲：要拷的字节数加余量。
    pub disk_needed: u64,
    /// 磁盘现在的空闲；0 = 查不到（查不到不拦）。
    pub disk_free: u64,
}

/// 第一步：新建站点前的全部校验。只读磁盘，什么都不写；哪一项不过就拒绝。
///
/// 按顺序：安装根是一份能照着拷的程序；登记表读得懂；名字合法、没有重名、文件夹不在、路径不过长
/// （[`plan_new_site`]）；工程代号没人用；四个端口不和别的站点、代理、受保护端口冲突，现在也没有别的程序占着；
/// 磁盘空闲够拷一份程序再加余量。
///
/// 碰网络、碰系统、看运行状态的几样由调用方给，这里不碰：`default_seen` 是默认站点最近一次采到的状态
/// （[`Occupancy::note_default_seen`]；还没采到给 `None`）；`pending` 是别的站点正在写、还没落到盘上的
/// （[`Occupancy::note_pending`]）；`port_in_use` 说一个端口现在是不是被别的程序占着；
/// `disk_free` 说一个文件夹所在的盘还剩多少字节（0 = 查不到）。
pub fn check_new_site(
    install_root: &Path,
    agent_port: u16,
    ask: &NewSiteAsk<'_>,
    default_seen: Option<&SeenSite>,
    pending: &[SiteClaim],
    port_in_use: &dyn Fn(u16) -> bool,
    disk_free: &dyn Fn(&Path) -> u64,
) -> Result<NewSiteCheck, SiteError> {
    let copy = load_copy_plan(install_root)?;
    let reg = load_registry(install_root)?;
    let occ = occupancy_with(install_root, &reg, agent_port, default_seen, pending);
    let plan = plan_new_site(install_root, &reg, &occ, ask.name)?;
    if let Some(owner) = occ.code_owner(ask.code, None) {
        return Err(SiteError::CodeTaken { code: ask.code.trim().to_string(), by: site_title(&owner.name, owner.is_default) });
    }
    let in_table = occ.port_conflicts(ask.ports, None);
    let mut conflicts = Vec::new();
    for (svc, port) in SvcName::ALL.into_iter().zip(ask.ports) {
        if let Some(c) = in_table.iter().find(|c| c.svc == svc) {
            conflicts.push(c.clone());
        } else if port_in_use(port) {
            conflicts.push(PortConflict { svc, port, with: PortOwner::Busy });
        }
    }
    if !conflicts.is_empty() {
        return Err(SiteError::Ports(conflicts));
    }
    let disk_needed = copy.bytes.saturating_add(NEW_SITE_DISK_MARGIN);
    let sites = sites_dir(install_root);
    let free = disk_free(if sites.is_dir() { sites.as_path() } else { install_root });
    if free > 0 && free < disk_needed {
        return Err(SiteError::DiskFull { need: disk_needed, free });
    }
    Ok(NewSiteCheck { plan, copy, occupancy: occ, disk_needed, disk_free: free })
}

/// 登记之前再对一遍：拷程序要一阵子，这期间别的站点可能改了名字、工程代号、端口。只读。
///
/// 查的是 [`check_new_site`] 里和「占不占」有关的几项，对着这时现读的登记表和占用表：名字没人用、文件夹没登记给别人、
/// 工程代号没人用、端口不冲突。新站点的文件夹这时已经在了（是这次任务建的，还没登记），不再查它；
/// 端口有没有被别的程序占着、磁盘够不够也不再查（程序已经拷完了）。
///
/// `pending` 同 [`check_new_site`]：别的站点正在写、还没落到盘上的；这次新建自己的那一条不要给。
///
/// 返回这时的占用表（新站点不在里面），生成新站点配置时要用（[`write_site_config`]）。
pub fn recheck_new_site(
    install_root: &Path,
    agent_port: u16,
    plan: &NewSitePlan,
    ask: &NewSiteAsk<'_>,
    default_seen: Option<&SeenSite>,
    pending: &[SiteClaim],
) -> Result<Occupancy, SiteError> {
    let reg = load_registry(install_root)?;
    let occ = occupancy_with(install_root, &reg, agent_port, default_seen, pending);
    if let Some(owner) = occ.name_owner(&plan.name, None) {
        return Err(SiteError::NameTaken { name: owner.name.clone() });
    }
    if let Some(old) = reg.sites.iter().find(|s| same_name(&s.name, &plan.name)) {
        return Err(SiteError::NameTaken { name: old.name.clone() });
    }
    if let Some(old) = reg.sites.iter().find(|s| s.dir.to_lowercase() == plan.dir.to_lowercase()) {
        return Err(SiteError::DirExists { dir: old.dir.clone() });
    }
    if let Some(owner) = occ.code_owner(ask.code, None) {
        return Err(SiteError::CodeTaken { code: ask.code.trim().to_string(), by: site_title(&owner.name, owner.is_default) });
    }
    let conflicts = occ.port_conflicts(ask.ports, None);
    if !conflicts.is_empty() {
        return Err(SiteError::Ports(conflicts));
    }
    Ok(occ)
}

// ───────────────────────── 新建站点：动磁盘的几步 ─────────────────────────

/// 「正在创建」标记里记的东西。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatingMarker {
    /// 这一次新建任务的记号（随机的）。清理时记号对得上才删。
    pub token: String,
    /// 要建的站点名字。
    #[serde(default)]
    pub name: String,
    /// 新建任务的编号（记在默认站点的任务表里）。
    #[serde(default)]
    pub job: u64,
    /// 开始的时间（ISO 8601）。
    #[serde(default)]
    pub started_at: String,
}

const MARKER_HEADER: &str = "# 这个站点文件夹正在创建，还没建完；建完后代理会删掉这个文件。\n# 新建失败、被取消或者代理中途退出时，代理靠它认出没建完的文件夹并整个删掉。不要手改，也不要拷到别的文件夹里。\n";

/// 给一次新建任务起一个随机的记号。
pub fn new_marker_token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        // 取不到随机数就退到时间加进程号：记号只用来认「是不是这一次任务建的」，不是密钥
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        return format!("{nanos:x}-{:x}", std::process::id());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn marker_path(site_root: &Path) -> PathBuf {
    site_root.join(CREATING_MARKER)
}

/// 读一个站点文件夹里的标记。没有、读不懂都是 `None`。
pub fn read_marker(site_root: &Path) -> Option<CreatingMarker> {
    let text = std::fs::read_to_string(marker_path(site_root)).ok()?;
    toml::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// 写一个新文件：已经有同名的就失败，不覆盖。
fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// 第二步：建站点文件夹，马上放进标记。返回 `sites\` 这个文件夹是不是这一次才建出来的（清理时要用）。
///
/// 文件夹按「必须是新建」来建：已经在了就拒绝（[`SiteError::DirExists`]），不复用、不覆盖。
/// 标记放不进去时，把刚建的空文件夹删掉再报错。
pub fn begin_site_dir(install_root: &Path, plan: &NewSitePlan, marker: &CreatingMarker) -> Result<bool, SiteError> {
    let sites = sites_dir(install_root);
    let made_sites_dir = !sites.exists();
    let undo_sites_dir = || {
        if made_sites_dir {
            let _ = std::fs::remove_dir(&sites);
        }
    };
    std::fs::create_dir_all(&sites).map_err(|e| SiteError::Create(format!("建不了文件夹 {SITES_DIR}：{e}")))?;
    if let Err(e) = std::fs::create_dir(&plan.root) {
        undo_sites_dir();
        return Err(if e.kind() == std::io::ErrorKind::AlreadyExists {
            SiteError::DirExists { dir: plan.dir.clone() }
        } else {
            SiteError::Create(format!("建不了站点文件夹 {SITES_DIR}\\{}：{e}", plan.dir))
        });
    }
    let written = toml::to_string(marker)
        .map_err(|e| e.to_string())
        .and_then(|body| write_new_file(&marker_path(&plan.root), format!("{MARKER_HEADER}{body}").as_bytes()).map_err(|e| e.to_string()));
    if let Err(e) = written {
        // 这个文件夹是上面刚建的，里面最多有一个没写完的标记
        let _ = std::fs::remove_file(marker_path(&plan.root));
        let _ = std::fs::remove_dir(&plan.root);
        undo_sites_dir();
        return Err(SiteError::Create(format!("在站点文件夹 {SITES_DIR}\\{} 里放不进「正在创建」的标记：{e}", plan.dir)));
    }
    Ok(made_sites_dir)
}

/// 拷完之后的小结。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyReport {
    /// 拷了几个文件（含 `release.json`）。
    pub files: usize,
    /// 一共多少字节。
    pub bytes: u64,
    /// 内容和发布清单里记的不一样的文件（比如单独升级过的服务程序）。照样拷了：新站点带的是磁盘上现在这一版。
    pub differing: Vec<String>,
}

/// 拷贝为什么停下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyStop {
    /// 有人取消了。
    Cancelled,
    /// 出错了：哪个文件、为什么。
    Failed(String),
}

/// 第三步：按清单把程序拷进新站点的文件夹。
///
/// - 只拷 [`CopyPlan`] 里的文件，最后拷 `release.json`（有了它，这一份才算一份完整的程序）。
/// - 目标一律「必须是新建」：文件夹是这次任务刚建的，里面不该有同名的东西，有就是出了岔子，停下。
/// - 每个文件拷完，把写下去的再读一遍，和读出来时算的哈希对一下。
/// - 自己读写而不用 `std::fs::copy`：不把只读属性带过去（以后升级这个站点时要能换文件），也好在大文件中间响应取消。
///
/// `on_file(已拷完几个, 一共几个, 正要拷的路径)` 每个文件开始前调一次，全部拷完再调一次（路径是空的）；
/// `cancelled` 在每个文件开始前和每写完一块之后问一次。
pub fn copy_release(
    install_root: &Path,
    site_root: &Path,
    plan: &CopyPlan,
    on_file: &mut dyn FnMut(usize, usize, &str),
    cancelled: &dyn Fn() -> bool,
) -> Result<CopyReport, CopyStop> {
    let total = plan.total();
    let mut report = CopyReport::default();
    let mut buf = vec![0u8; 1 << 20];
    for (i, f) in plan.files.iter().enumerate() {
        if cancelled() {
            return Err(CopyStop::Cancelled);
        }
        on_file(i, total, &f.path);
        let named = |why: String| CopyStop::Failed(format!("{}：{why}", f.path));
        let src = upgrade_store::safe_join(install_root, &f.path).map_err(named)?;
        let dst = upgrade_store::safe_join(site_root, &f.path).map_err(named)?;
        let (bytes, sha) = copy_checked(&f.path, &src, &dst, &mut buf, cancelled).map_err(|stop| match stop {
            CopyStop::Failed(why) => named(why),
            CopyStop::Cancelled => CopyStop::Cancelled,
        })?;
        if sha != f.sha256 {
            report.differing.push(f.path.clone());
        }
        report.files += 1;
        report.bytes += bytes;
    }
    if cancelled() {
        return Err(CopyStop::Cancelled);
    }
    on_file(plan.files.len(), total, "release.json");
    let (bytes, _) = copy_checked("release.json", &install_root.join("release.json"), &site_root.join("release.json"), &mut buf, cancelled).map_err(|stop| match stop {
        CopyStop::Failed(why) => CopyStop::Failed(format!("release.json：{why}")),
        CopyStop::Cancelled => CopyStop::Cancelled,
    })?;
    report.files += 1;
    report.bytes += bytes;
    on_file(total, total, "");
    Ok(report)
}

/// 拷一个文件：边读边写边算哈希，写完再读回来核对。返回（字节数, sha256）。
fn copy_checked(rel: &str, src: &Path, dst: &Path, buf: &mut [u8], cancelled: &dyn Fn() -> bool) -> Result<(u64, String), CopyStop> {
    use std::io::{Read, Write};
    let failed = |what: &str, e: std::io::Error| CopyStop::Failed(format!("{what}（{e}）"));
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed("建不了它所在的文件夹", e))?;
    }
    let mut from = std::fs::File::open(src).map_err(|e| failed("读不了安装文件夹里的这一份", e))?;
    let mut to = std::fs::OpenOptions::new().write(true).create_new(true).open(dst).map_err(|e| failed("在新站点的文件夹里建不了这个文件", e))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = from.read(buf).map_err(|e| failed("读不了安装文件夹里的这一份", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        to.write_all(&buf[..n]).map_err(|e| failed("写不进新站点的文件夹", e))?;
        total += n as u64;
        if cancelled() {
            return Err(CopyStop::Cancelled);
        }
    }
    to.flush().map_err(|e| failed("写不进新站点的文件夹", e))?;
    drop(to);
    upgrade_store::sync_executable_permission(rel, Some(src), dst).map_err(|e| failed("设不了可执行权限", e))?;
    let sha: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let written = upgrade_store::file_sha256(dst).map_err(|e| failed("拷过去之后读不回来", e))?;
    if written != sha {
        return Err(CopyStop::Failed("拷过去的和拷出来的不一致".into()));
    }
    Ok((total, sha))
}

/// 第四步：生成新站点的配置。只写新站点文件夹里的 `stack.toml`，别的站点的文件一个字节都不动。
///
/// 用的是现成的写配置逻辑，只是指向新站点的文件夹：先照拷过来的缺省配置生成并写入服务设置（四个端口等），
/// 再写工程参数，最后把这时别的站点的端口、它们各自的受保护端口和代理的端口并进它自己的受保护端口。写完读回来，名字和端口要和填的一样。
///
/// 别的站点的受保护端口也带上：新建时这些端口就不许用（[`Occupancy::port_conflicts`]），所以里面不会有新站点自己的端口；
/// 并进自己的名单，以后这个站点改端口时照样不许用——改端口只对照别的站点的服务端口（[`check_ports_change`]）和自己的名单，
/// 看不到别的站点手写的那一份（比如这台机器上别的安装在用的端口）。
///
/// `others` 是这时的占用表（新站点还没登记，不在里面）。数据库口令只经 `services` 进到这一个文件里。
pub fn write_site_config(site_root: &Path, services: &stackcfg::ServicesPortUpdate, project: &proto::ProjectForm, others: &Occupancy) -> Result<(), String> {
    let stack_toml = site_paths::stack_toml(site_root);
    stackcfg::update_services_toml_with_agent_port(&stack_toml, services, Some(others.agent_port).filter(|p| *p != 0))?;
    stackcfg::write_project(&stack_toml, project)?;
    let mut protect: Vec<u16> = others.sites.iter().flat_map(|s| s.ports.iter().chain(&s.protect_ports).copied()).collect();
    protect.push(others.agent_port);
    stackcfg::add_protect_ports(&stack_toml, &protect)?;
    let claim = read_claim(site_root, false);
    if !same_name(&claim.name, &project.name) || claim.ports != [services.database, services.backend, services.rs_server, services.frontend] {
        return Err("生成的配置读回来和填的不一样（名字或端口）".into());
    }
    Ok(())
}

/// 登记完之后去掉标记。去不掉不算新建失败：代理下次起来时会把已登记站点里的标记去掉（[`sweep_unfinished`]）。
pub fn finish_site_dir(site_root: &Path) -> std::io::Result<()> {
    retrying(|| std::fs::remove_file(marker_path(site_root)))
}

// ───────────────────────── 新建站点：没建成之后的清理 ─────────────────────────

/// 是不是符号链接或联接点。删东西之前要认清：只动真的文件夹。
fn is_link(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    md.file_type().is_symlink()
}

/// 删东西时被杀毒软件、索引服务临时占着是常事：隔一会儿再试，最多五次。要删的已经不在了算成了。
fn retrying(mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tried = 0u64;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if tried >= 4 => return Err(e),
            Err(_) => {
                tried += 1;
                std::thread::sleep(std::time::Duration::from_millis(200 * tried));
            }
        }
    }
}

/// 删一个文件夹里的一样东西，不跟着链接走：真的文件夹连里面的一起删，链接只删链接本身。
fn remove_entry(path: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(path)?;
    if md.is_dir() && !is_link(&md) {
        return std::fs::remove_dir_all(path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        if md.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            // 指向文件夹的链接或联接点：只去掉这个入口
            return std::fs::remove_dir(path);
        }
    }
    std::fs::remove_file(path)
}

/// 整个删掉一个没建完的站点文件夹，删完确认它真的不在了。
///
/// 先删标记以外的东西，最后才删标记和文件夹本身：中途哪一样删不掉（被别的程序占着），标记还在，
/// 下次还认得出它是没建完的半成品，可以接着清（[`sweep_unfinished`]）。
fn remove_marked_tree(root: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().eq_ignore_ascii_case(CREATING_MARKER) {
            continue;
        }
        let path = entry.path();
        retrying(|| remove_entry(&path))?;
    }
    retrying(|| std::fs::remove_file(marker_path(root)))?;
    retrying(|| std::fs::remove_dir(root))?;
    if std::fs::symlink_metadata(root).is_ok() {
        return Err(std::io::Error::other("删完之后它还在"));
    }
    Ok(())
}

/// 新建失败或被取消之后的清理：删掉这一次任务建的那个站点文件夹，别的不动。
///
/// 删之前逐项确认：`dir` 只是 `sites\` 下的一段名字；它是个真的文件夹（不是符号链接、联接点）；里面有「正在创建」的标记，
/// 而且标记里的记号就是这一次任务的。哪一项对不上都不删，回报原因。文件夹已经不在了算清理完了。
///
/// `made_sites_dir`：`sites\` 是这一次任务才建出来的（[`begin_site_dir`] 的返回值）。是的话，清完要是它空了就一并删掉，
/// 磁盘回到新建之前的样子；里面还有别的东西就留着。
pub fn remove_unfinished_site(install_root: &Path, dir: &str, token: &str, made_sites_dir: bool) -> Result<(), String> {
    if dir.is_empty() || dir == "." || dir == ".." || dir.contains(['/', '\\', ':']) {
        return Err(format!("{dir:?} 不是 {SITES_DIR}\\ 下的一个文件夹名，不删"));
    }
    let root = site_root(install_root, dir);
    match std::fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("看不了 {SITES_DIR}\\{dir}（{e}），不删")),
        Ok(md) => {
            if !md.is_dir() || is_link(&md) {
                return Err(format!("{SITES_DIR}\\{dir} 不是一个普通的文件夹，不删"));
            }
            match read_marker(&root) {
                Some(m) if !token.is_empty() && m.token == token => {}
                Some(_) => return Err(format!("{SITES_DIR}\\{dir} 里的标记不是这一次新建留下的，不删")),
                None => return Err(format!("{SITES_DIR}\\{dir} 里没有「正在创建」的标记，不删")),
            }
            remove_marked_tree(&root).map_err(|e| format!("删不掉没建完的站点文件夹 {SITES_DIR}\\{dir}（{e}）"))?;
        }
    }
    if made_sites_dir {
        // 只删得掉空的：里面还有别的东西（别的站点、登记表）就留着
        let _ = std::fs::remove_dir(sites_dir(install_root));
    }
    Ok(())
}

/// 代理起来时收拾上一次没走完的新建，对一个文件夹做了什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepAction {
    /// 没建完、也没登记的文件夹：整个删了。
    Removed { dir: String },
    /// 已经登记了，只是标记没来得及去掉：只去掉标记。
    MarkerCleared { dir: String },
    /// 想收拾没收拾成。
    Failed { dir: String, error: String },
}

impl SweepAction {
    /// 说的是 `sites\` 下的哪个文件夹。
    pub fn dir(&self) -> &str {
        match self {
            SweepAction::Removed { dir } | SweepAction::MarkerCleared { dir } | SweepAction::Failed { dir, .. } => dir,
        }
    }
}

/// 代理起来时收拾上一次没走完的新建（比如拷到一半代理被关了）：`sites\` 下带着「正在创建」标记的文件夹，
/// 没登记的整个删掉，已经登记的只去掉标记。没有标记的文件夹一概不碰。返回按文件夹名排好的清单。
///
/// 标记只有 [`begin_site_dir`] 会放，而且只放进它刚刚新建出来的文件夹；登记又是新建的最后一步。所以「有标记、没登记」
/// 的只能是没建完的半成品。调用方要保证这时没有新建任务在跑（代理刚起来、还没开始收请求，一个安装根只跑一个代理）。
pub fn sweep_unfinished(install_root: &Path, reg: &Registry) -> Vec<SweepAction> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(sites_dir(install_root)) else {
        return out;
    };
    for entry in entries.flatten() {
        let root = entry.path();
        let Ok(md) = std::fs::symlink_metadata(&root) else { continue };
        if !md.is_dir() || is_link(&md) {
            continue;
        }
        let marker = marker_path(&root);
        if !std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let dir = entry.file_name().to_string_lossy().into_owned();
        let registered = reg.sites.iter().any(|s| s.dir.to_lowercase() == dir.to_lowercase());
        out.push(if registered {
            match retrying(|| std::fs::remove_file(&marker)) {
                Ok(()) => SweepAction::MarkerCleared { dir },
                Err(e) => SweepAction::Failed { dir, error: format!("去不掉标记（{e}）") },
            }
        } else {
            match remove_marked_tree(&root) {
                Ok(()) => SweepAction::Removed { dir },
                Err(e) => SweepAction::Failed { dir, error: format!("删不掉（{e}）") },
            }
        });
    }
    out.sort_by(|a, b| a.dir().cmp(b.dir()));
    out
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deploy-agent-sites-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(name: &str, dir: &str) -> SiteEntry {
        SiteEntry { name: name.into(), dir: dir.into(), created_at: "2026-11-19T20:00:00+08:00".into(), created_version: "1.2.3".into() }
    }

    fn claim(name: &str, is_default: bool, code: &str, ports: [u16; 4], protect: &[u16]) -> SiteClaim {
        SiteClaim { name: name.into(), is_default, code: code.into(), ports, protect_ports: protect.to_vec() }
    }

    /// 两个站点：默认站点用缺省端口；第二个整组往后挪了一步，并把默认站点的端口和代理端口列为受保护。
    fn table() -> Occupancy {
        Occupancy {
            agent_port: 8600,
            sites: vec![
                claim("AMS", true, "1516", [8009, 8022, 9098, 3100], &[7000]),
                claim("项目B", false, "2000", [8109, 8122, 9198, 3200], &[8009, 8022, 9098, 3100, 8600]),
            ],
        }
    }

    #[test]
    fn names_are_trimmed_bounded_and_compared_without_case() {
        assert_eq!(clean_name("  项目 A  ").unwrap(), "项目 A");
        assert!(matches!(clean_name("   "), Err(SiteError::NameInvalid(_))));
        assert!(clean_name(&"长".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(matches!(clean_name(&"长".repeat(MAX_NAME_CHARS + 1)), Err(SiteError::NameInvalid(_))));
        for bad in ["a\"b", "a\\b", "a/b", "a\tb", "a\u{0}b"] {
            assert!(matches!(clean_name(bad), Err(SiteError::NameInvalid(_))), "{bad:?}");
        }
        assert!(same_name("AMS", " ams "));
        assert!(same_name("\u{c4}B 项目", "\u{e4}b 项目"));
        assert!(!same_name("AMS", "AMS2"));
    }

    #[test]
    fn dir_names_keep_chinese_and_spaces_and_replace_what_windows_forbids() {
        assert_eq!(site_dir_name(" 项目 A ").unwrap(), "项目 A");
        assert_eq!(site_dir_name("a<b>c:d\"e/f\\g|h?i*j%k").unwrap(), "a_b_c_d_e_f_g_h_i_j_k");
        assert_eq!(site_dir_name("a\tb").unwrap(), "a_b");
        assert_eq!(site_dir_name("名字. . ").unwrap(), "名字");
        assert_eq!(site_dir_name("v1.2").unwrap(), "v1.2");
        for (name, want) in [("CON", "CON_"), ("nul", "nul_"), ("Com1", "Com1_"), ("LPT9", "LPT9_"), ("aux.txt", "aux_.txt"), ("COM\u{b9}", "COM\u{b9}_")] {
            assert_eq!(site_dir_name(name).unwrap(), want, "{name}");
        }
        for fine in ["CONSOLE", "COM10", "COM", "LPT", "nulls", ".git"] {
            assert_eq!(site_dir_name(fine).unwrap(), fine, "{fine}");
        }
        for nothing_left in ["", "   ", ".", "..", " . . "] {
            assert!(matches!(site_dir_name(nothing_left), Err(SiteError::NameInvalid(_))), "{nothing_left:?}");
        }
    }

    #[test]
    fn site_paths_must_be_shorter_than_the_limit() {
        assert!(check_site_path(Path::new(&"a".repeat(MAX_SITE_PATH_CHARS - 1))).is_ok());
        assert_eq!(check_site_path(Path::new(&"a".repeat(MAX_SITE_PATH_CHARS))), Err(SiteError::PathTooLong { len: MAX_SITE_PATH_CHARS }));
        // 中文一个字算一个；基本平面以外的字算两个（Windows 按 UTF-16 码元数）
        assert_eq!(path_chars(Path::new("站点")), 2);
        assert_eq!(path_chars(Path::new("\u{20000}")), 2);
    }

    #[test]
    fn registry_round_trips_and_a_missing_file_means_no_other_sites() {
        let root = temp_root("roundtrip");
        assert_eq!(load_registry(&root).unwrap(), Registry::default(), "没有 sites 文件夹");
        std::fs::create_dir_all(sites_dir(&root)).unwrap();
        assert_eq!(load_registry(&root).unwrap(), Registry::default(), "有文件夹、没有登记表");

        let reg = register_site(&root, entry("项目 A", "项目 A")).unwrap();
        assert_eq!(reg.sites.len(), 1);
        let reg = register_site(&root, entry("B%1", "B_1")).unwrap();
        assert_eq!(load_registry(&root).unwrap(), reg);
        assert_eq!(reg.sites.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["项目 A", "B%1"]);

        let text = std::fs::read_to_string(registry_path(&root)).unwrap();
        assert!(text.starts_with('#'), "开头有一行说明");
        assert!(text.contains("version = 1") && text.contains("[[site]]"), "{text}");
        assert!(!registry_path(&root).with_extension("toml.tmp").exists(), "临时文件不留下");

        assert_eq!(register_site(&root, entry("项目 a", "别的")), Err(SiteError::NameTaken { name: "项目 A".into() }));
        assert_eq!(register_site(&root, entry("C", "b_1")), Err(SiteError::DirExists { dir: "B_1".into() }));
        assert_eq!(load_registry(&root).unwrap(), reg, "被拒绝的那两次什么都没写");

        // 带 BOM、没写版本的也读得懂（版本按 1）
        std::fs::write(registry_path(&root), "\u{feff}[[site]]\nname = \"A\"\ndir = \"A\"\n").unwrap();
        let reg = load_registry(&root).unwrap();
        assert_eq!((reg.version, reg.sites.len(), reg.sites[0].created_at.as_str()), (1, 1, ""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_registry_that_cannot_be_understood_is_an_error_and_is_not_overwritten() {
        let root = temp_root("unreadable");
        std::fs::create_dir_all(sites_dir(&root)).unwrap();
        let path = registry_path(&root);
        for (case, text) in [
            ("不是 TOML", "version = 1\n[[site]\nname = "),
            ("版本比本代理新", "version = 2\n"),
            ("版本是 0", "version = 0\n"),
            ("重名", "version = 1\n[[site]]\nname = \"A\"\ndir = \"A\"\n[[site]]\nname = \"a\"\ndir = \"A2\"\n"),
            ("两个站点一个文件夹", "version = 1\n[[site]]\nname = \"A\"\ndir = \"X\"\n[[site]]\nname = \"B\"\ndir = \"x\"\n"),
            ("少了文件夹名", "version = 1\n[[site]]\nname = \"A\"\n"),
            ("名字是空的", "version = 1\n[[site]]\nname = \" \"\ndir = \"A\"\n"),
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(matches!(load_registry(&root), Err(SiteError::Registry(_))), "{case}");
            assert!(matches!(register_site(&root, entry("新站点", "新站点")), Err(SiteError::Registry(_))), "{case}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{case}：读不懂的登记表原样留着");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn registry_entries_cannot_point_outside_the_sites_folder() {
        let root = temp_root("escape");
        std::fs::create_dir_all(sites_dir(&root)).unwrap();
        for dir in ["..", ".", "a\\\\b", "a/b", "..\\\\x", "C:", "CON", "x.", " x", ""] {
            let text = format!("version = 1\n[[site]]\nname = \"A\"\ndir = \"{dir}\"\n");
            std::fs::write(registry_path(&root), &text).unwrap();
            assert!(matches!(load_registry(&root), Err(SiteError::Registry(_))), "{dir:?}");
        }
        std::fs::remove_file(registry_path(&root)).unwrap();
        let bad = Registry { version: REGISTRY_VERSION, sites: vec![entry("A", "..")] };
        assert!(matches!(save_registry(&root, &bad), Err(SiteError::Registry(_))));
        assert!(!registry_path(&root).exists(), "不合规矩的登记表不写");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn occupancy_says_who_holds_each_port() {
        let occ = table();
        assert!(occ.port_conflicts([8209, 8222, 9298, 3300], None).is_empty());
        assert_eq!(
            occ.port_conflicts([8009, 8600, 7000, 0], None),
            vec![
                PortConflict { svc: SvcName::Database, port: 8009, with: PortOwner::Site { site: "AMS".into(), is_default: true, svc: SvcName::Database } },
                PortConflict { svc: SvcName::Backend, port: 8600, with: PortOwner::Agent },
                PortConflict { svc: SvcName::RsServer, port: 7000, with: PortOwner::Protected { site: "AMS".into(), is_default: true } },
                PortConflict { svc: SvcName::Frontend, port: 0, with: PortOwner::Zero },
            ]
        );
        // 这一组里自己撞自己：只报后面那个
        assert_eq!(
            occ.port_conflicts([8209, 8209, 9298, 3300], None),
            vec![PortConflict { svc: SvcName::Backend, port: 8209, with: PortOwner::SameSet { svc: SvcName::Database } }]
        );
        // 撞的是别的站点的另一个服务
        assert_eq!(
            occ.port_conflicts([3200, 8222, 9298, 3300], None),
            vec![PortConflict { svc: SvcName::Database, port: 3200, with: PortOwner::Site { site: "项目B".into(), is_default: false, svc: SvcName::Frontend } }]
        );
        let text = SiteError::Ports(occ.port_conflicts([8009, 8600, 7000, 0], None)).to_string();
        for part in ["站点「AMS」的数据库端口", "代理自己在听", "受保护端口名单", "不能是 0"] {
            assert!(text.contains(part), "{text}");
        }
        // 代理端口不知道（0）时不拿它比
        let unknown_agent = Occupancy { agent_port: 0, sites: Vec::new() };
        assert_eq!(unknown_agent.port_conflicts([1, 2, 3, 0], None), vec![PortConflict { svc: SvcName::Frontend, port: 0, with: PortOwner::Zero }]);
    }

    /// 端口冲突的六句话：拉丁字母的服务名（rs-server）和汉字之间空一格，句首只在后面空；汉字的名字照旧贴着写。
    /// 页面保存前自己对照时说的那一句（「…已经是…的…端口」）要和这里一字不差。
    #[test]
    fn port_conflict_text_puts_a_space_around_a_latin_service_name() {
        let say = |svc: SvcName, port: u16, with: PortOwner| PortConflict { svc, port, with }.to_string();
        let at = |site: &str, svc: SvcName| PortOwner::Site { site: site.into(), is_default: true, svc };
        let (db, be, rs, fe) = (SvcName::Database, SvcName::Backend, SvcName::RsServer, SvcName::Frontend);
        assert_eq!(say(rs, 0, PortOwner::Zero), "rs-server 端口不能是 0");
        assert_eq!(say(rs, 8009, PortOwner::SameSet { svc: db }), "rs-server 和数据库的端口不能重复（8009）");
        assert_eq!(say(fe, 9098, PortOwner::SameSet { svc: rs }), "前端和 rs-server 的端口不能重复（9098）");
        assert_eq!(say(rs, 8600, PortOwner::Agent), "rs-server 端口 8600 是代理自己在听的端口");
        assert_eq!(say(rs, 9198, at("PLANT-B", rs)), "rs-server 端口 9198 已经是站点「PLANT-B」的 rs-server 端口");
        assert_eq!(say(db, 9098, at("", rs)), "数据库端口 9098 已经是默认站点（还没配置）的 rs-server 端口");
        assert_eq!(say(rs, 7000, PortOwner::Protected { site: "AMS".into(), is_default: true }), "rs-server 端口 7000 在站点「AMS」的受保护端口名单里");
        assert_eq!(say(rs, 9298, PortOwner::Busy), "rs-server 端口 9298 现在正被别的程序占着");
        // 汉字的名字不加空格
        assert_eq!(say(db, 0, PortOwner::Zero), "数据库端口不能是 0");
        assert_eq!(say(be, 8209, PortOwner::SameSet { svc: db }), "后端和数据库的端口不能重复（8209）");
        assert_eq!(say(be, 8600, PortOwner::Agent), "后端端口 8600 是代理自己在听的端口");
        assert_eq!(say(fe, 8009, at("PLANT-A", db)), "前端端口 8009 已经是站点「PLANT-A」的数据库端口");
        assert_eq!(say(db, 7000, PortOwner::Protected { site: "AMS".into(), is_default: true }), "数据库端口 7000 在站点「AMS」的受保护端口名单里");
        assert_eq!(say(fe, 3300, PortOwner::Busy), "前端端口 3300 现在正被别的程序占着");
        // 几条连起来：分号后面是句首的写法
        let both = SiteError::Ports(vec![PortConflict { svc: db, port: 0, with: PortOwner::Zero }, PortConflict { svc: rs, port: 9298, with: PortOwner::Busy }]);
        assert_eq!(both.to_string(), "数据库端口不能是 0；rs-server 端口 9298 现在正被别的程序占着");
    }

    #[test]
    fn my_own_ports_and_ports_others_protect_for_me_are_not_conflicts() {
        let occ = table();
        // AMS（下标 0）保持自己的端口不变：项目B 把这些端口列为受保护，是在保护 AMS，不算冲突
        assert!(occ.port_conflicts([8009, 8022, 9098, 3100], Some(0)).is_empty());
        // 自己的两个端口对调
        assert!(occ.port_conflicts([8022, 8009, 9098, 3100], Some(0)).is_empty());
        // 自己的受保护名单照样不许占
        assert_eq!(
            occ.port_conflicts([7000, 8022, 9098, 3100], Some(0)),
            vec![PortConflict { svc: SvcName::Database, port: 7000, with: PortOwner::Protected { site: "AMS".into(), is_default: true } }]
        );
        // 改到别的站点占着的端口：照样报
        assert_eq!(occ.port_conflicts([8109, 8022, 9098, 3100], Some(0)).len(), 1);
        // 项目B（下标 1）不许占 AMS 的端口和代理端口；它自己的两个不算
        assert_eq!(occ.port_conflicts([8009, 8600, 9198, 3200], Some(1)).len(), 2);
        // 下标越界当成没有 me
        assert_eq!(occ.port_conflicts([8009, 8022, 9098, 3100], Some(9)).len(), 4);
    }

    #[test]
    fn names_and_project_codes_are_unique_on_one_machine() {
        let mut occ = table();
        assert_eq!(occ.name_owner(" ams ", None).map(|s| s.name.as_str()), Some("AMS"));
        assert!(occ.name_owner("AMS", Some(0)).is_none(), "自己不算");
        assert!(occ.name_owner("别的", None).is_none());
        assert_eq!(occ.code_owner("2000", None).map(|s| s.name.as_str()), Some("项目B"));
        assert_eq!(occ.code_owner(" 02000 ", None).map(|s| s.name.as_str()), Some("项目B"), "都是数字时按数值比");
        assert!(occ.code_owner("2000", Some(1)).is_none(), "自己不算");
        assert!(occ.code_owner("", None).is_none() && occ.code_owner("  ", None).is_none(), "没填代号不算重复");
        assert_eq!((occ.default_index(), occ.index_of("项目b"), occ.index_of("没有的"), occ.index_of("")), (Some(0), Some(1), None, None));
        // 还没配置的默认站点：名字、代号都是空的，谁也不挡
        occ.sites[0] = claim("", true, "", [8009, 8022, 9098, 3100], &[]);
        assert!(occ.name_owner("", None).is_none() && occ.code_owner("", None).is_none());
        assert_eq!(site_title("", true), "默认站点（还没配置）");
        assert_eq!(site_title(" AMS ", true), "站点「AMS」");
    }

    #[test]
    fn suggested_ports_skip_everything_taken() {
        let occ = table();
        // 缺省那组 AMS 占着，下一组项目B 占着，再下一组空着
        assert_eq!(occ.suggest_ports(|_| true), Some([8209, 8222, 9298, 3300]));
        // 系统里已经有别的程序在听其中一个：整组跳过
        assert_eq!(occ.suggest_ports(|p| p != 9298), Some([8309, 8322, 9398, 3400]));
        // 一个站点都没有、缺省端口也空着：就给缺省那组
        assert_eq!(Occupancy { agent_port: 8600, sites: Vec::new() }.suggest_ports(|_| true), Some(stackcfg::DEFAULT_PORTS));
        // 找不到就说找不到
        assert_eq!(occ.suggest_ports(|_| false), None);
    }

    #[test]
    fn claims_come_from_stack_toml_and_fall_back_to_the_packaged_default() {
        let root = temp_root("claims");
        // 什么都没有：只剩缺省端口
        assert_eq!(read_claim(&root, true), claim("", true, "", stackcfg::DEFAULT_PORTS, &[]));
        // 只有包里带的缺省配置：端口和受保护名单看它；名字和代号不看它（那不是这个站点的）
        std::fs::write(root.join("stack.default.toml"), "[project]\nname = \"样例\"\ncode = 1\n[database]\nport = 18009\n[guard]\nprotect_ports = [7000]\n").unwrap();
        assert_eq!(read_claim(&root, true), claim("", true, "", [18009, 8022, 9098, 3100], &[7000]));
        // 有自己的配置：名字、代号、端口都看它（没写的服务用缺省端口，没启用的也算）；受保护名单两份合起来
        std::fs::write(
            root.join("stack.toml"),
            "\u{feff}[project]\nname = \" AMS \"\ncode = 1516\n[backend]\nport = 18022\n[frontend]\nenabled = false\nport = 13100\n[guard]\nprotect_ports = [7001, 7000]\n",
        )
        .unwrap();
        assert_eq!(read_claim(&root, false), claim("AMS", false, "1516", [8009, 18022, 9098, 13100], &[7001, 7000]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_installed_version_comes_from_the_sites_own_release_json() {
        let root = temp_root("version");
        assert_eq!(installed_version(&root), "", "没有 release.json：不是发布包装出来的");
        std::fs::write(root.join("release.json"), "\u{feff}{ \"name\": \"plant-stack\", \"version\": \" 0.1.49 \", \"files\": [{ \"path\": \"stack.ps1\", \"size\": 1 }] }").unwrap();
        assert_eq!(installed_version(&root), "0.1.49");
        // 别的站点有自己的一份，互不相干
        let b = site_root(&root, "B");
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(installed_version(&b), "");
        std::fs::write(b.join("release.json"), r#"{"name":"plant-stack","version":"0.1.48"}"#).unwrap();
        assert_eq!((installed_version(&b), installed_version(&root)), ("0.1.48".to_string(), "0.1.49".to_string()));
        // 没写版本、版本不是文字、读不懂：空串
        for text in [r#"{"name":"plant-stack"}"#, r#"{"version":49}"#, "{ not json", ""] {
            std::fs::write(b.join("release.json"), text).unwrap();
            assert_eq!(installed_version(&b), "", "{text}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_table_is_built_from_the_install_root_and_the_registered_sites() {
        let root = temp_root("table");
        std::fs::write(root.join("stack.toml"), "[project]\nname = \"AMS\"\ncode = 1516\n").unwrap();
        let b = site_root(&root, "B");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("stack.toml"), "[project]\nname = \"B\"\ncode = 2\n[database]\nport = 8109\n").unwrap();
        let c = site_root(&root, "C");
        std::fs::create_dir_all(&c).unwrap();
        let reg = Registry { version: REGISTRY_VERSION, sites: vec![entry("B", "B"), entry("丢了的", "丢了的"), entry("C", "C")] };
        let occ = occupancy(&root, &reg, 8600);
        assert_eq!(occ.agent_port, 8600);
        assert_eq!(
            occ.sites,
            vec![
                claim("AMS", true, "1516", stackcfg::DEFAULT_PORTS, &[]),
                claim("B", false, "2", [8109, 8022, 9098, 3100], &[]),
                // 文件夹在、还没有配置：名字取登记表里的
                claim("C", false, "", stackcfg::DEFAULT_PORTS, &[]),
            ],
            "文件夹丢了的站点不进表"
        );
        // 指出「我」是哪一条：默认站点是第一条；登记的站点按登记的名字找（不分大小写）；文件夹丢了的、没登记的不在表里
        let me = |name: Option<&str>| occupancy_for(&root, &reg, 8600, name);
        assert_eq!(me(None), (occ.clone(), Some(0)));
        assert_eq!(me(Some("b")), (occ.clone(), Some(1)));
        assert_eq!(me(Some(" C ")).1, Some(2));
        assert_eq!((me(Some("丢了的")).1, me(Some("没有这个")).1), (None, None));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn planning_a_new_site_refuses_taken_names_and_existing_folders() {
        let root = temp_root("plan");
        let occ = table();
        let reg = Registry { version: REGISTRY_VERSION, sites: vec![entry("项目B", "项目B"), entry("丢了的", "丢了的"), entry("X:1", "X_1")] };

        let plan = plan_new_site(&root, &reg, &occ, "  新 站点  ").unwrap();
        assert_eq!(plan, NewSitePlan { name: "新 站点".into(), dir: "新 站点".into(), root: root.join("sites").join("新 站点") });
        assert!(!root.join("sites").exists(), "这一关只读不写");

        // 重名：默认站点的名字、登记了的名字（哪怕它的文件夹丢了）都算
        assert_eq!(plan_new_site(&root, &reg, &occ, "ams"), Err(SiteError::NameTaken { name: "AMS".into() }));
        assert_eq!(plan_new_site(&root, &reg, &occ, "丢了的"), Err(SiteError::NameTaken { name: "丢了的".into() }));
        // 名字不同、推出来的文件夹相同：已经登记给别人的不复用
        assert_eq!(plan_new_site(&root, &reg, &occ, "x?1"), Err(SiteError::DirExists { dir: "X_1".into() }));
        // 文件夹已经在磁盘上：没登记也不复用、不覆盖
        std::fs::create_dir_all(root.join("sites").join("遗留")).unwrap();
        assert_eq!(plan_new_site(&root, &reg, &occ, "遗留"), Err(SiteError::DirExists { dir: "遗留".into() }));
        // 路径太长
        let deep = root.join("很".repeat(MAX_SITE_PATH_CHARS));
        assert!(matches!(plan_new_site(&deep, &reg, &occ, "新站点"), Err(SiteError::PathTooLong { .. })));
        // 名字不合法、推不出文件夹名
        assert!(matches!(plan_new_site(&root, &reg, &occ, " "), Err(SiteError::NameInvalid(_))));
        assert!(matches!(plan_new_site(&root, &reg, &occ, "..."), Err(SiteError::NameInvalid(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ───────────────────────── 新建站点 ─────────────────────────

    /// 包里带的缺省配置（裁短的）：路径都是相对的，端口是缺省那组。
    const PACKAGED_CONFIG: &str = r#"[stack]
name = "plant-stack"
root = "."

[project]
e3d_root = ""   # E3D 工程所在的文件夹
name = ""
code = 0
e3d_version = "2.1"
mdb = "ALL"

[database]
port = 8009
host = "127.0.0.1"

[backend]
port = 8022

[rs_server]
enabled = true
port = 9098

[frontend]
enabled = true
port = 3100

[listen]
loopback_only = false
"#;

    /// 发布清单里列的文件：有比一块（1 MiB）大的，有在子文件夹里的，有路径带中文和空格的。
    const PACKAGED_FILES: [&str; 5] = ["stack.ps1", "stack.default.toml", "bin/aios-database.exe", "bin/web/index.html", "docs/说明 一.txt"];
    /// 谁也没占的一组端口。
    const FREE_PORTS: [u16; 4] = [8209, 8222, 9298, 3300];

    fn join(root: &Path, rel: &str) -> PathBuf {
        rel.split('/').fold(root.to_path_buf(), |path, seg| path.join(seg))
    }

    fn put(root: &Path, rel: &str, bytes: &[u8]) {
        let path = join(root, rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// 把 `root` 装成发布包装出来的安装根：清单里的程序文件和 `release.json`，再加上默认站点自己的东西
    /// （配置、数据、日志、任务记录），后面这些不在清单里。
    fn package_into(root: &Path) {
        for rel in PACKAGED_FILES {
            let bytes = match rel {
                "stack.default.toml" => PACKAGED_CONFIG.as_bytes().to_vec(),
                "bin/aios-database.exe" => (0..(3usize << 20) + 17).map(|i| (i % 251) as u8).collect(),
                other => format!("内容：{other}\n").into_bytes(),
            };
            put(root, rel, &bytes);
        }
        let files: Vec<serde_json::Value> = PACKAGED_FILES
            .iter()
            .map(|rel| {
                let path = join(root, rel);
                serde_json::json!({ "path": rel, "bytes": std::fs::metadata(&path).unwrap().len(), "sha256": upgrade_store::file_sha256(&path).unwrap() })
            })
            .collect();
        let release = serde_json::json!({ "name": "plant-stack", "version": "0.1.49", "files": files });
        std::fs::write(root.join("release.json"), serde_json::to_vec_pretty(&release).unwrap()).unwrap();
        put(root, "stack.toml", b"[project]\nname = \"AMS\"\ncode = 1516\n[database]\npassword = \"pw-default\"\n");
        put(root, "data/db/000001.sst", b"default site data");
        put(root, "logs/stack.log", b"default site log\n");
        put(root, "run/gui/jobs/1.result.json", b"{}");
        put(root, "work/backend/DbOption.toml", b"mdb = \"ALL\"\n");
    }

    fn packaged_root(tag: &str) -> PathBuf {
        let root = temp_root(tag);
        package_into(&root);
        root
    }

    /// 根下面每个文件夹、每个文件的哈希。两次的结果一样，就是磁盘上没有新增、改动、少掉任何东西。
    fn snapshot(root: &Path) -> BTreeMap<String, String> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    walk(base, &path, out);
                    out.insert(format!("{rel}/"), String::new());
                } else {
                    out.insert(rel, upgrade_store::file_sha256(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    /// 内容里带着 `needle` 的文件。
    fn files_containing(root: &Path, needle: &str) -> Vec<String> {
        snapshot(root)
            .into_keys()
            .filter(|rel| !rel.ends_with('/') && std::fs::read(join(root, rel)).unwrap().windows(needle.len()).any(|w| w == needle.as_bytes()))
            .collect()
    }

    fn ask<'a>(name: &'a str, code: &'a str, ports: [u16; 4]) -> NewSiteAsk<'a> {
        NewSiteAsk { name, code, ports }
    }

    /// 不碰网络和系统的校验：没有别的程序占端口，磁盘空闲查不到。代理端口是 8600。
    fn check(root: &Path, name: &str, code: &str, ports: [u16; 4]) -> Result<NewSiteCheck, SiteError> {
        check_new_site(root, 8600, &ask(name, code, ports), None, &[], &|_| false, &|_| 0)
    }

    fn marker(token: &str) -> CreatingMarker {
        CreatingMarker { token: token.into(), name: "新站".into(), job: 7, started_at: "2026-11-19T20:00:00+08:00".into() }
    }

    fn services(ports: [u16; 4], password: &str) -> stackcfg::ServicesPortUpdate {
        stackcfg::ServicesPortUpdate {
            database: ports[0],
            backend: ports[1],
            rs_server: ports[2],
            frontend: ports[3],
            database_password: Some(password.to_string()),
            ..Default::default()
        }
    }

    fn project(name: &str, code: &str) -> proto::ProjectForm {
        proto::ProjectForm { e3d_root: "D:/e3d/样例".into(), name: name.into(), dir: String::new(), code: code.into(), mdb: "ALL".into(), e3d_version: "2.1".into() }
    }

    /// 照新建任务的顺序把一个站点建完：校验、建文件夹放标记、拷、生成配置、登记、去标记。数据库口令是 `pw-<代号>`。
    fn build(root: &Path, name: &str, code: &str, ports: [u16; 4]) -> NewSitePlan {
        let checked = check(root, name, code, ports).unwrap();
        begin_site_dir(root, &checked.plan, &marker(&new_marker_token())).unwrap();
        let report = copy_release(root, &checked.plan.root, &checked.copy, &mut |_, _, _| {}, &|| false).unwrap();
        assert_eq!((report.files, report.differing.len()), (PACKAGED_FILES.len() + 1, 0));
        write_site_config(&checked.plan.root, &services(ports, &format!("pw-{code}")), &project(name, code), &checked.occupancy).unwrap();
        let registered = SiteEntry { name: checked.plan.name.clone(), dir: checked.plan.dir.clone(), created_at: "2026-11-19T20:00:00+08:00".into(), created_version: checked.copy.version.clone() };
        register_site(root, registered).unwrap();
        finish_site_dir(&checked.plan.root).unwrap();
        checked.plan
    }

    #[test]
    fn creating_a_site_writes_only_its_own_folder_and_the_registry() {
        let root = packaged_root("create");
        build(&root, "甲站", "2001", [8109, 8122, 9198, 3200]);
        let before = snapshot(&root);
        let b = build(&root, "乙 站", "2002", FREE_PORTS);
        let after = snapshot(&root);

        // 新增的只在乙站自己的文件夹里，改了的只有登记表；默认站点和甲站的文件一个字节都没动
        let own = "sites/乙 站/";
        for (path, hash) in &after {
            if !path.starts_with(own) && path != "sites/sites.toml" {
                assert_eq!(before.get(path), Some(hash), "{path} 不该新增或改动");
            }
        }
        assert!(before.keys().all(|path| after.contains_key(path)), "原有的东西一个都不该少");
        assert_ne!(before["sites/sites.toml"], after["sites/sites.toml"], "登记表里多了一条");

        // 乙站的文件夹里：清单里的文件、release.json、它自己的配置。标记去掉了；默认站点的配置、数据、日志、任务记录都没带过来
        let inside: Vec<&str> = after.keys().filter_map(|path| path.strip_prefix(own)).filter(|rest| !rest.is_empty()).collect();
        assert_eq!(inside, ["bin/", "bin/aios-database.exe", "bin/web/", "bin/web/index.html", "docs/", "docs/说明 一.txt", "release.json", "stack.default.toml", "stack.ps1", "stack.toml"]);
        for rel in PACKAGED_FILES.into_iter().chain(["release.json"]) {
            assert_eq!(after[&format!("{own}{rel}")], after[rel], "{rel}：拷过去的和安装根里的一个样");
        }
        // 它的配置：自己的名字、代号、端口；这时别的站点的端口和代理的端口进了它的受保护端口
        assert_eq!(read_claim(&b.root, false), claim("乙 站", false, "2002", FREE_PORTS, &[3100, 3200, 8009, 8022, 8109, 8122, 8600, 9098, 9198]));
        // 口令各在各的配置里，谁的也没进别人的文件
        assert_eq!(files_containing(&root, "pw-2002"), ["sites/乙 站/stack.toml"]);
        assert_eq!(files_containing(&root, "pw-2001"), ["sites/甲站/stack.toml"]);
        assert_eq!(files_containing(&root, "pw-default"), ["stack.toml"]);
        // 登记表：按建的先后，记着拷过去的程序版本
        let reg = load_registry(&root).unwrap();
        assert_eq!(reg.sites.iter().map(|s| (s.name.as_str(), s.dir.as_str(), s.created_version.as_str())).collect::<Vec<_>>(), [("甲站", "甲站", "0.1.49"), ("乙 站", "乙 站", "0.1.49")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 新站点把这时别的站点的受保护端口一并写进自己的名单：新建时不许用的端口，以后它改端口时也不许用。
    /// 写的只有新站点自己的配置。
    #[test]
    fn a_new_site_also_protects_what_the_other_sites_protect() {
        let root = packaged_root("inherit");
        // 默认站点手写了一份名单（比如这台机器上别的安装在用的端口）
        put(&root, "stack.toml", "[project]\nname = \"AMS\"\ncode = 1516\n[guard]\nprotect_ports = [9000, 7001]\n".as_bytes());
        let default_config = upgrade_store::file_sha256(&root.join("stack.toml")).unwrap();
        let a = build(&root, "甲站", "2001", [8109, 8122, 9198, 3200]);
        assert_eq!(read_claim(&a.root, false).protect_ports, [3100, 7001, 8009, 8022, 8600, 9000, 9098]);
        // 甲站自己后来又加了一个
        let a_toml = site_paths::stack_toml(&a.root);
        stackcfg::add_protect_ports(&a_toml, &[7002]).unwrap();
        let a_config = upgrade_store::file_sha256(&a_toml).unwrap();

        // 新建时这些端口不许用
        assert_eq!(
            check(&root, "乙站", "2002", [7001, 7002, 9298, 3300]).unwrap_err(),
            SiteError::Ports(vec![
                PortConflict { svc: SvcName::Database, port: 7001, with: PortOwner::Protected { site: "AMS".into(), is_default: true } },
                PortConflict { svc: SvcName::Backend, port: 7002, with: PortOwner::Protected { site: "甲站".into(), is_default: false } },
            ])
        );
        // 建出来的乙站：默认站点名单里的、甲站名单里的都带上了
        let b = build(&root, "乙站", "2002", FREE_PORTS);
        assert_eq!(read_claim(&b.root, false).protect_ports, [3100, 3200, 7001, 7002, 8009, 8022, 8109, 8122, 8600, 9000, 9098, 9198]);
        // 以后乙站改端口也不许用：写配置的那一头对照的是它自己的名单
        let b_toml = site_paths::stack_toml(&b.root);
        let b_config = upgrade_store::file_sha256(&b_toml).unwrap();
        for port in [7001, 7002, 9000] {
            let mut ports = FREE_PORTS;
            ports[1] = port;
            let err = stackcfg::update_services_toml_with_agent_port(&b_toml, &services(ports, "pw-2002"), Some(8600)).unwrap_err();
            assert!(err.contains("protect_ports"), "{port}：{err}");
        }
        assert_eq!(upgrade_store::file_sha256(&b_toml).unwrap(), b_config, "被拒绝的改动不该写进配置");
        // 别的站点的配置一个字节都没动
        assert_eq!(upgrade_store::file_sha256(&root.join("stack.toml")).unwrap(), default_config);
        assert_eq!(upgrade_store::file_sha256(&a_toml).unwrap(), a_config);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_packaged_install_with_all_its_files_can_be_copied() {
        let root = packaged_root("copyplan");
        let plan = load_copy_plan(&root).unwrap();
        assert_eq!(plan.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), PACKAGED_FILES);
        let listed: u64 = PACKAGED_FILES.iter().map(|rel| std::fs::metadata(join(&root, rel)).unwrap().len()).sum();
        assert_eq!((plan.bytes, plan.total(), plan.version.as_str()), (listed + std::fs::metadata(root.join("release.json")).unwrap().len(), PACKAGED_FILES.len() + 1, "0.1.49"));

        let release = std::fs::read_to_string(root.join("release.json")).unwrap();
        let refused = |text: &str| {
            std::fs::write(root.join("release.json"), text).unwrap();
            let err = load_copy_plan(&root).unwrap_err();
            assert!(matches!(err, SiteError::NotManaged(_)), "{err:?}");
            err.to_string()
        };
        // 清单里列了多站点自己用的位置
        assert!(refused(&release.replace("docs/说明 一.txt", "sites/x.txt")).contains("sites/x.txt"));
        // 清单不合规矩、一个文件都没列、读不懂
        refused(&release.replace("bin/web/index.html", "../index.html"));
        refused(r#"{"name":"plant-stack","version":"1","files":[]}"#);
        refused("{ not json");
        // 没列缺省配置：新站点的配置没处生成
        let sha = upgrade_store::file_sha256(&root.join("stack.ps1")).unwrap();
        assert!(refused(&format!(r#"{{"name":"plant-stack","version":"1","files":[{{"path":"stack.ps1","bytes":1,"sha256":"{sha}"}}]}}"#)).contains("stack.default.toml"));
        // 清单里列的文件不在磁盘上
        std::fs::remove_file(join(&root, "bin/web/index.html")).unwrap();
        assert!(refused(&release).contains("bin/web/index.html"));
        // 没有 release.json
        std::fs::remove_file(root.join("release.json")).unwrap();
        assert!(matches!(load_copy_plan(&root), Err(SiteError::NotManaged(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_refusal_leaves_the_disk_exactly_as_it_was() {
        let root = packaged_root("refuse");
        build(&root, "甲站", "2001", [8109, 8122, 9198, 3200]);
        std::fs::create_dir_all(site_root(&root, "遗留")).unwrap();
        let before = snapshot(&root);

        // 过得了的：只是查，什么都没写
        let ok = check(&root, " 新站 ", "3000", FREE_PORTS).unwrap();
        assert_eq!((ok.plan.name.as_str(), ok.plan.dir.as_str(), ok.copy.files.len()), ("新站", "新站", PACKAGED_FILES.len()));
        assert_eq!((ok.disk_needed, ok.disk_free), (ok.copy.bytes + NEW_SITE_DISK_MARGIN, 0));
        assert_eq!(ok.occupancy.sites.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["AMS", "甲站"]);
        // 重名（不分大小写）：默认站点的、登记了的
        assert_eq!(check(&root, "ams", "3000", FREE_PORTS), Err(SiteError::NameTaken { name: "AMS".into() }));
        assert_eq!(check(&root, " 甲站 ", "3000", FREE_PORTS), Err(SiteError::NameTaken { name: "甲站".into() }));
        // 工程代号已经有站点在用
        assert_eq!(check(&root, "新站", "02001", FREE_PORTS), Err(SiteError::CodeTaken { code: "02001".into(), by: "站点「甲站」".into() }));
        // 别的站点正在写、还没落到盘上的也算占着：正在保存的工程名和代号，正在新建的站点的名字、代号和端口
        let pending = [claim("AMS-改", true, "1600", [0; 4], &[]), claim("乙站", false, "2002", FREE_PORTS, &[])];
        let elsewhere = [8309, 8322, 9398, 3400];
        let busy = |name: &str, code: &str, ports: [u16; 4]| check_new_site(&root, 8600, &ask(name, code, ports), None, &pending, &|_| false, &|_| 0);
        assert_eq!(busy("ams-改", "3000", elsewhere).unwrap_err(), SiteError::NameTaken { name: "AMS-改".into() });
        assert_eq!(busy("乙站", "3000", elsewhere).unwrap_err(), SiteError::NameTaken { name: "乙站".into() });
        assert_eq!(busy("新站", "1600", elsewhere).unwrap_err(), SiteError::CodeTaken { code: "1600".into(), by: "站点「AMS-改」".into() });
        assert_eq!(busy("新站", "02002", elsewhere).unwrap_err(), SiteError::CodeTaken { code: "02002".into(), by: "站点「乙站」".into() });
        assert!(matches!(busy("新站", "3000", FREE_PORTS), Err(SiteError::Ports(list)) if list.len() == 4));
        assert!(busy("新站", "3000", elsewhere).is_ok());
        // 撞端口：别的站点的、代理的、别的程序现在占着的，一次说全；已经在表里撞了的不再去问系统
        let asked = std::cell::RefCell::new(Vec::new());
        let in_use = |port: u16| {
            asked.borrow_mut().push(port);
            port == 9298
        };
        let err = check_new_site(&root, 8600, &ask("新站", "3000", [8009, 8600, 9298, 3300]), None, &[], &in_use, &|_| 0).unwrap_err();
        assert_eq!(
            err,
            SiteError::Ports(vec![
                PortConflict { svc: SvcName::Database, port: 8009, with: PortOwner::Site { site: "AMS".into(), is_default: true, svc: SvcName::Database } },
                PortConflict { svc: SvcName::Backend, port: 8600, with: PortOwner::Agent },
                PortConflict { svc: SvcName::RsServer, port: 9298, with: PortOwner::Busy },
            ])
        );
        assert!(err.to_string().contains("9298 现在正被别的程序占着"), "{err}");
        assert_eq!(*asked.borrow(), [9298, 3300]);
        // 磁盘不够；正好够就放行
        let need = ok.disk_needed;
        assert_eq!(check_new_site(&root, 8600, &ask("新站", "3000", FREE_PORTS), None, &[], &|_| false, &|_| need - 1), Err(SiteError::DiskFull { need, free: need - 1 }));
        assert!(check_new_site(&root, 8600, &ask("新站", "3000", FREE_PORTS), None, &[], &|_| false, &|_| need).is_ok());
        assert!(SiteError::DiskFull { need: 300 << 20, free: (100 << 20) + 5 }.to_string().contains("要 300 MB，现在只剩 100 MB"));
        // 名字不合法；同名文件夹已经在了（没登记也不复用、不覆盖）
        assert!(matches!(check(&root, "a/b", "3000", FREE_PORTS), Err(SiteError::NameInvalid(_))));
        assert_eq!(check(&root, "遗留", "3000", FREE_PORTS), Err(SiteError::DirExists { dir: "遗留".into() }));
        assert_eq!(snapshot(&root), before, "被拒绝的这些次，磁盘上没有新增、改动任何东西");

        // 不是发布包装出来的部署（没有 release.json）：不许新建，同样什么都不写
        std::fs::remove_file(root.join("release.json")).unwrap();
        let before = snapshot(&root);
        assert!(matches!(check(&root, "新站", "3000", FREE_PORTS), Err(SiteError::NotManaged(_))));
        assert_eq!(snapshot(&root), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_site_folder_path_that_would_be_too_long_is_refused_before_anything_is_written() {
        let base = temp_root("long");
        // 安装根的路径正好长到：再加上 `\sites\新站` 就到上限；按多级子目录拼，避免单段目录名在 ext4 上超 255 字节
        let target_root_len = MAX_SITE_PATH_CHARS - "\\sites\\新站".encode_utf16().count();
        let mut root = base.clone();
        while path_chars(&root) < target_root_len {
            let rem = target_root_len - path_chars(&root) - 1;
            let seg_len = if rem <= 40 {
                rem
            } else if rem == 41 {
                39
            } else {
                40
            };
            root = root.join("深".repeat(seg_len));
        }
        std::fs::create_dir_all(&root).unwrap();
        package_into(&root);
        let before = snapshot(&root);
        assert_eq!(check(&root, "新站", "3000", FREE_PORTS), Err(SiteError::PathTooLong { len: MAX_SITE_PATH_CHARS }));
        assert!(check(&root, "新", "3000", FREE_PORTS).is_ok(), "名字短一个字就放得下");
        assert_eq!(snapshot(&root), before);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_copy_that_is_cancelled_or_fails_half_way_is_cleaned_up_and_nothing_else_changes() {
        let root = packaged_root("halfway");

        // 取消：拷到第三个文件（比一块大的那个）中间喊停
        let before = snapshot(&root);
        let checked = check(&root, "新站", "3000", FREE_PORTS).unwrap();
        let made_sites_dir = begin_site_dir(&root, &checked.plan, &marker("第一次")).unwrap();
        assert!(made_sites_dir, "这时还没有 sites 文件夹，是这一次建的");
        assert_eq!(read_marker(&checked.plan.root), Some(marker("第一次")));
        let started = Cell::new(0usize);
        let stop = copy_release(&root, &checked.plan.root, &checked.copy, &mut |done, _, _| started.set(done + 1), &|| started.get() >= 3);
        assert_eq!(stop, Err(CopyStop::Cancelled));
        let partial = std::fs::metadata(join(&checked.plan.root, "bin/aios-database.exe")).unwrap().len();
        assert!(checked.plan.root.join("stack.ps1").is_file() && partial > 0 && partial < (3 << 20), "已经拷了一部分：{partial}");
        remove_unfinished_site(&root, &checked.plan.dir, "第一次", made_sites_dir).unwrap();
        assert_eq!(snapshot(&root), before, "清理后和新建之前一个样，连空的 sites 文件夹也不留");

        // 失败：校验过后，清单里的一个文件没了
        let checked = check(&root, "新站", "3000", FREE_PORTS).unwrap();
        std::fs::remove_file(join(&root, "docs/说明 一.txt")).unwrap();
        let before = snapshot(&root);
        let made_sites_dir = begin_site_dir(&root, &checked.plan, &marker("第二次")).unwrap();
        let stop = copy_release(&root, &checked.plan.root, &checked.copy, &mut |_, _, _| {}, &|| false);
        assert!(matches!(&stop, Err(CopyStop::Failed(why)) if why.contains("docs/说明 一.txt")), "{stop:?}");
        assert!(join(&checked.plan.root, "bin/web/index.html").is_file(), "前面几个已经拷过去了");
        remove_unfinished_site(&root, &checked.plan.dir, "第二次", made_sites_dir).unwrap();
        assert_eq!(snapshot(&root), before, "清理后只少了这一次新建的文件夹");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_deletes_only_the_folder_this_task_marked() {
        let root = packaged_root("cleanup");
        let finished = build(&root, "甲站", "2001", [8109, 8122, 9198, 3200]);
        let checked = check(&root, "乙站", "2002", FREE_PORTS).unwrap();
        let made_sites_dir = begin_site_dir(&root, &checked.plan, &marker("这一次")).unwrap();
        assert!(!made_sites_dir, "sites 文件夹早就在了");
        // 同名文件夹已经在了：不复用、不覆盖
        assert_eq!(begin_site_dir(&root, &checked.plan, &marker("又一次")), Err(SiteError::DirExists { dir: "乙站".into() }));
        assert_eq!(read_marker(&checked.plan.root), Some(marker("这一次")), "原来的标记没被动过");
        let before = snapshot(&root);

        // 没有标记的文件夹（建完了的站点）：不删
        assert!(remove_unfinished_site(&root, &finished.dir, "这一次", false).unwrap_err().contains("没有「正在创建」的标记"));
        // 标记是别的任务留下的、记号是空的：不删
        assert!(remove_unfinished_site(&root, "乙站", "别的任务", false).unwrap_err().contains("不是这一次新建留下的"));
        assert!(remove_unfinished_site(&root, "乙站", "", false).is_err());
        // 不是 sites 下的一段名字：不删
        for bad in ["", ".", "..", "..\\sites\\乙站", "乙站/bin", "C:"] {
            assert!(remove_unfinished_site(&root, bad, "这一次", false).is_err(), "{bad:?}");
        }
        assert_eq!(snapshot(&root), before, "对不上的这些次什么都没删");

        // 记号对得上：只删它。sites 里还有别的东西，哪怕说它是这一次建的也留着
        remove_unfinished_site(&root, "乙站", "这一次", true).unwrap();
        let after = snapshot(&root);
        let gone: Vec<&str> = before.keys().filter(|path| !after.contains_key(*path)).map(String::as_str).collect();
        assert_eq!(gone, ["sites/乙站/", "sites/乙站/.site-creating"]);
        assert!(after.iter().all(|(path, hash)| before.get(path) == Some(hash)), "留下的一个字节都没动");
        // 已经不在了：算清理完了
        remove_unfinished_site(&root, "乙站", "这一次", false).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_startup_sweep_removes_marked_unregistered_folders_and_touches_nothing_else() {
        let root = packaged_root("sweep");
        assert!(sweep_unfinished(&root, &Registry::default()).is_empty(), "没有 sites 文件夹：没事可做");
        build(&root, "甲站", "2001", [8109, 8122, 9198, 3200]);
        // 乙站：登记了，只是标记没来得及去掉
        let b = build(&root, "乙站", "2002", FREE_PORTS);
        std::fs::write(b.root.join(CREATING_MARKER), "token = 'x'\n").unwrap();
        // 半成品：有标记、没登记
        put(&root, "sites/半成品/.site-creating", b"token = 'y'\n");
        put(&root, "sites/半成品/bin/aios-database.exe", b"half");
        // 没有标记也没登记的文件夹：不是新建任务留下的，不碰
        put(&root, "sites/遗留/readme.txt", b"keep");
        // sites 下面直接放着一个叫标记名的文件：不是站点文件夹，不碰
        put(&root, "sites/.site-creating", b"token = 'z'\n");
        let before = snapshot(&root);

        let reg = load_registry(&root).unwrap();
        assert_eq!(sweep_unfinished(&root, &reg), vec![SweepAction::MarkerCleared { dir: "乙站".into() }, SweepAction::Removed { dir: "半成品".into() }]);
        let after = snapshot(&root);
        let gone: Vec<&str> = before.keys().filter(|path| !after.contains_key(*path)).map(String::as_str).collect();
        assert_eq!(gone, ["sites/乙站/.site-creating", "sites/半成品/", "sites/半成品/.site-creating", "sites/半成品/bin/", "sites/半成品/bin/aios-database.exe"]);
        assert!(after.iter().all(|(path, hash)| before.get(path) == Some(hash)), "留下的一个字节都没动");
        assert!(sweep_unfinished(&root, &reg).is_empty(), "再扫一遍：没事可做");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 删到一半删不动（文件被别的程序独占着）：标记留到最后才删，所以还在，下次起来认得出它、接着清。
    #[cfg(windows)]
    #[test]
    fn a_cleanup_that_gets_stuck_keeps_the_marker_so_the_next_sweep_can_finish_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = packaged_root("stuck");
        let before = snapshot(&root);
        let checked = check(&root, "新站", "3000", FREE_PORTS).unwrap();
        let made_sites_dir = begin_site_dir(&root, &checked.plan, &marker("这一次")).unwrap();
        copy_release(&root, &checked.plan.root, &checked.copy, &mut |_, _, _| {}, &|| false).unwrap();

        // 不许别人删、读、写地开着一个文件
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(join(&checked.plan.root, "bin/web/index.html")).unwrap();
        let stuck = remove_unfinished_site(&root, &checked.plan.dir, "这一次", made_sites_dir).unwrap_err();
        assert!(stuck.contains("删不掉没建完的站点文件夹"), "{stuck}");
        assert_eq!(read_marker(&checked.plan.root), Some(marker("这一次")), "标记还在");
        assert!(join(&checked.plan.root, "bin/web/index.html").is_file());

        // 占着的程序松手之后，代理下次起来时的清扫把它删干净；别的一个字节都没动
        drop(held);
        assert_eq!(sweep_unfinished(&root, &load_registry(&root).unwrap()), vec![SweepAction::Removed { dir: "新站".into() }]);
        let mut after = snapshot(&root);
        assert_eq!(after.remove("sites/"), Some(String::new()), "空的 sites 文件夹留着（清扫不知道它是谁建的）");
        assert_eq!(after, before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_that_no_longer_match_the_manifest_are_copied_as_they_are_and_reported() {
        let root = packaged_root("differ");
        // 单独升级过的服务程序：磁盘上的和发布清单里记的不一样了
        put(&root, "bin/web/index.html", "<html>单独升级过的一版</html>".as_bytes());
        let checked = check(&root, "新站", "3000", FREE_PORTS).unwrap();
        begin_site_dir(&root, &checked.plan, &marker("t")).unwrap();
        let mut seen: Vec<(usize, usize, String)> = Vec::new();
        let report = copy_release(&root, &checked.plan.root, &checked.copy, &mut |done, total, path| seen.push((done, total, path.to_string())), &|| false).unwrap();
        assert_eq!(report, CopyReport { files: 6, bytes: checked.copy.bytes, differing: vec!["bin/web/index.html".to_string()] });
        assert_eq!(std::fs::read(join(&checked.plan.root, "bin/web/index.html")).unwrap(), std::fs::read(join(&root, "bin/web/index.html")).unwrap(), "带过去的是磁盘上现在这一版");
        // 进度：每个文件开始前报一次，release.json 最后拷，全部拷完再报一次
        assert_eq!(seen.len(), 7);
        assert_eq!(seen[0], (0, 6, "stack.ps1".to_string()));
        assert_eq!(seen[5..], [(5, 6, "release.json".to_string()), (6, 6, String::new())]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_the_default_site_is_actually_running_counts_as_taken_too() {
        // 平时状态和盘上的配置一样（名字不分大小写，代号按数值，状态里没有的端口是 0）：什么都不加
        let mut occ = table();
        occ.note_default_seen(&SeenSite { name: "ams".into(), code: "01516".into(), ports: [8009, 8022, 0, 3100] });
        assert_eq!(occ, table());

        // 模拟数据：盘上没有名字、代号，端口也不是状态里那一组。名字、代号补上，状态里的端口另记一条
        let mut occ = Occupancy { agent_port: 8600, sites: vec![claim("", true, "", [8009, 8022, 9098, 3100], &[])] };
        occ.note_default_seen(&SeenSite { name: " AvevaMarineSample ".into(), code: "1516".into(), ports: [5391, 5392, 5393, 5394] });
        assert_eq!(occ.sites, [claim("AvevaMarineSample", true, "1516", [8009, 8022, 9098, 3100], &[]), claim("AvevaMarineSample", true, "1516", [5391, 5392, 5393, 5394], &[])]);
        assert_eq!(occ.name_owner("avevamarinesample", None).map(|s| s.is_default), Some(true));
        assert!(occ.code_owner("1516", None).is_some());
        let hit = occ.port_conflicts([5391, 8022, 9298, 3300], None);
        assert_eq!(hit.iter().map(|c| c.port).collect::<Vec<_>>(), [5391, 8022]);
        assert!(hit[0].to_string().contains("5391 已经是站点「AvevaMarineSample」的"), "{}", hit[0]);

        // 配置改了、服务还照旧的在跑：盘上的新名字、新端口占着，状态里旧的也还占着
        let mut occ = table();
        occ.note_default_seen(&SeenSite { name: "旧名字".into(), code: "1516".into(), ports: [8009, 8022, 9098, 3999] });
        assert_eq!(occ.sites.len(), 3);
        assert_eq!(occ.sites[2], claim("旧名字", true, "1516", [8009, 8022, 9098, 3999], &[]));
        assert!(occ.name_owner("旧名字", None).is_some() && occ.name_owner("AMS", None).is_some());
        assert_eq!(occ.port_conflicts([8209, 8222, 9298, 3999], None).len(), 1);

        // 状态说还没配置（名字、代号是空的）：只看端口
        let mut occ = table();
        occ.note_default_seen(&SeenSite::default());
        assert_eq!(occ, table());
        occ.note_default_seen(&SeenSite { ports: [5391, 0, 0, 0], ..Default::default() });
        assert_eq!(occ.sites.len(), 3);
        assert_eq!(occ.sites[2], claim("AMS", true, "", [5391, 0, 0, 0], &[]));
    }

    #[test]
    fn the_check_before_registering_sees_what_changed_while_copying() {
        let root = packaged_root("recheck");
        let checked = check(&root, "新站", "3000", FREE_PORTS).unwrap();
        begin_site_dir(&root, &checked.plan, &marker("t")).unwrap();
        copy_release(&root, &checked.plan.root, &checked.copy, &mut |_, _, _| {}, &|| false).unwrap();
        let again = |seen: Option<&SeenSite>| recheck_new_site(&root, 8600, &checked.plan, &ask("新站", "3000", FREE_PORTS), seen, &[]);
        let rewrite = |text: &str| std::fs::write(root.join("stack.toml"), text).unwrap();

        // 没人动过：过，拿到这时的占用表。新站点自己的文件夹已经在了，但还没登记，不在表里
        let occ = again(None).unwrap();
        assert_eq!(occ.sites.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["AMS"]);
        // 拷的这一阵子，默认站点实际跑着的端口和新站点要的撞了
        let seen = SeenSite { name: "AMS".into(), code: "1516".into(), ports: [8009, 8022, 9098, FREE_PORTS[3]] };
        assert!(matches!(again(Some(&seen)), Err(SiteError::Ports(list)) if list.len() == 1 && list[0].port == FREE_PORTS[3]));
        // 拷的这一阵子，别的站点收下了一个保存工程参数的任务（还没写完）：它要的工程代号、工程名也算占着
        let saving = |name: &str, code: &str| recheck_new_site(&root, 8600, &checked.plan, &ask("新站", "3000", FREE_PORTS), None, &[claim(name, true, code, [0; 4], &[])]);
        assert_eq!(saving("AMS", "03000"), Err(SiteError::CodeTaken { code: "3000".into(), by: "站点「AMS」".into() }));
        assert_eq!(saving("新站", "1516"), Err(SiteError::NameTaken { name: "新站".into() }));
        assert!(saving("AMS", "1517").is_ok());
        // 拷的这一阵子，默认站点的配置改了：工程代号、名字、端口各撞一次
        rewrite("[project]\nname = \"AMS\"\ncode = 3000\n");
        assert_eq!(again(None), Err(SiteError::CodeTaken { code: "3000".into(), by: "站点「AMS」".into() }));
        rewrite("[project]\nname = \"新站\"\ncode = 1516\n");
        assert_eq!(again(None), Err(SiteError::NameTaken { name: "新站".into() }));
        rewrite(&format!("[project]\nname = \"AMS\"\ncode = 1516\n[backend]\nport = {}\n", FREE_PORTS[1]));
        assert!(matches!(again(None), Err(SiteError::Ports(_))));
        // 另一个名字抢先登记了同一个文件夹
        rewrite("[project]\nname = \"AMS\"\ncode = 1516\n");
        register_site(&root, entry("别的名字", "新站")).unwrap();
        assert_eq!(again(None), Err(SiteError::DirExists { dir: "新站".into() }));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ───────────────────────── 已有的站点改自己的配置 ─────────────────────────

    #[test]
    fn a_site_changing_its_ports_cannot_take_another_sites_ports() {
        let occ = table();
        // 项目B（下标 1）改端口：自己现在的、没人用的都行
        assert_eq!(check_ports_change(&occ, Some(1), [8109, 8122, 9198, 3200]), Ok(()));
        assert_eq!(check_ports_change(&occ, Some(1), [8209, 8222, 9298, 3300]), Ok(()));
        // 撞上默认站点的服务端口：逐条报，说清是谁的哪个服务
        let err = check_ports_change(&occ, Some(1), [8009, 8122, 3100, 3200]).unwrap_err();
        assert_eq!(
            err,
            SiteError::Ports(vec![
                PortConflict { svc: SvcName::Database, port: 8009, with: PortOwner::Site { site: "AMS".into(), is_default: true, svc: SvcName::Database } },
                PortConflict { svc: SvcName::RsServer, port: 3100, with: PortOwner::Site { site: "AMS".into(), is_default: true, svc: SvcName::Frontend } },
            ])
        );
        assert!(err.to_string().contains("8009 已经是站点「AMS」的") && err.to_string().contains("3100 已经是站点「AMS」的"), "{err}");
        // 默认站点（下标 0）改端口：撞上项目B 的不行
        assert!(matches!(check_ports_change(&occ, Some(0), [8109, 8022, 9098, 3100]), Err(SiteError::Ports(list)) if list.len() == 1 && list[0].port == 8109));
        // 只拦「别的站点的服务端口」这一种：写了 0、组内重复、代理的端口、自己受保护名单里的，写配置的那一头拦；
        // 别的站点受保护名单里的不拦
        assert_eq!(check_ports_change(&occ, Some(0), [0, 8022, 8022, 8600]), Ok(()));
        assert_eq!(check_ports_change(&occ, Some(0), [7000, 8022, 9098, 3100]), Ok(()));
        let third = Occupancy { agent_port: 8600, sites: [table().sites, vec![claim("项目C", false, "3000", [8209, 8222, 9298, 3300], &[8109, 9000])]].concat() };
        assert_eq!(check_ports_change(&third, Some(0), [9000, 8022, 9098, 3100]), Ok(()));
        // 不知道「我」是哪一条（不在表里）：表里的都算别人的
        assert!(matches!(check_ports_change(&occ, None, [8109, 8122, 9198, 3200]), Err(SiteError::Ports(list)) if list.len() == 4));
        // 还没落到盘上的也算：正在新建的站点带着端口；正在保存工程参数的不带端口，不占
        let mut busy = occ.clone();
        busy.note_pending(claim("新站", false, "3000", [8209, 8222, 9298, 3300], &[]));
        busy.note_pending(claim("AMS", true, "1517", [0; 4], &[]));
        let err = check_ports_change(&busy, Some(1), [8209, 8122, 9198, 3200]).unwrap_err();
        assert_eq!(err, SiteError::Ports(vec![PortConflict { svc: SvcName::Database, port: 8209, with: PortOwner::Site { site: "新站".into(), is_default: false, svc: SvcName::Database } }]));
        assert_eq!(check_ports_change(&busy, Some(1), [8309, 8122, 9198, 3200]), Ok(()));
        // 加进来的在表尾：原来各条的下标没变
        assert_eq!(busy.sites[..2], occ.sites[..]);
    }

    #[test]
    fn a_site_changing_its_project_cannot_take_another_sites_name_or_code() {
        let occ = table();
        let reg = Registry { version: REGISTRY_VERSION, sites: vec![entry("项目B", "项目B"), entry("丢了的", "丢了的")] };
        // 项目B（下标 1，登记的名字是「项目B」）：留着自己的名字和代号、换一个没人用的代号都行
        let b = |name: &str, code: &str| check_project_change(&reg, &occ, Some(1), Some("项目B"), name, code);
        assert_eq!(b("项目B", "2000"), Ok(()));
        assert_eq!(b(" 项目b ", "02000"), Ok(()), "自己占着的不算重");
        assert_eq!(b("项目B", "2001"), Ok(()));
        assert_eq!(b("项目B", ""), Ok(()), "没填代号不算重复");
        // 别人的名字：默认站点现在的工程名（不分大小写）、登记了但文件夹丢了的
        assert_eq!(b(" ams ", "2000"), Err(SiteError::NameTaken { name: "AMS".into() }));
        assert_eq!(b("丢了的", "2000"), Err(SiteError::NameTaken { name: "丢了的".into() }));
        // 别人的代号（数值一样就算）
        assert_eq!(b("项目B", "01516"), Err(SiteError::CodeTaken { code: "01516".into(), by: "站点「AMS」".into() }));

        // 默认站点（下标 0，没有登记的名字）
        let d = |name: &str, code: &str| check_project_change(&reg, &occ, Some(0), None, name, code);
        assert_eq!(d("AMS", "1516"), Ok(()));
        assert_eq!(d("新名字", "1517"), Ok(()));
        assert_eq!(d("", ""), Ok(()), "空的工程名、空的代号不查");
        assert_eq!(d("项目b", "1516"), Err(SiteError::NameTaken { name: "项目B".into() }));
        assert_eq!(d("丢了的", "1516"), Err(SiteError::NameTaken { name: "丢了的".into() }));
        assert_eq!(d("AMS", "2000"), Err(SiteError::CodeTaken { code: "2000".into(), by: "站点「项目B」".into() }));
        // 名字和代号都撞：先说名字
        assert_eq!(d("项目B", "2000"), Err(SiteError::NameTaken { name: "项目B".into() }));

        // 还没落到盘上的也算：别的站点正在保存的工程名和代号、正在新建的站点
        let mut busy = occ.clone();
        busy.note_pending(claim("AMS-改", true, "1600", [0; 4], &[]));
        busy.note_pending(claim("新站", false, "3000", [8209, 8222, 9298, 3300], &[]));
        let b = |name: &str, code: &str| check_project_change(&reg, &busy, Some(1), Some("项目B"), name, code);
        assert_eq!(b("ams-改", "2000"), Err(SiteError::NameTaken { name: "AMS-改".into() }));
        assert_eq!(b("项目B", "1600"), Err(SiteError::CodeTaken { code: "1600".into(), by: "站点「AMS-改」".into() }));
        assert_eq!(b("新站", "2000"), Err(SiteError::NameTaken { name: "新站".into() }));
        assert_eq!(b("项目B", "3000"), Err(SiteError::CodeTaken { code: "3000".into(), by: "站点「新站」".into() }));
        assert_eq!(b("项目B", "2000"), Ok(()));

        // 登记的名字和配置里的工程名不一样的站点（配置被手改过）：两个写法别人都不能用，它自己可以改回登记的名字
        let odd = Occupancy { agent_port: 8600, sites: vec![claim("AMS", true, "1516", [8009, 8022, 9098, 3100], &[]), claim("手改的", false, "2000", [8109, 8122, 9198, 3200], &[])] };
        assert_eq!(check_project_change(&reg, &odd, Some(0), None, "项目B", "1516"), Err(SiteError::NameTaken { name: "项目B".into() }));
        assert_eq!(check_project_change(&reg, &odd, Some(0), None, "手改的", "1516"), Err(SiteError::NameTaken { name: "手改的".into() }));
        assert_eq!(check_project_change(&reg, &odd, Some(1), Some("项目B"), "项目B", "2000"), Ok(()));
    }

    #[test]
    fn the_project_name_of_a_built_site_is_locked() {
        let root = temp_root("name-lock");
        let own = root.join("stack.toml");
        let packaged = root.join("stack.default.toml");
        let project = |name: &str| format!("[project]\nname = \"{name}\"\ncode = 1516\n");
        let locked = |keep: &[&str]| NameLock::Locked { keep: keep.iter().map(|k| k.to_string()).collect() };

        // 默认站点：还没有配置、配置读不懂、没有工程名，都不锁
        assert_eq!(name_lock(&root, None), NameLock::Open);
        std::fs::write(&own, "[project\n").unwrap();
        assert_eq!(name_lock(&root, None), NameLock::Open);
        std::fs::write(&own, project("  ")).unwrap();
        assert_eq!(name_lock(&root, None), NameLock::Open);
        // 有工程名：包里没带缺省配置、缺省配置里的样例名是别的、是空的、只是大小写不同，都锁
        std::fs::write(&own, project(" AMS ")).unwrap();
        assert_eq!(name_lock(&root, None), locked(&["AMS"]));
        for sample in ["AvevaMarineSample", "", "ams"] {
            std::fs::write(&packaged, project(sample)).unwrap();
            assert_eq!(name_lock(&root, None), locked(&["AMS"]), "样例名「{sample}」");
        }
        // 还是包里带的样例工程名（首次配置先写了服务端口，样例名跟着缺省配置进来）：不锁
        std::fs::write(&packaged, "\u{feff}[project]\nname = \"AMS\"\ncode = 1\n").unwrap();
        assert_eq!(name_lock(&root, None), NameLock::Open);

        // 登记的站点一律锁，不看样例名：认它配置里现在的工程名和登记的名字
        let b = site_root(&root, "B");
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(name_lock(&b, Some("项目B")), locked(&["项目B"]), "还没有配置：只认登记的名字");
        std::fs::write(b.join("stack.toml"), project("项目B")).unwrap();
        std::fs::write(b.join("stack.default.toml"), project("项目B")).unwrap();
        assert_eq!(name_lock(&b, Some(" 项目B ")), locked(&["项目B"]));
        std::fs::write(b.join("stack.toml"), project("手改的")).unwrap();
        assert_eq!(name_lock(&b, Some("项目B")), locked(&["手改的", "项目B"]));

        // 现在的工程名由调用方给的（模拟的站点，工程名只在状态里）：盘上那份配置里写着什么都不看，别的规矩一样。
        // 这时默认站点盘上写的是「AMS」，包里的样例名也是「AMS」；乙站盘上写的是「手改的」
        assert_eq!((name_lock_for("", &root, None), name_lock_for("  ", &root, None)), (NameLock::Open, NameLock::Open), "还没配置");
        assert_eq!(name_lock_for(" AMS ", &root, None), NameLock::Open, "还是样例名");
        assert_eq!(name_lock_for("状态里的", &root, None), locked(&["状态里的"]));
        assert_eq!(name_lock_for("", &b, Some("项目B")), locked(&["项目B"]));
        assert_eq!(name_lock_for("项目B", &b, Some(" 项目B ")), locked(&["项目B"]));
        assert_eq!(name_lock_for("状态里的", &b, Some("项目B")), locked(&["状态里的", "项目B"]));

        // 照锁查要写进去的工程名：没锁的随便；锁了的只能是原来的写法（首尾空白不算），大小写不同、清空、换别的都不行
        assert_eq!((check_name_lock(&NameLock::Open, "随便"), check_name_lock(&NameLock::Open, "")), (Ok(()), Ok(())));
        let lock = locked(&["手改的", "项目B"]);
        assert_eq!((check_name_lock(&lock, " 手改的 "), check_name_lock(&lock, "项目B")), (Ok(()), Ok(())));
        for other in ["项目b", "", "别的"] {
            assert_eq!(check_name_lock(&lock, other), Err(SiteError::NameReadOnly { name: "手改的".into() }), "「{other}」");
        }
        let refused = SiteError::NameReadOnly { name: "手改的".into() }.to_string();
        assert!(refused.contains("「手改的」") && refused.contains("不能改") && refused.contains("新建一个站点"), "{refused}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn copying_a_site_preserves_executable_mode_on_scripts_and_elf_binaries() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("unix-exec");
        put(&root, "stack.default.toml", PACKAGED_CONFIG.as_bytes());
        put(&root, "stack.sh", b"#!/usr/bin/env bash\necho ok\n");
        put(&root, "bin/aios-database", b"\x7fELF\x02\x01\x01\x00fake-elf");
        put(&root, "www/index.html", b"<div id=\"app\"></div>");
        std::fs::set_permissions(root.join("stack.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(root.join("bin/aios-database"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut items = Vec::new();
        for rel in ["stack.default.toml", "stack.sh", "bin/aios-database", "www/index.html"] {
            let p = join(&root, rel);
            let bytes = std::fs::metadata(&p).unwrap().len();
            let sha = upgrade_store::file_sha256(&p).unwrap();
            items.push(format!(r#"{{"path":"{rel}","bytes":{bytes},"sha256":"{sha}"}}"#));
        }
        put(&root, "release.json", format!(r#"{{"name":"plant-stack","version":"0.1.57","files":[{}]}}"#, items.join(",")).as_bytes());

        let sub = build(&root, "二号站", "2002", FREE_PORTS);
        let sh_mode = std::fs::metadata(sub.root.join("stack.sh")).unwrap().permissions().mode();
        let bin_mode = std::fs::metadata(sub.root.join("bin/aios-database")).unwrap().permissions().mode();
        let html_mode = std::fs::metadata(sub.root.join("www/index.html")).unwrap().permissions().mode();
        assert_ne!(sh_mode & 0o111, 0, "stack.sh 必须保留可执行权限: {sh_mode:o}");
        assert_ne!(bin_mode & 0o111, 0, "bin/aios-database 必须保留可执行权限: {bin_mode:o}");
        assert_eq!(html_mode & 0o111, 0, "普通静态文件不应带可执行位: {html_mode:o}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
