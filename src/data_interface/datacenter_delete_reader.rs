//! 交付删除记录（`datacenter_delete`）的只读读者——`GET /api/v1/datacenter/deletes` 的数据面
//! （spec §4.14；plant-ui #1 的对外口，2026-09-23 用户拍板）。
//!
//! 拍板的三条：对外口放 gen-model、**只读**、不带 `instance_code`——那是 rs-server
//! `change_name_into_illegal` 的编码规则，本仓不复制（plan 2026-09-22 D3），调用方拿 `name`
//! 原文自己编；鉴权同 `/api/v1`。gen-model 对这张表仍**只写不删**（D7）：本模块一条 `DELETE`
//! 都没有，删者仍是 rs-server（中台 `remove-apply` 成功之后）。
//!
//! 每行多带 `published`（`datacenter_version:{refno}` 有没有行）与 `published_status`（那行的
//! `status`）。最新 issue #1 要求写事件前先确认版本行存在，因此新写入正常恒为 `published=true`；
//! 这两格继续兼容旧数据和异常诊断。过滤条件全是字面量（refno 先解成 [`RefU64`] 再渲成 `pe:⟨…⟩`、`reason` 只认两个
//! 枚举、时间先解成 `DateTime<Utc>` 再渲成 `d'…'`、其余是整数），没有拼进去的原文字串。
//!
//! 模型中心「待删除节点」页签（gen-model #94）另有一条按 SITE → ZONE 计数的聚合
//! [`delete_record_tree`]（`GET /api/v1/datacenter/deletes/tree`，spec §4.14.1）：单元一级仍走
//! [`list_delete_records`]（按 ZONE 或「未归属区域」筛、分页），不另开接口。
//!
//! 每行另带名称口径（ADR-098，#138）的「已被接替」：记录所在的库里，现在（`pe`，没有软删的行）有一个叫这个旧位号、
//! 类型相同、有真实名字的单元，而且它的参考号与记录上的不同。删除、改名两种原因都算；读的时候现算，不落库。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::HashSet;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Context;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use surrealdb::{Surreal, engine::any::Any};

use crate::data_interface::increment_pipeline::DATACENTER_DELETE;
use crate::fast_model::name_diff::NameRules;

/// `limit` 缺省。
pub const DEFAULT_LIMIT: usize = 500;
/// `limit` 上限：超过就夹到这里（不报错——调用方要的是「尽量多」，不是精确数）。
pub const MAX_LIMIT: usize = 5000;
/// `published` 联查一次问几条 `datacenter_version` 行。
const PUBLISHED_LOOKUP_CHUNK: usize = 200;
const DATACENTER_VERSION: &str = "datacenter_version";
/// 聚合时一次点查几个 ZONE 的 `pe` 行。
const ZONE_LOOKUP_CHUNK: usize = 200;
/// 判接替时一次问几个旧位号。
const NAME_LOOKUP_CHUNK: usize = 200;

/// 记录首次发生的事件：交付单元自身被删 / 自身改了位号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteReason {
    Deleted,
    Renamed,
}

impl DeleteReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
        }
    }

    /// 大小写不敏感；别的字串一律 `None`（调用方回 400）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deleted" => Some(Self::Deleted),
            "renamed" => Some(Self::Renamed),
            _ => None,
        }
    }
}

/// 校验过的过滤条件。空 = 整表。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteRecordFilter {
    /// 只要 `zone_refno` 在其中的行（走 `idx_datacenter_delete_zone`）。空 = 不按 ZONE 筛。
    pub zone_refnos: Vec<RefU64>,
    /// 只要 `zone_refno` 为空（owner 链上找不到 ZONE）的行：[`delete_record_tree`] 的「未归属区域」。
    /// 与 `zone_refnos` 同给时两个条件 AND 在一起、恒为空（HTTP 口直接回 400）。
    pub zone_unassigned: bool,
    pub dbnum: Option<u32>,
    pub reason: Option<DeleteReason>,
    /// 只要 `sesno >= since_sesno` 的行（发生在这一版及之后）。sesno 是各库自己的会话号，只有和
    /// `dbnum` 同用才有意义（HTTP 口缺 `dbnum` 回 400）。
    pub since_sesno: Option<u32>,
    /// 只要 `sesno_time >= from` 的行（含）。按真实时刻比，不按文本比：存的文本带什么时区都对。
    /// 带了 `from` / `to` 任一个，`sesno_time` 为空的行就不出。
    pub from: Option<DateTime<Utc>>,
    /// 只要 `sesno_time < to` 的行（不含）：与 `from` 组成半开区间，按天 / 按周连着查不重不漏。
    pub to: Option<DateTime<Utc>>,
    /// 只要已被接替（`true`）/ 没被接替（`false`）的行；`None` 不筛。现算的标记进不了 WHERE，给了它就整表读出再筛、再分页。
    pub superseded: Option<bool>,
    /// 只要指定类型（`BRAN` / `EQUI` / …，大写）；空 = 全部类型。
    pub nouns: Vec<String>,
    /// 关键字过滤（小写），命中位号 `name`、类型 `type` 或 `refno`（`a/b` 或 `a_b`）之一即保留。
    pub query: Option<String>,
    /// 跳过前几条（`START`）。
    pub start: usize,
    /// 一页几条；`0` 按 [`DEFAULT_LIMIT`]，超过 [`MAX_LIMIT`] 夹到上限。
    pub limit: usize,
}

impl DeleteRecordFilter {
    /// 是否带有需要读出后再在内存中过滤的条件（`noun` / `query`）。
    pub fn has_post_sql_filter(&self) -> bool {
        !self.nouns.is_empty() || self.query.is_some()
    }

    /// 是否需要整表按 WHERE 读出后再在内存中计算或过滤，而不是直接走 SQL 分页。
    pub fn needs_full_scan(&self) -> bool {
        self.superseded.is_some() || self.has_post_sql_filter()
    }

    fn matches_raw_row(&self, row: &RawRow) -> bool {
        if !self.nouns.is_empty() {
            let matched_noun = row
                .noun
                .as_deref()
                .map(|raw| raw.trim().to_ascii_uppercase())
                .is_some_and(|noun| self.nouns.iter().any(|want| want == &noun));
            if !matched_noun {
                return false;
            }
        }
        if let Some(q) = self.query.as_deref() {
            let refno_u64 = row.refno.refno();
            let pdms = refno_u64.to_pdms_str().to_ascii_lowercase();
            let underscore = pdms.replace('/', "_");
            let name_hit = row
                .name
                .as_deref()
                .is_some_and(|name| name.to_ascii_lowercase().contains(q));
            let noun_hit = row
                .noun
                .as_deref()
                .is_some_and(|noun| noun.to_ascii_lowercase().contains(q));
            if !name_hit && !noun_hit && !pdms.contains(q) && !underscore.contains(q) {
                return false;
            }
        }
        true
    }
    /// 实际生效的页大小。
    pub fn effective_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_LIMIT
        } else {
            self.limit.min(MAX_LIMIT)
        }
    }

    /// `" WHERE …"` 或空串。条件全是字面量：refno 渲成 `pe:⟨…⟩`、`reason` 是枚举、数字是数字。
    fn where_clause(&self) -> String {
        let mut conditions = Vec::new();
        if !self.zone_refnos.is_empty() {
            let mut seen = HashSet::new();
            let zones = self
                .zone_refnos
                .iter()
                .filter(|zone| seen.insert(**zone))
                .map(RefU64::to_pe_key)
                .collect::<Vec<_>>()
                .join(", ");
            conditions.push(format!("zone_refno IN [{zones}]"));
        }
        if self.zone_unassigned {
            conditions.push("zone_refno = NONE".to_string());
        }
        if let Some(dbnum) = self.dbnum {
            conditions.push(format!("dbnum = {dbnum}"));
        }
        if let Some(reason) = self.reason {
            conditions.push(format!("reason = '{}'", reason.as_str()));
        }
        if let Some(since) = self.since_sesno {
            conditions.push(format!("sesno >= {since}"));
        }
        if self.from.is_some() || self.to.is_some() {
            // 必须排在转换之前：AND 短路才挡得住 `<datetime> NONE`（那一行会让整条查询报错）。
            conditions.push("sesno_time != NONE".to_string());
        }
        if let Some(from) = self.from {
            conditions.push(format!(
                "<datetime> sesno_time >= {}",
                datetime_literal(from)
            ));
        }
        if let Some(to) = self.to {
            conditions.push(format!("<datetime> sesno_time < {}", datetime_literal(to)));
        }
        if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        }
    }

    /// 这一页的行：按 `dbnum, sesno, name, id` 排成全序（`id` 兜底），表不动时翻页不漂。
    /// `id` 必须在投影里：ORDER BY 引用投影外的字段会被解析器拒掉（Missing order idiom）。
    pub(crate) fn page_sql(&self) -> String {
        format!(
            "SELECT id, refno, name, type, zone_refno, dbnum, sesno, sesno_time, reason \
             FROM {DATACENTER_DELETE}{} ORDER BY dbnum, sesno, name, id LIMIT {} START {};",
            self.where_clause(),
            self.effective_limit(),
            self.start,
        )
    }

    /// 过滤后的全部行（不分页），序同 [`Self::page_sql`]。
    pub(crate) fn all_sql(&self) -> String {
        format!(
            "SELECT id, refno, name, type, zone_refno, dbnum, sesno, sesno_time, reason \
             FROM {DATACENTER_DELETE}{} ORDER BY dbnum, sesno, name, id;",
            self.where_clause(),
        )
    }

    /// 过滤后的总数（不分页）。有过滤条件时对子查询计数：SurrealDB 2.1.4 的 `count() … GROUP ALL` 命中
    /// `zone_refno` 的索引时只算索引键上的条件，ZONE 加 reason 会把别的 reason 也数进来（见 `common.surql`
    /// 里 `pe_dbnum_noun` 那段注释）。
    pub(crate) fn count_sql(&self) -> String {
        let where_clause = self.where_clause();
        if where_clause.is_empty() {
            format!("SELECT count() AS n FROM {DATACENTER_DELETE} GROUP ALL;")
        } else {
            format!("SELECT count() AS n FROM (SELECT id FROM {DATACENTER_DELETE}{where_clause}) GROUP ALL;")
        }
    }

    /// 过滤后按 ZONE 计数（不分页）；`zone_refno` 为空的行自成一组，那一组的行里没有 `zone_refno`。
    pub(crate) fn zone_count_sql(&self) -> String {
        format!(
            "SELECT zone_refno, count() AS n FROM {DATACENTER_DELETE}{} GROUP BY zone_refno;",
            self.where_clause()
        )
    }
}

fn datetime_literal(time: DateTime<Utc>) -> String {
    format!("d'{}'", time.to_rfc3339_opts(SecondsFormat::AutoSi, true))
}

/// 一行交付删除记录的对外形状（spec §3：refno 一律 `a/b`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRecordRow {
    /// 交付单元参考号 `a/b`。
    pub refno: String,
    /// 要在中台删掉的那个位号（E3D `NAME` 原文，含首位 `/`）。
    pub name: String,
    /// 交付单元 noun（`BRAN` / `SUPPO` / `EQUI` / `HANG` …）。
    #[serde(rename = "type")]
    pub noun: String,
    /// 沿 owner 链最近的 ZONE `a/b`；链断为 `null`。
    pub zone_refno: Option<String>,
    pub dbnum: u32,
    /// 发生在哪一版：这次改名 / 删除所在的会话，不是窗口末端。
    pub sesno: u32,
    /// 那一版在 E3D 里被写入的时刻（RFC3339；增量落的是 UTC 文本 `…+00:00`）；读不到为 `null`。
    pub sesno_time: Option<String>,
    /// `deleted` | `renamed`。
    pub reason: String,
    /// `datacenter_version:{refno}` 有行 = 这个单元提资过；新写事件正常恒为 `true`。
    pub published: bool,
    /// 那行的 `status`；旧数据或异常情况下 `published = false` 时为 `null`。
    pub published_status: Option<String>,
    /// 名称口径的「已被接替」：同库里现在有一个叫这个旧位号、类型相同、有真实名字、参考号不同的单元。
    pub superseded: bool,
    /// 接替它的新单元 `a/b`；没被接替为 `null`。
    pub superseded_by: Option<String>,
}

/// `GET /api/v1/datacenter/deletes` 的响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRecordsPage {
    pub items: Vec<DeleteRecordRow>,
    /// 过滤后的总行数（不分页）。
    pub total: usize,
    pub start: usize,
    /// 实际生效的页大小（缺省 / 夹过上限之后的值）。
    pub limit: usize,
    /// `start + items.len() < total`。
    pub has_more: bool,
}

#[derive(Debug, Deserialize)]
struct RawRow {
    refno: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    noun: Option<String>,
    #[serde(default)]
    zone_refno: Option<RefnoEnum>,
    #[serde(default)]
    dbnum: Option<u32>,
    #[serde(default)]
    sesno: Option<u32>,
    #[serde(default)]
    sesno_time: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

impl RawRow {
    fn identity(&self) -> RecordIdentity {
        RecordIdentity {
            refno: self.refno.refno(),
            name: self.name.clone().unwrap_or_default(),
            noun: self.noun.clone().unwrap_or_default(),
            dbnum: self.dbnum.unwrap_or_default(),
        }
    }
}

/// 判接替要的四样：记录上的参考号、旧位号、类型、库号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordIdentity {
    pub refno: RefU64,
    pub name: String,
    pub noun: String,
    pub dbnum: u32,
}

#[derive(Debug, Deserialize)]
struct PeIdRow {
    id: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
}

/// 记录 → 接替它的新单元（名称口径，#138）：同库、`pe` 里没有软删、名称就是记录上的旧位号、类型相同、参考号不同。
/// 旧位号不是真实名字（空、自动命名）的记录不会被接替。按（库号, 类型）分组点查 `pe`（走 `pe_dbnum_noun`），
/// 名称用绑定参数。同一个旧位号对到多个候选时取参考号最小的那个。
pub async fn superseded_by_of(
    db: &Surreal<Any>,
    records: impl Iterator<Item = RecordIdentity>,
    rules: &NameRules,
) -> anyhow::Result<HashMap<RefU64, RefU64>> {
    let mut groups: std::collections::BTreeMap<(u32, String), Vec<RecordIdentity>> =
        std::collections::BTreeMap::new();
    for record in records {
        if record.noun.is_empty()
            || rules.real_name(Some(&record.name)).as_deref() != Some(record.name.as_str())
        {
            continue;
        }
        groups
            .entry((record.dbnum, record.noun.clone()))
            .or_default()
            .push(record);
    }
    let mut out = HashMap::new();
    for ((dbnum, noun), records) in groups {
        let names: Vec<String> = records
            .iter()
            .map(|record| record.name.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut by_name: HashMap<String, Vec<RefU64>> = HashMap::new();
        for chunk in names.chunks(NAME_LOOKUP_CHUNK) {
            let rows: Vec<PeIdRow> = db
                .query(
                    "SELECT id, name FROM pe WHERE dbnum = $dbnum AND noun = $noun \
                     AND name IN $names AND deleted != true;",
                )
                .bind(("dbnum", i64::from(dbnum)))
                .bind(("noun", noun.clone()))
                .bind(("names", chunk.to_vec()))
                .await
                .context("查接替的新单元传输失败")?
                .check()
                .context("查接替的新单元语句失败")?
                .take(0)
                .context("解接替的新单元")?;
            for row in rows {
                if let Some(name) = row.name {
                    by_name.entry(name).or_default().push(row.id.refno());
                }
            }
        }
        for record in records {
            let successor = by_name.get(&record.name).and_then(|candidates| {
                candidates
                    .iter()
                    .filter(|candidate| **candidate != record.refno)
                    .min_by_key(|candidate| candidate.0)
                    .copied()
            });
            if let Some(successor) = successor {
                out.insert(record.refno, successor);
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct CountRow {
    n: usize,
}

#[derive(Debug, Deserialize)]
struct PublishedRow {
    id: RefnoEnum,
    #[serde(default)]
    status: Option<String>,
}

/// 读一页交付删除记录，「已被接替」按缺省命名规则判（[`list_delete_records_with`]）。
pub async fn list_delete_records(
    db: &Surreal<Any>,
    filter: &DeleteRecordFilter,
) -> anyhow::Result<DeleteRecordsPage> {
    list_delete_records_with(db, filter, &NameRules::default()).await
}

/// 读一页交付删除记录。只读：页、总数、`published` 联查、`pe` 上的接替点查，不写不删。
/// 带了 [`DeleteRecordFilter::superseded`] 时整表（按 WHERE）读出、现算标记、筛过再分页，`total` 是筛过之后的数。
pub async fn list_delete_records_with(
    db: &Surreal<Any>,
    filter: &DeleteRecordFilter,
    rules: &NameRules,
) -> anyhow::Result<DeleteRecordsPage> {
    let limit = filter.effective_limit();
    let (mut rows, mut total) = if filter.needs_full_scan() {
        let mut rows: Vec<RawRow> = db
            .query(filter.all_sql())
            .await
            .context("读 datacenter_delete 传输失败")?
            .check()
            .context("读 datacenter_delete 语句失败")?
            .take(0)
            .context("解 datacenter_delete 行")?;
        if filter.has_post_sql_filter() {
            rows.retain(|row| filter.matches_raw_row(row));
        }
        let total = rows.len();
        (rows, total)
    } else {
        let mut response = db
            .query(filter.page_sql())
            .query(filter.count_sql())
            .await
            .context("读 datacenter_delete 传输失败")?
            .check()
            .context("读 datacenter_delete 语句失败")?;
        let rows: Vec<RawRow> = response.take(0).context("解 datacenter_delete 行")?;
        let counts: Vec<CountRow> = response.take(1).context("解 datacenter_delete 总数")?;
        (rows, counts.first().map(|row| row.n).unwrap_or(0))
    };

    let successors = superseded_by_of(db, rows.iter().map(RawRow::identity), rules).await?;
    let mut rows: Vec<(RefU64, RawRow, Option<RefU64>)> = rows
        .into_iter()
        .map(|row| {
            let refno = row.refno.refno();
            (refno, row, successors.get(&refno).copied())
        })
        .collect();
    if let Some(want) = filter.superseded {
        rows.retain(|(_, _, successor)| successor.is_some() == want);
        total = rows.len();
    }
    if filter.needs_full_scan() {
        rows = rows.into_iter().skip(filter.start).take(limit).collect();
    }

    let published = published_status_of(db, rows.iter().map(|(refno, _, _)| *refno)).await?;
    let items = rows
        .into_iter()
        .map(|(refno, row, successor)| {
            let status = published.get(&refno).cloned();
            DeleteRecordRow {
                refno: refno.to_pdms_str(),
                name: row.name.unwrap_or_default(),
                noun: row.noun.unwrap_or_default(),
                zone_refno: row.zone_refno.map(|zone| zone.refno().to_pdms_str()),
                dbnum: row.dbnum.unwrap_or_default(),
                sesno: row.sesno.unwrap_or_default(),
                sesno_time: row.sesno_time,
                reason: row.reason.unwrap_or_default(),
                published: status.is_some(),
                published_status: status.flatten(),
                superseded: successor.is_some(),
                superseded_by: successor.map(|refno| refno.to_pdms_str()),
            }
        })
        .collect::<Vec<_>>();
    let has_more = filter.start + items.len() < total;
    Ok(DeleteRecordsPage {
        items,
        total,
        start: filter.start,
        limit,
        has_more,
    })
}

/// `datacenter_version:{refno}` 的 `status`：有行 → `Some(status)`（`status` 字段缺 → `Some(None)`），
/// 没行 → 键不在。显式 record id 点查、`record::exists` 过滤，表还不存在的新库也稳定回空。
async fn published_status_of(
    db: &Surreal<Any>,
    refnos: impl Iterator<Item = RefU64>,
) -> anyhow::Result<HashMap<RefU64, Option<String>>> {
    let mut distinct = HashSet::new();
    let refnos = refnos
        .filter(|refno| distinct.insert(*refno))
        .collect::<Vec<_>>();
    let mut out = HashMap::new();
    for chunk in refnos.chunks(PUBLISHED_LOOKUP_CHUNK) {
        let keys = chunk
            .iter()
            .map(|refno| refno.to_table_key(DATACENTER_VERSION))
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<PublishedRow> = db
            .query(format!(
                "SELECT id, status FROM [{keys}] WHERE record::exists(id);"
            ))
            .await
            .context("读 datacenter_version 传输失败")?
            .check()
            .context("读 datacenter_version 语句失败")?
            .take(0)
            .context("解 datacenter_version 行")?;
        for row in rows {
            out.insert(row.id.refno(), row.status);
        }
    }
    Ok(out)
}

/// `GET /api/v1/datacenter/deletes/tree` 的响应：按 SITE → ZONE 计数（spec §4.14.1）。
/// 不变式：`total = Σ sites[].count + unassigned`，一行都不漏。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRecordTree {
    /// 过滤后的总行数。
    pub total: usize,
    /// `zone_refno` 为空（owner 链上找不到 ZONE）的行数：「未归属区域」。
    pub unassigned: usize,
    /// 其中已被接替的行数（名称口径，#138）。
    pub superseded: usize,
    /// 「未归属区域」里已被接替的行数。
    pub unassigned_superseded: usize,
    /// 按 `site_name` 排、没名字的在后、同名按 refno；认不出 SITE 的那一组（`site_refno = null`）垫底。
    pub sites: Vec<DeleteTreeSite>,
    /// 本库当前待删除表内可选类型（大写升序；在 `noun` / `q` 过滤前采集，便于 UI 类型下拉保持完整）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nouns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteTreeSite {
    /// ZONE 的 owner（`noun = SITE`）`a/b`；`null` = 这一组 ZONE 认不出所属 SITE（`pe` 里没有 ZONE 那一行，
    /// 或它的 owner 不是 SITE）。
    pub site_refno: Option<String>,
    /// SITE 的 `NAME`（含首位 `/`）；无名或认不出为 `null`。
    pub site_name: Option<String>,
    /// SITE 在 `pe` 里已软删（墓碑行，名字是删前的）。
    pub site_deleted: bool,
    /// 名下 ZONE 计数之和。
    pub count: usize,
    /// 名下已被接替的行数之和。
    pub superseded_count: usize,
    /// 排序同 SITE。
    pub zones: Vec<DeleteTreeZone>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteTreeZone {
    /// 交付删除记录上的 `zone_refno` `a/b`；按它调 `GET /api/v1/datacenter/deletes?zone_refno=` 取单元。
    pub zone_refno: String,
    /// ZONE 的 `NAME`（含首位 `/`）；`pe` 里没有这一行或无名为 `null`。
    pub zone_name: Option<String>,
    /// ZONE 在 `pe` 里已软删：整块删掉的 ZONE 墓碑行仍留着删前的 `NAME` 与 owner。
    pub zone_deleted: bool,
    pub count: usize,
    /// 其中已被接替的行数。
    pub superseded_count: usize,
}

#[derive(Debug, Deserialize)]
struct ZoneCountRow {
    #[serde(default)]
    zone_refno: Option<RefnoEnum>,
    n: usize,
}

/// ZONE 的 `pe` 行，连同沿 `owner` 记录链接带出的上一级。
#[derive(Debug, Deserialize)]
struct ZoneRow {
    id: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    deleted: Option<bool>,
    #[serde(default)]
    owner: Option<RefnoEnum>,
    #[serde(default)]
    owner_noun: Option<String>,
    #[serde(default)]
    owner_name: Option<String>,
    #[serde(default)]
    owner_deleted: Option<bool>,
}

/// 按 SITE → ZONE 聚合的待删计数，「已被接替」按缺省命名规则判（[`delete_record_tree_with`]）。
pub async fn delete_record_tree(
    db: &Surreal<Any>,
    filter: &DeleteRecordFilter,
) -> anyhow::Result<DeleteRecordTree> {
    delete_record_tree_with(db, filter, &NameRules::default()).await
}

/// 按 SITE → ZONE 聚合的待删计数。只读：一条 `GROUP BY zone_refno` 计数，再分块点查这些 ZONE 的
/// `pe` 行带出名字与 owner（SITE）。ZONE / SITE 名字只能从 `pe` 读：整块删掉的 ZONE 在当前文件里
/// 已经没有了，`pe` 的墓碑行还留着删前的 `NAME` 与 owner。只用 `filter` 的 WHERE 部分，`start` /
/// `limit` / `superseded` 不参与（聚合不分页）；各级另数已被接替的行（整表按 WHERE 读出、现算）。
pub async fn delete_record_tree_with(
    db: &Surreal<Any>,
    filter: &DeleteRecordFilter,
    rules: &NameRules,
) -> anyhow::Result<DeleteRecordTree> {
    let mut rows: Vec<RawRow> = db
        .query(filter.all_sql())
        .await
        .context("读 datacenter_delete 传输失败")?
        .check()
        .context("读 datacenter_delete 语句失败")?
        .take(0)
        .context("解 datacenter_delete 行")?;
    let available_nouns: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            row.noun
                .as_deref()
                .map(|raw| raw.trim().to_ascii_uppercase())
                .filter(|noun| !noun.is_empty())
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if filter.has_post_sql_filter() {
        rows.retain(|row| filter.matches_raw_row(row));
    }

    let mut unassigned = 0;
    let mut zone_map: std::collections::BTreeMap<RefU64, usize> = std::collections::BTreeMap::new();
    for row in &rows {
        match row.zone_refno.as_ref() {
            Some(zone) => *zone_map.entry(zone.refno()).or_default() += 1,
            None => unassigned += 1,
        }
    }
    let zone_counts: Vec<(RefU64, usize)> = zone_map.into_iter().collect();
    let zones = zone_rows_of(db, zone_counts.iter().map(|(zone, _)| *zone)).await?;
    let successors = superseded_by_of(db, rows.iter().map(RawRow::identity), rules).await?;
    let mut superseded: HashMap<Option<RefU64>, usize> = HashMap::new();
    for row in &rows {
        if successors.contains_key(&row.refno.refno()) {
            *superseded
                .entry(row.zone_refno.as_ref().map(RefnoEnum::refno))
                .or_default() += 1;
        }
    }
    let mut tree = assemble_tree(zone_counts, unassigned, &zones, &superseded);
    tree.nouns = available_nouns;
    Ok(tree)
}

/// ZONE 的 `pe` 行（显式 record id 点查，软删行照样在场）；`pe` 里没有的 ZONE 不在结果里。
async fn zone_rows_of(
    db: &Surreal<Any>,
    zones: impl Iterator<Item = RefU64>,
) -> anyhow::Result<HashMap<RefU64, ZoneRow>> {
    let mut distinct = HashSet::new();
    let zones = zones
        .filter(|zone| distinct.insert(*zone))
        .collect::<Vec<_>>();
    let mut out = HashMap::new();
    for chunk in zones.chunks(ZONE_LOOKUP_CHUNK) {
        let keys = chunk
            .iter()
            .map(RefU64::to_pe_key)
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<ZoneRow> = db
            .query(format!(
                "SELECT id, name, deleted, owner, owner.noun AS owner_noun, owner.name AS owner_name, \
                 owner.deleted AS owner_deleted FROM [{keys}] WHERE record::exists(id);"
            ))
            .await
            .context("读 ZONE 的 pe 行传输失败")?
            .check()
            .context("读 ZONE 的 pe 行语句失败")?
            .take(0)
            .context("解 ZONE 的 pe 行")?;
        for row in rows {
            out.insert(row.id.refno(), row);
        }
    }
    Ok(out)
}

/// 计数 + ZONE 行 → 树。ZONE 的 owner 只有 `noun = SITE` 才认作 SITE，其余（含 `pe` 里没有 ZONE
/// 那一行）都归 `site_refno = null` 那一组。
fn assemble_tree(
    zone_counts: Vec<(RefU64, usize)>,
    unassigned: usize,
    zone_rows: &HashMap<RefU64, ZoneRow>,
    superseded: &HashMap<Option<RefU64>, usize>,
) -> DeleteRecordTree {
    struct SiteAcc {
        name: Option<String>,
        deleted: bool,
        count: usize,
        superseded_count: usize,
        zones: Vec<(RefU64, DeleteTreeZone)>,
    }
    let non_empty = |name: &Option<String>| name.clone().filter(|name| !name.is_empty());
    let mut total = unassigned;
    let mut sites: HashMap<Option<RefU64>, SiteAcc> = HashMap::new();
    for (zone, count) in zone_counts {
        total += count;
        let superseded_count = superseded.get(&Some(zone)).copied().unwrap_or(0);
        let row = zone_rows.get(&zone);
        let site = row
            .filter(|row| row.owner_noun.as_deref() == Some("SITE"))
            .and_then(|row| row.owner.as_ref().map(RefnoEnum::refno));
        let acc = sites.entry(site).or_insert_with(|| SiteAcc {
            name: site.and(row).and_then(|row| non_empty(&row.owner_name)),
            deleted: site.and(row).and_then(|row| row.owner_deleted) == Some(true),
            count: 0,
            superseded_count: 0,
            zones: Vec::new(),
        });
        acc.count += count;
        acc.superseded_count += superseded_count;
        acc.zones.push((
            zone,
            DeleteTreeZone {
                zone_refno: zone.to_pdms_str(),
                zone_name: row.and_then(|row| non_empty(&row.name)),
                zone_deleted: row.and_then(|row| row.deleted) == Some(true),
                count,
                superseded_count,
            },
        ));
    }
    let mut sites = sites.into_iter().collect::<Vec<_>>();
    sites.sort_by(|(a_refno, a), (b_refno, b)| {
        a_refno
            .is_none()
            .cmp(&b_refno.is_none())
            .then_with(|| by_name_then_refno(&a.name, *a_refno, &b.name, *b_refno))
    });
    let sites = sites
        .into_iter()
        .map(|(site, mut acc)| {
            acc.zones.sort_by(|(a_refno, a), (b_refno, b)| {
                by_name_then_refno(&a.zone_name, Some(*a_refno), &b.zone_name, Some(*b_refno))
            });
            DeleteTreeSite {
                site_refno: site.map(|site| site.to_pdms_str()),
                site_name: acc.name,
                site_deleted: acc.deleted,
                count: acc.count,
                superseded_count: acc.superseded_count,
                zones: acc.zones.into_iter().map(|(_, zone)| zone).collect(),
            }
        })
        .collect();
    DeleteRecordTree {
        total,
        unassigned,
        superseded: superseded.values().sum(),
        unassigned_superseded: superseded.get(&None).copied().unwrap_or(0),
        sites,
        nouns: Vec::new(),
    }
}

/// 有名字的在前、按名字排，同名（或都没名字）按 refno 数值排。
fn by_name_then_refno(
    a_name: &Option<String>,
    a_refno: Option<RefU64>,
    b_name: &Option<String>,
    b_refno: Option<RefU64>,
) -> Ordering {
    match (a_name, b_name) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
    .then_with(|| {
        a_refno
            .map(|refno| refno.0)
            .cmp(&b_refno.map(|refno| refno.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::increment_pipeline::{
        DatacenterDeleteRecord, render_datacenter_delete_insert_ignore,
    };
    use surrealdb::engine::any::connect;

    fn refu(n: u64) -> RefU64 {
        RefU64((7997u64 << 32) | n)
    }

    fn utc(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("rfc3339")
            .with_timezone(&Utc)
    }

    /// 过滤条件全是字面量、顺序固定；空过滤没有 WHERE；有过滤时对子查询计数；`limit` 缺省 / 夹上限；
    /// `START` 跟着 `start`。
    #[test]
    fn the_sql_shape_is_literal_and_stable() {
        let all = DeleteRecordFilter::default();
        assert_eq!(
            all.page_sql(),
            "SELECT id, refno, name, type, zone_refno, dbnum, sesno, sesno_time, reason \
             FROM datacenter_delete ORDER BY dbnum, sesno, name, id LIMIT 500 START 0;"
        );
        assert_eq!(
            all.count_sql(),
            "SELECT count() AS n FROM datacenter_delete GROUP ALL;"
        );

        let narrow = DeleteRecordFilter {
            zone_refnos: vec![refu(5), refu(6), refu(5)],
            dbnum: Some(7997),
            reason: Some(DeleteReason::Renamed),
            since_sesno: Some(12),
            start: 40,
            limit: 20,
            ..Default::default()
        };
        assert_eq!(
            narrow.page_sql(),
            "SELECT id, refno, name, type, zone_refno, dbnum, sesno, sesno_time, reason \
             FROM datacenter_delete WHERE zone_refno IN [pe:7997_5, pe:7997_6] AND dbnum = 7997 \
             AND reason = 'renamed' AND sesno >= 12 ORDER BY dbnum, sesno, name, id LIMIT 20 START 40;",
            "重复的 ZONE 去重、顺序保留"
        );
        assert_eq!(
            narrow.count_sql(),
            "SELECT count() AS n FROM (SELECT id FROM datacenter_delete WHERE zone_refno IN [pe:7997_5, pe:7997_6] \
             AND dbnum = 7997 AND reason = 'renamed' AND sesno >= 12) GROUP ALL;"
        );

        let timed = DeleteRecordFilter {
            from: Some(utc("2026-09-21T00:00:00+08:00")),
            to: Some(utc("2026-09-22T00:00:00+08:00")),
            ..Default::default()
        };
        assert_eq!(
            timed.count_sql(),
            "SELECT count() AS n FROM (SELECT id FROM datacenter_delete WHERE sesno_time != NONE \
             AND <datetime> sesno_time >= d'2026-09-20T16:00:00Z' \
             AND <datetime> sesno_time < d'2026-09-21T16:00:00Z') GROUP ALL;",
            "时间界换成 UTC 字面量；空值守卫排在转换之前"
        );

        let capped = DeleteRecordFilter {
            limit: MAX_LIMIT + 1,
            ..Default::default()
        };
        assert_eq!(capped.effective_limit(), MAX_LIMIT);
        assert_eq!(
            DeleteReason::parse(" Deleted "),
            Some(DeleteReason::Deleted)
        );
        assert_eq!(DeleteReason::parse("dropped"), None);
    }

    /// 「未归属区域」是 `zone_refno = NONE`；按 ZONE 计数与分页口共用同一个 WHERE。
    #[test]
    fn unassigned_and_zone_count_sql_share_the_where() {
        let unassigned = DeleteRecordFilter {
            zone_unassigned: true,
            dbnum: Some(7997),
            ..Default::default()
        };
        assert_eq!(
            unassigned.count_sql(),
            "SELECT count() AS n FROM (SELECT id FROM datacenter_delete WHERE zone_refno = NONE AND dbnum = 7997) \
             GROUP ALL;"
        );
        let renamed = DeleteRecordFilter {
            dbnum: Some(7997),
            reason: Some(DeleteReason::Renamed),
            ..Default::default()
        };
        assert_eq!(
            renamed.zone_count_sql(),
            "SELECT zone_refno, count() AS n FROM datacenter_delete WHERE dbnum = 7997 \
             AND reason = 'renamed' GROUP BY zone_refno;"
        );
        assert_eq!(
            DeleteRecordFilter::default().zone_count_sql(),
            "SELECT zone_refno, count() AS n FROM datacenter_delete GROUP BY zone_refno;"
        );
    }

    async fn seeded() -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("dc_delete")
            .use_db("reader")
            .await
            .expect("use db");
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .expect("schema transport")
            .check()
            .expect("schema");
        let rows = [
            (3u64, "/A-OLD", "BRAN", Some(refu(5)), 12u32, "renamed"),
            (3, "/A-MID", "BRAN", Some(refu(5)), 14, "renamed"),
            (21, "/E'Q\\1", "EQUI", None, 30, "deleted"),
            (40, "/S-1", "SUPPO", Some(refu(6)), 31, "deleted"),
        ];
        for (n, name, noun, zone, sesno, reason) in rows {
            db.query(render_datacenter_delete_insert_ignore(
                &DatacenterDeleteRecord {
                    refno: refu(n),
                    name,
                    noun,
                    zone,
                    dbnum: 7997,
                    sesno,
                    sesno_time: (sesno == 12).then_some("2026-09-22T10:00:00+08:00"),
                    reason,
                },
            ))
            .await
            .expect("insert ignore transport")
            .check()
            .expect("insert ignore");
        }
        db
    }

    /// 整表 / 按 ZONE / 按 reason / 按 sesno 起点 / 分页都按同一份稳定序回；`published` 在
    /// `datacenter_version` 表还不存在时稳定为 `false`，有行之后只对那个 refno 翻真、带 `status`。
    /// 全程一条写语句都没有落在 `datacenter_delete` 上（只读读者）。
    #[tokio::test(flavor = "multi_thread")]
    async fn lists_pages_filters_and_the_published_flag() {
        let db = seeded().await;

        let all = list_delete_records(&db, &DeleteRecordFilter::default())
            .await
            .expect("list all");
        assert_eq!(all.total, 3, "同一 refno 的后续事件由 INSERT IGNORE 忽略");
        assert_eq!(all.limit, DEFAULT_LIMIT);
        assert!(!all.has_more);
        assert_eq!(
            all.items
                .iter()
                .map(|row| (row.sesno, row.name.as_str()))
                .collect::<Vec<_>>(),
            vec![(12, "/A-OLD"), (30, "/E'Q\\1"), (31, "/S-1")],
            "按 dbnum, sesno, name 稳定排序"
        );
        let first = &all.items[0];
        assert_eq!(first.refno, "7997/3");
        assert_eq!(first.noun, "BRAN");
        assert_eq!(first.zone_refno.as_deref(), Some("7997/5"));
        assert_eq!(first.dbnum, 7997);
        assert_eq!(
            first.sesno_time.as_deref(),
            Some("2026-09-22T10:00:00+08:00")
        );
        assert_eq!(first.reason, "renamed");
        assert!(
            all.items.iter().all(|row| !row.published),
            "datacenter_version 表还不存在：没人提资过，一行都不算 published"
        );
        let orphan = &all.items[1];
        assert_eq!(orphan.zone_refno, None, "链断的 zone_refno 是 NONE → null");
        assert_eq!(orphan.name, "/E'Q\\1", "转义过的位号原样回来");

        let by_zone = list_delete_records(
            &db,
            &DeleteRecordFilter {
                zone_refnos: vec![refu(5)],
                ..Default::default()
            },
        )
        .await
        .expect("by zone");
        assert_eq!(by_zone.total, 1);
        assert!(by_zone.items.iter().all(|row| row.refno == "7997/3"));

        let deleted_since_31 = list_delete_records(
            &db,
            &DeleteRecordFilter {
                reason: Some(DeleteReason::Deleted),
                since_sesno: Some(31),
                ..Default::default()
            },
        )
        .await
        .expect("deleted since 31");
        assert_eq!(
            deleted_since_31
                .items
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["/S-1"]
        );
        assert_eq!(deleted_since_31.total, 1);

        let page = list_delete_records(
            &db,
            &DeleteRecordFilter {
                start: 1,
                limit: 2,
                ..Default::default()
            },
        )
        .await
        .expect("page");
        assert_eq!(
            page.items
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["/E'Q\\1", "/S-1"]
        );
        assert_eq!((page.total, page.start, page.limit), (3, 1, 2));
        assert!(!page.has_more, "1 + 2 == 3");

        // 只有 EQUI 21 提资过：published 只对它翻真、带 status。
        db.query("UPSERT datacenter_version:7997_21 CONTENT { instance_code: 'E_Q_1', status: 'Insert' };")
            .await
            .expect("publish transport")
            .check()
            .expect("publish");
        let after = list_delete_records(&db, &DeleteRecordFilter::default())
            .await
            .expect("list after publish");
        let flags = after
            .items
            .iter()
            .map(|row| {
                (
                    row.refno.as_str(),
                    row.published,
                    row.published_status.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            flags,
            vec![
                ("7997/3", false, None),
                ("7997/21", true, Some("Insert")),
                ("7997/40", false, None),
            ]
        );

        let still: Vec<CountRow> = db
            .query("SELECT count() AS n FROM datacenter_delete GROUP ALL;")
            .await
            .expect("count transport")
            .check()
            .expect("count")
            .take(0)
            .expect("count rows");
        assert_eq!(still[0].n, 3, "读者不删行，同一 refno 只保留首次事件");
    }

    /// 按 ZONE 过滤（`zone_refno` 建了索引）再翻页：每行正好出现一次、顺序和一次取全一样——这个单字段
    /// 索引上排序分页实测是对的（`pe_dbnum_noun` 那个坑出在复合索引上），这里钉住。总数要算上 ZONE 以外的
    /// 条件：`count() … GROUP ALL` 命中这个索引时会丢掉索引键以外的条件（见 `common.surql` 里那段注释）。
    #[tokio::test(flavor = "multi_thread")]
    async fn zone_filtered_pages_and_totals_follow_every_condition() {
        let db = seeded().await;
        // 记录号越大 sesno 越小：按索引（记录号）顺序截前几行就会拿错
        for i in 1..=12u64 {
            db.query(render_datacenter_delete_insert_ignore(&DatacenterDeleteRecord {
                refno: refu(100 + i),
                name: "/Z",
                noun: "BRAN",
                zone: Some(refu(5)),
                dbnum: 7997,
                sesno: 100 - i as u32,
                sesno_time: None,
                reason: "deleted",
            }))
            .await
            .expect("insert ignore transport")
            .check()
            .expect("insert ignore");
        }
        let zone = |start: usize, limit: usize| DeleteRecordFilter {
            zone_refnos: vec![refu(5)],
            start,
            limit,
            ..Default::default()
        };
        let whole = list_delete_records(&db, &zone(0, 100)).await.expect("list zone");
        assert_eq!(whole.total, 13, "ZONE 5 下这 12 行加 /A-OLD");
        let expected: Vec<String> = whole.items.iter().map(|row| row.refno.clone()).collect();
        assert_eq!(expected.len(), 13);
        let mut walked = Vec::new();
        for start in (0..13).step_by(5) {
            let page = list_delete_records(&db, &zone(start, 5)).await.expect("list page");
            walked.extend(page.items.into_iter().map(|row| row.refno));
        }
        assert_eq!(walked, expected, "每页 5 行翻完要和一次取全一样");

        let deleted = DeleteRecordFilter {
            zone_refnos: vec![refu(5)],
            reason: Some(DeleteReason::Deleted),
            ..Default::default()
        };
        let page = list_delete_records(&db, &deleted).await.expect("list deleted");
        assert_eq!((page.total, page.items.len()), (12, 12), "/A-OLD 是 renamed，总数也不算它");
    }

    /// 时间界按真实时刻比、不按文本比；`[from, to)` 半开；带了时间界时 `sesno_time` 为空的行不出，
    /// 也不会让整条查询报错。
    #[tokio::test(flavor = "multi_thread")]
    async fn time_bounds_compare_instants_not_text() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("dc_delete").use_db("time").await.expect("use db");
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .expect("schema transport")
            .check()
            .expect("schema");
        // /T-A 是北京时间 09-22 10:00（= 02:00Z）；/T-B 的文本排在 /T-A 前面，真实时刻（09:00Z）却在它后面；
        // /T-C 正好是北京时间 09-23 零点；/T-D 没有时刻。
        let rows = [
            (1u64, "/T-A", 10u32, Some("2026-09-22T10:00:00+08:00")),
            (2, "/T-B", 11, Some("2026-09-22T09:00:00+00:00")),
            (3, "/T-C", 12, Some("2026-09-23T00:00:00+08:00")),
            (4, "/T-D", 13, None),
        ];
        for (n, name, sesno, sesno_time) in rows {
            db.query(render_datacenter_delete_insert_ignore(
                &DatacenterDeleteRecord {
                    refno: refu(n),
                    name,
                    noun: "BRAN",
                    zone: None,
                    dbnum: 7997,
                    sesno,
                    sesno_time,
                    reason: "deleted",
                },
            ))
            .await
            .expect("insert ignore transport")
            .check()
            .expect("insert ignore");
        }
        let names = |page: &DeleteRecordsPage| {
            page.items
                .iter()
                .map(|row| row.name.clone())
                .collect::<Vec<_>>()
        };

        let after_five_utc = list_delete_records(
            &db,
            &DeleteRecordFilter {
                from: Some(utc("2026-09-22T05:00:00Z")),
                ..Default::default()
            },
        )
        .await
        .expect("from only");
        assert_eq!(
            names(&after_five_utc),
            vec!["/T-B", "/T-C"],
            "/T-A 的文本比 05:00Z 大，真实时刻（02:00Z）却更早，不能出"
        );

        let beijing_22nd = list_delete_records(
            &db,
            &DeleteRecordFilter {
                from: Some(utc("2026-09-22T00:00:00+08:00")),
                to: Some(utc("2026-09-23T00:00:00+08:00")),
                ..Default::default()
            },
        )
        .await
        .expect("from + to");
        assert_eq!(
            names(&beijing_22nd),
            vec!["/T-A", "/T-B"],
            "to 不含：/T-C 正好落在 to 上"
        );
        assert_eq!(beijing_22nd.total, 2, "总数与页用同一个 WHERE");

        let from_c = list_delete_records(
            &db,
            &DeleteRecordFilter {
                from: Some(utc("2026-09-23T00:00:00+08:00")),
                ..Default::default()
            },
        )
        .await
        .expect("from inclusive");
        assert_eq!(
            names(&from_c),
            vec!["/T-C"],
            "from 含：/T-C 正好落在 from 上"
        );

        let unbounded = list_delete_records(&db, &DeleteRecordFilter::default())
            .await
            .expect("no bounds");
        assert_eq!(unbounded.total, 4, "不带时间界时，没有时刻的行照常出");
    }

    /// 按 SITE → ZONE 计数（spec §4.14.1，#94）：SITE 从 ZONE 的 owner 链接带出；整块删掉的 ZONE / SITE
    /// 墓碑行仍给出删前的名字与归属；`zone_refno` 为空的行进「未归属区域」，按 `zone_unassigned` 分页取得回；
    /// `pe` 里没有那一行的 ZONE 归 `site_refno = null` 那一组垫底。`total` 恒为各 SITE 之和加未归属。
    #[tokio::test(flavor = "multi_thread")]
    async fn tree_counts_by_site_and_zone() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("dc_delete").use_db("tree").await.expect("use db");
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .expect("schema transport")
            .check()
            .expect("schema");
        // SITE 2 下 ZONE 5（在）与 ZONE 6（墓碑）；SITE 10 与它的 ZONE 11 都是墓碑；ZONE 99 在 pe 里没有行。
        let pe = format!(
            "CREATE {s2} SET noun = 'SITE', name = '/1PTU-PIPE';\n\
             CREATE {z5} SET noun = 'ZONE', name = '/1PTU-PIPE-Z1', owner = {s2};\n\
             CREATE {z6} SET noun = 'ZONE', name = '/1PTU-PIPE-Z2', owner = {s2}, deleted = true;\n\
             CREATE {s10} SET noun = 'SITE', name = '/0AUX', deleted = true;\n\
             CREATE {z11} SET noun = 'ZONE', name = '/0AUX-Z1', owner = {s10}, deleted = true;",
            s2 = refu(2).to_pe_key(),
            z5 = refu(5).to_pe_key(),
            z6 = refu(6).to_pe_key(),
            s10 = refu(10).to_pe_key(),
            z11 = refu(11).to_pe_key(),
        );
        db.query(pe)
            .await
            .expect("pe transport")
            .check()
            .expect("pe");
        let rows = [
            (31u64, "/A-1", "BRAN", Some(5u64), 7997u32, 10u32, "renamed"),
            (32, "/A-2", "BRAN", Some(5), 7997, 11, "deleted"),
            (33, "/A-3", "SUPPO", Some(5), 7997, 12, "deleted"),
            (41, "/B-1", "BRAN", Some(6), 7997, 13, "deleted"),
            (42, "/B-2", "EQUI", Some(6), 7997, 14, "deleted"),
            (51, "/C-1", "HANG", Some(11), 7997, 15, "deleted"),
            (61, "/D-1", "BRAN", Some(99), 7997, 16, "deleted"),
            (71, "/E-1", "EQUI", None, 7997, 17, "deleted"),
            (81, "/F-1", "BRAN", None, 8000, 3, "deleted"),
        ];
        for (n, name, noun, zone, dbnum, sesno, reason) in rows {
            db.query(render_datacenter_delete_insert_ignore(
                &DatacenterDeleteRecord {
                    refno: refu(n),
                    name,
                    noun,
                    zone: zone.map(refu),
                    dbnum,
                    sesno,
                    sesno_time: None,
                    reason,
                },
            ))
            .await
            .expect("insert ignore transport")
            .check()
            .expect("insert ignore");
        }

        let tree = delete_record_tree(&db, &DeleteRecordFilter::default())
            .await
            .expect("tree");
        assert_eq!(
            serde_json::to_value(&tree).expect("tree json"),
            serde_json::json!({
                "total": 9,
                "unassigned": 2,
                "superseded": 0,
                "unassigned_superseded": 0,
                "nouns": ["BRAN", "EQUI", "HANG", "SUPPO"],
                "sites": [
                    { "site_refno": "7997/10", "site_name": "/0AUX", "site_deleted": true, "count": 1, "superseded_count": 0,
                      "zones": [{ "zone_refno": "7997/11", "zone_name": "/0AUX-Z1", "zone_deleted": true, "count": 1, "superseded_count": 0 }] },
                    { "site_refno": "7997/2", "site_name": "/1PTU-PIPE", "site_deleted": false, "count": 5, "superseded_count": 0,
                      "zones": [
                        { "zone_refno": "7997/5", "zone_name": "/1PTU-PIPE-Z1", "zone_deleted": false, "count": 3, "superseded_count": 0 },
                        { "zone_refno": "7997/6", "zone_name": "/1PTU-PIPE-Z2", "zone_deleted": true, "count": 2, "superseded_count": 0 }
                      ] },
                    { "site_refno": null, "site_name": null, "site_deleted": false, "count": 1, "superseded_count": 0,
                      "zones": [{ "zone_refno": "7997/99", "zone_name": null, "zone_deleted": false, "count": 1, "superseded_count": 0 }] }
                ]
            }),
            "按名字排、认不出 SITE 的垫底；墓碑 ZONE / SITE 带删前的名字"
        );
        assert_eq!(
            tree.total,
            tree.sites.iter().map(|site| site.count).sum::<usize>() + tree.unassigned,
            "一行都不漏"
        );

        let one_db = delete_record_tree(
            &db,
            &DeleteRecordFilter {
                dbnum: Some(7997),
                ..Default::default()
            },
        )
        .await
        .expect("tree by dbnum");
        assert_eq!((one_db.total, one_db.unassigned), (8, 1));

        let renamed = delete_record_tree(
            &db,
            &DeleteRecordFilter {
                reason: Some(DeleteReason::Renamed),
                ..Default::default()
            },
        )
        .await
        .expect("tree by reason");
        assert_eq!((renamed.total, renamed.unassigned), (1, 0));
        assert_eq!(renamed.sites.len(), 1);
        assert_eq!(renamed.sites[0].site_name.as_deref(), Some("/1PTU-PIPE"));
        assert_eq!(
            renamed.sites[0]
                .zones
                .iter()
                .map(|zone| (zone.zone_refno.as_str(), zone.count))
                .collect::<Vec<_>>(),
            vec![("7997/5", 1)]
        );

        let unassigned = list_delete_records(
            &db,
            &DeleteRecordFilter {
                zone_unassigned: true,
                ..Default::default()
            },
        )
        .await
        .expect("unassigned page");
        assert_eq!(
            unassigned
                .items
                .iter()
                .map(|row| (row.name.as_str(), row.dbnum))
                .collect::<Vec<_>>(),
            vec![("/E-1", 7997), ("/F-1", 8000)],
            "「未归属区域」展开就是 zone_refno 为空的行"
        );
        assert_eq!(unassigned.total, tree.unassigned);

        let tombstone_zone = list_delete_records(
            &db,
            &DeleteRecordFilter {
                zone_refnos: vec![refu(6)],
                ..Default::default()
            },
        )
        .await
        .expect("tombstone zone page");
        assert_eq!(
            tombstone_zone
                .items
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["/B-1", "/B-2"],
            "墓碑 ZONE 照样按 zone_refno 展开到单元"
        );

        let fresh = connect("mem://").await.expect("mem boots");
        fresh
            .use_ns("dc_delete")
            .use_db("fresh")
            .await
            .expect("use db");
        let empty = delete_record_tree(&fresh, &DeleteRecordFilter::default())
            .await
            .expect("tree on a fresh db");
        assert_eq!(
            empty,
            DeleteRecordTree {
                total: 0,
                unassigned: 0,
                superseded: 0,
                unassigned_superseded: 0,
                sites: Vec::new(),
                nouns: Vec::new(),
            },
            "表还不存在的新库稳定回空树"
        );
    }

    /// 名称口径的「已被接替」（#138）：删后同名重建、先改名再由新单元用了旧名，两种都标接替并给出新参考号；
    /// 改回原名（同一个参考号）、同名不同类型、自动命名、别的库、软删的同名行都不算。按标记筛选时 `total`
    /// 是筛过之后的数；树的各级数出已被接替的行。全程不写 `datacenter_delete`。
    #[tokio::test(flavor = "multi_thread")]
    async fn superseded_records_are_flagged_filtered_and_counted() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("dc_delete")
            .use_db("superseded")
            .await
            .expect("use db");
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .expect("schema transport")
            .check()
            .expect("schema");
        let pe = "CREATE pe:7997_5 SET noun = 'ZONE', name = '/Z', dbnum = 7997;\n\
                  CREATE pe:7997_30 SET noun = 'BRAN', name = '/A-1', dbnum = 7997, owner = pe:7997_5;\n\
                  CREATE pe:7997_4 SET noun = 'BRAN', name = '/B-1-OLD', dbnum = 7997;\n\
                  CREATE pe:7997_40 SET noun = 'BRAN', name = '/B-1', dbnum = 7997;\n\
                  CREATE pe:7997_6 SET noun = 'EQUI', name = '/C-1', dbnum = 7997;\n\
                  CREATE pe:7997_60 SET noun = 'BRAN', name = '/D-1', dbnum = 7997;\n\
                  CREATE pe:7997_70 SET noun = 'BRAN', name = '/Copy-of-E', dbnum = 7997;\n\
                  CREATE pe:7998_80 SET noun = 'BRAN', name = '/F-1', dbnum = 7998;\n\
                  CREATE pe:7997_90 SET noun = 'BRAN', name = '/G-1', dbnum = 7997, deleted = true;";
        db.query(pe)
            .await
            .expect("pe transport")
            .check()
            .expect("pe");
        let rows = [
            (3u64, "/A-1", "BRAN", Some(5u64), "deleted"),
            (4, "/B-1", "BRAN", Some(5), "renamed"),
            (6, "/C-1", "EQUI", None, "renamed"),
            (7, "/D-1", "EQUI", None, "deleted"),
            (8, "/Copy-of-E", "BRAN", None, "deleted"),
            (9, "/F-1", "BRAN", None, "deleted"),
            (10, "/G-1", "BRAN", None, "deleted"),
        ];
        for (n, name, noun, zone, reason) in rows {
            db.query(render_datacenter_delete_insert_ignore(
                &DatacenterDeleteRecord {
                    refno: refu(n),
                    name,
                    noun,
                    zone: zone.map(refu),
                    dbnum: 7997,
                    sesno: n as u32,
                    sesno_time: None,
                    reason,
                },
            ))
            .await
            .expect("insert ignore transport")
            .check()
            .expect("insert ignore");
        }

        let all = list_delete_records(&db, &DeleteRecordFilter::default())
            .await
            .expect("list all");
        assert_eq!(
            all.items
                .iter()
                .map(|row| (row.name.as_str(), row.superseded, row.superseded_by.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                ("/A-1", true, Some("7997/30")),
                ("/B-1", true, Some("7997/40")),
                ("/C-1", false, None),
                ("/D-1", false, None),
                ("/Copy-of-E", false, None),
                ("/F-1", false, None),
                ("/G-1", false, None),
            ],
            "删后重建 / 改名让出名称算接替；改回原名、类型不同、自动命名、别的库、软删不算"
        );
        assert_eq!(all.total, 7);

        let only = list_delete_records(
            &db,
            &DeleteRecordFilter {
                superseded: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("superseded only");
        assert_eq!(
            only.items.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            vec!["/A-1", "/B-1"]
        );
        assert_eq!((only.total, only.has_more), (2, false));
        let rest = list_delete_records(
            &db,
            &DeleteRecordFilter {
                superseded: Some(false),
                start: 1,
                limit: 2,
                ..Default::default()
            },
        )
        .await
        .expect("not superseded, paged");
        assert_eq!(
            rest.items.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            vec!["/D-1", "/Copy-of-E"]
        );
        assert_eq!((rest.total, rest.has_more), (5, true));

        let tree = delete_record_tree(&db, &DeleteRecordFilter::default())
            .await
            .expect("tree");
        assert_eq!((tree.total, tree.superseded, tree.unassigned_superseded), (7, 2, 0));
        assert_eq!(tree.sites.len(), 1);
        assert_eq!(tree.sites[0].superseded_count, 2);
        assert_eq!(tree.sites[0].zones[0].superseded_count, 2);

        let still: Vec<CountRow> = db
            .query("SELECT count() AS n FROM datacenter_delete GROUP ALL;")
            .await
            .expect("count transport")
            .check()
            .expect("count")
            .take(0)
            .expect("count rows");
        assert_eq!(still[0].n, 7, "标记不落库");
    }

    /// 按位号关键字 `query` 与类型 `nouns` 过滤树与分页，并与 `superseded` 组合分页一致；
    /// `tree.nouns` 在按类型收窄时仍保留全库可选类型，便于 UI 下拉保持完整。
    #[tokio::test(flavor = "multi_thread")]
    async fn filters_tree_and_pages_by_query_and_noun() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("dc_delete")
            .use_db("q_noun")
            .await
            .expect("use db");
        db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
            .await
            .expect("schema transport")
            .check()
            .expect("schema");
        let pe = format!(
            "CREATE {s2} SET noun = 'SITE', name = '/1PTU-PIPE';\n\
             CREATE {z5} SET noun = 'ZONE', name = '/Z-PIPE', owner = {s2};\n\
             CREATE {z6} SET noun = 'ZONE', name = '/Z-EQUIP', owner = {s2};\n\
             CREATE pe:7997_100 SET noun = 'BRAN', name = '/C-CO-1R341-B', dbnum = 7997;",
            s2 = refu(2).to_pe_key(),
            z5 = refu(5).to_pe_key(),
            z6 = refu(6).to_pe_key(),
        );
        db.query(pe).await.expect("pe").check().expect("pe check");
        let rows = [
            (11u64, "/C-CO-1R341-B", "BRAN", Some(5u64), "deleted"),
            (12, "/C-CO-1R341-B", "EQUI", Some(6), "deleted"),
            (13, "/PUMP-02", "EQUI", Some(6), "renamed"),
            (14, "/SUPP-01", "SUPPO", None, "deleted"),
        ];
        for (n, name, noun, zone, reason) in rows {
            db.query(render_datacenter_delete_insert_ignore(
                &DatacenterDeleteRecord {
                    refno: refu(n),
                    name,
                    noun,
                    zone: zone.map(refu),
                    dbnum: 7997,
                    sesno: n as u32,
                    sesno_time: None,
                    reason,
                },
            ))
            .await
            .expect("insert")
            .check()
            .expect("insert check");
        }

        // 1) 同名关键字 `1r341` 同时命中 BRAN 和 EQUI，跨越两个 ZONE。
        let tree_q = delete_record_tree(
            &db,
            &DeleteRecordFilter {
                query: Some("1r341".into()),
                ..Default::default()
            },
        )
        .await
        .expect("tree q");
        assert_eq!((tree_q.total, tree_q.unassigned, tree_q.superseded), (2, 0, 1));
        assert_eq!(tree_q.nouns, vec!["BRAN", "EQUI", "SUPPO"]);

        // 2) 只筛 `EQUI`，tree.nouns 依然保留 `BRAN`, `EQUI`, `SUPPO`；`unassigned`（只有 SUPPO）不再统计。
        let tree_equi = delete_record_tree(
            &db,
            &DeleteRecordFilter {
                nouns: vec!["EQUI".into()],
                ..Default::default()
            },
        )
        .await
        .expect("tree equi");
        assert_eq!((tree_equi.total, tree_equi.unassigned, tree_equi.superseded), (2, 0, 0));
        assert_eq!(tree_equi.nouns, vec!["BRAN", "EQUI", "SUPPO"]);
        assert_eq!(tree_equi.sites[0].zones.len(), 1);
        assert_eq!(tree_equi.sites[0].zones[0].zone_refno, "7997/6");

        // 3) 分页口按 `refno`（斜杠或下划线）及逗号多类型过滤，并与 superseded 组合。
        let by_ref = list_delete_records(
            &db,
            &DeleteRecordFilter {
                query: Some("7997_13".into()),
                ..Default::default()
            },
        )
        .await
        .expect("list refno");
        assert_eq!(by_ref.total, 1);
        assert_eq!(by_ref.items[0].name, "/PUMP-02");

        let combo = list_delete_records(
            &db,
            &DeleteRecordFilter {
                nouns: vec!["BRAN".into(), "EQUI".into()],
                query: Some("1r341".into()),
                superseded: Some(false),
                start: 0,
                limit: 1,
                ..Default::default()
            },
        )
        .await
        .expect("list combo");
        assert_eq!(combo.total, 1);
        assert!(!combo.has_more);
        assert_eq!(combo.items[0].noun, "EQUI");
    }
}
