//! 只读增量查询。按已入库的保存链比较窗口首尾或每对相邻保存，独立于任务记录。
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

mod cache;
pub mod index;
mod roundoff;
mod saves;
use cache::{CacheKey, VIEWS};
use saves::SaveProgress;

use super::cancel::CancelToken;
use aios_e3d_record::db_file_header::{SessionStamp, session_chain};
use aios_e3d_record::refno_route::refno_dbnum_of;
use chrono::{DateTime, FixedOffset};
use e3d_io::index::IndexCandidate;
use serde::{Deserialize, Serialize};

use super::element_versions::{SessionSets, modified_impact};
use super::historical_model::{source_fingerprint, source_service};
use super::name_diff::{Category, DiffOutcome, Key, SideIndex, key_text};
use super::name_diff_source::{
    CurrentNames, NameDiffStats, cap_warnings, compare_sessions, configured_name_rules,
    configured_pure_metadata, side_index, window_baseline,
};
use super::unit_versions::{COMPUTE_BUDGET, MAX_LIMIT, UnitVersionsError as Error};
use crate::model::service::E3dModelService;
use crate::model_domain::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use crate::model_domain::model_impact::OperationImpact;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    #[default]
    Net,
    Saves,
}

/// 只允许筛选实际变化；未变化行不会出现在任何增量视图中。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeType {
    Added,
    Modified,
    Deleted,
}

impl ChangeType {
    fn matches(self, category: &Category) -> bool {
        matches!(
            (self, category),
            (Self::Added, Category::Added)
                | (Self::Modified, Category::Modified)
                | (Self::Deleted, Category::Deleted)
        )
    }
}

#[derive(Debug, Default, Clone)]
pub struct ViewQuery {
    pub view: View,
    pub root_refno: Option<String>,
    pub name_contains: Option<String>,
    pub noun: Option<String>,
    pub change_type: Option<ChangeType>,
    pub all_history: bool,
    pub continuation: Option<String>,
    pub dbnum: u32,
    pub site: Option<String>,
    pub since: Option<DateTime<FixedOffset>>,
    pub until: Option<DateTime<FixedOffset>>,
    pub a: Option<u32>,
    pub from: Option<u32>,
    pub b: Option<u32>,
    pub by_name: bool,
    pub by_unit: bool,
    pub ignore_coordinate_roundoff: bool,
    pub cursor: usize,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Site {
    refno: String,
    name: String,
    /// 该参考号改过名时保留旧名，供按旧名查证。
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_name: Option<String>,
    /// 仅当同一名称在两端各有一个不同的 SITE 时，标在目标侧候选上。
    #[serde(skip_serializing_if = "Option::is_none")]
    paired_refno: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// 新参考号仅代表当时的目标侧。最新已入库保存已无此对象时，保留参考号并禁用定位。
    #[serde(skip_serializing_if = "Option::is_none")]
    can_locate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    renamed_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    renamed_to: Option<String>,
    category: Category,
    name: String,
    noun: String,
    old_refno: Option<String>,
    new_refno: Option<String>,
    reasons: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ViewReport {
    view: View,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_refno: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name_contains: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    noun: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_type: Option<ChangeType>,
    all_history: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    saves: Option<SaveProgress>,
    dbnum: u32,
    by_name: bool,
    by_unit: bool,
    a: Option<u32>,
    b: Option<u32>,
    first_save: Option<String>,
    last_save: Option<String>,
    sites: Vec<Site>,
    total: usize,
    added: usize,
    deleted: usize,
    modified: usize,
    hidden_renumbered: usize,
    /// 仅请求忽略尾差时返回，零表示已应用筛选但没有隐藏项。
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden_coordinate_roundoff: Option<usize>,
    unassigned: usize,
    items: Vec<Item>,
    next_cursor: Option<usize>,
    warnings: Vec<String>,
}

fn invalid(message: &str) -> Error {
    Error::new("INVALID_VERSION_PAIR", message)
}

/// 时间区间为 [since, until)，基准是首个命中会话的前一条，不能用 sesno - 1。
/// 不设时间时只看最近一次已入库保存。首条会话作为基线，不能凭空推断首次导入。
fn bounds(
    chain: &[SessionStamp],
    q: &ViewQuery,
    warnings: &mut Vec<String>,
) -> Result<Option<(usize, usize)>, Error> {
    if q.all_history {
        if q.a.is_some()
            || q.from.is_some()
            || q.b.is_some()
            || q.since.is_some()
            || q.until.is_some()
        {
            return Err(invalid("全部历史不能与保存时间或指定窗口同时使用"));
        }
        return Ok((chain.len() > 1).then(|| (0, chain.len() - 1)));
    }
    let at = |n| {
        chain.iter().position(|s| s.sesno == n).ok_or_else(|| {
            Error::new(
                "SESSION_NOT_FOUND",
                format!("会话 {n} 不在已入库的会话链上"),
            )
        })
    };
    if q.a.is_some() || q.from.is_some() || q.b.is_some() {
        if q.since.is_some() || q.until.is_some() {
            return Err(invalid("会话窗口和保存时间范围不能同时填写"));
        }
        let end = q.b.ok_or_else(|| invalid("缺少目标会话 b"))?;
        let start = match (q.a, q.from) {
            (Some(a), None) => a,
            (None, Some(from)) => window_baseline(
                &chain.iter().map(|s| s.sesno).collect::<Vec<_>>(),
                q.dbnum,
                from,
                end,
            )?,
            _ => return Err(invalid("请填写 a 或 from 中的一项")),
        };
        let (a, b) = (at(start)?, at(end)?);
        if a >= b {
            return Err(invalid("基准会话必须早于目标会话"));
        }
        return Ok(Some((a, b)));
    }
    if q.since.is_none() && q.until.is_none() {
        return Ok((chain.len() >= 2).then(|| (chain.len() - 2, chain.len() - 1)));
    }
    if matches!((q.since, q.until), (Some(l),Some(r)) if l >= r) {
        return Err(invalid("开始时间必须早于结束时间"));
    }
    let mut matched = None;
    let mut missing = 0;
    for (i, stamp) in chain.iter().enumerate() {
        let Some(time) = stamp.local_time() else {
            missing += 1;
            continue;
        };
        if q.since.is_some_and(|l| time < l) || q.until.is_some_and(|r| time >= r) {
            continue;
        }
        if i == 0 {
            warnings.push("首次保存没有前一会话，仅作为比较基准".into());
            continue;
        }
        if let Some((_, previous)) = matched {
            if previous + 1 != i {
                return Err(invalid(
                    "保存时间缺失或乱序，命中多个不连续窗口，请缩小时间范围",
                ));
            }
        }
        matched = Some((matched.map_or(i - 1, |(a, _)| a), i));
    }
    if missing == chain.len() {
        return Err(Error::new(
            "SESSION_TIME_UNAVAILABLE",
            "这个库没有可用的保存时间",
        ));
    }
    if missing > 0 {
        warnings.push(format!("{missing} 个会话缺少保存时间，无法按时间选中"));
    }
    Ok(matched)
}

fn checked_key(raw: &str, dbnum: u32) -> Result<Key, Error> {
    let node = crate::model::service::parse_refno(raw)
        .map_err(|_| Error::new("INVALID_REFNO", "节点参考号无效"))?;
    if refno_dbnum_of(node) != Some(dbnum) {
        return Err(Error::new("INVALID_REFNO", "节点参考号与所选 DB 号不匹配"));
    }
    Ok((node.word0, node.word1))
}

impl ViewQuery {
    fn normalize(&mut self) -> Result<(), Error> {
        for value in [&mut self.site, &mut self.name_contains, &mut self.noun] {
            *value = value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if let Some(noun) = self.noun.as_mut() {
            if noun.len() > 64 || noun.chars().any(char::is_whitespace) {
                return Err(invalid("请指定一个有效的构件类型"));
            }
            noun.make_ascii_uppercase();
        }
        if let Some(root) = self.root_refno.as_deref() {
            if self.site.is_some() {
                return Err(invalid("不能同时指定 SITE 和实体节点"));
            }
            self.root_refno = Some(key_text(checked_key(root.trim(), self.dbnum)?));
        }
        if self.view == View::Saves && self.cursor != 0 {
            return Err(invalid("逐次保存应使用续查标记"));
        }
        if self.continuation.is_some()
            && (self.view != View::Saves || self.a.is_none() || self.b.is_none())
        {
            return Err(invalid("续查必须固定逐次保存的起止窗口"));
        }
        if self.ignore_coordinate_roundoff && !self.by_name {
            return Err(invalid("忽略坐标尾差仅适用于按名称查看"));
        }
        Ok(())
    }

    fn empty_report(&self) -> ViewReport {
        ViewReport {
            view: self.view,
            dbnum: self.dbnum,
            by_name: self.by_name,
            by_unit: self.by_unit,
            root_refno: self.root_refno.clone(),
            name_contains: self.name_contains.clone(),
            noun: self.noun.clone(),
            change_type: self.change_type,
            all_history: self.all_history,
            saves: (self.view == View::Saves).then(SaveProgress::default),
            hidden_coordinate_roundoff: self.ignore_coordinate_roundoff.then_some(0),
            ..Default::default()
        }
    }
}

/// 筛选和候选共用两端的名称索引。合并参考号后再判断重名会丢失同一侧的歧义。
fn resolve_sites(
    q: &ViewQuery,
    a: &SideIndex,
    b: &SideIndex,
) -> Result<(Vec<Key>, Vec<Site>), Error> {
    if let Some(raw) = &q.root_refno {
        // 即使两端都没有这个节点，也保留精确范围。空 scope 在比较器中意味着整库。
        return Ok((vec![checked_key(raw, q.dbnum)?], Vec::new()));
    }
    let mut sites = BTreeMap::<Key, Site>::new();
    let mut names = BTreeMap::<&str, [Vec<Key>; 2]>::new();
    for (side, index) in [a, b].into_iter().enumerate() {
        for (&key, header) in index.iter().filter(|(_, h)| h.noun == "SITE") {
            let name = header.name.as_deref().unwrap_or_default().trim();
            if !name.is_empty() {
                names.entry(name).or_default()[side].push(key);
            }
            let site = sites.entry(key).or_insert_with(|| Site {
                refno: key_text(key),
                name: name.to_owned(),
                previous_name: None,
                paired_refno: None,
            });
            if site.name != name {
                site.previous_name = Some(std::mem::replace(&mut site.name, name.to_owned()));
            }
        }
    }
    for [old, new] in names.values() {
        if let ([before], [after]) = (old.as_slice(), new.as_slice())
            && before != after
            && let Some(site) = sites.get_mut(after)
        {
            site.paired_refno = Some(key_text(*before));
        }
    }
    let raw = q.site.as_deref().unwrap_or_default().trim();
    let scope = if raw.is_empty() {
        Vec::new()
    } else if let Ok(node) = crate::model::service::parse_refno(raw) {
        if refno_dbnum_of(node) != Some(q.dbnum) {
            return Err(Error::new("INVALID_REFNO", "SITE 参考号与所选 DB 号不匹配"));
        }
        let key = (node.word0, node.word1);
        sites
            .contains_key(&key)
            .then_some(key)
            .into_iter()
            .collect()
    } else if let Some([old, new]) = names.get(raw) {
        if old.len() > 1 || new.len() > 1 {
            return Err(Error::new(
                "INVALID_REFNO",
                "同名 SITE 不止一个，请使用参考号",
            ));
        }
        old.iter()
            .chain(new)
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    if !raw.is_empty() && scope.is_empty() {
        return Err(Error::new(
            "REFNO_NOT_FOUND",
            format!("两端会话均未找到 SITE {raw}，请核对名称或参考号"),
        ));
    }
    Ok((scope, sites.into_values().collect()))
}

impl Item {
    fn matches_name(&self, needle: &str) -> bool {
        needle.is_empty()
            || std::iter::once(&self.name)
                .chain(self.renamed_from.iter())
                .chain(self.renamed_to.iter())
                .any(|name| name.to_lowercase().contains(needle))
    }
}

impl ViewReport {
    fn count(&mut self) {
        self.total = self.items.len();
        (self.added, self.deleted, self.modified) = (0, 0, 0);
        for row in &self.items {
            match row.category {
                Category::Added => self.added += 1,
                Category::Deleted => self.deleted += 1,
                Category::Modified => self.modified += 1,
                Category::Unchanged => unreachable!(),
            }
        }
    }

    // 缓存只保存完整的单次比较。全范围匹配只复制本页，搜索词不污染其他查询。
    fn page(&self, q: &ViewQuery, mut warnings: Vec<String>) -> Self {
        let mut page = Self {
            dbnum: self.dbnum,
            by_name: self.by_name,
            by_unit: self.by_unit,
            a: self.a,
            b: self.b,
            first_save: self.first_save.clone(),
            last_save: self.last_save.clone(),
            sites: self.sites.clone(),
            hidden_renumbered: self.hidden_renumbered,
            hidden_coordinate_roundoff: self.hidden_coordinate_roundoff,
            unassigned: self.unassigned,
            ..q.empty_report()
        };
        let limit = q.limit.unwrap_or(100).clamp(1, MAX_LIMIT);
        if q.name_contains.is_some() || q.noun.is_some() || q.change_type.is_some() {
            let needle = q
                .name_contains
                .as_deref()
                .unwrap_or_default()
                .to_lowercase();
            for item in self.items.iter().filter(|row| {
                q.noun
                    .as_deref()
                    .is_none_or(|noun| noun.eq_ignore_ascii_case(&row.noun))
                    && q.change_type.is_none_or(|kind| kind.matches(&row.category))
                    && row.matches_name(&needle)
            }) {
                match item.category {
                    Category::Added => page.added += 1,
                    Category::Modified => page.modified += 1,
                    Category::Deleted => page.deleted += 1,
                    Category::Unchanged => unreachable!(),
                }
                if page.total >= q.cursor && page.items.len() < limit {
                    page.items.push(item.clone());
                }
                page.total += 1;
            }
        } else {
            page.total = self.total;
            page.added = self.added;
            page.modified = self.modified;
            page.deleted = self.deleted;
            let start = q.cursor.min(self.total);
            page.items = self.items[start..start.saturating_add(limit).min(self.total)].to_vec();
        }
        let end = q.cursor.saturating_add(page.items.len());
        page.next_cursor = (end < page.total).then_some(end);
        warnings.extend_from_slice(&self.warnings);
        cap_warnings(&mut warnings);
        page.warnings = warnings;
        page
    }

    /// 内容只比一次。同时保留各自的行、计数和提示，切换单元视图时不再逐项读取。
    fn named(&mut self, mut outcome: DiffOutcome) -> Self {
        self.by_name = true;
        self.by_unit = false;
        debug_assert!(self.items.is_empty());
        // 两项隐藏数分别按原始精确结果和本次额外筛选计算，不能把尾差换号计入纯换号。
        self.hidden_renumbered = outcome
            .rows
            .iter()
            .filter(|r| r.category == Category::Unchanged && r.renumbered)
            .count();
        let hidden_units = outcome
            .units
            .iter()
            .filter(|u| u.category == Category::Unchanged && u.renumbered)
            .count();
        let hidden = self
            .hidden_coordinate_roundoff
            .map(|_| roundoff::filter(&mut outcome, &configured_delivery_unit_types()));
        self.hidden_coordinate_roundoff = hidden.map(|(rows, _)| rows);
        self.warnings.extend(outcome.warnings);
        if !outcome.duplicates.is_empty() {
            self.warnings.push(format!(
                "有 {} 组重名无法配对，已跳过。请取消按名称查看参考号",
                outcome.duplicates.len()
            ));
            for dup in outcome.duplicates.iter().take(5) {
                self.warnings.push(format!(
                    "{}重名 {}（{}）",
                    if dup.side == "base" {
                        "基准侧"
                    } else {
                        "目标侧"
                    },
                    dup.name,
                    dup.refnos.join("、")
                ));
            }
        }
        let mut units = Self {
            by_unit: true,
            hidden_renumbered: hidden_units,
            hidden_coordinate_roundoff: hidden.map(|(_, units)| units),
            ..self.clone()
        };
        if outcome.skipped.unnamed_units > 0 {
            units.warnings.push(format!(
                "目标范围有 {} 个交付单元没有真实名称，未按名称配对",
                outcome.skipped.unnamed_units
            ));
        }
        units.unassigned = outcome
            .rows
            .iter()
            .filter(|row| {
                row.category != Category::Unchanged
                    && row.unit.is_none()
                    && row.moved_from_unit.is_none()
            })
            .count();
        for unit in outcome.units {
            if unit.category == Category::Unchanged {
                continue;
            }
            units.items.push(Item {
                can_locate: None,
                renamed_from: unit.renamed_from,
                renamed_to: unit.renamed_to,
                category: unit.category,
                noun: unit.noun,
                name: unit.name,
                old_refno: unit.old_refno,
                new_refno: unit.new_refno,
                reasons: unit.changes,
            });
        }
        for row in outcome.rows {
            if row.category == Category::Unchanged {
                continue;
            }
            let mut reasons: Vec<_> = row.changes.into_iter().map(|c| c.text).collect();
            if let Some(old) = &row.renamed_from {
                reasons.push(format!("由 {old} 改名"));
            }
            if let Some(new) = &row.renamed_to {
                reasons.push(format!("已改名为 {new}"));
            }
            if row.noun_changed {
                reasons.push("同名构件类型改变，旧类型删除、新类型新增".into());
            }
            if row.changes_truncated {
                reasons.push("仅显示部分差异".into());
            }
            self.items.push(Item {
                can_locate: None,
                renamed_from: row.renamed_from,
                renamed_to: row.renamed_to,
                category: row.category,
                noun: row.noun,
                name: row.name,
                old_refno: row.old_refno,
                new_refno: row.new_refno,
                reasons,
            });
        }
        units
    }
}

/// 参考号口径。删除取旧侧，改挂时旧、新单元都受影响。汇总类别由单元自身两端的存在性确定。
fn by_reference(
    report: &mut ViewReport,
    a: &SideIndex,
    b: &SideIndex,
    scope: &[Key],
    types: &[String],
    changes: impl IntoIterator<Item = Result<(Key, String), Error>>,
) -> Result<(), Error> {
    let mut grouped = BTreeMap::<Key, Vec<String>>::new();
    for change in changes {
        let (key, reason) = change?;
        let mut roots = BTreeSet::new();
        let mut inside = false;
        for side in [a, b] {
            let chain = side.chain(key);
            if chain.is_empty() || (!scope.is_empty() && !chain.iter().any(|at| scope.contains(at)))
            {
                continue;
            }
            inside = true;
            if !report.by_unit {
                roots.insert(key);
                break;
            }
            if let Some(root) = chain.into_iter().find(|k| {
                side.header(*k)
                    .is_some_and(|h| is_delivery_unit_noun(&h.noun, types))
            }) {
                roots.insert(root);
            }
        }
        if inside && roots.is_empty() {
            report.unassigned += 1;
        }
        for root in roots {
            let reasons = grouped.entry(root).or_default();
            if reasons.len() < 5 {
                reasons.push(if root == key {
                    reason.clone()
                } else {
                    format!("成员 {} · {reason}", key_text(key))
                });
            } else if reasons.len() == 5 {
                reasons.push("另有成员变化".into());
            }
        }
    }
    for (key, reasons) in grouped {
        let visible = |h: &&super::name_diff::Header| {
            !report.by_unit || is_delivery_unit_noun(&h.noun, types)
        };
        let old = a.header(key).filter(visible);
        let new = b.header(key).filter(visible);
        let Some(h) = new.or(old) else {
            continue;
        };
        report.items.push(Item {
            can_locate: None,
            renamed_from: old
                .and_then(|old| old.name.clone())
                .filter(|name| new.is_some() && Some(name) != h.name.as_ref()),
            renamed_to: None,
            category: if new.is_none() {
                Category::Deleted
            } else if old.is_none() {
                Category::Added
            } else {
                Category::Modified
            },
            name: h.name.clone().unwrap_or_default(),
            noun: h.noun.clone(),
            old_refno: old.map(|_| key_text(key)),
            new_refno: new.map(|_| key_text(key)),
            reasons,
        });
    }
    Ok(())
}

pub fn increment_view(q: ViewQuery, applied: u32) -> Result<ViewReport, Error> {
    increment_view_with_cancel(q, applied, &CancelToken::new())
}

pub fn increment_view_with_cancel(
    q: ViewQuery,
    applied: u32,
    cancel: &CancelToken,
) -> Result<ViewReport, Error> {
    increment_view_indexed(q, applied, cancel, None)
}

#[cfg(test)]
fn read_view(q: ViewQuery, applied: u32, service: &E3dModelService) -> Result<ViewReport, Error> {
    read_with_cancel(q, applied, service, &CancelToken::new(), None)
}

pub fn increment_view_indexed(
    q: ViewQuery,
    applied: u32,
    cancel: &CancelToken,
    index: Option<&index::ChangeIndex>,
) -> Result<ViewReport, Error> {
    let service = source_service().map_err(|e| Error::new("SOURCE_NOT_FOUND", e))?;
    read_with_cancel(q, applied, &service, cancel, index)
}

fn read_with_cancel(
    mut q: ViewQuery,
    applied: u32,
    service: &E3dModelService,
    cancel: &CancelToken,
    index: Option<&index::ChangeIndex>,
) -> Result<ViewReport, Error> {
    q.normalize()?;
    let file = service
        .source_file(q.dbnum)
        .map_err(|e| Error::new("SOURCE_NOT_FOUND", e))?;
    let fingerprint = || {
        // 外库引用按当前 NAME 解析，按名称时必须把 MDB 内关联库的文件变化也纳入失效条件。
        if q.by_name {
            super::realtime::digest::fingerprint_of(file, &service.pins)
        } else {
            source_fingerprint(file)
        }
    };
    let before = fingerprint().map_err(|_| Error::new("SOURCE_NOT_FOUND", "无法读取库文件"))?;
    let mut pending = Vec::new();
    let report = compare_view(
        &q,
        applied,
        service,
        file,
        &before,
        &mut pending,
        cancel,
        index,
    );
    if fingerprint().ok().as_ref() != Some(&before) {
        return Err(Error::new(
            "SOURCE_CHANGED",
            "读取期间库文件发生变化，请重新查询",
        ));
    }
    let report = report?;
    if cancel.is_cancelled() {
        return Err(Error::new("COMPUTATION_CANCELLED", "已取消查询"));
    }
    for (key, table) in pending {
        VIEWS.insert(key, table);
    }
    Ok(report)
}

fn compare_view(
    q: &ViewQuery,
    applied: u32,
    service: &E3dModelService,
    file: &std::path::Path,
    fingerprint: &str,
    pending: &mut Vec<(CacheKey, Arc<ViewReport>)>,
    cancel: &CancelToken,
    index: Option<&index::ChangeIndex>,
) -> Result<ViewReport, Error> {
    let started = Instant::now();
    let mut report = q.empty_report();
    let chain = match index.filter(|_| q.view == View::Saves && !q.by_name && !q.by_unit) {
        Some(index) => index.saved_chain(file,fingerprint),
        None => session_chain(file).map(Arc::new),
    }.map_err(|e| Error::new("SESSION_TIME_UNAVAILABLE",e))?;
    let top = chain
        .iter()
        .position(|s| s.sesno == applied)
        .ok_or_else(|| Error::new("SESSION_NOT_FOUND", "应用水位不在会话链上"))?;
    let chain = &chain[..=top];
    let Some((left, right)) = bounds(chain, q, &mut report.warnings)? else {
        return Ok(report);
    };
    let (a, b) = (chain[left].sesno, chain[right].sesno);
    report.a = Some(a);
    report.b = Some(b);
    report.first_save = chain[left + 1].rfc3339();
    report.last_save = chain[right].rfc3339();
    let mut reader = Reader {
        started,
        service,
        file,
        fingerprint,
        cancel,
        pending,
        sets: None,
        index,
    };
    let mut page = if q.view == View::Saves {
        reader.read_saves(q, &chain[left..=right], report)?
    } else {
        let warnings = std::mem::take(&mut report.warnings);
        reader.pair(q, report, warnings)?
    };
    // 当前水位独立于固定的历史比较窗口，只在返回本页时核对，不能写回缓存。
    if (b != applied || q.view == View::Saves) && page.items.iter().any(|r| r.new_refno.is_some()) {
        // 只核对本页的参考号。按当前已入库会话点查，不能因一次定位重扫全库。
        let mut reader = e3d_io::ReadOnlyEngine::open_at(file, applied).ok();
        let mut unavailable = reader.is_none();
        for row in &mut page.items {
            if cancel.is_cancelled() {
                return Err(Error::new("COMPUTATION_CANCELLED", "已取消查询"));
            }
            if let Some(reference) = &row.new_refno {
                let exists = checked_key(reference, q.dbnum).ok().is_some_and(|(first, second)| {
                    let key = e3d_io::refno::RefNo::new(first, second);
                    match reader.as_mut().map(|r| r.find_element(key)) {
                        Some(Ok(hit)) => hit.is_some(),
                        _ => {
                            unavailable = true;
                            false
                        }
                    }
                });
                if !exists {
                    row.can_locate = Some(false);
                }
            }
        }
        if unavailable {
            page.warnings.push("无法核对部分已入库节点，已停用对应定位".into());
        }
        cap_warnings(&mut page.warnings);
    }
    Ok(page)
}

struct Reader<'a> {
    started: Instant,
    service: &'a E3dModelService,
    file: &'a std::path::Path,
    fingerprint: &'a str,
    cancel: &'a CancelToken,
    pending: &'a mut Vec<(CacheKey, Arc<ViewReport>)>,
    sets: Option<SessionSets>,
    index: Option<&'a index::ChangeIndex>,
}

fn compare_references(
    file: &std::path::Path,
    a: u32,
    b: u32,
    sets: &mut SessionSets,
    old: &SideIndex,
    new: &SideIndex,
    scope: &[Key],
    report: &mut ViewReport,
    cancel: &CancelToken,
    started: Instant,
    cacheable: &mut bool,
) -> Result<(), Error> {
    let window = e3d_model::increment::collect_window(file, a, b)
        .map_err(|e| Error::new("INDEX_DIFF_FAILED", e))?;
    let (base, target) = (sets.at(a)?, sets.at(b)?);
    let changes = window.diff.changes.iter().filter_map(|candidate| {
        if cancel.is_cancelled() {
            return Some(Err(Error::new("COMPUTATION_CANCELLED", "已取消查询")));
        }
        if started.elapsed() > COMPUTE_BUDGET {
            return Some(Err(Error::new(
                "COMPUTATION_TIMEOUT",
                "对比超时，请缩小时间范围",
            )));
        }
        let r = candidate.refno();
        let k = (r.word0, r.word1);
        let why = match candidate {
            IndexCandidate::Inserted { .. } => "新增参考号",
            IndexCandidate::Deleted { .. } => "删除参考号",
            IndexCandidate::Modified { .. } => match modified_impact(&base, &target, r, b) {
                Ok(None) => return None,
                Ok(Some(OperationImpact::Skip)) => "元数据变化",
                Ok(Some(OperationImpact::TransformOnly)) => "位置或方向变化",
                Ok(Some(OperationImpact::Regen)) => "构件内容变化",
                Err(_) => {
                    *cacheable = false;
                    "内容读取不完整，按修改保留"
                }
            },
        };
        Some(Ok((k, why.to_owned())))
    });
    by_reference(
        report,
        old,
        new,
        scope,
        &configured_delivery_unit_types(),
        changes,
    )?;
    Ok(())
}

impl Reader<'_> {
    fn pair(
        &mut self,
        q: &ViewQuery,
        mut report: ViewReport,
        window_warnings: Vec<String>,
    ) -> Result<ViewReport, Error> {
        let (a, b) = report
            .a
            .zip(report.b)
            .ok_or_else(|| invalid("缺少保存窗口"))?;
        let (started, service, file) = (self.started, self.service, self.file);
        let key = CacheKey::new(q, a, b, self.fingerprint);
        if self.cancel.is_cancelled() {
            return Err(Error::new("COMPUTATION_CANCELLED", "已取消查询"));
        }
        if q.view == View::Saves
            && !q.by_name
            && !q.by_unit
            && let Some(index) = self.index
        {
            match index.page(file, q, &report, self.cancel) {
                Ok(Some(page)) => return Ok(page),
                Ok(None) => log::debug!("变更索引尚未完成，按原算法读取 {} {a}..{b}", q.dbnum),
                Err(e) => log::warn!("变更索引不可用，按原算法读取 {} {a}..{b}: {e:#}", q.dbnum),
            }
            if self.cancel.is_cancelled() {
                return Err(Error::new("COMPUTATION_CANCELLED", "已取消查询"));
            }
        }
        if let Some(hit) = VIEWS.get(&key) {
            return Ok(hit.page(q, window_warnings));
        }
        let old = side_index(file, q.dbnum, a, &mut report.warnings)?;
        let new = side_index(file, q.dbnum, b, &mut report.warnings)?;
        let (scope, sites) = match resolve_sites(q, &old, &new) {
            Err(e) if q.view == View::Saves && e.code == "REFNO_NOT_FOUND" => return Ok(report),
            result => result?,
        };
        report.sites = sites;
        if !scope.is_empty()
            && scope
                .iter()
                .all(|k| old.header(*k).is_none() && new.header(*k).is_none())
        {
            if q.view == View::Net {
                report.warnings.extend(window_warnings);
                report
                    .warnings
                    .push("区间两端均未找到该节点，可切换到逐次保存查看中间变化".to_owned());
            }
            return Ok(report);
        }
        if self.sets.is_none() {
            self.sets = Some(SessionSets::open(service, q.dbnum)?);
        }
        let sets = self.sets.as_mut().expect("已打开保存数据");
        // 下面的表按固定两端缓存。时间、名称及视图回显只属于请求。
        report.name_contains = None;
        report.noun = None;
        report.change_type = None;
        report.all_history = false;
        report.view = View::Net;
        report.saves = None;
        let mut cacheable = report.warnings.is_empty();
        if q.by_name {
            let outcome = compare_sessions(
                file,
                sets,
                q.dbnum,
                a,
                b,
                &scope,
                &configured_name_rules(),
                &configured_pure_metadata(),
                &CurrentNames::new(service),
                &mut NameDiffStats::default(),
                &mut report.warnings,
                started,
            )?;
            cacheable &= report.warnings.is_empty() && !outcome.incomplete;
            let mut units = report.named(outcome);
            if q.by_unit {
                std::mem::swap(&mut report, &mut units);
            }
            if cacheable && q.view == View::Net {
                units.count();
                self.pending.push((key.other_unit_mode(), Arc::new(units)));
            }
        } else {
            compare_references(
                file,
                a,
                b,
                sets,
                &old,
                &new,
                &scope,
                &mut report,
                self.cancel,
                started,
                &mut cacheable,
            )?;
        }
        if started.elapsed() > COMPUTE_BUDGET {
            return Err(Error::new(
                "COMPUTATION_TIMEOUT",
                "对比超时，请缩小时间范围",
            ));
        }
        report.count();
        let page = report.page(q, window_warnings);
        if cacheable && (q.view == View::Net || page.next_cursor.is_some()) {
            self.pending.push((key, Arc::new(report)));
        }
        Ok(page)
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../tools/aios-probes/src/bin/db8000_two_delete_fixture/archive.rs"]
mod fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::name_diff::tests::{k, run_with, suite, unit_types};

    fn site_scope(q: &ViewQuery, a: &SideIndex, b: &SideIndex) -> Result<Vec<Key>, Error> {
        resolve_sites(q, a, b).map(|(roots, _)| roots)
    }

    #[test]
    fn db8000_view_matches_historical_site_and_respects_applied_watermark() {
        use crate::e3d_direct::direct_store::DbPin;
        use crate::model_domain::cata_closure::InMemoryCataLocator;
        let fixture_dir = std::env::var_os("AIOS_DB8000_TWO_DELETE_FIXTURE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete")
            });
        let extracted = fixture::verify_and_extract(&fixture_dir).unwrap();
        let file = extracted.path_for_role("parent_deleted").unwrap();
        let digest = fixture::sha256_file(&file).unwrap();
        let service = E3dModelService::from_source_files(
            vec![DbPin {
                dbnum: 8000,
                db_type: "DESI".into(),
                file: file.clone(),
                sesno: None,
            }],
            InMemoryCataLocator::from_parts(Default::default(), Default::default()),
            extracted.root.clone(),
        )
        .unwrap();
        let index = side_index(&file, 8000, 24, &mut vec![]).unwrap();
        let equi = (24384, 24778);
        let site = index
            .chain(equi)
            .into_iter()
            .find(|key| index.header(*key).is_some_and(|h| h.noun == "SITE"))
            .unwrap();
        let query = |by_name, by_unit| ViewQuery {
            dbnum: 8000,
            site: Some(key_text(site)),
            by_name,
            by_unit,
            ..Default::default()
        };
        for (by_name, by_unit) in [(false, false), (false, true), (true, false), (true, true)] {
            // 文件已保存到 26，应用水位只到 25。“最近一次”只能看 24 → 25。
            let report = read_view(query(by_name, by_unit), 25, &service).unwrap();
            assert_eq!((report.a, report.b), (Some(24), Some(25)));
            assert!(report.sites.iter().any(|s| s.refno == key_text(site)));
            if by_name || by_unit {
                assert!(
                    report
                        .items
                        .iter()
                        .any(|r| r.new_refno.as_deref() == Some("24384/24778")
                            && r.category == Category::Modified),
                    "{report:?}"
                );
            } else {
                assert!(
                    report
                        .items
                        .iter()
                        .any(|r| r.old_refno.as_deref() == Some("24384/24779")
                            && r.category == Category::Deleted),
                    "{report:?}"
                );
            }
        }
        let check_location = ViewQuery {
            dbnum: 8000,
            root_refno: Some(key_text(equi)),
            a: Some(24),
            b: Some(25),
            ..Default::default()
        };
        for (applied, expected) in [(25, None), (26, Some(false)), (25, None)] {
            let page = read_view(check_location.clone(), applied, &service).unwrap();
            let equipment = page
                .items
                .iter()
                .find(|r| r.new_refno.as_deref() == Some("24384/24778"))
                .unwrap();
            assert_eq!(equipment.can_locate, expected);
        }
        // 同一窗口翻页时即使水位已前进，也要比较原来的两个会话。
        let mut pinned = query(true, true);
        pinned.a = Some(24);
        pinned.b = Some(25);
        let report = read_view(pinned, 26, &service).unwrap();
        assert_eq!(
            (report.a, report.b, report.modified, report.deleted),
            (Some(24), Some(25), 1, 0)
        );
        let mut batch = query(true, true);
        batch.from = Some(26);
        batch.b = Some(26);
        assert_eq!(
            read_view(batch, 25, &service).unwrap_err().code,
            "SESSION_NOT_FOUND"
        );
        let report = read_view(query(true, true), 26, &service).unwrap();
        assert_eq!((report.a, report.b), (Some(25), Some(26)));
        assert!(
            report
                .items
                .iter()
                .any(|row| row.old_refno.as_deref() == Some("24384/24778")
                    && row.category == Category::Deleted),
            "{report:?}"
        );
        // 已算过 25 → 26，回退到 25 后不能借缓存读到 26。
        let mut rolled_back = query(true, true);
        rolled_back.a = Some(25);
        rolled_back.b = Some(26);
        assert_eq!(
            read_view(rolled_back, 25, &service).unwrap_err().code,
            "SESSION_NOT_FOUND"
        );
        // 两次保存分别删除子构件和父设备，不能按最后一棵树裁掉旧记录。
        let exact = ViewQuery {
            dbnum: 8000,
            root_refno: Some(key_text(equi)),
            a: Some(24),
            b: Some(26),
            view: View::Saves,
            limit: Some(1),
            ..Default::default()
        };
        let mut q = exact.clone();
        let mut rows = vec![];
        for _ in 0..12 {
            let page = read_view(q.clone(), 26, &service).unwrap();
            assert_eq!(page.root_refno.as_deref(), Some("24384/24778"));
            assert_eq!(page.view, View::Saves);
            let progress = page.saves.as_ref().unwrap();
            assert_eq!(progress.total, 2);
            assert_eq!(
                progress.groups.iter().map(|g| g.len).sum::<usize>(),
                page.items.len()
            );
            for (group, item) in progress.groups.iter().zip(&page.items) {
                rows.push((group.b, item.old_refno.clone(), item.category));
            }
            q.continuation = progress.continuation.clone();
            if q.continuation.is_none() {
                assert_eq!(progress.checked, 2);
                break;
            }
        }
        assert!(q.continuation.is_none());
        assert!(
            rows.contains(&(26, Some("24384/24778".into()), Category::Deleted)),
            "{rows:?}"
        );
        assert!(
            rows.contains(&(25, Some("24384/24779".into()), Category::Deleted)),
            "{rows:?}"
        );
        assert!(rows.windows(2).all(|p| p[0].0 >= p[1].0));
        let leaf = read_view(
            ViewQuery {
                root_refno: Some("24384/24779".into()),
                limit: None,
                ..exact.clone()
            },
            26,
            &service,
        )
        .unwrap();
        assert_eq!(leaf.items.len(), 1);
        assert_eq!(leaf.items[0].old_refno.as_deref(), Some("24384/24779"));
        // 同一保存有多条变化时，逐条翻页和一次读取的行序必须完全相同。
        let all = ViewQuery {
            limit: Some(100),
            ..exact.clone()
        };
        let mut all_rows = Vec::new();
        let mut read = all;
        loop {
            let page = read_view(read.clone(), 26, &service).unwrap();
            let saves = page.saves.as_ref().unwrap();
            let mut index = 0;
            for group in &saves.groups {
                for row in &page.items[index..index + group.len] {
                    all_rows.push((group.b, row.old_refno.clone(), row.category));
                }
                index += group.len;
            }
            assert_eq!(index, page.items.len());
            read.continuation = saves.continuation.clone();
            if read.continuation.is_none() {
                break;
            }
            assert!(all_rows.len() <= rows.len());
        }
        assert_eq!(rows, all_rows);
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            read_with_cancel(exact, 26, &service, &cancelled, None)
                .unwrap_err()
                .code,
            "COMPUTATION_CANCELLED"
        );
        assert_eq!(fixture::sha256_file(&file).unwrap(), digest);
    }

    /// 仓库已有的会话归档含整个 SITE 同名重建。这里选到分钟边界，和三端实际输入一致。
    #[test]
    fn rebuilt_site_hides_only_unchanged_pairs_and_keeps_resized_member_under_its_unit() {
        use crate::e3d_direct::direct_store::DbPin;
        use crate::model_domain::cata_closure::InMemoryCataLocator;
        use chrono::{Local, TimeZone};
        use std::fs::File;
        use std::path::Path;

        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sessions/ams8000-room-structure-chain");
        let manifest: serde_json::Value =
            serde_json::from_reader(File::open(dir.join("manifest.json")).unwrap()).unwrap();
        let zip_path = dir.join(manifest["archive"]["path"].as_str().unwrap());
        assert_eq!(
            fixture::sha256_file(&zip_path).unwrap(),
            manifest["archive"]["sha256"]
        );
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("ams8000_0001");
        let mut archive = zip::ZipArchive::new(File::open(zip_path).unwrap()).unwrap();
        let mut db = archive.by_name("final/ams8000_0001").unwrap();
        assert_eq!(db.size(), manifest["final"]["bytes"].as_u64().unwrap());
        std::io::copy(&mut db, &mut File::create(&file).unwrap()).unwrap();
        assert_eq!(
            fixture::sha256_file(&file).unwrap(),
            manifest["final"]["sha256"]
        );
        let service = E3dModelService::from_source_files(
            vec![DbPin {
                dbnum: 8000,
                db_type: "DESI".into(),
                file,
                sesno: None,
            }],
            InMemoryCataLocator::from_parts(Default::default(), Default::default()),
            temp.path().to_owned(),
        )
        .unwrap();
        // 查询边界与 SessionStamp::local_time 一样，按本地时区解释会话页的 DATE 字段。
        let query = |by_name, by_unit| ViewQuery {
            dbnum: 8000,
            site: Some("/AIOS-SUITE-8000".into()),
            since: Some(
                Local
                    .with_ymd_and_hms(2026, 10, 28, 18, 34, 0)
                    .single()
                    .unwrap()
                    .fixed_offset(),
            ),
            until: Some(
                Local
                    .with_ymd_and_hms(2026, 11, 4, 16, 25, 0)
                    .single()
                    .unwrap()
                    .fixed_offset(),
            ),
            by_name,
            by_unit,
            limit: Some(500),
            ..Default::default()
        };
        let raw = read_view(query(false, false), 1945, &service).unwrap();
        assert_eq!((raw.a, raw.b), (Some(999), Some(1945)));
        assert_eq!(
            raw.sites
                .iter()
                .filter(|s| s.name == "/AIOS-SUITE-8000")
                .count(),
            2
        );
        let paired: Vec<_> = raw
            .sites
            .iter()
            .filter(|s| s.name == "/AIOS-SUITE-8000")
            .filter_map(|s| Some((s.paired_refno.as_deref()?, s.refno.as_str())))
            .collect();
        assert_eq!(paired, [("24384/27897", "24384/103641")]);
        // 精确选一个 SITE 节点只能命中该侧，按名称应覆盖两端，不能只取同名的第一个根。
        assert_eq!((raw.added, raw.modified, raw.deleted), (188, 0, 160));
        for (root, added, deleted) in [("24384/27897", 0, 160), ("24384/103641", 188, 0)] {
            let mut selected = query(false, false);
            selected.site = Some(root.into());
            let single = read_view(selected, 1945, &service).unwrap();
            assert_eq!(
                (single.added, single.modified, single.deleted),
                (added, 0, deleted)
            );
        }
        let by_name = read_view(query(true, false), 1945, &service).unwrap();
        let units = read_view(query(true, true), 1945, &service).unwrap();
        for name in ["/AIOS-SUITE-EQ-B", "/AIOS-SUITE-BOX-A1"] {
            let kinds = raw
                .items
                .iter()
                .filter(|r| r.name == name)
                .map(|r| r.category)
                .collect::<Vec<_>>();
            assert_eq!(kinds, [Category::Deleted, Category::Added]);
        }
        assert!(by_name.hidden_renumbered > 0 && units.hidden_renumbered > 0);
        for report in [&by_name, &units] {
            assert_eq!(report.items.len(), report.total);
            assert!(!report.items.iter().any(|r| r.name == "/AIOS-SUITE-EQ-B"));
            assert_eq!(
                report
                    .items
                    .iter()
                    .map(|r| (&r.name, &r.noun))
                    .collect::<BTreeSet<_>>()
                    .len(),
                report.total
            );
        }
        let resized = by_name
            .items
            .iter()
            .find(|r| r.name == "/AIOS-SUITE-BOX-A1")
            .unwrap();
        assert_eq!(resized.category, Category::Modified);
        assert_eq!(resized.old_refno.as_deref(), Some("24384/27900"));
        assert_eq!(resized.new_refno.as_deref(), Some("24384/110498"));
        assert!(
            resized
                .reasons
                .iter()
                .any(|s| s.contains("XLEN") && s.contains("1600") && s.contains("2000"))
        );
        let parent = units
            .items
            .iter()
            .find(|r| r.name == "/AIOS-SUITE-EQ-A")
            .unwrap();
        assert_eq!(parent.category, Category::Modified);
        assert!(
            parent
                .reasons
                .iter()
                .any(|s| s.contains("BOX-A1") && s.contains("XLEN"))
        );
        assert!(!units.items.iter().any(|r| r.name == resized.name));

        // 同名重建后，分支 HPOS 和它的有名成员 POS 都只有一个 f64 步长的尾差。
        let branch = "/AIOS-SUITE-PIPE-P-BRAN-5";
        let child = format!("{branch}-P1");
        assert_eq!(
            (units.total, units.modified, units.hidden_renumbered),
            (12, 4, 21)
        );
        assert_eq!(units.hidden_coordinate_roundoff, None);
        let mut filtered = query(true, true);
        filtered.ignore_coordinate_roundoff = true;
        filtered.limit = Some(10);
        let first = read_view(filtered, 1945, &service).unwrap();
        assert_eq!(
            (first.total, first.added, first.modified, first.deleted),
            (11, 8, 3, 0)
        );
        assert_eq!(first.hidden_coordinate_roundoff, Some(1));
        assert_eq!((first.hidden_renumbered, first.unassigned), (21, 41));
        assert_eq!(first.next_cursor, Some(10));
        let last = read_view(
            ViewQuery {
                dbnum: 8000,
                a: first.a,
                b: first.b,
                site: query(true, true).site,
                by_name: true,
                by_unit: true,
                ignore_coordinate_roundoff: true,
                cursor: 10,
                limit: Some(10),
                ..Default::default()
            },
            1945,
            &service,
        )
        .unwrap();
        assert_eq!(
            (
                last.items.len(),
                last.next_cursor,
                last.hidden_coordinate_roundoff
            ),
            (1, None, Some(1))
        );
        let exact = read_view(query(true, true), 1945, &service).unwrap();
        assert_eq!(
            serde_json::to_value(&exact).unwrap(),
            serde_json::to_value(&units).unwrap()
        );
        let kept: Vec<_> = first.items.iter().chain(&last.items).collect();
        let expected: Vec<_> = exact.items.iter().filter(|r| r.name != branch).collect();
        assert_eq!(
            serde_json::to_value(kept).unwrap(),
            serde_json::to_value(expected).unwrap()
        );

        let mut details = query(true, false);
        details.ignore_coordinate_roundoff = true;
        let details = read_view(details, 1945, &service).unwrap();
        assert_eq!(details.hidden_coordinate_roundoff, Some(2));
        assert_eq!(details.total + 2, by_name.total);
        assert_eq!(details.hidden_renumbered, by_name.hidden_renumbered);
        assert!(
            !details
                .items
                .iter()
                .any(|r| r.name == branch || r.name == child)
        );
        let mut invalid = query(false, true);
        invalid.ignore_coordinate_roundoff = true;
        assert_eq!(
            read_view(invalid, 1945, &service).unwrap_err().code,
            "INVALID_VERSION_PAIR"
        );
    }

    #[test]
    fn paging_does_not_mutate_the_full_table_or_reuse_window_warnings() {
        let a = suite();
        let mut b = a.clone();
        b.set(11, "XLEN", "118").set(33, "SPRE", "/MODIFIED");
        let mut table = ViewReport::default();
        let mut units = table.named(run_with(&a, &b, None, &[]));
        table.count();
        units.count();
        assert!(table.by_name && !table.by_unit && units.by_name && units.by_unit);
        assert_eq!(units.modified, 2);
        let mut q = ViewQuery {
            limit: Some(1),
            ..Default::default()
        };
        let first = table.page(&q, vec!["时间提示".into()]);
        assert_eq!(first.warnings[0], "时间提示");
        q.cursor = first.next_cursor.unwrap();
        let second = table.page(&q, vec![]);
        assert_eq!(second.warnings, table.warnings);
        assert_eq!(second.total, first.total);
        assert_ne!(first.items[0].name, second.items[0].name);
        q.cursor = usize::MAX;
        let end = table.page(&q, vec![]);
        assert!(end.items.is_empty() && end.next_cursor.is_none());
        assert_eq!(table.items.len(), table.total);
    }

    fn chain() -> Vec<SessionStamp> {
        [3, 7, 10, 13]
            .into_iter()
            .enumerate()
            .map(|(i, sesno)| SessionStamp {
                sesno,
                stamp_words: [2026, 12, 16 * 24 + 9, i as u32 * 60, 0],
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn time_is_half_open_and_baseline_is_previous_save_even_across_gaps() {
        let c = chain();
        let mut q = ViewQuery {
            since: Some(c[1].local_time().unwrap().fixed_offset()),
            until: Some(c[3].local_time().unwrap().fixed_offset()),
            ..Default::default()
        };
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), Some((0, 2)));
        q.since = q.until;
        assert!(bounds(&c, &q, &mut vec![]).is_err());
        q.until = None;
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), Some((2, 3)));
        q.since = Some(q.since.unwrap() + chrono::Duration::seconds(1));
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), None);
        q.since = None;
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), Some((2, 3)));
        q.from = Some(4);
        q.b = Some(7);
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), Some((0, 1)));
        q.a = Some(3);
        assert!(bounds(&c, &q, &mut vec![]).is_err());
    }

    #[test]
    fn no_matching_save_is_distinct_from_an_empty_comparison() {
        let c = chain();
        let mut warnings = vec![];
        let q = ViewQuery {
            until: Some(c[1].local_time().unwrap().fixed_offset()),
            ..Default::default()
        };
        assert_eq!(bounds(&c, &q, &mut warnings).unwrap(), None);
        assert!(warnings.iter().any(|w| w.contains("首次保存")));
        assert_eq!(
            bounds(&c[..1], &ViewQuery::default(), &mut vec![]).unwrap(),
            None
        );
        let mut empty = ViewReport {
            a: Some(3),
            b: Some(7),
            ..Default::default()
        };
        empty.named(run_with(&suite(), &suite(), None, &[]));
        empty.count();
        assert_eq!(
            (empty.a, empty.b, empty.total, empty.next_cursor),
            (Some(3), Some(7), 0, None)
        );
        for bad in [
            ViewQuery {
                a: Some(7),
                b: Some(3),
                ..Default::default()
            },
            ViewQuery {
                from: Some(7),
                ..Default::default()
            },
            ViewQuery {
                b: Some(10),
                ..Default::default()
            },
            ViewQuery {
                since: q.until,
                a: Some(3),
                b: Some(7),
                ..Default::default()
            },
        ] {
            assert_eq!(
                bounds(&c, &bad, &mut vec![]).unwrap_err().code,
                "INVALID_VERSION_PAIR"
            );
        }
    }

    #[test]
    fn name_filter_preserves_rename_and_type_change_but_never_guesses_between_duplicates() {
        let a = suite();
        let mut b = suite();
        b.rename(20, Some("/EQ-RENAMED"));
        b.remove(11)
            .add(12, "CYLI", Some(10), Some("/AIOS-SUITE-BOX-A1"), &[]);
        b.add(40, "VALV", Some(31), Some("/AIOS-SUITE-V1"), &[]);
        let mut report = ViewReport {
            by_name: true,
            ..Default::default()
        };
        report.named(run_with(&a, &b, None, &[]));
        report.count();
        let actions = |name: &str| {
            report
                .items
                .iter()
                .filter(|r| r.name == name)
                .map(|r| r.category)
                .collect::<Vec<_>>()
        };
        assert_eq!(actions("/AIOS-SUITE-EQ-B"), [Category::Deleted]);
        assert_eq!(actions("/EQ-RENAMED"), [Category::Added]);
        assert_eq!(
            actions("/AIOS-SUITE-BOX-A1"),
            [Category::Deleted, Category::Added]
        );
        assert!(actions("/AIOS-SUITE-V1").is_empty());
        assert!(report.warnings.iter().any(|w| w.contains("/AIOS-SUITE-V1")));
        assert_eq!(
            report.total,
            report.added + report.deleted + report.modified
        );
        let units = ViewReport::default().named(run_with(&a, &b, None, &[]));
        let renamed = units
            .items
            .iter()
            .find(|r| r.name == "/EQ-RENAMED")
            .unwrap();
        assert!(renamed.reasons.iter().any(|s| s.contains("改名")));
    }

    #[test]
    fn moving_out_of_site_into_an_ambiguous_name_never_fakes_a_delete_or_an_add() {
        let mut a = suite();
        a.add(90, "SITE", None, Some("/S2"), &[])
            .add(91, "EQUI", Some(90), Some("/EQ2"), &[]);
        let mut b = a.clone();
        let name = "/AIOS-SUITE-BOX-A1";
        b.move_to(11, 91).add(92, "BOX", Some(91), Some(name), &[]);
        for (before, after, side) in [(&a, &b, "目标侧"), (&b, &a, "基准侧")] {
            let mut report = ViewReport::default();
            report.named(run_with(before, after, None, &[k(1)]));
            assert!(report.items.iter().all(|row| row.name != name));
            assert!(
                report
                    .warnings
                    .iter()
                    .any(|w| w.contains(side) && w.contains(name))
            );
        }
        // 只在另一个 SITE 出现的重名不能污染本次结果。
        b.remove(11).add(93, "BOX", Some(91), Some(name), &[]);
        assert!(run_with(&b, &b, None, &[k(1)]).duplicates.is_empty());
    }

    #[test]
    fn site_name_is_exact_and_ambiguous_matches_require_a_reference() {
        let mut a = suite();
        a.add(90, "SITE", None, Some("/AIOS-SUITE-SITE"), &[]);
        let index = a.index(3);
        let mut q = ViewQuery {
            dbnum: 8000,
            site: Some("/AIOS-SUITE-SITE".into()),
            ..Default::default()
        };
        assert_eq!(
            site_scope(&q, &index, &index).unwrap_err().code,
            "INVALID_REFNO"
        );
        q.site = Some("/AIOS-SUITE".into());
        assert_eq!(
            site_scope(&q, &index, &index).unwrap_err().code,
            "REFNO_NOT_FOUND"
        );
        let (_, choices) = resolve_sites(&ViewQuery::default(), &suite().index(1), &index).unwrap();
        assert!(choices.iter().all(|s| s.paired_refno.is_none()));
        q.site = Some("8000_90".into());
        assert_eq!(site_scope(&q, &index, &index).unwrap(), [k(90)]);
    }

    #[test]
    fn missing_time_must_not_silently_join_discrete_windows() {
        let mut c = chain();
        let q = ViewQuery {
            since: Some(c[1].local_time().unwrap().fixed_offset()),
            ..Default::default()
        };
        c[2].stamp_words = [0; 5];
        assert!(bounds(&c, &q, &mut vec![]).is_err());
        for s in &mut c {
            s.stamp_words = [0; 5];
        }
        assert_eq!(
            bounds(&c, &q, &mut vec![]).unwrap_err().code,
            "SESSION_TIME_UNAVAILABLE"
        );
    }

    #[test]
    fn historical_site_keeps_deleted_elements_and_moves_and_checks_db() {
        let mut a = suite();
        a.add(90, "SITE", None, Some("/NEW"), &[])
            .add(91, "EQUI", Some(90), Some("/OTHER"), &[]);
        let mut b = a.clone();
        b.move_to(11, 91).remove(20);
        let (a, b) = (a.index(3), b.index(13));
        let mut q = ViewQuery {
            dbnum: 8000,
            site: Some("/AIOS-SUITE-SITE".into()),
            ..Default::default()
        };
        let scope = site_scope(&q, &a, &b).unwrap();
        assert_eq!(scope, vec![k(1)]);
        let mut report = ViewReport {
            by_unit: true,
            ..Default::default()
        };
        by_reference(
            &mut report,
            &a,
            &b,
            &scope,
            &unit_types(),
            [11, 20, 21, 91, 2].map(|n| Ok((k(n), "变化".into()))),
        )
        .unwrap();
        report.count();
        assert_eq!(
            (
                report.total,
                report.modified,
                report.deleted,
                report.unassigned
            ),
            (2, 1, 1, 1)
        );
        assert_eq!(report.items[1].old_refno.as_deref(), Some("8000/20"));
        assert_eq!(report.items[1].new_refno, None);
        q.site = Some("8000/90".into());
        let mut report = ViewReport::default();
        by_reference(
            &mut report,
            &a,
            &b,
            &site_scope(&q, &a, &b).unwrap(),
            &unit_types(),
            [Ok((k(11), "改挂".into()))],
        )
        .unwrap();
        assert_eq!(report.items.len(), 1);
        q.dbnum = 7999;
        assert!(site_scope(&q, &a, &b).is_err());
        q.dbnum = 8000;
        q.site = Some("8000/11".into());
        assert!(site_scope(&q, &a, &b).is_err());
    }

    #[test]
    fn site_rename_and_transfer_use_both_historical_sides() {
        let mut a = suite();
        a.add(90, "SITE", None, Some("/S2"), &[])
            .add(91, "EQUI", Some(90), Some("/EQ2"), &[]);
        let mut b = a.clone();
        b.rename(1, Some("/NEW-S1")).move_to(11, 91);
        let (_, choices) = resolve_sites(&ViewQuery::default(), &a.index(3), &b.index(13)).unwrap();
        let renamed = choices.iter().find(|s| s.name == "/NEW-S1").unwrap();
        assert_eq!(renamed.previous_name.as_deref(), Some("/AIOS-SUITE-SITE"));
        assert!(renamed.paired_refno.is_none());
        for (site, expected) in [("/AIOS-SUITE-SITE", 1), ("/NEW-S1", 1), ("/S2", 90)] {
            let q = ViewQuery {
                dbnum: 8000,
                site: Some(site.into()),
                ..Default::default()
            };
            let scope = site_scope(&q, &a.index(3), &b.index(13)).unwrap();
            assert_eq!(scope, [k(expected)]);
            let mut report = ViewReport::default();
            report.named(run_with(&a, &b, None, &scope));
            assert!(
                report
                    .items
                    .iter()
                    .any(|r| r.name == "/AIOS-SUITE-BOX-A1" && r.category == Category::Modified)
            );
            let units = ViewReport::default().named(run_with(&a, &b, None, &scope));
            assert_eq!(units.items.len(), 1);
            assert_eq!(
                units.items[0].name,
                if expected == 1 {
                    "/AIOS-SUITE-EQ-A"
                } else {
                    "/EQ2"
                }
            );
            assert!(
                units.items[0]
                    .reasons
                    .iter()
                    .any(|s| s.contains(if expected == 1 { "移出" } else { "移入" }))
            );
        }
    }

    #[test]
    fn by_name_hides_renumber_only_and_keeps_one_modified_before_paging() {
        let a = suite();
        let mut b = suite();
        b.remove(11).add(
            12,
            "BOX",
            Some(10),
            Some("/AIOS-SUITE-BOX-A1"),
            &[("XLEN", "100"), ("YLEN", "200")],
        );
        let mut report = ViewReport::default();
        let unit_report = report.named(run_with(&a, &b, None, &[]));
        assert!(unit_report.items.is_empty());
        assert_eq!(report.hidden_renumbered, 1);
        assert!(report.items.is_empty());
        b.set(12, "XLEN", "110").set(33, "SPRE", "/OTHER");
        let mut report = ViewReport::default();
        let units = report.named(run_with(&a, &b, None, &[]));
        assert_eq!(
            report
                .items
                .iter()
                .filter(|r| r.name == "/AIOS-SUITE-BOX-A1")
                .count(),
            1
        );
        let first = &report.items[0];
        assert_eq!(
            (
                first.category,
                first.old_refno.as_deref(),
                first.new_refno.as_deref()
            ),
            (Category::Modified, Some("8000/11"), Some("8000/12"))
        );
        report.count();
        let report = report.page(
            &ViewQuery {
                limit: Some(1),
                ..Default::default()
            },
            vec![],
        );
        assert_eq!((report.items.len(), report.next_cursor), (1, Some(1)));
        assert_eq!(report.modified, report.total);
        assert_eq!(units.items.len(), 2);
        assert!(units.items.iter().all(|u| !u.reasons.is_empty()));
    }
    #[test]
    fn node_scope_and_name_matching_precede_pagination() {
        let old = suite();
        let mut new = old.clone();
        new.rename(11, Some("/阀门-ABC")).remove(20);
        let old = old.index(3);
        let new = new.index(13);
        let mut q = ViewQuery {
            dbnum: 8000,
            root_refno: Some("8000_10".into()),
            ..Default::default()
        };
        q.normalize().unwrap();
        assert_eq!(q.root_refno.as_deref(), Some("8000/10"));
        let (scope, _) = resolve_sites(&q, &old, &new).unwrap();
        assert_eq!(scope, vec![k(10)]);
        let mut table = ViewReport::default();
        by_reference(
            &mut table,
            &old,
            &new,
            &scope,
            &unit_types(),
            [10, 11, 20].map(|n| Ok((k(n), "变化".to_owned()))),
        )
        .unwrap();
        table.count();
        assert_eq!(table.total, 2);
        let renamed = table.items.pop().unwrap();
        for _ in 0..104 {
            table.items.push(table.items[0].clone());
        }
        table.items.push(renamed);
        table.count();
        for term in ["  阀门-abc ", "box-A1"] {
            q.name_contains = Some(term.into());
            q.normalize().unwrap();
            let page = table.page(&q, vec![]);
            assert_eq!((page.total, page.modified, page.next_cursor), (1, 1, None));
            assert_eq!(page.items[0].name, "/阀门-ABC");
            assert_eq!(
                page.items[0].renamed_from.as_deref(),
                Some("/AIOS-SUITE-BOX-A1")
            );
        }
        q.name_contains = Some("变化".to_owned());
        assert_eq!(table.page(&q, vec![]).total, 0);
        q.name_contains = None;
        assert_eq!(table.page(&q, vec![]).next_cursor, Some(100));
        q.site = Some("/A".into());
        assert!(q.normalize().is_err());
        q.site = None;
        q.dbnum = 7999;
        assert_eq!(q.normalize().unwrap_err().code, "INVALID_REFNO");
    }

    #[test]
    fn full_history_uses_chain_and_rejects_mixed_windows() {
        let c = chain();
        let mut q = ViewQuery {
            all_history: true,
            ..Default::default()
        };
        assert_eq!(bounds(&c, &q, &mut vec![]).unwrap(), Some((0, 3)));
        assert_eq!(bounds(&c[..1], &q, &mut vec![]).unwrap(), None);
        q.since = c[2].local_time().map(|t| t.fixed_offset());
        assert!(bounds(&c, &q, &mut vec![]).is_err());
        q.continuation = Some("bad".into());
        assert!(q.normalize().is_err());
    }
}

#[cfg(test)]
#[test]
fn combined_filters_are_applied_before_paging() {
    let mut all = ViewReport::default();
    for (id, name, noun, category) in [
        (1, "/PUMP-A", "PIPE", Category::Modified),
        (2, "/PUMP-B", "EQUI", Category::Added),
        (3, "/RENAMED", "EQUI", Category::Modified),
        (4, "/PUMP-C", "EQUI", Category::Modified),
    ] {
        all.items.push(Item {
            category,
            name: name.into(),
            noun: noun.into(),
            reasons: vec![],
            new_refno: Some(format!("24384/{id}")),
            old_refno: None,
            renamed_from: (id == 3).then(|| "/PUMP-OLD".into()),
            renamed_to: None,
            can_locate: None,
        });
    }
    all.count();
    let mut q = ViewQuery {
        name_contains: Some("  pump ".into()),
        noun: Some(" equi ".into()),
        change_type: Some(ChangeType::Modified),
        limit: Some(1),
        ..Default::default()
    };
    q.normalize().unwrap();
    let first = all.page(&q, vec![]);
    assert_eq!(
        (first.total, first.added, first.modified, first.deleted),
        (2, 0, 2, 0)
    );
    assert_eq!(first.items[0].name, "/RENAMED");
    q.cursor = first.next_cursor.unwrap();
    let second = all.page(&q, vec![]);
    assert_eq!(second.items[0].name, "/PUMP-C");
    assert!(second.next_cursor.is_none());
    assert_eq!(all.page(&ViewQuery::default(), vec![]).total, 4);
    q.noun = Some("bad noun".into());
    assert!(q.normalize().is_err());
}
