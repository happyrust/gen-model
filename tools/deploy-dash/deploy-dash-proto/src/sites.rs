//! 一台机器上的多个站点（规范 042）：站点清单 `GET /v1/sites`、新建站点 `POST /v1/sites`、
//! 向导用的缺省值 `GET /v1/sites/new-defaults`，以及这一组接口的能力名和错误码。
//!
//! - **默认站点**是安装根那一个。不带站点的原有路径指的都是它，行为不变。
//! - 站点的名字就是工程名。带站点的写法是 `/v1/sites/<名字>/<原有路径去掉 /v1/ 之后的部分>`，
//!   名字按 UTF-8 做百分号编码（`PROTOCOL.md` 6.12）。
//! - 新建站点是一个任务（`kind = create_site`），记在默认站点的任务表里：提交时新站点还不存在。

use serde::{Deserialize, Serialize};

use crate::jobs::JobInfo;
use crate::status::ProjectForm;

/// `caps` 里的这一项表示这台机器可以有多个站点：能新建站点，带站点的路径能指到默认站点以外的站点。
/// 没有这一项的代理只有默认站点一个，客户端不显示多站点这一层。
pub const CAP_SITES: &str = "sites.v1";

/// 站点的状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteState {
    /// 配置过了（有工程名）。
    Configured,
    /// 还没配置（没有工程名）。默认站点这时没有名字。
    Unconfigured,
    /// 登记了，但它的文件夹不在了。
    Missing,
    #[default]
    #[serde(other)]
    Unknown,
}

/// 一个站点四个服务的端口（配置里写的；服务没启用也列出来）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SitePorts {
    pub database: u16,
    pub backend: u16,
    pub rs_server: u16,
    pub frontend: u16,
}

/// 一个站点启用了几个服务、其中几个正常（按代理最近一次采到的状态）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteServiceCount {
    pub enabled: u32,
    pub ok: u32,
}

/// `GET /v1/sites` 里的一个站点。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteSummary {
    /// 站点名字（= 工程名）。默认站点还没配置时是空串：这时只能用不带站点的路径找它。
    pub name: String,
    /// 是不是默认站点（安装根那一个）。一份清单里有且只有一个，排在第一条。
    pub is_default: bool,
    pub state: SiteState,
    /// 站点在 `sites\` 下的文件夹名；默认站点在安装根，这里是空串。
    pub dir: String,
    /// 四个服务的端口；读不到这个站点的配置（文件夹不在了）是 `null`。
    pub ports: Option<SitePorts>,
    /// 这个站点装的程序版本（它自己那份 `release.json` 里的）；不知道是空串。
    pub version: String,
    /// 启用了几个服务、几个正常；还没采到这个站点的状态（代理刚起，或者文件夹不在了）是 `null`。
    pub services: Option<SiteServiceCount>,
    /// 工程参数里的工程代号，原样（不改大小写）。读不到或没填是空串。
    /// 空串不写出这个键：老的站点清单夹具往返不变，新客户端按缺省读成空串。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
}

/// `GET /v1/sites`：这台机器上的站点。默认站点排第一条，其余按登记的先后。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteList {
    pub schema: u32,
    pub agent_version: String,
    pub sites: Vec<SiteSummary>,
}

/// `POST /v1/sites` 的请求体：新建一个站点。新站点的名字就是 `project.name`。
///
/// 代理先做校验，任何一项不过就拒绝，这时磁盘上什么都没写；过了回 `202`（[`SiteCreateAccepted`]），
/// 后面的事是一个任务：建文件夹、按发布清单拷一份程序、生成配置、登记。失败或取消只清掉本次新建的那个文件夹。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateSiteRequest {
    /// 新站点的工程参数，六项都要写（没有的写空串）。`name`、`e3d_root`、`code`、`e3d_version` 不能空。
    pub project: ProjectForm,
    pub services: NewSiteServices,
    /// 建好之后接着向新站点提交一个启动任务（`up`，记在新站点自己的任务表里）。
    pub start: bool,
    /// 只校验、不新建：过了回 `200`（[`SiteCreateChecked`]），不过回和真正提交时一样的拒绝。
    /// 向导在提交前用它指出冲突。
    pub check_only: bool,
    /// 发起人的备注，原样进审计。
    pub note: String,
}

/// 新站点四个服务的端口和几项服务设置（写法同 `PUT /v1/config/services`，没有 `stack_name`、`reset_work`）。
/// 没写的可选项用发布包里缺省配置的值，不取任何已有站点的值。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewSiteServices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::ResourceSettings>,
    pub database: u16,
    pub backend: u16,
    pub rs_server: u16,
    pub frontend: u16,
    /// 四个服务只听本机。
    pub loopback_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_user: Option<String>,
    /// 数据库口令。只写进新站点自己的配置文件；任务记录、任务输出、审计、日志和任何应答里都没有它。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_password: Option<String>,
    /// 新站点有没有房间。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_enabled: Option<bool>,
    /// 房间名称关键字（含任一个即可）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_key_words: Option<Vec<String>>,
    /// 房间节点类型（如 `FRMW`、`SBFR`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_noun: Option<String>,
    /// 面板搜索层数（1..=8）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_panel_depth: Option<u32>,
    /// 房间号提取正则（空串 = 默认按 `-` 分割取最后一段）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_extract_rule: Option<String>,
    /// 房间号命名正则（空串 = 不校验）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_name_rule: Option<String>,
}

/// 口令不进调试输出：只写有没有给。
impl std::fmt::Debug for NewSiteServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSiteServices")
            .field("database", &self.database)
            .field("backend", &self.backend)
            .field("rs_server", &self.rs_server)
            .field("frontend", &self.frontend)
            .field("loopback_only", &self.loopback_only)
            .field("database_host", &self.database_host)
            .field("database_user", &self.database_user)
            .field("database_password", &self.database_password.as_ref().map(|_| "***"))
            .field("room_enabled", &self.room_enabled)
            .field("room_key_words", &self.room_key_words)
            .finish()
    }
}

/// `POST /v1/sites` 的 `202`：新建任务已收下。前四项和 `JobAccepted` 一样；任务在默认站点的任务表里，
/// 用不带站点的 `/v1/jobs/<id>` 看进度、取输出、取消。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteCreateAccepted {
    pub schema: u32,
    pub agent_version: String,
    pub job_id: u64,
    pub job: JobInfo,
    /// 新站点的名字（整理过的工程名）。任务成功之后用 `/v1/sites/<名字>/…` 找它。
    pub site: String,
    /// 新站点在 `sites\` 下的文件夹名。
    pub dir: String,
}

/// `POST /v1/sites` 带 `check_only` 时的 `200`：校验过了，什么都没建。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteCreateChecked {
    pub schema: u32,
    pub agent_version: String,
    pub site: String,
    pub dir: String,
    /// 拷一份程序要的磁盘空间（字节，含余量）。
    pub disk_needed_bytes: u64,
    /// 新站点所在的盘还剩多少（字节）；不知道是 0。
    pub disk_free_bytes: u64,
}

/// `GET /v1/sites/new-defaults`：新建站点向导的缺省值。都不来自已有站点的配置：
/// 端口是照占用表算出来的一组空闲端口，其余取自发布包里的缺省配置。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewSiteDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_advice: Option<crate::ResourceAdvice>,
    pub schema: u32,
    pub agent_version: String,
    /// 这台机器现在能不能新建站点。`false` 时 `reason` 是错误码（同 `POST /v1/sites` 的拒绝），`message` 是给人看的原因。
    pub can_create: bool,
    pub reason: String,
    pub message: String,
    /// 建议的一组端口；找不到一组空闲的是 `null`。
    pub ports: Option<SitePorts>,
    pub loopback_only: bool,
    pub e3d_version: String,
    pub mdb: String,
    pub room_enabled: bool,
    /// 拷一份程序要的磁盘空间（字节，含余量）；算不出来是 0。
    pub disk_needed_bytes: u64,
    /// 新站点所在的盘还剩多少（字节）；不知道是 0。
    pub disk_free_bytes: u64,
    /// 新站点会带的程序版本（安装根那份 `release.json` 里的）；不知道是空串。
    pub version: String,
}

/// 站点这一组接口的错误码（`ErrorBody::error`）。
///
/// `site_exists`、`site_code_taken`、`site_port_conflict` 不只新建站点时回：已有的站点写工程参数（`PUT …/config/project`、
/// `configure` 任务）、写服务端口（`PUT …/config/services`）时撞了别的站点，回的也是这几个。
pub mod site_error_code {
    /// 404：`/v1/sites/<名字>/…` 里的名字不是这台机器上的站点。
    /// 和 `not_found` 分开：不认带站点路径的老代理回的是 `not_found`。
    pub const SITE_NOT_FOUND: &str = "site_not_found";
    /// 409：已经有叫这个名字的站点（不分大小写）。
    pub const SITE_EXISTS: &str = "site_exists";
    /// 409：工程代号已经被另一个站点用了。
    pub const SITE_CODE_TAKEN: &str = "site_code_taken";
    /// 409：端口和别的站点、代理自己、受保护的端口冲突，或者正被别的程序占着。
    /// `message` 里逐个写明是哪个端口、和谁冲突。
    /// 已有的站点改服务端口时，只有撞上别的站点的服务端口才回这个；其余几种照原来回 `400 bad_request`。
    pub const SITE_PORT_CONFLICT: &str = "site_port_conflict";
    /// 409：这个站点的工程名已经锁了（站点的名字就是工程名，建好之后不能改），写工程参数时却带了不一样的工程名。
    /// 锁没锁见 `GET …/config` 的 `project_name_locked`。
    pub const SITE_NAME_READONLY: &str = "site_name_readonly";
    /// 409：`sites\` 下已经有这个文件夹（不覆盖、不合并、不自动改名）。
    pub const SITE_DIR_EXISTS: &str = "site_dir_exists";
    /// 400：名字不合法（空、太长、带不许有的字符）。
    pub const SITE_NAME_INVALID: &str = "site_name_invalid";
    /// 400：新站点文件夹的路径太长。
    pub const SITE_PATH_TOO_LONG: &str = "site_path_too_long";
    /// 507：磁盘空间不够拷一份程序。和升级用的是同一个词。
    pub const DISK_FULL: &str = crate::upgrade::upgrade_error_code::DISK_FULL;
    /// 409：这台不是发布包装出来的部署（安装根没有读得懂的 `release.json`，或者清单里的文件不全），
    /// 不知道该拷哪些文件，不能新建站点。和升级用的是同一个词。
    pub const NOT_MANAGED: &str = crate::upgrade::upgrade_error_code::NOT_MANAGED;
    /// 409：正在升级或换回，这期间不能新建站点；`busy_job_id` 是那个任务。
    pub const UPGRADING: &str = "upgrading";
}
