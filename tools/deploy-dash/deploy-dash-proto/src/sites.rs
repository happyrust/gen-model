//! 一台机器上的多个站点（规范 042）：站点清单 `GET /v1/sites`，以及这一组接口的能力名和错误码。
//!
//! - **默认站点**是安装根那一个。不带站点的原有路径指的都是它，行为不变。
//! - 站点的名字就是工程名。带站点的写法是 `/v1/sites/<名字>/<原有路径去掉 /v1/ 之后的部分>`，
//!   名字按 UTF-8 做百分号编码（`PROTOCOL.md` 6.12）。
//! - 新建站点的请求和应答，等那个接口做出来时再加。

use serde::{Deserialize, Serialize};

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
}

/// `GET /v1/sites`：这台机器上的站点。默认站点排第一条，其余按登记的先后。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteList {
    pub schema: u32,
    pub agent_version: String,
    pub sites: Vec<SiteSummary>,
}

/// 站点这一组接口的错误码（`ErrorBody::error`）。
pub mod site_error_code {
    /// 404：`/v1/sites/<名字>/…` 里的名字不是这台机器上的站点。
    /// 和 `not_found` 分开：不认带站点路径的老代理回的是 `not_found`。
    pub const SITE_NOT_FOUND: &str = "site_not_found";
}
