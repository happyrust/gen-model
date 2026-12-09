//! 数据管理（ADR-109）：`/v1/db/*` 浏览、查询、修改站点的 SurrealDB。
//!
//! - 代理用库的 HTTP `POST /rpc`（CBOR）取数，保住类型。发给客户端的值是「带类型标记的 JSON」：普通值照常，
//!   SurrealDB 特有的类型写成 `{"$surreal": 种类, "q": SurrealQL 写法, "v": SurrealDB 的 JSON 写法}`（见 [`DB_TYPED_MARK`]、
//!   [`db_value_kind`]）。`q` 能原样写回库里；没有 `q` 的值写不回去，含它的记录不许编辑。
//! - 读（表清单、记录、总数、单条、`POST /v1/db/query`）用代理在库里建的 VIEWER 账号，写语句由库自己挡住；
//!   写（`POST /v1/db/write`）用站点的 root 账号，要 `confirm: true`，每次进审计。
//! - 读不到时 HTTP 200，`state` 说为什么（[`db_state`]），同 `/v1/rooms`。免令牌模式下这一组也要令牌。
//! - 带站点的写法照 042：`/v1/sites/<名字>/db/…`。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `caps` 里的这一项表示代理有 `/v1/db/*` 的读接口。每个站点都报。
pub const CAP_DB: &str = "db.v1";
/// `caps` 里的这一项表示这台代理开着写模式（`agent.toml` 的 `db_write`，缺省开）：有 `POST /v1/db/write`。
pub const CAP_DB_WRITE: &str = "db.write.v1";
/// `caps` 里的这一项表示代理提供启动后端前的数据库存储版本预检与写入接口（`/v1/db/storage-version*`）。
pub const CAP_DB_STORAGE_VERSION: &str = "db.storage_version.v1";

/// 带类型标记的值里那个键。用户数据里本身就有这个键的对象会再包一层（种类 `object`，内容在 `o` 里）。
pub const DB_TYPED_MARK: &str = "$surreal";

/// 带类型标记的值的种类。
pub mod db_value_kind {
    /// 记录 ID：`q` 是 `表:键`，`v` 同 `q`。
    pub const RECORD: &str = "record";
    /// 时间：`q` 是 `d"…"`，`v` 是 RFC 3339。
    pub const DATETIME: &str = "datetime";
    /// 时长：`q` 如 `1h30m`，`v` 是 SurrealDB 的写法（微秒写 `µs`）。
    pub const DURATION: &str = "duration";
    /// 小数：`q` 如 `1.5dec`，`v` 是数字的文字。
    pub const DECIMAL: &str = "decimal";
    /// UUID：`q` 是 `u"…"`。
    pub const UUID: &str = "uuid";
    /// NONE：`q` 是 `NONE`，`v` 是 `null`。
    pub const NONE: &str = "none";
    /// 表名：`q` 是 `type::table("…")`。
    pub const TABLE: &str = "table";
    /// 字节：`q` 是 `encoding::base64::decode("…")`，`v` 是数字数组。
    pub const BYTES: &str = "bytes";
    /// 值是整数的浮点：`q` 如 `1f`（JSON 的 `1.0` 到了网页会变成整数）。
    pub const FLOAT: &str = "float";
    /// 超出 ±2^53 的整数：`q`、`v` 都是数字的文字。
    pub const INT: &str = "int";
    /// 几何：`q` 是 `(x, y)` 或 GeoJSON 对象，`v` 是 GeoJSON。
    pub const GEOMETRY: &str = "geometry";
    /// 包了一层的对象（用户数据里本身就有 `$surreal` 键）：内容在 `o`，没有 `q`、`v`。
    pub const OBJECT: &str = "object";
    /// 代理认不得或写不回去的值（NaN、无穷大、区间、不认识的标签）：没有 `q`，`v` 是给人看的文字。
    pub const UNKNOWN: &str = "unknown";
}

/// `/v1/db/*` 答复里 `state` 的取值。
pub mod db_state {
    pub const OK: &str = "ok";
    /// 站点还没配置好：没有 `stack.toml`、后端配置还没生成、里面没有库账号或 ns/db。
    pub const NOT_CONFIGURED: &str = "not_configured";
    /// 连不上库（多半没在跑）。
    pub const DB_DOWN: &str = "db_down";
    /// 库不认账号：root 口令不对，或者只读账号建不起来。不拿 root 顶替只读账号。
    pub const AUTH_FAILED: &str = "auth_failed";
    /// 整次请求有语法错误，一条都没执行（`error_line` / `error_column` 是出错位置）。
    pub const PARSE_ERROR: &str = "parse_error";
    /// 到点没答复。库那边可能还在算。
    pub const TIMEOUT: &str = "timeout";
    /// 库的答复超过上限，没读完。
    pub const TOO_LARGE: &str = "too_large";
    /// 别的错误（`reason` 里有原文）。
    pub const ERROR: &str = "error";
}

/// 表的种类（照 Surrealist 的分组）。
pub mod db_table_kind {
    pub const NORMAL: &str = "normal";
    /// `TYPE RELATION`。
    pub const RELATION: &str = "relation";
    /// `AS SELECT …`。
    pub const VIEW: &str = "view";
}

/// `POST /v1/db/query` 与 `POST /v1/db/write` 的 `mode`。
pub mod db_mode {
    /// 只读账号执行的。
    pub const READ: &str = "read";
    /// root 执行的。
    pub const WRITE: &str = "write";
}

/// 限额。
pub mod db_limits {
    /// 一页记录缺省几行、最多几行。
    pub const PAGE_DEFAULT: u32 = 50;
    pub const PAGE_MAX: u32 = 200;
    /// `filter`（WHERE 子句）最长几字节。
    pub const FILTER_MAX_BYTES: usize = 2048;
    /// 语句文字最长几字节。
    pub const SQL_MAX_BYTES: usize = 256 * 1024;
    /// 一条语句的结果最多给几行。
    pub const STATEMENT_ROWS_MAX: usize = 1000;
    /// 一次答复里的结果最多几字节（超了后面的行不给，标 `truncated`）。
    pub const ANSWER_MAX_BYTES: usize = 8 * 1024 * 1024;
    /// 查询、写等多久。
    pub const QUERY_TIMEOUT_SECS: u64 = 60;
    /// 数总数等多久。
    pub const COUNT_TIMEOUT_SECS: u64 = 10;
}

/// `GET /v1/db/info`。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbInfo {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    /// 库的版本（`/version` 的原文，如 `surrealdb-2.1.4`）；读不到是空串。
    pub version: String,
    /// 站点后端用的命名空间与库；站点没配置好是空串。
    pub ns: String,
    pub db: String,
    /// 只读账号能用。
    pub viewer_ready: bool,
    /// 这台代理开着写模式。
    pub write_allowed: bool,
    /// 库里几张表；读不到是 0。
    pub tables: u32,
}

/// 表清单里的一张表。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbTable {
    pub name: String,
    /// [`db_table_kind`] 之一。
    pub kind: String,
    /// `INFO FOR DB` 里这张表的 `DEFINE TABLE` 原文。
    pub define: String,
}

/// `GET /v1/db/tables`：按名字排。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbTables {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub tables: Vec<DbTable>,
}

/// 一个字段或索引的定义。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbDefine {
    pub name: String,
    pub define: String,
}

/// `GET /v1/db/table?name=`：`INFO FOR TABLE` 里的字段与索引，各按名字排。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbTableInfo {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub name: String,
    pub fields: Vec<DbDefine>,
    pub indexes: Vec<DbDefine>,
}

/// `GET /v1/db/records?table=&start=&limit=&order=&dir=asc|desc&filter=`：一页记录。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbRecordsPage {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub table: String,
    pub start: u64,
    pub limit: u32,
    /// 这一页后面还有。
    pub has_more: bool,
    /// 按要求排了序。对空列排序取不到行、退回不排序时是 `false`；没要求排序也是 `false`。
    pub sorted: bool,
    /// 带类型标记的 JSON，一行一条记录。
    pub rows: Vec<Value>,
    /// 库报的用时。
    pub time: String,
}

/// `GET /v1/db/count?table=&filter=`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbCount {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub table: String,
    /// 没数出来是 `null`。
    pub count: Option<u64>,
}

/// `GET /v1/db/record?id=<记录 ID 的 SurrealQL 写法>`。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbRecord {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub id: String,
    /// 带类型标记的 JSON；没有这条记录是 `null`。
    pub record: Option<Value>,
}

/// `POST /v1/db/query` 的请求体。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbQueryRequest {
    pub sql: String,
}

/// `POST /v1/db/write` 的请求体：没带 `confirm: true` 回 409 `confirm_required`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbWriteRequest {
    pub sql: String,
    #[serde(default)]
    pub confirm: bool,
}

/// 一条语句的结果。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbStatement {
    /// `OK` 或 `ERR`。
    pub status: String,
    pub time: String,
    /// 带类型标记的 JSON；`ERR` 时是错误原文（字符串）。
    pub result: Value,
    /// 结果是数组时它原有几行（截断以前）；不是数组是 `null`。
    pub rows: Option<u64>,
    /// 这条的结果被截了（行数或答复大小到顶）。
    pub truncated: bool,
}

/// `POST /v1/db/query`、`POST /v1/db/write` 的答复。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbQueryResult {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    /// [`db_mode`] 之一。
    pub mode: String,
    pub statements: Vec<DbStatement>,
    /// 有哪条结果被截了。
    pub truncated: bool,
    /// 语法错误的位置（行、列从 1 数）；没有是 `null`。
    pub error_line: Option<u32>,
    pub error_column: Option<u32>,
    /// 代理这边从发出到收完用了多久。
    pub elapsed_ms: u64,
}

/// 数据库存储版本预检结论（`GET /v1/db/storage-version`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageVersionStatus {
    Matched,
    Missing,
    Mismatch,
    #[default]
    Unavailable,
    #[serde(other)]
    Unknown,
}

/// `GET /v1/db/storage-version`：启动 `aios-database` 前检查目标库 `storage_version:current`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbStorageVersionCheck {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub status: StorageVersionStatus,
    pub stored: Option<u32>,
    pub expected: u32,
    pub schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<String>,
    pub addr: String,
    pub ns: String,
    pub db: String,
}

/// `POST /v1/db/storage-version/stamp` 的请求体。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbStorageVersionStampRequest {
    pub force: bool,
    pub confirm: bool,
}

/// `POST /v1/db/storage-version/stamp` 的答复。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DbStorageVersionStampResult {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub written: bool,
    pub forced: bool,
    pub previous: Option<u32>,
    pub current: u32,
    pub addr: String,
    pub ns: String,
    pub db: String,
}
