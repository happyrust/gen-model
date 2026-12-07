//! 房间触发的纯判据：窗口规划器看变更集，判断要不要排一条整库房间归属重算（`RoomOnly`）。
//! 自 `fast_model::room_sync::room_recompute` 迁出（plan 2026-12-07 dissolve-data-interface 5.3）：规划器在模型域，不能向上引用房间域。

use std::collections::BTreeSet;

use e3d_io::refno::RefNo;

use crate::model_domain::model_update_plan::{ModelWorkAction, ModelWorkItem};

/// 房间定义族：房间节点（FRMW / SBFR）、`project_hd` 的容器（CWALL / CFLOOR）、面板本体（PANE）。
/// 与 `room_topology::RoomHierarchy` 两种口径的并集——按 noun 判，不分口径：不在本项目层级里的
/// noun 在本项目的文件里本来就不出现。
pub(crate) const ROOM_DEFINITION_NOUNS: [&str; 5] = ["PANE", "FRMW", "SBFR", "CWALL", "CFLOOR"];

/// 判断给定 `noun` 是否属于房间定义族（内置 5 类或运行期 `RoomHierarchy` 自定义房间节点类型）。
pub(crate) fn is_room_definition_noun(noun: &str, configured_room_noun: Option<&str>) -> bool {
    let trimmed = noun.trim();
    if ROOM_DEFINITION_NOUNS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(trimmed))
    {
        return true;
    }
    configured_room_noun
        .map(str::trim)
        .filter(|custom| !custom.is_empty())
        .is_some_and(|custom| custom.eq_ignore_ascii_case(trimmed))
}

/// 变更集里碰到房间定义族的元素了没有。`Some(原因)` 点名前几个 `noun refno（改动种类）`；
/// `None` = 这一窗一个都没碰。`Unresolved`（连是什么都读不出）的条目不算——它的 noun 是 `"?"`。
pub(crate) fn room_definition_change(entries: &[e3d_model::ledger::LedgerEntry]) -> Option<String> {
    room_definition_change_excluding_cache_stamps(entries, &BTreeSet::new())
}

/// [`room_definition_change`] 的去戳变体：同一元素的改动若已由元数据门全集判为纯缓存戳
/// (`NoModelTier::CacheStamp`：`CACHID` / `SPAMAP`) 且条目类型为 `AttributesModified`，
/// 则不触发 `RoomOnly` 整库重算；`MetadataOnly`（如房间 `NAME` 改名）、`UnreadAttribute`
/// 以及所有结构性变更均照常触发。
pub(crate) fn room_definition_change_excluding_cache_stamps(
    entries: &[e3d_model::ledger::LedgerEntry],
    cache_stamp_refnos: &BTreeSet<(u32, u32)>,
) -> Option<String> {
    room_definition_change_excluding_cache_stamps_with_room_noun(entries, cache_stamp_refnos, None)
}

/// 带可选自定义房间节点类型的去戳变体，使自定义 `RoomHierarchy` 也能命中 `RoomOnly` 规划触发。
pub(crate) fn room_definition_change_excluding_cache_stamps_with_room_noun(
    entries: &[e3d_model::ledger::LedgerEntry],
    cache_stamp_refnos: &BTreeSet<(u32, u32)>,
    configured_room_noun: Option<&str>,
) -> Option<String> {
    let hits: Vec<&e3d_model::ledger::LedgerEntry> = entries
        .iter()
        .filter(|entry| entry.kind != e3d_model::ledger::ChangeKind::Unresolved)
        .filter(|entry| is_room_definition_noun(&entry.noun, configured_room_noun))
        .filter(|entry| {
            !(entry.kind == e3d_model::ledger::ChangeKind::AttributesModified
                && cache_stamp_refnos.contains(&(entry.refno.word0, entry.refno.word1)))
        })
        .collect();
    if hits.is_empty() {
        return None;
    }
    let sample = hits
        .iter()
        .take(5)
        .map(|entry| {
            format!(
                "{} {}（{}）",
                entry.noun.to_ascii_uppercase(),
                entry.refno,
                entry.kind.label()
            )
        })
        .collect::<Vec<_>>()
        .join("、");
    Some(if hits.len() > 5 {
        format!("{} 个房间定义族元素变了，例如 {sample}", hits.len())
    } else {
        format!("{} 个房间定义族元素变了：{sample}", hits.len())
    })
}

/// 补充检查 `TypeChanged` 元素在 S 端（`base`）的原类型：
/// 当房间定义族成员（例如 `PANE`）改型为非房间类型时，账本 `entry.noun` 只记录了目标新类型，
/// 仍需依据基线旧类型触发一次 `RoomOnly` 整库重算，消除旧房间边残留。
pub(crate) fn room_definition_change_from_base_nouns(entries: &[(RefNo, String)]) -> Option<String> {
    room_definition_change_from_base_nouns_with_room_noun(entries, None)
}

/// 带可选自定义房间节点类型的 S 端改型前类型判定。
pub(crate) fn room_definition_change_from_base_nouns_with_room_noun(
    entries: &[(RefNo, String)],
    configured_room_noun: Option<&str>,
) -> Option<String> {
    let hits: Vec<&(RefNo, String)> = entries
        .iter()
        .filter(|(_, noun)| is_room_definition_noun(noun, configured_room_noun))
        .collect();
    if hits.is_empty() {
        return None;
    }
    let sample = hits
        .iter()
        .take(5)
        .map(|(refno, noun)| format!("{} {}（原类型改型）", noun.to_ascii_uppercase(), refno))
        .collect::<Vec<_>>()
        .join("、");
    Some(if hits.len() > 5 {
        format!("{} 个房间定义族元素改型，例如 {sample}", hits.len())
    } else {
        format!("{} 个房间定义族元素改型：{sample}", hits.len())
    })
}

/// `PANE` 下属几何子节点（如 `PLOO` / `PAVE` / `PLOPEN` / `NBOX`）发生变化时的 `RoomOnly` 触发说明。
pub(crate) fn room_definition_change_from_panel_descendants(
    entries: &[(RefNo, String, RefNo)],
) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let sample = entries
        .iter()
        .take(5)
        .map(|(child, noun, panel)| {
            format!("{} {}（所属面板 {}）", noun.to_ascii_uppercase(), child, panel)
        })
        .collect::<Vec<_>>()
        .join("、");
    Some(if entries.len() > 5 {
        format!("{} 个面板几何子元素变了，例如 {sample}", entries.len())
    } else {
        format!("{} 个面板几何子元素变了：{sample}", entries.len())
    })
}

/// 本库这一窗的 `RoomOnly` 工作项：`target_refno = dbnum=<n>`（不是根，一窗最多一条）。
pub(crate) fn room_only_work_item(dbnum: u32, db_type: &str, end_sesno: i32) -> ModelWorkItem {
    ModelWorkItem {
        dbnum,
        db_type: db_type.to_string(),
        source_end_sesno: end_sesno,
        action: ModelWorkAction::RoomOnly,
        target_refno: format!("dbnum={dbnum}"),
        noun: String::new(),
    }
}
