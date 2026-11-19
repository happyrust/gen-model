//! 一台机器上的多个站点：名字和文件夹名的规则、登记表、占用表（规范 042）。
//!
//! 这里是纯逻辑，不碰网络：写的只有登记表，读的还有各站点自己的 `stack.toml`。接口和新建流程在别处，都建在这上面。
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

use crate::config::site_paths;
use crate::stackcfg;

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
}

impl fmt::Display for SiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SiteError::NameInvalid(msg) | SiteError::Registry(msg) => f.write_str(msg),
            SiteError::NameTaken { name } => write!(f, "已经有叫「{name}」的站点（名字不分大小写）"),
            SiteError::CodeTaken { code, by } => write!(f, "工程代号 {code} 已经被{by}用了"),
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
}

/// 一条端口冲突：哪个服务想用哪个端口，撞上了谁。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortConflict {
    pub svc: SvcName,
    pub port: u16,
    pub with: PortOwner,
}

impl fmt::Display for PortConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (svc, port) = (self.svc.title(), self.port);
        match &self.with {
            PortOwner::Zero => write!(f, "{svc}端口不能是 0"),
            PortOwner::SameSet { svc: other } => write!(f, "{svc}和{}的端口不能重复（{port}）", other.title()),
            PortOwner::Agent => write!(f, "{svc}端口 {port} 是代理自己在听的端口"),
            PortOwner::Site { site, is_default, svc: other } => write!(f, "{svc}端口 {port} 已经是{}的{}端口", site_title(site, *is_default), other.title()),
            PortOwner::Protected { site, is_default } => write!(f, "{svc}端口 {port} 在{}的受保护端口名单里", site_title(site, *is_default)),
        }
    }
}

/// 两个工程代号算不算同一个：去掉空白后一样，或者都是数字且数值一样（`007` 和 `7`）。空的和谁都不同。
fn same_code(a: &str, b: &str) -> bool {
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
    let mut sites = vec![read_claim(install_root, true)];
    for e in &reg.sites {
        let root = site_root(install_root, &e.dir);
        if root.is_dir() {
            let mut claim = read_claim(&root, false);
            if claim.name.is_empty() {
                claim.name = e.name.clone();
            }
            sites.push(claim);
        }
    }
    Occupancy { agent_port, sites }
}

impl Occupancy {
    /// 默认站点在 `sites` 里的下标。
    pub fn default_index(&self) -> Option<usize> {
        self.sites.iter().position(|s| s.is_default)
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
            } else if let Some((s, j)) = self
                .sites
                .iter()
                .enumerate()
                .filter(|(k, _)| Some(*k) != me)
                .find_map(|(_, s)| s.ports.iter().position(|p| *p == port).map(|j| (s, j)))
            {
                Some(PortOwner::Site { site: s.name.clone(), is_default: s.is_default, svc: SvcName::ALL[j] })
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

#[cfg(test)]
mod tests {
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
}
