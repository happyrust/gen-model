//! 稳态增量窗口 S→T 的模型面选根：`roots_S ∪ roots_T` 与 `touches_roots`
//! （ADR-056 P2-1 / D3 / D9 / N7）。
//! 输入只有两类：**文件**（e3d-io `DbSet@S` / `DbSet@T`、e3d-model `plan_update` 的
//! 一行 `gen_root` 也不读（ADR-079）：`S` 是这扇窗的**模型左端**——数据窗左端与库上
//! `roots_S ∩ roots_T` 全部进 `regen`（「全部根过期」的行为），[`WindowRootPlan::degraded`]
//! 记原因，回执字段 `credential_advance_degraded`。`lazy` 在退化时也不动——没生成过的根

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use aios_core::RefnoEnum;
use anyhow::Context;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use e3d_model::element_diff::ElementDiff;
use e3d_model::increment::{
    AffectedClosure, IncrementReport, NoModelTier, PlanLimits, UpdatePlan, collect_window,
    plan_update, plan_update_with,
};
use e3d_model::ledger::{ChangeKind, ChangeLedger, Disposition};

use crate::data_interface::e3d_collector::open_pinned_set;
use crate::data_interface::generation_root::{
    GenerationRoot, GenerationRootKind, enumerate_from_seeds, enumerate_generation_roots,
    enumerate_generation_roots_in_subtree, is_coarse_hierarchy_noun, is_delivery_unit_noun,
    normalized_noun, noun_is_significant, refno_from_e3d, refno_to_e3d, subtree_element_from_set,
};
use crate::data_interface::manual_update::DeliveryUnitSummary;
use crate::data_interface::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
use crate::data_interface::rigid_motion::{
    CandidateKind, TransformClassification, TransformUnit, WindowCandidate,
    classify_transform_roots,
};
use crate::fast_model::e3d_model_service::{SourceIndex, scan_index, scan_index_cached};

/// 候选数占索引键数的比例超过它就不信闭包、全部持久根按过期重排（ADR-056 实施约束 5、审核 P1-1）。
pub const CREDENTIAL_ADVANCE_CANDIDATE_RATIO: f64 = 0.30;

/// `roots_S` 的元素：窗口左端 `S`（= 这个库的模型左端，ADR-092 D1）上的一个生成根，由 `DbSet@S` 枚举。
/// 并落库（ADR-060 D4 / ADR-079）。库里不再有逐根的行可读（`gen_root` 退役）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRoot {
    pub refno: RefnoEnum,
    pub noun: String,
}

impl From<&GenerationRoot> for PersistedRoot {
    fn from(root: &GenerationRoot) -> Self {
        Self {
            refno: root.root,
            noun: root.noun.clone(),
        }
    }
}

/// 一窗差分对候选根的波及情况——纯数据，由 [`WindowRootSources::impact`] 从 e3d-model
/// 的产物折出来，也可以在测试里手搓。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowImpact {
    /// `roots_S ∪ roots_T` 里落在祖先闭包中的根。
    pub touched: BTreeSet<RefnoEnum>,
    /// [`AffectedClosure::is_complete`]：有一条 owner 链读挂就是 `false`。
    pub closure_complete: bool,
    /// 设计侧反查（P4）判不了的原因：`Some` = 这一窗的引用者集合**未知**，不是空
    /// （`DesignReferenceCascade::degraded`）。开关关着时永远是 `None`。
    pub cascade_degraded: Option<String>,
    /// `plan_update` 连分类都做不了的候选数（`IncrementReport::unresolved`）。
    pub unresolved: usize,
    /// 索引差分候选数（`IncrementReport::candidates`）。
    pub candidates: usize,
    /// `candidates` 里**只有戳跳了**的候选数（`IncrementReport::cache_stamp`，Q6 第三档 [`NoModelTier::CacheStamp`]；
    /// 而这些候选去向 `NoModel`、不上卷、不级联，对闭包可不可信一个字都没说——ams7997 52→53 / 54→55 两窗
    pub cache_stamp: usize,
    /// target 端索引键总数（护栏分母）。
    pub index_keys: usize,
}

impl WindowImpact {
    /// 不能前移凭证的原因；`None` = 闭包可信、可以前移。
    /// 比例护栏是「超过」不是「达到」：空库（0 键 0 候选）不算退化。分子是**净候选数**
    pub fn degraded_reason(&self) -> Option<String> {
        let mut reasons = Vec::new();
        if !self.closure_complete {
            reasons.push("closure incomplete (an owner chain was unreadable)".to_string());
        }
        if self.unresolved > 0 {
            reasons.push(format!("unresolved={}", self.unresolved));
        }
        if let Some(reason) = &self.cascade_degraded {
            reasons.push(format!(
                "design-reference cascade could not answer: {reason}"
            ));
        }
        let limit = CREDENTIAL_ADVANCE_CANDIDATE_RATIO * self.index_keys as f64;
        let net_candidates = self.net_candidates();
        if net_candidates as f64 > limit {
            let stamp_note = if self.cache_stamp > 0 {
                format!(
                    " ({} indexed minus {} stamp-only)",
                    self.candidates, self.cache_stamp
                )
            } else {
                String::new()
            };
            reasons.push(format!(
                "too many candidates: {net_candidates}{stamp_note} > {:.0}% of {} index keys",
                CREDENTIAL_ADVANCE_CANDIDATE_RATIO * 100.0,
                self.index_keys
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }

    /// 比例护栏的分子：索引差分候选数减去只有戳跳了的候选数（[`Self::cache_stamp`]）。
    /// `cache_stamp ⊆ no_model ⊆ candidates`（e3d-model `IncrementReport::accounts_for` 钉），饱和减只是防御。
    pub fn net_candidates(&self) -> usize {
        self.candidates.saturating_sub(self.cache_stamp)
    }
}

/// 一窗选根的结果，见模块头的四个去向。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowRootPlan {
    pub regen: Vec<GenerationRoot>,
    pub delete: Vec<PersistedRoot>,
    pub advance: Vec<RefnoEnum>,
    pub lazy: Vec<GenerationRoot>,
    /// 放弃凭证前移的原因（`credential_advance_degraded`）。
    pub degraded: Option<String>,
}

impl WindowRootPlan {
    /// `RegenRoot` / `DeleteCleanup` 工作项，按 `(action, target)` 排序去重——与
    pub fn work_items(&self, dbnum: u32, db_type: &str, end_sesno: i32) -> Vec<ModelWorkItem> {
        let item = |action: ModelWorkAction, refno: RefnoEnum, noun: &str| ModelWorkItem {
            dbnum,
            db_type: db_type.to_string(),
            source_end_sesno: end_sesno,
            action,
            target_refno: refno.to_pdms_str(),
            noun: noun.to_string(),
        };
        let mut items: Vec<ModelWorkItem> = self
            .regen
            .iter()
            .map(|root| item(ModelWorkAction::RegenRoot, root.root, &root.noun))
            .chain(
                self.delete
                    .iter()
                    .map(|root| item(ModelWorkAction::DeleteCleanup, root.refno, &root.noun)),
            )
            .collect();
        items.sort_by_key(|item| (item.action, item.target_refno.clone()));
        items.dedup_by(|a, b| a.action == b.action && a.target_refno == b.target_refno);
        items
    }

    /// 折成数据尾事务要持久化的 [`ModelUpdatePlan`]：工作项 + 免重生成名单 + 退化告警。
    pub fn into_model_update_plan(
        self,
        dbnum: u32,
        db_type: &str,
        end_sesno: i32,
        base_roots: usize,
        mut warnings: Vec<String>,
    ) -> ModelUpdatePlan {
        let lazy_roots = Some(self.lazy.len() as u32);
        let work_items = self.work_items(dbnum, db_type, end_sesno);
        if let Some(reason) = &self.degraded {
            warnings.push(format!(
                "dbnum={dbnum}: credential_advance_degraded — {reason}; every persisted root \
                 that is still a root at {end_sesno} is regenerated instead of advanced"
            ));
        }
        ModelUpdatePlan {
            work_items,
            warnings,
            lazy_roots,
            base_roots: Some(base_roots as u32),
            credential_advance: self
                .advance
                .iter()
                .map(|refno| refno.to_pdms_str())
                .collect(),
            credential_advance_degraded: self.degraded,
            // 根集来自 `enumerate_generation_roots(DbSet@T)`，自身即 T 端存活证明：
            // 下游 `apply_one` 据此跳过 old-pdms-io 的存活复核（spec 035 T412）。
            window_planned: true,
            ..Default::default()
        }
    }
}

/// 纯函数：把候选根按波及情况分到四个去向。
pub fn plan_window_roots(
    roots_t: &[GenerationRoot],
    roots_s: &[PersistedRoot],
    impact: &WindowImpact,
) -> WindowRootPlan {
    let degraded = impact.degraded_reason();
    let at_target: BTreeSet<RefnoEnum> = roots_t.iter().map(|root| root.root).collect();
    let persisted: BTreeSet<RefnoEnum> = roots_s.iter().map(|root| root.refno).collect();
    let mut plan = WindowRootPlan {
        degraded: degraded.clone(),
        ..Default::default()
    };
    for root in roots_t {
        let touched = impact.touched.contains(&root.root);
        let was_persisted = persisted.contains(&root.root);
        if touched || (degraded.is_some() && was_persisted) {
            plan.regen.push(root.clone());
        } else if was_persisted {
            plan.advance.push(root.root);
        } else {
            plan.lazy.push(root.clone());
        }
    }
    plan.delete = roots_s
        .iter()
        .filter(|root| !at_target.contains(&root.refno))
        .cloned()
        .collect();
    plan
}

/// 覆盖账（`docs/plans/2026-09-15-delete-window-model-orphans-dev-plan.md` D3）：变更账本说要删的
/// 模型单元（e3d-model [`UpdatePlan::remove`]，几何挂在它身上的那一级——BOX / CYLI / FTUB…）里，
/// （09-15 S5 那四行孤儿：`gen_root` 里没有增量新建的 EQUI，`delete = ∅`、`regen = ∅` 而账本
/// `remove = {BOX}`，两个数并排躺在同一行日志里三天没人看见），或闭包 / 属主链读挂。哪一种都要在
pub fn uncovered_removed_units(
    removed: &[RemovedUnit],
    delete: &[PersistedRoot],
    regen: &[GenerationRoot],
) -> Vec<RefnoEnum> {
    let covering: BTreeSet<RefnoEnum> = delete
        .iter()
        .map(|root| root.refno)
        .chain(regen.iter().map(|root| root.root))
        .collect();
    removed
        .iter()
        .filter(|unit| {
            !covering.contains(&unit.refno)
                && !unit
                    .ancestors_s
                    .iter()
                    .any(|ancestor| covering.contains(ancestor))
        })
        .map(|unit| unit.refno)
        .collect()
}

/// [`uncovered_removed_units`] 非空时进窗口回执 `warnings` 的那一行。只点名、不判 `Partial`、
/// 不进 `/health`（计划 D4）：模型行残留不影响数据面正确性，它是单窗的账。点名最多前 12 个，
pub fn delete_coverage_gap_warning(
    dbnum: u32,
    gap: &[RefnoEnum],
    removed: &[RemovedUnit],
    roots_s: usize,
    roots_t: usize,
    delete: usize,
    regen: usize,
) -> String {
    const NAMED: usize = 12;
    let noun_of = |refno: &RefnoEnum| -> String {
        removed
            .iter()
            .find(|unit| unit.refno == *refno)
            .map(|unit| unit.noun.as_str())
            .filter(|noun| !noun.is_empty())
            .map(|noun| format!("{} {noun}", refno.to_pdms_str()))
            .unwrap_or_else(|| refno.to_pdms_str())
    };
    let mut named: Vec<String> = gap.iter().take(NAMED).map(noun_of).collect();
    if gap.len() > NAMED {
        named.push(format!("… (+{} more)", gap.len() - NAMED));
    }
    format!(
        "dbnum={dbnum}: delete-coverage gap — the change ledger removes {} model unit(s) that no \
         DeleteCleanup root and no RegenRoot covers: {}; their model rows are not cleaned by this \
         window (roots_S={roots_s} roots_T={roots_t} delete={delete} regen={regen} remove={})",
        gap.len(),
        named.join(", "),
        removed.len()
    )
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UncoveredRemovedResolution {
    pub promoted_live_roots: Vec<RefnoEnum>,
    pub scheduled_orphan_deletes: Vec<RefnoEnum>,
    pub degraded_unknown_ancestry: Vec<RefnoEnum>,
}

/// 分三类处理未被 `plan.delete` / `plan.regen` 覆盖的已删单元：
/// 1. `ancestors_s`（或自身）在 `roots_t` 中仍有存活根：禁止下发 `DeleteCleanup`（否则会误删存活父根），
///    将该存活根提升进 `plan.regen` 并移出 `advance` / `lazy`；
/// 2. `ancestors_s` 缺失或为空：因无法排除存活父根，拒绝盲删，按窗口退化提升所有持久根重算；
/// 3. `ancestors_s` 非空且均已不在 `roots_t`：确认属主已亡，安全补发 `DeleteCleanup`。
pub fn reconcile_uncovered_removed_units(
    plan: &mut WindowRootPlan,
    roots_t: &[GenerationRoot],
    roots_s: &[PersistedRoot],
    gap: &[RefnoEnum],
    removed: &[RemovedUnit],
) -> UncoveredRemovedResolution {
    let mut resolution = UncoveredRemovedResolution::default();
    if gap.is_empty() {
        return resolution;
    }
    let roots_t_by_ref: BTreeMap<RefnoEnum, &GenerationRoot> =
        roots_t.iter().map(|root| (root.root, root)).collect();
    let mut regen_set: BTreeSet<RefnoEnum> = plan.regen.iter().map(|root| root.root).collect();
    let mut delete_set: BTreeSet<RefnoEnum> = plan.delete.iter().map(|root| root.refno).collect();
    let mut promoted_set: BTreeSet<RefnoEnum> = BTreeSet::new();

    for &refno in gap {
        let unit = removed.iter().find(|item| item.refno == refno);
        let live_matches: Vec<&GenerationRoot> = unit
            .map(|u| {
                std::iter::once(&u.refno)
                    .chain(u.ancestors_s.iter())
                    .filter_map(|cand| roots_t_by_ref.get(cand).copied())
                    .collect()
            })
            .unwrap_or_else(|| roots_t_by_ref.get(&refno).copied().into_iter().collect());

        if !live_matches.is_empty() {
            for live_root in live_matches {
                if regen_set.insert(live_root.root) {
                    plan.regen.push(live_root.clone());
                }
                plan.advance.retain(|item| *item != live_root.root);
                plan.lazy.retain(|item| item.root != live_root.root);
                if promoted_set.insert(live_root.root) {
                    resolution.promoted_live_roots.push(live_root.root);
                }
            }
            continue;
        }

        if unit.is_none_or(|u| u.ancestors_s.is_empty()) {
            resolution.degraded_unknown_ancestry.push(refno);
            continue;
        }

        if delete_set.insert(refno) {
            let noun = unit.map(|u| u.noun.clone()).unwrap_or_default();
            plan.delete.push(PersistedRoot { refno, noun });
        }
        resolution.scheduled_orphan_deletes.push(refno);
    }

    if !resolution.degraded_unknown_ancestry.is_empty() {
        let persisted_set: BTreeSet<RefnoEnum> = roots_s.iter().map(|root| root.refno).collect();
        for persisted in roots_s {
            if let Some(live_root) = roots_t_by_ref.get(&persisted.refno)
                && regen_set.insert(live_root.root)
            {
                plan.regen.push((*live_root).clone());
            }
        }
        plan.advance.retain(|item| !persisted_set.contains(item));
        let reason = format!(
            "uncovered removed unit(s) with unreadable S-side ancestry ({})",
            resolution.degraded_unknown_ancestry.len()
        );
        match &mut plan.degraded {
            Some(existing) => {
                existing.push_str("; ");
                existing.push_str(&reason);
            }
            None => plan.degraded = Some(reason),
        }
    }

    resolution
}

/// 窗口规划那一行回执里 e3d-model 账的**计划半**（GitHub #75）。
/// [`IncrementReport::totals_line`] 把计划账与 `execute_plan` 的执行账印在同一行：
/// gen-model 生产只消费 `collect_window → plan_update`、按根重算，从不跑 `execute_plan`（e3d-model `increment`
/// 管身 +0 −0」——BRAN 只改 `HPOS` 那一窗（ams7997 385→387）正是 `derived=1 | … derived regen=0 … tubes +0 -0`，
pub(crate) fn plan_totals_line(report: &IncrementReport) -> String {
    format!(
        "window {}→{}: candidates={} (+{} ~{} -{}) rolled_up={} unchanged={} no_model={} \
         (metadata_only={} unread_attribute={} cache_stamp={}) unresolved={} cascades={} units regen={} \
         remove={} derived={}",
        report.base_sesno,
        report.target_sesno,
        report.candidates,
        report.inserted,
        report.modified,
        report.deleted,
        report.rolled_up,
        report.unchanged,
        report.no_model.values().sum::<usize>(),
        report.metadata_only,
        report.unread_attribute,
        report.cache_stamp,
        report.unresolved.len(),
        report.cascades.len(),
        report.units_to_regenerate,
        report.units_to_remove,
        report.derived_to_regenerate,
    )
}

/// 「这一窗对这个元素的改动一个字都不碰模型」（e3d-model `plan_update_with` 的谓词，2026-09-08；
/// 2026-09-15 S6 起回答带档）。
/// 且**每一个**变了的属性都过 [`crate::data_interface::model_impact::attribute_is_metadata_only`]
/// [`crate::data_interface::model_impact::metadata_only_tier`] 那一份：全部落在老名单
/// `NAME / DESC / PURP / FUNC / LCHKDA` 上回 [`NoModelTier::MetadataOnly`]，否则
/// [`NoModelTier::UnreadAttribute`]；**只有戳**（`CACHID`，2026-09-19 起还有 `SPAMAP`——名单只有 e3d-model
/// 戳由 e3d-model 的戳表拿第一票、读取集合守卫拿第二票，跟着别的放行属性时不改档）——档位只进回执三个计数，
/// 不改去向；第三档另有一处用：护栏分子把它净掉（[`WindowImpact::cache_stamp`]）。`attributes` 为空回 `None`——那是「没变」（`is_unchanged`）或只动了结构，都不是这里的事。
/// 账本。放行的候选不再触发 e3d-model 的粗级联（桥架分支「子树里改了任何东西就整条重建」那类按 noun 不按
/// 就是这形状）。与 e3d-model 的 `is_placement_only` 是两个问题：那个问「除了摆放还动了别的没有」，
pub(crate) fn change_metadata_tier(diff: &ElementDiff) -> Option<NoModelTier> {
    change_metadata_tier_with_uda(diff, None)
}

/// [`change_metadata_tier`] 的带 UDA 字典版（GitHub #331）：在原有四条结构门与两票基础上，
/// 经 [`crate::data_interface::model_impact::metadata_only_tier_with_uda`] 放行字典明确定义为
/// 非数值型的 `:Name` UDA（如 `TEXT`/`WORD`/`LOG`/`REF`）；数值型 UDA（如 `:HXYsize`）与未知 UDA 照旧保守拒放。
pub(crate) fn change_metadata_tier_with_uda(
    diff: &ElementDiff,
    uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>,
) -> Option<NoModelTier> {
    if diff.type_changed.is_some()
        || diff.owner_changed.is_some()
        || diff.members.is_some()
        || diff.opaque
    {
        return None;
    }
    crate::data_interface::model_impact::metadata_only_tier_with_uda(
        diff.attributes.iter().map(String::as_str),
        uda_catalog,
    )
}

/// [`change_metadata_tier`] 的布尔形态：门放不放行，不问档。
pub(crate) fn change_is_metadata_only(diff: &ElementDiff) -> bool {
    change_metadata_tier(diff).is_some()
}

/// GitHub #76：元数据门放行的候选要不要做祖先闭包的**种子**。
/// 门放行（[`change_metadata_tier`] 回 `Some`）只决定它不上卷、不级联（账本去向 `no_model`）；它照旧做 e3d-model
/// `None`（门没放行）不归这里管——那样的候选本就该做种子。戳的名单只有 e3d-model 那一份
pub(crate) fn metadata_only_change_seeds_no_root(diff: &ElementDiff) -> bool {
    metadata_only_change_seeds_no_root_with_uda(diff, None)
}

/// [`metadata_only_change_seeds_no_root`] 的带 UDA 字典版（GitHub #331）。
pub(crate) fn metadata_only_change_seeds_no_root_with_uda(
    diff: &ElementDiff,
    uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>,
) -> bool {
    match change_metadata_tier_with_uda(diff, uda_catalog) {
        Some(NoModelTier::MetadataOnly) | Some(NoModelTier::UnreadAttribute) => !diff
            .attributes
            .iter()
            .any(|name| crate::data_interface::model_impact::attribute_is_cache_stamp(name)),
        Some(NoModelTier::CacheStamp) | None => false,
    }
}

/// GitHub #68：同一文件连续窗口之间复用的根集——上一窗的 `roots_T` 就是下一窗的 `roots_S`
/// （dabacon 只追加，钉住会话的 `DbSet` 不变；枚举只读本文件的 TYPE / NAME / members，不碰目录）。
struct CachedRootSet {
    sesno: u32,
    unit_types: Vec<String>,
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    index_digest: u64,
    roots: Arc<Vec<GenerationRoot>>,
}

const ROOT_SET_CACHE_PER_FILE_CAP: usize = 4;
const ROOT_SET_CACHE_DISK_FORMAT_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedCachedRoot {
    w0: u32,
    w1: u32,
    noun: String,
    name: String,
    is_delivery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedRootSetEnvelope {
    format_version: u32,
    dbnum: u32,
    file_name: String,
    min_file_len: u64,
    sesno: u32,
    unit_types: Vec<String>,
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    index_digest: u64,
    roots: Vec<PersistedCachedRoot>,
}

fn source_index_digest(index: &SourceIndex) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    let mix_u32 = |h: &mut u64, v: u32| {
        for b in v.to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    let mix_usize = |h: &mut u64, v: usize| {
        for b in (v as u64).to_le_bytes() {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
    };
    mix_u32(&mut hash, index.dbnum);
    for &b in index.db_type.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    mix_usize(&mut hash, index.roots.len());
    for root in &index.roots {
        mix_u32(&mut hash, root.word0);
        mix_u32(&mut hash, root.word1);
    }
    mix_usize(&mut hash, index.owners.len());
    for (&(k0, k1), owner) in index.owners.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, owner.word0);
        mix_u32(&mut hash, owner.word1);
        mix_u32(
            &mut hash,
            index.noun_hashes.get(&(k0, k1)).copied().unwrap_or(0),
        );
    }
    mix_usize(&mut hash, index.locations.len());
    for (&(k0, k1), &(page_no, offset_words)) in index.locations.iter() {
        mix_u32(&mut hash, k0);
        mix_u32(&mut hash, k1);
        mix_u32(&mut hash, page_no);
        mix_u32(&mut hash, offset_words);
    }
    hash
}

static ROOT_SET_CACHE: OnceLock<Mutex<HashMap<(u32, PathBuf), VecDeque<CachedRootSet>>>> =
    OnceLock::new();

fn root_set_cache() -> &'static Mutex<HashMap<(u32, PathBuf), VecDeque<CachedRootSet>>> {
    ROOT_SET_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 根集缓存的文件键：同一文件可能以不同字符串进来（冻结源路径 vs MDB 目录清单路径），
fn root_set_file_key(file: &Path) -> PathBuf {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf())
}

fn root_set_file_name(file: &Path) -> String {
    file.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

fn root_set_file_len(file: &Path) -> u64 {
    std::fs::metadata(file).map(|m| m.len()).unwrap_or(0)
}

fn runtime_root_set_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AIOS_ROOT_SET_CACHE_DIR") {
        let trimmed = dir.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        return Some(PathBuf::from(trimmed));
    }
    if cfg!(test) {
        return None;
    }
    let exe_is_server = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_stem()
                .map(|s| s.to_string_lossy().starts_with("aios-database"))
        })
        .unwrap_or(false);
    if !exe_is_server {
        return None;
    }
    Some(PathBuf::from("assets").join("root_set_cache"))
}

fn root_set_disk_path(dir: &Path, dbnum: u32, sesno: u32) -> PathBuf {
    dir.join(format!("db_{dbnum}_s{sesno}.json"))
}

fn load_persisted_root_set_from_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
) -> Option<Arc<Vec<GenerationRoot>>> {
    let path = root_set_disk_path(dir, dbnum, sesno);
    let raw = std::fs::read(&path).ok()?;
    let env: PersistedRootSetEnvelope = serde_json::from_slice(&raw).ok()?;
    let file_len = root_set_file_len(file);
    let index_digest = source_index_digest(index);
    // Append-only dabacon files grow as newer sessions arrive, while a pinned
    // historical session retains the exact same `SourceIndex` digest; reject
    // shrunken/truncated files or any structural digest mismatch fail-closed.
    if env.format_version != ROOT_SET_CACHE_DISK_FORMAT_VERSION
        || env.dbnum != dbnum
        || env.sesno != sesno
        || env.file_name != root_set_file_name(file)
        || (env.min_file_len > 0 && file_len < env.min_file_len)
        || env.unit_types != unit_types
        || env.owners_len != index.owners.len()
        || env.worl_roots != worl_keys(index)
        || env.index_digest != index_digest
    {
        return None;
    }
    let roots = env
        .roots
        .into_iter()
        .map(|r| GenerationRoot {
            root: refno_from_e3d(RefNo::new(r.w0, r.w1)),
            noun: r.noun,
            name: r.name,
            kind: if r.is_delivery {
                GenerationRootKind::DeliveryUnit
            } else {
                GenerationRootKind::Normal
            },
        })
        .collect();
    Some(Arc::new(roots))
}

fn save_persisted_root_set_in_dir(
    dir: &Path,
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: &[GenerationRoot],
) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let env = PersistedRootSetEnvelope {
        format_version: ROOT_SET_CACHE_DISK_FORMAT_VERSION,
        dbnum,
        file_name: root_set_file_name(file),
        min_file_len: root_set_file_len(file),
        sesno,
        unit_types: unit_types.to_vec(),
        owners_len: index.owners.len(),
        worl_roots: worl_keys(index),
        index_digest: source_index_digest(index),
        roots: roots
            .iter()
            .map(|r| {
                let e = refno_to_e3d(r.root);
                PersistedCachedRoot {
                    w0: e.word0,
                    w1: e.word1,
                    noun: r.noun.clone(),
                    name: r.name.clone(),
                    is_delivery: matches!(r.kind, GenerationRootKind::DeliveryUnit),
                }
            })
            .collect(),
    };
    let Ok(bytes) = serde_json::to_vec(&env) else {
        return;
    };
    let dst = root_set_disk_path(dir, dbnum, sesno);
    static ROOT_SET_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = ROOT_SET_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("db_{dbnum}_s{sesno}.tmp-{}-{seq}", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() {
        if std::fs::rename(&tmp, &dst).is_err() {
            let _ = std::fs::remove_file(&dst);
            let _ = std::fs::rename(&tmp, &dst);
        }
    }
    let _ = std::fs::remove_file(&tmp);

    // Prune older session cache files for this dbnum beyond ROOT_SET_CACHE_PER_FILE_CAP.
    let prefix = format!("db_{dbnum}_s");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ses_files: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(&prefix)?.strip_suffix(".json")?;
            let s = rest.parse::<u32>().ok()?;
            Some((s, e.path()))
        })
        .collect();
    if ses_files.len() > ROOT_SET_CACHE_PER_FILE_CAP {
        ses_files.sort_by_key(|(s, _)| *s);
        let to_drop = ses_files.len() - ROOT_SET_CACHE_PER_FILE_CAP;
        for (_, old_path) in ses_files.into_iter().take(to_drop) {
            if old_path != dst {
                let _ = std::fs::remove_file(old_path);
            }
        }
    }
}

fn root_set_reuse_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_REUSE").is_none_or(|value| value != "0")
}

/// 增量枚举要不要同时跑一遍全枚举对拍：debug 构建默认开（回放夹具跑的就是它），release 用
/// 逐用例关，INC-I02 的 ams7997-plan-chain 这么用）。对不上时以全枚举为准并出声。
fn root_enumeration_parity_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_PARITY")
        .map(|value| value != "0")
        .unwrap_or_else(|| cfg!(debug_assertions))
}

fn refno_key(refno: RefNo) -> (u32, u32) {
    (refno.word0, refno.word1)
}

fn worl_keys(index: &SourceIndex) -> Vec<(u32, u32)> {
    index.roots.iter().map(|refno| refno_key(*refno)).collect()
}

fn push_cached_root_set_in_mem(
    dbnum: u32,
    file: &Path,
    entry: CachedRootSet,
) {
    let mut cache = root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ring = cache.entry((dbnum, root_set_file_key(file))).or_default();
    ring.retain(|existing| !(existing.sesno == entry.sesno && existing.unit_types == entry.unit_types));
    ring.push_back(entry);
    while ring.len() > ROOT_SET_CACHE_PER_FILE_CAP {
        ring.pop_front();
    }
}

fn cached_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
) -> Option<Arc<Vec<GenerationRoot>>> {
    if !root_set_reuse_enabled() {
        return None;
    }
    let owners_len = index.owners.len();
    let worl = worl_keys(index);
    let index_digest = source_index_digest(index);
    {
        let cache = root_set_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ring) = cache.get(&(dbnum, root_set_file_key(file))) {
            if let Some(hit) = ring.iter().rev().find(|cached| {
                cached.sesno == sesno
                    && cached.unit_types == unit_types
                    && cached.owners_len == owners_len
                    && cached.worl_roots == worl
                    && cached.index_digest == index_digest
            }) {
                return Some(hit.roots.clone());
            }
        }
    }
    if let Some(dir) = runtime_root_set_cache_dir() {
        if let Some(roots) =
            load_persisted_root_set_from_dir(&dir, dbnum, file, sesno, unit_types, index)
        {
            push_cached_root_set_in_mem(
                dbnum,
                file,
                CachedRootSet {
                    sesno,
                    unit_types: unit_types.to_vec(),
                    owners_len,
                    worl_roots: worl,
                    index_digest,
                    roots: roots.clone(),
                },
            );
            return Some(roots);
        }
    }
    None
}

/// 把一次枚举出的根集按 `(dbnum, file)` 记下：下一窗在同一文件、同 sesno、同口径、
/// 同索引形状时，`roots_S` 直接命中（GitHub #68 第 1 步）。init 枚举过全库根的
/// `initialization_roots` 也写这里——首个数据窗不再冷枚举。
pub(crate) fn remember_root_set(
    dbnum: u32,
    file: &Path,
    sesno: u32,
    unit_types: &[String],
    index: &SourceIndex,
    roots: Arc<Vec<GenerationRoot>>,
) {
    if !root_set_reuse_enabled() {
        return;
    }
    let index_digest = source_index_digest(index);
    push_cached_root_set_in_mem(
        dbnum,
        file,
        CachedRootSet {
            sesno,
            unit_types: unit_types.to_vec(),
            owners_len: index.owners.len(),
            worl_roots: worl_keys(index),
            index_digest,
            roots: roots.clone(),
        },
    );
    if let Some(dir) = runtime_root_set_cache_dir() {
        save_persisted_root_set_in_dir(&dir, dbnum, file, sesno, unit_types, index, &roots);
    }
}

/// 沿索引属主表上溯到 WORL 的直接成员（顶层子树的根）。属主是 WORL（`worl` 里）、缺席或自身就停；
fn top_level_member(
    owners: &BTreeMap<(u32, u32), RefNo>,
    worl: &BTreeSet<(u32, u32)>,
    refno: RefNo,
) -> RefNo {
    let mut current = refno;
    if worl.contains(&refno_key(current)) {
        return current;
    }
    for _ in 0..RIGID_MOTION_MAX_ANCESTOR_DEPTH {
        match owners.get(&refno_key(current)) {
            Some(&owner)
                if owner != current
                    && !(owner.word0 == 0 && owner.word1 == 0)
                    && !worl.contains(&refno_key(owner))
                    // 与 scan_index 的根集定义一致：属主不在索引里，当前元素自己就是顶层根。
                    && owners.contains_key(&refno_key(owner)) =>
            {
                current = owner;
            }
            _ => break,
        }
    }
    current
}

enum TopRootKind {
    World(Vec<RefnoEnum>),
    IgnoreMeta,
    Other,
}

fn classify_top_roots(
    set: &Arc<DbSet>,
    roots: &[RefNo],
) -> anyhow::Result<(
    Vec<(RefNo, TopRootKind)>,
    BTreeSet<(u32, u32)>,
    BTreeSet<(u32, u32)>,
)> {
    let mut classified = Vec::with_capacity(roots.len());
    let mut worlds = BTreeSet::new();
    let mut ignored_meta = BTreeSet::new();
    for &root in roots {
        let el = subtree_element_from_set(set, refno_from_e3d(root))?;
        let key = refno_key(root);
        let kind = match normalized_noun(&el.noun).as_str() {
            "WORL" => {
                worlds.insert(key);
                TopRootKind::World(el.members)
            }
            "DBMETA" | "DBMDAT" => {
                ignored_meta.insert(key);
                TopRootKind::IgnoreMeta
            }
            _ => TopRootKind::Other,
        };
        classified.push((root, kind));
    }
    Ok((classified, worlds, ignored_meta))
}

/// GitHub #68 第 2 步：T 端只按账本触到的顶层子树重枚举，其余顶层子树沿用 S 端根集。
/// 认不准就 `None`（调用方回全枚举）：账本退化 / 有读挂、`WORL` 自身在账上、账上候选的顶层成员对不上
fn incremental_target_roots(
    base: &Arc<DbSet>,
    base_index: &SourceIndex,
    roots_s: &[GenerationRoot],
    target: &Arc<DbSet>,
    index: &SourceIndex,
    plan: &UpdatePlan,
    enumerate_subtrees: impl FnOnce(&[RefnoEnum]) -> anyhow::Result<Vec<Vec<GenerationRoot>>>,
) -> anyhow::Result<Option<Vec<GenerationRoot>>> {
    enum TopMemberSlot {
        Reuse(Vec<GenerationRoot>),
        Enumerate(usize),
    }

    if plan.full_rebuild.is_some() || !plan.report.unresolved.is_empty() {
        return Ok(None);
    }
    let (roots_t_classified, worl_t, ignored_meta_t) = classify_top_roots(target, &index.roots)?;
    let (_, worl_s, ignored_meta_s) = classify_top_roots(base, &base_index.roots)?;
    let mut touched: BTreeSet<(u32, u32)> = BTreeSet::new();
    for entry in plan.ledger.entries() {
        let refno = entry.refno;
        if worl_t.contains(&refno_key(refno)) || worl_s.contains(&refno_key(refno)) {
            return Ok(None);
        }
        if index.owners.contains_key(&refno_key(refno)) {
            let top = refno_key(top_level_member(index.owners.as_ref(), &worl_t, refno));
            if !ignored_meta_t.contains(&top) {
                touched.insert(top);
            }
        }
        let exists_s = base
            .element(refno)
            .exists()
            .map_err(|error| anyhow::anyhow!("{refno}: {error}"))?;
        if exists_s {
            let mut top = refno;
            for ancestor in owner_chain_in_set(base, refno)?
                .into_iter()
                .map(refno_to_e3d)
            {
                if worl_s.contains(&refno_key(ancestor)) {
                    break;
                }
                top = ancestor;
            }
            let top_key = refno_key(top);
            if !ignored_meta_s.contains(&top_key) {
                touched.insert(top_key);
            }
        }
    }
    let mut groups: HashMap<(u32, u32), Vec<GenerationRoot>> = HashMap::new();
    for root in roots_s {
        let top = top_level_member(base_index.owners.as_ref(), &worl_s, refno_to_e3d(root.root));
        groups.entry(refno_key(top)).or_default().push(root.clone());
    }
    let mut slots: Vec<TopMemberSlot> = Vec::new();
    let mut to_enumerate: Vec<RefnoEnum> = Vec::new();
    let mut seen_members: BTreeSet<(u32, u32)> = BTreeSet::new();
    for (top_root, kind) in roots_t_classified {
        match kind {
            TopRootKind::IgnoreMeta => continue,
            TopRootKind::World(members) => {
                for member in members {
                    let member_refno = refno_to_e3d(member);
                    let member_key = refno_key(member_refno);
                    if !seen_members.insert(member_key) {
                        // 损坏 DAG 使同一顶层成员重复出现时与全枚举存在重复发射差异，直接回退全枚举。
                        return Ok(None);
                    }
                    if touched.contains(&member_key) {
                        let idx = to_enumerate.len();
                        to_enumerate.push(member);
                        slots.push(TopMemberSlot::Enumerate(idx));
                    } else if let Some(group) = groups.remove(&member_key) {
                        slots.push(TopMemberSlot::Reuse(group));
                    } else if !base
                        .element(member_refno)
                        .exists()
                        .map_err(|error| anyhow::anyhow!("{member_refno}: {error}"))?
                    {
                        // T 端多出一个不在账上的顶层成员：账本不全，不冒这个险。
                        return Ok(None);
                    }
                }
            }
            TopRootKind::Other => {
                let root_key = refno_key(top_root);
                if !seen_members.insert(root_key) {
                    return Ok(None);
                }
                if touched.contains(&root_key) {
                    let idx = to_enumerate.len();
                    to_enumerate.push(refno_from_e3d(top_root));
                    slots.push(TopMemberSlot::Enumerate(idx));
                } else if let Some(group) = groups.remove(&root_key) {
                    slots.push(TopMemberSlot::Reuse(group));
                } else if !base
                    .element(top_root)
                    .exists()
                    .map_err(|error| anyhow::anyhow!("{top_root}: {error}"))?
                {
                    return Ok(None);
                }
            }
        }
    }
    for member in &touched {
        if index.owners.contains_key(member) && !seen_members.contains(member) {
            // 账上候选的顶层成员在 T 端存在却不是 WORL 直接成员或独立顶层根：形状对不上。
            return Ok(None);
        }
    }
    for (top, group) in groups {
        let top_refno = RefNo::new(top.0, top.1);
        if !group.is_empty()
            && !touched.contains(&top)
            && target
                .element(top_refno)
                .exists()
                .map_err(|error| anyhow::anyhow!("{top_refno}: {error}"))?
        {
            // S 端有根的顶层子树在 T 端还在、却既没被遍历到也不在账上。
            return Ok(None);
        }
    }
    let mut enumerated = if to_enumerate.is_empty() {
        Vec::new()
    } else {
        enumerate_subtrees(&to_enumerate)?
    };
    anyhow::ensure!(
        enumerated.len() == to_enumerate.len(),
        "incremental_target_roots expected {} subtree results, got {}",
        to_enumerate.len(),
        enumerated.len()
    );
    let mut out = Vec::with_capacity(roots_s.len());
    for slot in slots {
        match slot {
            TopMemberSlot::Reuse(group) => out.extend(group),
            TopMemberSlot::Enumerate(idx) => out.extend(std::mem::take(&mut enumerated[idx])),
        }
    }
    Ok(Some(out))
}

/// 窗口规划各段的墙钟（GitHub #68 第 3 条路：`IncrementPipeline 阶段耗时` 里 `plan=` 只有一个总数，
/// 先把它拆开再定修法）。只记账，不改任何判决：`collect` 内的十三段由 [`WindowRootSources::collect`]
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct WindowSourceTimings {
    pub ledger: Duration,
    pub closure: Duration,
    pub xgeometry: Duration,
    pub index_s: Duration,
    pub roots_s: Duration,
    pub index_t: Duration,
    pub roots_t: Duration,
    pub nested: Duration,
    pub changes: Duration,
    pub rigid: Duration,
    pub cascades: Duration,
    /// 三条级联各自的墙钟（它们在 scoped 线程里并行，`cascades` 只是最慢那条的下界）。
    pub cascade_structural: Duration,
    pub cascade_cable: Duration,
    pub cascade_design_ref: Duration,
    pub removed: Duration,
    pub cache: Duration,
    /// `roots_S` 怎么来的（`cached` / `full`）、`roots_T` 怎么来的（`incremental` / `incremental+parity` /
    pub roots_s_mode: &'static str,
    pub roots_t_mode: &'static str,
    /// 对拍用的那一遍全枚举（只在 `incremental+parity` / `parity-mismatch` 时非零），已计在 `roots_t` 里；减掉它就是增量枚举本身的费用。
    pub parity: Duration,
    /// 三条级联里**问不出会话 / 开不了库**的成员数（GitHub #159）。此前这些失败被 `.ok()` 吞掉，
    pub unreadable_members: usize,
    /// 三条级联里因此判不了、整窗退化的**库**数（同一库多个成员只算一次）。
    pub unreadable_dbs: usize,
}

impl WindowSourceTimings {
    /// `collect` 内各段，毫秒；顺序即执行顺序。
    pub(crate) fn line(&self) -> String {
        format!(
            "ledger={}ms closure={}ms xgeom={}ms index_S={}ms roots_S={}ms[{}] index_T={}ms roots_T={}ms[{} parity={}ms] \
             nested={}ms changes={}ms rigid={}ms cascades={}ms(s={} c={} d={}) removed={}ms cache={}ms \
             unreadable=[m{} d{}]",
            self.ledger.as_millis(),
            self.closure.as_millis(),
            self.xgeometry.as_millis(),
            self.index_s.as_millis(),
            self.roots_s.as_millis(),
            self.roots_s_mode,
            self.index_t.as_millis(),
            self.roots_t.as_millis(),
            self.roots_t_mode,
            self.parity.as_millis(),
            self.nested.as_millis(),
            self.changes.as_millis(),
            self.rigid.as_millis(),
            self.cascades.as_millis(),
            self.cascade_structural.as_millis(),
            self.cascade_cable.as_millis(),
            self.cascade_design_ref.as_millis(),
            self.removed.as_millis(),
            self.cache.as_millis(),
            self.unreadable_members,
            self.unreadable_dbs,
        )
    }
}

/// 读一段墙钟并把起点挪到现在（给顺序执行的段计时用）。
fn lap(tick: &mut Instant) -> Duration {
    let now = Instant::now();
    let elapsed = now.duration_since(*tick);
    *tick = now;
    elapsed
}

/// 文件侧输入：只读两端 `DbSet`，不碰 SurrealDB。生产由
pub struct WindowRootSources {
    pub base_sesno: u32,
    pub target_sesno: u32,
    /// `DbSet@S` 上按同一口径枚举出的全部生成根 = `roots_S`（ADR-079：左端是模型水位，
    pub roots_s: Vec<PersistedRoot>,
    /// `DbSet@T` 上按 MDU / significant 口径枚举出的全部生成根。
    pub roots_t: Vec<GenerationRoot>,
    pub plan: UpdatePlan,
    pub closure: AffectedClosure,
    /// target 端索引键总数（`scan_index(...).owners.len()`）。
    pub index_keys: usize,
    /// R2 observation only. The window planner does not filter work or advance
    pub xgeometry_observed: usize,
    pub xgeometry_unreadable: usize,
    /// R17–R20 observation only: roots whose owner chain contains another
    pub nested_roots: usize,
    pub duplicate_coverage_elements: usize,
    /// 结构连接正向级联（C2）：变更的结构件正向读 `CREF` / `JOIS` / `JOIE` / `CFRA`、核对回指后
    /// 对端 owner 链上的根。[`Self::impact`] 把它并进 `touched`；开关
    pub structural_connection:
        crate::data_interface::structural_connection::StructuralConnectionCascade,
    /// 电缆端点 / 路由反向级联（C8 同库版）：变更的 `EQUI` / `ELCONN` / `CWBRAN` 到 T 端文件的
    pub cable_endpoint: crate::data_interface::cable_endpoint::CableEndpointCascade,
    /// 设计侧通用一跳反查（换源计划 P4）：变更元素到 **MDB 每个设计库**的每张 kind-16 反向表点查
    /// 引用者，`POSREF` 的引用者上卷成根由 [`Self::impact`] 并进 `touched`；`COMPRE` 的引用者（支撑件）只在
    /// 反查判不了时把原因交给 [`WindowImpact::cascade_degraded`]（放弃凭证前移）。开关
    /// `model_design_reference_cascade` 关着时是 `DesignReferenceCascade::off()`（零 I/O）。
    pub design_reference: crate::data_interface::reverse_reference::DesignReferenceCascade,
    /// 按根归因的候选表（刚体前移 ADR-066 S4b 与单元级发布 ADR-080 D10 共用）：候选（两端属主链、
    pub(crate) rigid: RigidMotionSources,
    /// 覆盖账（计划 D3）的输入：账本 [`UpdatePlan::remove`] 里每个被删的模型单元，连同它在 **S 端**
    pub removed_units: Vec<RemovedUnit>,
    /// 元素级变化清单的候选（计划 2026-10-24 W3）：账本按 refno 折成一元素一条，带两端属主链；选完根之后
    pub(crate) changes: crate::data_interface::task_change_list::WindowChanges,
    /// 元数据门判定为仅缓存戳（[`NoModelTier::CacheStamp`]：`CACHID` / `SPAMAP`）跳变的元素 `(word0, word1)`：
    /// 不得用于跳过结构事件，仅在 `room_definition_change_excluding_cache_stamps` 过滤 `AttributesModified`。
    pub(crate) cache_stamp_refnos: BTreeSet<(u32, u32)>,
    /// `TypeChanged` 元素在 S 端（`base`）的房间定义族 noun：当新类型不再是房间 noun 时仍需触发 `RoomOnly`。
    pub(crate) type_changed_base_room_nouns: Vec<(RefNo, String)>,
    /// `PANE` 下属几何子节点（如 `PLOO` / `PAVE` / `PLOPEN` / `NBOX`）的变更记录：`(子节点, 类型, 所属 PANE)`。
    pub(crate) panel_descendant_room_changes: Vec<(RefNo, String, RefNo)>,
    /// GitHub #68：`collect` 内各段的墙钟，只记账。
    pub(crate) timings: WindowSourceTimings,
}

/// 账本 [`UpdatePlan::remove`] 里的一个被删模型单元（几何挂在它身上的那一级：BOX / CYLI / FTUB…，
/// 不是生成根），带 S 端属主链（不含自身，最近的属主在前）与账本记的 noun。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedUnit {
    pub refno: RefnoEnum,
    pub noun: String,
    pub ancestors_s: Vec<RefnoEnum>,
}

/// 账本 `remove` 集 → [`RemovedUnit`]：noun 取账本 `Deleted` 条目的，属主链沿 `DbSet@S` 上溯
fn collect_removed_units(plan: &UpdatePlan, base: &Arc<DbSet>) -> Vec<RemovedUnit> {
    let nouns: BTreeMap<(u32, u32), &str> = plan
        .ledger
        .entries()
        .iter()
        .filter(|entry| entry.kind == ChangeKind::Deleted)
        .map(|entry| ((entry.refno.word0, entry.refno.word1), entry.noun.as_str()))
        .collect();
    plan.remove
        .iter()
        .map(|&(word0, word1)| {
            let refno = RefNo::new(word0, word1);
            RemovedUnit {
                refno: refno_from_e3d(refno),
                noun: nouns
                    .get(&(word0, word1))
                    .map(|noun| noun.to_string())
                    .unwrap_or_default(),
                ancestors_s: owner_chain_in_set(base, refno).unwrap_or_default(),
            }
        })
        .collect()
}

/// [`WindowRootSources::rigid`] 的形状。纯数据；刚体分桶在 `rigid_motion::classify_transform_roots`，
#[derive(Debug, Default)]
pub(crate) struct RigidMotionSources {
    /// 刚体开关（`model_transform_cheap_path`）：假时候选表可能非空（单元级开关开着），但没有 `Δ`。
    pub enabled: bool,
    pub candidates: Vec<WindowCandidate>,
    pub root_ancestors_t: BTreeMap<RefnoEnum, Vec<RefnoEnum>>,
    /// 算不出的地方（世界矩阵 / 属主链读挂）——那些候选已按 `Other` 处理，这里只留给 warnings。
    pub notes: Vec<String>,
}

/// 属主链最长走多少级就认作回环。e3d-model 的 `MAX_ANCESTOR_DEPTH` 不公开，这里独立钉一份。
const RIGID_MOTION_MAX_ANCESTOR_DEPTH: usize = 64;

/// 沿 T 端索引属主表上溯，**不含自身**。停在：属主缺席、属主 == 自身、属主不在索引里
pub(crate) fn owner_chain_t(owners: &BTreeMap<(u32, u32), RefNo>, refno: RefNo) -> Vec<RefnoEnum> {
    let mut chain = Vec::new();
    let mut current = refno;
    while chain.len() < RIGID_MOTION_MAX_ANCESTOR_DEPTH {
        let Some(&owner) = owners.get(&(current.word0, current.word1)) else {
            break;
        };
        if owner == current
            || !owner.is_valid()
            || !owners.contains_key(&(owner.word0, owner.word1))
        {
            break;
        }
        chain.push(refno_from_e3d(owner));
        current = owner;
    }
    chain
}

fn find_pane_ancestor_in_index(
    index: &crate::fast_model::e3d_model_service::SourceIndex,
    refno: RefNo,
    pane_hash: u32,
) -> Option<RefNo> {
    let mut current = refno;
    for _ in 0..16 {
        let Some(&owner) = index.owners.get(&(current.word0, current.word1)) else {
            break;
        };
        if owner == current || !owner.is_valid() {
            break;
        }
        if index
            .noun_hashes
            .get(&(owner.word0, owner.word1))
            .copied()
            == Some(pane_hash)
        {
            return Some(owner);
        }
        if !index.owners.contains_key(&(owner.word0, owner.word1)) {
            break;
        }
        current = owner;
    }
    None
}

/// 沿某一端 `DbSet` 的属主链上溯，**不含自身**。起点在这一端不存在回空链（Inserted 在 base、
fn owner_chain_in_set(set: &Arc<DbSet>, refno: RefNo) -> anyhow::Result<Vec<RefnoEnum>> {
    let mut current = set.element(refno);
    if !current
        .exists()
        .map_err(|error| anyhow::anyhow!("{refno}: {error}"))?
    {
        return Ok(Vec::new());
    }
    let mut chain = Vec::new();
    while chain.len() < RIGID_MOTION_MAX_ANCESTOR_DEPTH {
        match current
            .owner()
            .map_err(|error| anyhow::anyhow!("{}: {error}", current.refno()))?
        {
            Some(owner) if owner.refno() == current.refno() => break,
            Some(owner) => {
                chain.push(refno_from_e3d(owner.refno()));
                current = owner;
            }
            None => break,
        }
    }
    Ok(chain)
}

/// 只看候选**自己的 noun** 就能定的刚体排除（不用读祖先）：
/// - **P23**（`e3d_model::category::PLACEMENT_DERIVED_NOUNS`，ADR-066 D1 规则 3 的补条 / 开发计划
///   SPINE CURVE RPATH POINTR POL*`，属主拉伸 / 扫掠的输入——注意 `PLOO` 的 gb 是 0，只靠「gb==1 容器之下」
///   那条接不住 `PANE → PLOO → PAVE`）、几何集成员（`GeometrySet` / `NegGeometrySet`，整个集合作为一件交付）。
///   它们自己没有挂在自己 refno 上的记录，挪它 = 属主网格变；core 侧对应 `EVALAT` 规则 J（`HOLC` 孔洞 → 自身类别 4）
/// Core3D `change/EVALAT`（`0x1022C679`，GitHub #330）在进 `UPGRPH` 之前直接强制 `cls = 4`
/// （整件重建、禁走刚体便宜路）且未被 `P23`（`0x1022EAEE`）与属主消费规则覆盖的名词：
/// - 入口 13 类中除 P23（`HRGATE`/`RAIL`/`KICKPL`/`HRPOST`）与开孔（`WLOPEN`/`BPOPEN`）之外：
const EVALAT_FORCE_REBUILD_NOUNS: [&str; 10] = [
    "POHE", "POLYHE", "FLRLAY", "STRTWR", "AIDGRO", "AIDLIN", "AIDARC", "AIDCIR", "AIDPOI",
    "AIDTEX",
];

fn is_evalat_force_rebuild_noun(noun: &str) -> bool {
    EVALAT_FORCE_REBUILD_NOUNS.contains(&noun)
}

/// 返回 `Err(reason)` 时 reason 原样进 `CandidateKind::Anchor { rigid }`，回执 `transform_fallback_reason` 带出。
fn anchor_noun_exclusion(refno: RefNo, noun: &str) -> Result<(), String> {
    let noun = noun.trim().to_ascii_uppercase();
    if e3d_model::is_cable_tray_element(&noun) {
        return Err(format!(
            "anchor {refno} is a cable tray piece ({noun}); its placement is a pseudo attribute"
        ));
    }
    if e3d_model::category::is_placement_derived(&noun) {
        return Err(format!(
            "anchor {refno} is a placement-derived noun ({noun}); core UPGRPH rebuilds it on POS/ORI (P23, 0x1022EAEE)"
        ));
    }
    if is_evalat_force_rebuild_noun(&noun) {
        return Err(format!(
            "anchor {refno} is a core EVALAT force-rebuild noun ({noun}); core EVALAT forces cls=4 on POS/ORI (0x1022C679, #330)"
        ));
    }
    let category = e3d_model::category::classify(&noun);
    if category.is_negative() {
        return Err(format!(
            "anchor {refno} is negative geometry ({noun}); its owner's mesh consumes it (CSG), core EVALAT rule J"
        ));
    }
    if matches!(category, e3d_model::category::Category::ProfileData) {
        return Err(format!(
            "anchor {refno} is profile/path data ({noun}); its owner's mesh consumes it, core EVALAT rule S"
        ));
    }
    if matches!(
        category,
        e3d_model::category::Category::GeometrySet | e3d_model::category::Category::NegGeometrySet
    ) {
        return Err(format!(
            "anchor {refno} is a geometry-set member ({noun}); the set is delivered as one piece"
        ));
    }
    Ok(())
}

/// 候选**相对直接属主**的排除（计划 S3 / D1-b 第二条）：候选不是模型单元（没有挂在自己 refno 上的记录，
/// `is_model_unit` 为假），而直接属主**消费成员**（`Category::consumes_members`：正体 / 目录件 / 复合件 / `TMPL`）
/// ——那它就是属主网格的输入，挪它 = 属主重算。命中的形状：`PLOPEN` / `WLOPEN` / `BPOPEN` 开孔在 PANE / WALL /
/// BPANEL 下（core 规则 R：`PLOPEN` → `FNDTOP` 顶层件类别 4）、`CMPF` 负体包在正体下（`collect_negatives_deep`）、
/// 模型单元**不在此列**：BOX 在 TMPL 下、NOZZ 在 EQUI 下、CTRAY 在 CWAY 下——记录挂在自己 refno 上，跟着 Δ 走就对；
fn anchor_owner_exclusion(
    refno: RefNo,
    noun: &str,
    owner: RefnoEnum,
    owner_noun: &str,
) -> Result<(), String> {
    let noun = noun.trim().to_ascii_uppercase();
    if e3d_model::category::is_model_unit(&noun) {
        return Ok(());
    }
    let owner_noun = owner_noun.trim().to_ascii_uppercase();
    if e3d_model::category::classify(&owner_noun).consumes_members() {
        return Err(format!(
            "anchor {refno} ({noun}) is not a model unit and its owner {owner_noun} {owner} consumes its members"
        ));
    }
    Ok(())
}

/// core `EVALAT` 规则 M 的四个结构件 noun：`CLIMBM({PANE, GENSEC, SCTN, BPANEL})` 成功（自身或祖先是它们之一）
/// 的任何非 0 类别变化，core 都把**那个结构件**记成类别 4 整件重建（`docs/evidence/2026-09-06-…evalat…` §2.2）。
const STRUCTURAL_MEMBER_RULE_M_NOUNS: [&str; 4] = ["PANE", "GENSEC", "SCTN", "BPANEL"];

/// 这个祖先 noun 是不是规则 M 的结构件。
fn is_structural_member_rule_m(noun: &str) -> bool {
    STRUCTURAL_MEMBER_RULE_M_NOUNS.contains(&noun.trim().to_ascii_uppercase().as_str())
}

/// 刚体锚点资格里**只看 noun** 就能定的全部判决（ADR-066 D1 规则 3 + 2026-09-15 计划 S2 / S3 的补条），
/// （`CWBRAN` 子树、点 / 环容器 `graphics_ignored_below`、规则 M 结构件）。`lineage` 是 T 端严格祖先
fn anchor_lineage_exclusion(
    refno: RefNo,
    noun: &str,
    lineage: &[(RefnoEnum, String)],
) -> Result<(), String> {
    anchor_noun_exclusion(refno, noun)?;
    if let Some((owner, owner_noun)) = lineage.first() {
        anchor_owner_exclusion(refno, noun, *owner, owner_noun)?;
    }
    for (ancestor, ancestor_noun) in lineage {
        if ancestor_noun == "CWBRAN" {
            return Err(format!("anchor inside CWBRAN {ancestor}"));
        }
        if e3d_model::category::graphics_ignored_below(ancestor_noun) {
            return Err(format!(
                "anchor under point/loop container {ancestor_noun} {ancestor}"
            ));
        }
        if is_structural_member_rule_m(ancestor_noun) {
            return Err(format!(
                "anchor under structural member {ancestor_noun} {ancestor}; core EVALAT rule M rebuilds the member"
            ));
        }
    }
    Ok(())
}

/// e3d-model `elmodl::SBFI_DESP_MIN`：墙名下的刀凑得齐这么多项 `DESP` 才开洞（`elmodl::carries_host_cut` 那道门）。
const HOST_CUTTER_DESP_MIN: usize = 10;

/// 宿主墙与它开洞用的刀：`(刀 noun, 宿主 noun)`。GWALL 的网格扣的是 SBFI 的**世界体**（e3d-model `elmodl.rs` 的
/// `HOST_CUTTERS` 那张表：GWALL 收 SBFI → `sleeve_world_cutter`），收刀是 `collect_host_cutters`：「沿成员往下钻，
/// 遇到刀 noun 就停」。弧墙 WALL 名下 datum 树里的 FIXING 自 e3d-model #64 起按目录负体开洞
/// 「刀要重建 → 墙一并重建」由 e3d-model 的 `increment::host_cutter_walls_of`（GWALL）与 `datum_fixing_host_of`
/// （弧墙）管（gen-model #150）。
const HOST_CUTTERS: [(&str, &str); 2] = [("FIXING", "WALL"), ("SBFI", "GWALL")];

/// 成员配件向直墙/楼板开洞的无 `DESP` 门槛组合（`e3d-model/src/elmodl/negatives.rs::host_fitting_mode`）。
const FITTING_HOST_CUTTERS: [(&str, &str); 7] = [
    ("FITT", "STWALL"),
    ("CMFI", "STWALL"),
    ("SBFI", "STWALL"),
    ("PFIT", "FLOOR"),
    ("CMPF", "FLOOR"),
    ("SBFI", "FLOOR"),
    ("COFI", "FLOOR"),
];

/// 墙 datum 的两级：没有 POS/ORI，标架由属主现算。
const WALL_DATUM_NOUNS: [&str; 2] = ["JLDATU", "PLDATU"];

/// 锚点子树最多审多少个元素；再大就不审、判不刚（审不起的宁可整根重算）。
const ANCHOR_SUBTREE_CAP: usize = 200_000;

/// 锚点子树（含锚点自己，T 端成员表自上而下）里与「越过锚点边界的几何依赖」有关的事实，
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AnchorSubtreeFacts {
    /// 子树里全部元素的 `(word0, word1)`。
    inside: BTreeSet<(u32, u32)>,
    /// 子树里、从锚点往下钻没穿过同名刀也没穿过同类宿主就碰到的刀：`(刀, 刀 noun)`——只有这些会被锚点**之上**的
    host_cutters: Vec<(RefNo, &'static str)>,
    /// 子树里、从锚点往下钻未穿过同名刀或对应宿主就碰到的成员配件刀：`(刀, 刀 noun, 宿主 noun)`。
    fitting_cutters: Vec<(RefNo, &'static str, &'static str)>,
    /// 子树里 GENSEC/SCTN 的关节：`(梁, JOIS | JOIE, 关节元素)`，跨库一并记录。
    beam_joints: Vec<(RefNo, &'static str, RefNo)>,
    /// 子树里的关节 FIXING/SJOI/PJOI 被哪根梁用：`(关节, 梁)`，跨库一并记录。
    joint_consumers: Vec<(RefNo, RefNo)>,
    /// 子树里跨板开孔连接边：`(源, "CFRA" | "PFRE", 对端)`。
    cofi_links: Vec<(RefNo, &'static str, RefNo)>,
    /// 子树超过 [`ANCHOR_SUBTREE_CAP`]，没审完。
    truncated: bool,
}

fn optional_ref_attr(
    element: &e3d_io::db_element::DbElement,
    attribute: &str,
) -> Result<Option<RefNo>, e3d_io::db_element::DbElementError> {
    match element.get_ref(attribute) {
        Ok(value) => Ok(value),
        Err(e3d_io::db_element::DbElementError::UnknownAttribute { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

fn optional_ref_array_attr(
    element: &e3d_io::db_element::DbElement,
    attribute: &str,
) -> Result<Option<Vec<RefNo>>, e3d_io::db_element::DbElementError> {
    match element.get_ref_array(attribute) {
        Ok(value) => Ok(value),
        Err(e3d_io::db_element::DbElementError::UnknownAttribute { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

/// 读 T 端文件收集 [`AnchorSubtreeFacts`]。只读成员表、noun、`DESP`、`JOIS` / `JOIE` / `CREF` / `CFRA` / `PFRE`。
fn anchor_subtree_facts(target: &Arc<DbSet>, anchor: RefNo) -> anyhow::Result<AnchorSubtreeFacts> {
    let mut facts = AnchorSubtreeFacts::default();
    // `(元素, 已穿过的刀 / 宿主 noun)`：收刀照 e3d-model 的下钻——遇到刀 noun 就停；子树里自带的宿主
    // 连同名下的刀一起挪，它下面的刀不归锚点之上的宿主。
    let mut stack: Vec<(RefNo, Vec<&'static str>)> = vec![(anchor, Vec::new())];
    let desp_len = |element: &e3d_io::db_element::DbElement| -> anyhow::Result<usize> {
        Ok(element
            .get_double_array("DESP")
            .with_context(|| format!("DESP of {}", element.refno()))?
            .map_or(0, |desp| desp.len()))
    };
    while let Some((refno, crossed)) = stack.pop() {
        if !facts.inside.insert((refno.word0, refno.word1)) {
            continue;
        }
        if facts.inside.len() > ANCHOR_SUBTREE_CAP {
            facts.truncated = true;
            return Ok(facts);
        }
        let element = target.element(refno);
        let noun = element
            .element_type()
            .with_context(|| format!("noun of {refno} in anchor {anchor} subtree"))?;
        let mut below = crossed.clone();
        for (cutter, host) in HOST_CUTTERS {
            if noun == cutter {
                if !crossed.contains(&cutter)
                    && !crossed.contains(&host)
                    && desp_len(&element)? >= HOST_CUTTER_DESP_MIN
                {
                    facts.host_cutters.push((refno, cutter));
                }
                below.push(cutter);
            } else if noun == host {
                below.push(host);
            }
        }
        for (cutter, host) in FITTING_HOST_CUTTERS {
            if noun == cutter {
                if !crossed.contains(&cutter) && !crossed.contains(&host) {
                    facts.fitting_cutters.push((refno, cutter, host));
                }
                if !below.contains(&cutter) {
                    below.push(cutter);
                }
            } else if noun == host && !below.contains(&host) {
                below.push(host);
            }
        }
        match noun.as_str() {
            "GENSEC" | "SCTN" => {
                let is_expected_joint = |joint_noun: &str| match noun.as_str() {
                    "GENSEC" => matches!(joint_noun, "FIXING" | "PJOI"),
                    "SCTN" => matches!(
                        joint_noun,
                        "FIXING" | "SJOI" | "PJOI" | "SCOJ" | "PCOJ" | "SUBJ"
                    ),
                    _ => false,
                };
                for attribute in ["JOIS", "JOIE"] {
                    let Some(joint) = optional_ref_attr(&element, attribute)
                        .with_context(|| format!("{attribute} of {noun} {refno}"))?
                    else {
                        continue;
                    };
                    let matches_joint = if joint.dbno() != refno.dbno() {
                        true
                    } else {
                        let joint_el = target.element(joint);
                        joint_el
                            .exists()
                            .with_context(|| format!("exists {attribute} joint {joint} of {noun} {refno}"))?
                            && is_expected_joint(
                                &joint_el
                                    .element_type()
                                    .with_context(|| format!("noun of {attribute} joint {joint} of {noun} {refno}"))?,
                            )
                    };
                    if matches_joint {
                        facts.beam_joints.push((refno, attribute, joint));
                    }
                }
            }
            "FIXING" | "SJOI" | "PJOI" | "SCOJ" | "PCOJ" | "SUBJ" => {
                if let Some(beam) = optional_ref_attr(&element, "CREF")
                    .with_context(|| format!("CREF of {noun} {refno}"))?
                {
                    let is_expected_beam = |beam_noun: &str| match noun.as_str() {
                        "FIXING" | "PJOI" => matches!(beam_noun, "GENSEC" | "SCTN"),
                        "SJOI" | "SCOJ" | "PCOJ" | "SUBJ" => beam_noun == "SCTN",
                        _ => false,
                    };
                    let consumes = if beam.dbno() != refno.dbno() {
                        true
                    } else {
                        let beam_element = target.element(beam);
                        if beam_element
                            .exists()
                            .with_context(|| format!("exists CREF beam {beam} of {noun} {refno}"))?
                        {
                            let beam_noun = beam_element
                                .element_type()
                                .with_context(|| format!("noun of CREF beam {beam} of {noun} {refno}"))?;
                            if is_expected_beam(&beam_noun) {
                                let mut referenced = false;
                                for attribute in ["JOIS", "JOIE"] {
                                    if optional_ref_attr(&beam_element, attribute)
                                        .with_context(|| format!("{attribute} of {beam_noun} {beam}"))?
                                        == Some(refno)
                                    {
                                        referenced = true;
                                        break;
                                    }
                                }
                                referenced
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if consumes {
                        facts.joint_consumers.push((refno, beam));
                    }
                }
            }
            "CMPF" | "PFIT" => {
                if let Some(targets) = optional_ref_array_attr(&element, "CFRA")
                    .with_context(|| format!("CFRA of {noun} {refno}"))?
                {
                    for cofi in targets.into_iter().filter(RefNo::is_valid) {
                        let connected = if cofi.dbno() != refno.dbno() {
                            true
                        } else {
                            let cofi_el = target.element(cofi);
                            cofi_el
                                .exists()
                                .with_context(|| format!("exists CFRA peer {cofi} of {noun} {refno}"))?
                                && cofi_el
                                    .element_type()
                                    .with_context(|| format!("noun of CFRA peer {cofi} of {noun} {refno}"))?
                                    == "COFI"
                        };
                        if connected {
                            facts.cofi_links.push((refno, "CFRA", cofi));
                        }
                    }
                }
            }
            "COFI" => {
                let mut cursor = refno;
                let mut visited = BTreeSet::new();
                visited.insert((cursor.word0, cursor.word1));
                for hop in 0..8 {
                    let Some(peer) = optional_ref_attr(&target.element(cursor), "PFRE")
                        .with_context(|| format!("PFRE of COFI {cursor} (from {refno} hop {hop})"))?
                        .filter(RefNo::is_valid)
                    else {
                        break;
                    };
                    if peer.dbno() != refno.dbno() {
                        facts.cofi_links.push((refno, "PFRE", peer));
                        break;
                    }
                    let peer_el = target.element(peer);
                    if !peer_el
                        .exists()
                        .with_context(|| format!("exists PFRE peer {peer} of COFI {cursor}"))?
                    {
                        break;
                    }
                    let peer_noun = peer_el
                        .element_type()
                        .with_context(|| format!("noun of PFRE peer {peer} of COFI {cursor}"))?;
                    if matches!(peer_noun.as_str(), "CMPF" | "PFIT") {
                        facts.cofi_links.push((refno, "PFRE", peer));
                        break;
                    }
                    if peer_noun == "COFI" {
                        facts.cofi_links.push((refno, "PFRE", peer));
                        if !visited.insert((peer.word0, peer.word1)) {
                            break;
                        }
                        cursor = peer;
                        continue;
                    }
                    break;
                }
            }
            _ => {}
        }
        let members = element
            .member_refnos()
            .with_context(|| format!("members of {refno} in anchor {anchor} subtree"))?;
        for member in members.into_iter().rev() {
            stack.push((member, below.clone()));
        }
    }
    Ok(facts)
}

/// 锚点子树**越过锚点边界**的几何依赖（ADR-066 D1 规则 3 · 2026-09-30 补的三类，GitHub #36）。`lineage` 同
///    e3d-model `fixing_host_frame` 沿墙 spine 现算，`world_matrix` 在这条链上折出的 Δ 不是它真正的位移。
///    （GENSEC 名下的 datum `world_matrix` 认得，而且规则 M 已经挡在前面。）
/// 3. **跨锚点边界的结构连接**：子树里的 `GENSEC`（`FIXING`）与 `SCTN`（`SJOI` / `PJOI`）均从关节取负体扣梁端
///    （`e3d-model` 端切与关节标架跟随连接边联动），`CMPF`/`PFIT` 经 `CFRA <-> COFI.PFRE` 跨板开孔，且跨库一端一律算在外面。
///    原因带 `structural connection`。
fn anchor_subtree_exclusion(
    refno: RefNo,
    lineage: &[(RefnoEnum, String)],
    facts: &AnchorSubtreeFacts,
) -> Result<(), String> {
    if facts.truncated {
        return Err(format!(
            "anchor {refno} subtree exceeds {ANCHOR_SUBTREE_CAP} elements; host cutters / structural connections not vetted"
        ));
    }
    for (cutter_noun, host_noun) in HOST_CUTTERS {
        // 最近的宿主；中间隔着同名刀就收不到锚点这一支（e3d-model 的下钻遇刀就停）。
        let host = lineage
            .iter()
            .take_while(|(_, noun)| noun != cutter_noun)
            .find(|(_, noun)| noun == host_noun);
        let Some((host, _)) = host else {
            continue;
        };
        if let Some((cutter, _)) = facts
            .host_cutters
            .iter()
            .find(|(_, noun)| *noun == cutter_noun)
        {
            return Err(format!(
                "anchor {refno} moves host cutter {cutter_noun} {cutter} but not its host cutter owner {host_noun} {host}; \
                 the host cuts its hole from the cutter's world solid (e3d-model collect_host_cutters)"
            ));
        }
    }
    for (cutter_noun, host_noun) in FITTING_HOST_CUTTERS {
        let host = lineage
            .iter()
            .take_while(|(_, noun)| noun != cutter_noun)
            .find(|(_, noun)| noun == host_noun);
        let Some((host, _)) = host else {
            continue;
        };
        if let Some((cutter, _, _)) = facts
            .fitting_cutters
            .iter()
            .find(|(_, cutter, host_expected)| *cutter == cutter_noun && *host_expected == host_noun)
        {
            return Err(format!(
                "anchor {refno} moves fitting cutter {cutter_noun} {cutter} under {host_noun} {host}; \
                 the host takes its member fitting cuts (e3d-model host_fitting_mode)"
            ));
        }
    }
    for (index, (datum, datum_noun)) in lineage.iter().enumerate() {
        if !WALL_DATUM_NOUNS.contains(&datum_noun.as_str()) {
            continue;
        }
        let host = lineage[index + 1..]
            .iter()
            .find(|(_, noun)| !WALL_DATUM_NOUNS.contains(&noun.as_str()));
        if let Some((wall, _)) = host.filter(|(_, noun)| noun == "WALL") {
            return Err(format!(
                "anchor {refno} sits in the implicit datum frame of {datum_noun} {datum} on WALL {wall}; \
                 e3d-model fixing_host_frame computes that frame from the wall spine, so world_matrix's Δ is not its motion"
            ));
        }
    }
    let inside = |other: RefNo| {
        other.dbno() == refno.dbno() && facts.inside.contains(&(other.word0, other.word1))
    };
    if let Some((beam, attribute, joint)) = facts
        .beam_joints
        .iter()
        .find(|(_, _, joint)| !inside(*joint))
    {
        return Err(format!(
            "anchor {refno} carries beam {beam} whose {attribute} joint {joint} lies outside it; \
             the beam's end cut comes from that structural connection (e3d-model collect_joint_negatives) and does not move with Δ"
        ));
    }
    if let Some((joint, beam)) = facts
        .joint_consumers
        .iter()
        .find(|(_, beam)| !inside(*beam))
    {
        return Err(format!(
            "anchor {refno} carries joint {joint} of beam {beam} outside it; \
             that structural connection moves the beam's end cut with Δ while the beam stays"
        ));
    }
    if let Some((source, attribute, peer)) = facts
        .cofi_links
        .iter()
        .find(|(_, _, peer)| !inside(*peer))
    {
        return Err(format!(
            "anchor {refno} carries cross-panel connector {source} whose {attribute} peer {peer} lies outside it; \
             that structural connection crosses the rigid-motion boundary"
        ));
    }
    Ok(())
}

/// 一个只动了摆放的候选：`Δ = W_T·W_S⁻¹`（两端世界矩阵都在文件侧算），外加排除的判决
/// （候选自己：桥架件 / P23 / 负体 / 剖面数据 / 几何集；直接属主消费成员；祖先：`CWBRAN` / 点环容器 / 规则 M 结构件），
fn rigid_anchor(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    refno: RefNo,
    chain_t: &[RefnoEnum],
) -> anyhow::Result<CandidateKind> {
    let w_s = e3d_model::transform::world_matrix(&base.element(refno))
        .map_err(|error| anyhow::anyhow!("world matrix of {refno} at S: {error}"))?;
    let w_t = e3d_model::transform::world_matrix(&target.element(refno))
        .map_err(|error| anyhow::anyhow!("world matrix of {refno} at T: {error}"))?;
    let delta = w_t * w_s.inverse();
    let own_noun = target
        .element(refno)
        .element_type()
        .map_err(|error| anyhow::anyhow!("noun of {refno} at T: {error}"))?;
    let mut lineage: Vec<(RefnoEnum, String)> = Vec::with_capacity(chain_t.len());
    for ancestor in chain_t {
        let noun = target
            .element(refno_to_e3d(*ancestor))
            .element_type()
            .map_err(|error| anyhow::anyhow!("noun of ancestor {ancestor}: {error}"))?;
        lineage.push((*ancestor, noun));
    }
    let mut rigid = anchor_lineage_exclusion(refno, &own_noun, &lineage);
    if rigid.is_ok() {
        for (ancestor, noun) in &lineage {
            let element = target.element(refno_to_e3d(*ancestor));
            if e3d_model::category::derives_implied_tubes(&element)
                .map_err(|error| anyhow::anyhow!("route check of {ancestor}: {error}"))?
            {
                rigid = Err(format!("anchor inside route container {noun} {ancestor}"));
                break;
            }
        }
    }
    if rigid.is_ok() {
        let facts = anchor_subtree_facts(target, refno)?;
        rigid = anchor_subtree_exclusion(refno, &lineage, &facts);
    }
    Ok(CandidateKind::Anchor { delta, rigid })
}

/// 账本里去向 [`Disposition::NoModel`] 的候选（`(word0, word1)` 键）：两票元数据门放行的（只改了 `NAME` /
/// `DESC` 一类）、或改动落在没有模型归属的元素上的——e3d-model 没把它折进任何单元 / 派生容器，没有几何跟着变。
/// 去向）由 e3d-model `accounts_for` 判；这里只防御一下：同时还登记了别的去向的 refno 不算，宁可挡路。
fn no_model_candidates(ledger: &ChangeLedger) -> BTreeSet<(u32, u32)> {
    let mut no_model: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut otherwise: BTreeSet<(u32, u32)> = BTreeSet::new();
    for (key, disposition) in ledger.dispositions() {
        match disposition {
            Disposition::NoModel => {
                no_model.insert(*key);
            }
            Disposition::RolledUp | Disposition::Unresolved => {
                otherwise.insert(*key);
            }
        }
    }
    no_model.difference(&otherwise).copied().collect()
}

/// 把 e3d-model 的账本折成按根归因的候选表（刚体前移 ADR-066 与单元级发布 D10 共用，任一开关开着才调）。
/// 每个 refno 一条：账本里只动了摆放的（`placement_only`）算 `Anchor`；去向 `no_model` 的
/// 换类型 / 动成员 / 动了别的属性 / opaque / 读不出来）。
fn collect_rigid_motion_sources(
    plan: &UpdatePlan,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    owners: &BTreeMap<(u32, u32), RefNo>,
    roots_t: &[GenerationRoot],
    rigid_enabled: bool,
) -> RigidMotionSources {
    let mut out = RigidMotionSources {
        enabled: rigid_enabled,
        ..Default::default()
    };
    let anchors = plan.ledger.placement_only();
    let no_model = no_model_candidates(&plan.ledger);
    let mut kinds: BTreeMap<(u32, u32), (RefNo, Vec<String>, bool)> = BTreeMap::new();
    for entry in plan.ledger.entries() {
        let slot = kinds
            .entry((entry.refno.word0, entry.refno.word1))
            .or_insert_with(|| (entry.refno, Vec::new(), false));
        slot.1.push(format!("{:?}: {}", entry.kind, entry.detail));
        slot.2 |= matches!(
            entry.kind,
            ChangeKind::Deleted | ChangeKind::Reparented | ChangeKind::TypeChanged
        );
    }
    for (key, (refno, details, needs_base_chain)) in kinds {
        let chain_t = owner_chain_t(owners, refno);
        let chain_s = if needs_base_chain {
            match owner_chain_in_set(base, refno) {
                Ok(chain) => chain,
                Err(error) => {
                    out.notes
                        .push(format!("base owner chain of {refno} unreadable: {error:#}"));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let kind = if anchors.contains(&key) {
            if rigid_enabled {
                match rigid_anchor(base, target, refno, &chain_t) {
                    Ok(kind) => kind,
                    Err(error) => {
                        out.notes
                            .push(format!("placement anchor {refno} unreadable: {error:#}"));
                        CandidateKind::Other(format!("placement anchor unreadable: {error:#}"))
                    }
                }
            } else {
                CandidateKind::Other(format!(
                    "placement-only (Δ not computed: model_transform_cheap_path off): {}",
                    details.join("; ")
                ))
            }
        } else if no_model.contains(&key) {
            CandidateKind::NoModel(details.join("; "))
        } else {
            CandidateKind::Other(details.join("; "))
        };
        out.candidates.push(WindowCandidate {
            refno: refno_from_e3d(refno),
            kind,
            chain_t,
            chain_s,
        });
    }
    out.root_ancestors_t = roots_t
        .iter()
        .map(|root| (root.root, owner_chain_t(owners, refno_to_e3d(root.root))))
        .collect();
    out
}

/// `enumerate_generation_roots` 的并行版：先把 DFS 挂起集按弹出序串行展开到
/// `PARALLEL_TARGET_UNITS` 个待处理单元（展开即发射，发射序 = DFS 前序逐字不变；
/// 串行 DFS——每单元一个同会话 `DbSet`（`map_init` 按迭代分段开池，不用
fn enumerate_generation_roots_parallel(
    file: &Path,
    sesno: u32,
    db_type: &str,
    roots: &[RefNo],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    enumerate_generation_roots_parallel_with_bootstrap(None, file, sesno, db_type, roots, unit_types)
}

fn enumerate_generation_roots_parallel_with_bootstrap(
    bootstrap: Option<&Arc<DbSet>>,
    file: &Path,
    sesno: u32,
    db_type: &str,
    roots: &[RefNo],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    let per_root = enumerate_generation_roots_parallel_per_root(
        bootstrap, file, sesno, db_type, roots, unit_types,
    )?;
    Ok(per_root.into_iter().flatten().collect())
}

fn enumerate_generation_roots_parallel_per_root(
    bootstrap: Option<&Arc<DbSet>>,
    file: &Path,
    sesno: u32,
    db_type: &str,
    roots: &[RefNo],
    unit_types: &[String],
) -> anyhow::Result<Vec<Vec<GenerationRoot>>> {
    use rayon::prelude::*;

    const PARALLEL_TARGET_UNITS: usize = 64;
    const PARALLEL_MIN_SERIAL_NODES: usize = 2048;

    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let mut cached_schema = None;
    let owned_bootstrap = match bootstrap {
        Some(_) => None,
        None => {
            let schema = crate::data_interface::direct_store::DirectSchema::shared()?;
            let set = open_pinned_set(&schema, file, db_type, sesno)
                .context("pin db for root enumeration")?;
            cached_schema = Some(schema);
            Some(set)
        }
    };
    let bootstrap_ref = bootstrap
        .or(owned_bootstrap.as_ref())
        .expect("bootstrap DbSet present");

    let mut per_root_out = vec![Vec::new(); roots.len()];
    let mut per_root_claimed = Vec::with_capacity(roots.len());
    let mut all_frontier: Vec<(usize, RefnoEnum, bool)> = Vec::new();
    let mut visited_nodes: usize = 0;
    for (root_idx, &root) in roots.iter().enumerate() {
        let mut claimed = HashSet::new();
        let mut frontier: Vec<(RefnoEnum, bool)> = vec![(refno_from_e3d(root), false)];
        // 前沿 = DFS 挂起栈按弹出序展开。小子树先串行跑够节点阈值再切 rayon，避免开多份 DbSet 超过遍历本身耗时。
        while !frontier.is_empty()
            && (frontier.len() < PARALLEL_TARGET_UNITS || visited_nodes < PARALLEL_MIN_SERIAL_NODES)
        {
            let (current, inside_delivery) = frontier.pop().expect("frontier non-empty");
            visited_nodes += 1;
            let members = if !claimed.insert(current) {
                Vec::new()
            } else {
                let element = subtree_element_from_set(bootstrap_ref, current)?;
                let noun = normalized_noun(&element.noun);
                if matches!(noun.as_str(), "DBMETA" | "DBMDAT") {
                    Vec::new()
                } else {
                    let delivery = is_delivery_unit_noun(&noun, unit_types);
                    if delivery
                        || (!inside_delivery
                            && !is_coarse_hierarchy_noun(&noun)
                            && noun_is_significant(&noun))
                    {
                        per_root_out[root_idx].push(GenerationRoot {
                            root: current,
                            noun: noun.clone(),
                            name: element.name.trim().to_string(),
                            kind: if delivery {
                                GenerationRootKind::DeliveryUnit
                            } else {
                                GenerationRootKind::Normal
                            },
                        });
                    }
                    let next_inside = inside_delivery || delivery;
                    element
                        .members
                        .iter()
                        .map(|&member| (member, next_inside))
                        .collect()
                }
            };
            frontier.extend(members.into_iter().rev());
        }
        per_root_claimed.push(std::sync::Mutex::new(claimed));
        all_frontier.extend(
            frontier
                .into_iter()
                .rev()
                .map(|(node, inside)| (root_idx, node, inside)),
        );
    }
    if all_frontier.is_empty() {
        return Ok(per_root_out);
    }
    // 至少有一条子树凑足并行宽度：同一批只在并行前取一次 schema，各 rayon worker 复用本地 DbSet。
    let schema = match cached_schema {
        Some(schema) => schema,
        None => crate::data_interface::direct_store::DirectSchema::shared()?,
    };
    let db_type = db_type.to_string();
    let file = file.to_path_buf();
    let build_local = move || -> anyhow::Result<Arc<DbSet>> {
        open_pinned_set(&schema, &file, &db_type, sesno).context("pin db for root enumeration")
    };
    let units = all_frontier
        .par_iter()
        .map_init(&build_local, |local, &(root_idx, node, inside)| {
            // 这一段开库失败：把原因带回去，整次枚举按错误收场。
            let local = local
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            let claimed = &per_root_claimed[root_idx];
            let claim = |refno| {
                claimed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(refno)
            };
            let unit = enumerate_from_seeds([(node, inside)], unit_types, claim, |refno| {
                subtree_element_from_set(local, refno)
            })?;
            Ok((root_idx, unit))
        })
        .collect::<anyhow::Result<Vec<(usize, Vec<GenerationRoot>)>>>()?;
    for (root_idx, unit) in units {
        per_root_out[root_idx].extend(unit);
    }
    Ok(per_root_out)
}

fn nested_root_observation(
    roots: &[GenerationRoot],
    owners: &BTreeMap<(u32, u32), RefNo>,
) -> (usize, usize) {
    let root_keys: BTreeSet<(u32, u32)> = roots
        .iter()
        .map(|root| {
            let refno = refno_to_e3d(root.root);
            (refno.word0, refno.word1)
        })
        .collect();
    let root_is_nested = |start: (u32, u32)| {
        let mut current = start;
        let mut seen = BTreeSet::new();
        for _ in 0..256 {
            if !seen.insert(current) {
                return false;
            }
            let Some(owner) = owners.get(&current) else {
                return false;
            };
            let owner_key = (owner.word0, owner.word1);
            if owner_key == current {
                return false;
            }
            if root_keys.contains(&owner_key) {
                return true;
            }
            current = owner_key;
        }
        false
    };
    // 两段计数都是 `owners`/`root_keys` 上的纯读闭包，直接并行——
    use rayon::prelude::*;
    let nested_roots = root_keys
        .iter()
        .collect::<Vec<_>>()
        .par_iter()
        .filter(|root| root_is_nested(***root))
        .count();
    let duplicate_coverage_elements = owners
        .keys()
        .collect::<Vec<_>>()
        .par_iter()
        .filter(|start| {
            let mut current = ***start;
            let mut seen = BTreeSet::new();
            let mut covering_roots = usize::from(root_keys.contains(&current));
            for _ in 0..256 {
                if !seen.insert(current) {
                    break;
                }
                let Some(owner) = owners.get(&current) else {
                    break;
                };
                let owner_key = (owner.word0, owner.word1);
                if owner_key == current {
                    break;
                }
                covering_roots += usize::from(root_keys.contains(&owner_key));
                if covering_roots >= 2 {
                    return true;
                }
                current = owner_key;
            }
            false
        })
        .count();
    (nested_roots, duplicate_coverage_elements)
}

fn under_xgeometry_in_set(set: &Arc<DbSet>, refno: RefNo) -> anyhow::Result<bool> {
    let mut current = set.element(refno);
    let mut seen = BTreeSet::new();
    for _ in 0..256 {
        let key = (current.refno().word0, current.refno().word1);
        anyhow::ensure!(
            seen.insert(key),
            "XGEOM owner chain contains a cycle at {}",
            current.refno()
        );
        if current.element_type()?.eq_ignore_ascii_case("XGEOM") {
            return Ok(true);
        }
        match current.owner()? {
            Some(owner) if owner.refno() != current.refno() => current = owner,
            _ => return Ok(false),
        }
    }
    anyhow::bail!("XGEOM owner chain exceeds 256 elements from {refno}")
}

fn xgeometry_gate_observed(
    created: bool,
    deleted: bool,
    pre: Option<bool>,
    post: Option<bool>,
) -> Option<bool> {
    if created && !deleted {
        post
    } else if deleted && !created {
        pre
    } else {
        Some(pre? && post?)
    }
}

fn observe_xgeometry_candidates(
    plan: &UpdatePlan,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
) -> (usize, usize) {
    let mut candidates = BTreeMap::<(u32, u32), (RefNo, bool, bool)>::new();
    for entry in plan.ledger.entries() {
        let state = candidates
            .entry((entry.refno.word0, entry.refno.word1))
            .or_insert((entry.refno, false, false));
        state.1 |= entry.kind == ChangeKind::Created;
        state.2 |= entry.kind == ChangeKind::Deleted;
    }
    let mut observed = 0;
    let mut unreadable = 0;
    for (_, (refno, created, deleted)) in candidates {
        let pre = (!created || deleted)
            .then(|| under_xgeometry_in_set(base, refno).ok())
            .flatten();
        let post = (!deleted || created)
            .then(|| under_xgeometry_in_set(target, refno).ok())
            .flatten();
        match xgeometry_gate_observed(created, deleted, pre, post) {
            Some(true) => observed += 1,
            Some(false) => {}
            None => unreadable += 1,
        }
    }
    (observed, unreadable)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WindowCollectPolicy {
    pub skip_metadata_only_changes: bool,
    pub entry_drop_no_geometry: bool,
    pub rigid_enabled: bool,
    pub unit_level_enabled: bool,
    pub structural_on: bool,
    pub cable_on: bool,
    pub design_on: bool,
}

impl WindowCollectPolicy {
    pub(crate) fn from_options() -> Self {
        let structural_on = crate::options::model_structural_connection_cascade();
        let cable_on = crate::options::model_cable_endpoint_cascade();
        let design_on = crate::options::model_design_reference_cascade();
        Self {
            skip_metadata_only_changes: crate::options::model_skip_metadata_only_changes(),
            entry_drop_no_geometry: crate::options::model_entry_drop_no_geometry(),
            rigid_enabled: crate::options::model_transform_cheap_path(),
            unit_level_enabled: crate::options::model_unit_level_publish()
                && structural_on
                && cable_on
                && design_on,
            structural_on,
            cable_on,
            design_on,
        }
    }

    pub(crate) fn with_structural(mut self, on: bool) -> Self {
        self.structural_on = on;
        self.unit_level_enabled = crate::options::model_unit_level_publish()
            && self.structural_on
            && self.cable_on
            && self.design_on;
        self
    }

    pub(crate) fn with_cable(mut self, on: bool) -> Self {
        self.cable_on = on;
        self.unit_level_enabled = crate::options::model_unit_level_publish()
            && self.structural_on
            && self.cable_on
            && self.design_on;
        self
    }
}

impl WindowRootSources {
    /// 一次窗口的全部文件侧工作：索引差分 → `plan_update` → 祖先闭包 → `DbSet@T` 根枚举。
    /// 阻塞 I/O，异步上下文请放进 `spawn_blocking`。
    pub fn collect(
        file: &Path,
        base_sesno: u32,
        target_sesno: u32,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        unit_types: &[String],
        design_dbs: &[crate::data_interface::reverse_reference::SourceDb],
    ) -> anyhow::Result<Self> {
        let structural_on = crate::options::model_structural_connection_cascade();
        let cable_on = crate::options::model_cable_endpoint_cascade();
        let design_on = crate::options::model_design_reference_cascade();
        let unit_level_enabled = crate::options::model_unit_level_publish()
            && structural_on
            && cable_on
            && design_on;
        Self::collect_with_policy(
            file,
            base_sesno,
            target_sesno,
            base,
            target,
            unit_types,
            design_dbs,
            WindowCollectPolicy {
                skip_metadata_only_changes: crate::options::model_skip_metadata_only_changes(),
                entry_drop_no_geometry: crate::options::model_entry_drop_no_geometry(),
                rigid_enabled: crate::options::model_transform_cheap_path(),
                unit_level_enabled,
                structural_on,
                cable_on,
                design_on,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn collect_with_policy(
        file: &Path,
        base_sesno: u32,
        target_sesno: u32,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        unit_types: &[String],
        design_dbs: &[crate::data_interface::reverse_reference::SourceDb],
        policy: WindowCollectPolicy,
    ) -> anyhow::Result<Self> {
        let mut timings = WindowSourceTimings::default();
        let mut tick = Instant::now();
        let window = collect_window(file, base_sesno, target_sesno).with_context(|| {
            format!(
                "collect window {base_sesno}→{target_sesno} of {}",
                file.display()
            )
        })?;
        // 元数据门（2026-09-08，默认开；S6 起两票 = 字典 DCHC=0 ∧ 生成器不读）：只改了 NAME / DESC
        // 一类、或 core 不重画且我们不读的属性的候选不上卷、不级联。谓词是 gen-model 的
        // （`change_metadata_tier` → `model_impact`），e3d-model 只收一个闭包并按档计数；关着时逐位回到 `plan_update`。
        let tiers = std::cell::RefCell::new(BTreeMap::<(u32, u32), NoModelTier>::new());
        // GitHub #76：放行的候选里，变了的属性**不带戳**的那些不做祖先闭包的种子（`metadata_only_change_seeds_no_root`）
        let unseeded = std::cell::RefCell::new(BTreeSet::<(u32, u32)>::new());
        let uda_catalog = target.uda_catalog().map(Arc::as_ref);
        let plan = if policy.skip_metadata_only_changes {
            plan_update_with(
                base,
                target,
                &window,
                PlanLimits::default(),
                |diff: &ElementDiff| {
                    let tier = change_metadata_tier_with_uda(diff, uda_catalog);
                    if let (Some(tier), Some(key)) = (
                        tier,
                        crate::data_interface::task_change_list::parse_refno_key(&diff.refno),
                    ) {
                        tiers.borrow_mut().insert(key, tier);
                        if metadata_only_change_seeds_no_root_with_uda(diff, uda_catalog) {
                            unseeded.borrow_mut().insert(key);
                        }
                    }
                    tier
                },
            )
        } else {
            plan_update(base, target, &window)
        };
        let tiers = tiers.into_inner();
        let unseeded = unseeded.into_inner();
        let cache_stamp_refnos: BTreeSet<(u32, u32)> = tiers
            .iter()
            .filter_map(|(&key, &tier)| (tier == NoModelTier::CacheStamp).then_some(key))
            .collect();
        timings.ledger = lap(&mut tick);
        let drop_no_geometry = policy.entry_drop_no_geometry;
        let closure = if drop_no_geometry || !unseeded.is_empty() {
            plan.affected_closure_filtering_ledger(base, target, |entry| {
                // 删除与类型变化可能需要清旧几何；即便账本有 noun 也保守保留。
                if matches!(entry.kind, ChangeKind::Deleted | ChangeKind::TypeChanged) {
                    return true;
                }
                // GitHub #76：门放行且不带戳的候选不做种子——几何不读它、E3D 也没给它盖戳，它的根不因它而变。
                if unseeded.contains(&(entry.refno.word0, entry.refno.word1)) {
                    return false;
                }
                !(drop_no_geometry
                    && crate::data_interface::model_impact::noun_is_no_geometry_model_entry(
                        &entry.noun,
                    ))
            })
        } else {
            plan.affected_closure(base, target)
        };
        timings.closure = lap(&mut tick);
        let (xgeometry_observed, xgeometry_unreadable) =
            observe_xgeometry_candidates(&plan, base, target);
        timings.xgeometry = lap(&mut tick);
        // `roots_S`：左端文件上的根集（ADR-079）。左端是模型水位，它承诺 S 时刻的每个根都已发布，
        let (base_index, index_t_pair) = rayon::join(
            || {
                let started = Instant::now();
                scan_index_cached(file, Some(base_sesno))
                    .with_context(|| format!("scan index of {} at {base_sesno}", file.display()))
                    .map(|index| (index, started.elapsed()))
            },
            || {
                let started = Instant::now();
                scan_index_cached(file, Some(target_sesno))
                    .with_context(|| format!("scan index of {} at {target_sesno}", file.display()))
                    .map(|index| (index, started.elapsed()))
            },
        );
        let (base_index_inner, index_s_elapsed) = base_index?;
        let (index_inner, index_t_elapsed) = index_t_pair?;
        let base_index = Arc::new(base_index_inner);
        timings.index_s = index_s_elapsed;
        timings.index_t = index_t_elapsed;
        // 双扫并行时墙钟不归入任何 lap 分项——各自 CPU 时长已记入 index_s/index_t，tick 从这里重新起算。
        let _ = lap(&mut tick);
        // GitHub #68 第 1 步：上一窗在同一文件上枚举过的 `roots_T`（会话 == S、口径与索引形状都对得上）就是这一窗的
        // `roots_S`；认不出来照旧在 `DbSet@S` 上全枚举。
        let roots_s_full: Arc<Vec<GenerationRoot>> =
            match cached_root_set(base_index.dbnum, file, base_sesno, unit_types, &base_index) {
                Some(cached) => {
                    timings.roots_s_mode = "cached";
                    cached
                }
                None => {
                    timings.roots_s_mode = "full";
                    Arc::new(
                        enumerate_generation_roots_parallel_with_bootstrap(
                            Some(base),
                            file,
                            base_sesno,
                            &base_index.db_type,
                            &base_index.roots,
                            unit_types,
                        )
                        .with_context(|| {
                            format!(
                                "enumerate generation roots of {} at {base_sesno}",
                                file.display()
                            )
                        })?,
                    )
                }
            };
        let roots_s = roots_s_full
            .iter()
            .map(PersistedRoot::from)
            .collect::<Vec<_>>();
        timings.roots_s = lap(&mut tick);
        let index = Arc::new(index_inner);
        // GitHub #68 第 2 步：T 端只重枚举账本触到的顶层子树，其余沿用 S 端根集；debug 构建 / 开了对拍时同时跑
        let full_target_roots = || {
            enumerate_generation_roots_parallel_with_bootstrap(
                Some(target),
                file,
                target_sesno,
                &index.db_type,
                &index.roots,
                unit_types,
            )
            .with_context(|| {
                format!(
                    "enumerate generation roots of {} at {target_sesno}",
                    file.display()
                )
            })
        };
        let incremental = if root_set_reuse_enabled() {
            incremental_target_roots(
                base,
                &base_index,
                &roots_s_full,
                target,
                &index,
                &plan,
                |members| {
                    let e3d_roots: Vec<RefNo> = members.iter().copied().map(refno_to_e3d).collect();
                    enumerate_generation_roots_parallel_per_root(
                        Some(target),
                        file,
                        target_sesno,
                        &index.db_type,
                        &e3d_roots,
                        unit_types,
                    )
                    .with_context(|| {
                        format!(
                            "enumerate generation roots of {} ({} touched subtrees) at {target_sesno}",
                            file.display(),
                            e3d_roots.len()
                        )
                    })
                },
            )?
        } else {
            None
        };
        let roots_t = match incremental {
            Some(incremental) if root_enumeration_parity_enabled() => {
                let parity_started = Instant::now();
                let full = full_target_roots()?;
                timings.parity = parity_started.elapsed();
                if full == incremental {
                    timings.roots_t_mode = "incremental+parity";
                    incremental
                } else {
                    timings.roots_t_mode = "parity-mismatch";
                    println!(
                        "[窗口规划] 增量根枚举与全枚举不一致 dbnum={} window {base_sesno}→{target_sesno}：增量 {} 根 / \
                         全 {} 根，这一窗改用全枚举（GitHub #68）",
                        index.dbnum,
                        incremental.len(),
                        full.len()
                    );
                    full
                }
            }
            Some(incremental) => {
                timings.roots_t_mode = "incremental";
                incremental
            }
            None => {
                timings.roots_t_mode = "full";
                full_target_roots()?
            }
        };
        remember_root_set(
            index.dbnum,
            file,
            target_sesno,
            unit_types,
            &index,
            Arc::new(roots_t.clone()),
        );
        timings.roots_t = lap(&mut tick);
        let (nested_roots, duplicate_coverage_elements) =
            nested_root_observation(&roots_t, index.owners.as_ref());
        timings.nested = lap(&mut tick);
        // 变化清单的候选（W3）：账本 + T 端属主表在手，删除 / 改挂 / 换类型的再读一次 S 端链（有界）。
        let changes = crate::data_interface::task_change_list::collect_candidates(
            &plan,
            index.owners.as_ref(),
            |refno| owner_chain_in_set(base, refno),
            &tiers,
        );
        let configured_room_noun = crate::fast_model::room_topology::RoomHierarchy::configured()
            .map(|hierarchy| hierarchy.room_noun().to_string());
        let type_changed_base_room_nouns: Vec<(RefNo, String)> = plan
            .ledger
            .entries()
            .iter()
            .filter(|entry| entry.kind == ChangeKind::TypeChanged)
            .filter_map(|entry| {
                let el = base.element(entry.refno);
                if el.exists().ok()? {
                    let base_noun = el.element_type().ok()?;
                    if crate::data_interface::room_recompute::is_room_definition_noun(
                        &base_noun,
                        configured_room_noun.as_deref(),
                    ) {
                        return Some((entry.refno, base_noun));
                    }
                }
                None
            })
            .collect();
        let has_direct_room_trigger = crate::data_interface::room_recompute::room_definition_change_excluding_cache_stamps_with_room_noun(
            plan.ledger.entries(),
            &cache_stamp_refnos,
            configured_room_noun.as_deref(),
        )
        .is_some()
            || !type_changed_base_room_nouns.is_empty();
        let panel_descendant_room_changes: Vec<(RefNo, String, RefNo)> = if has_direct_room_trigger {
            Vec::new()
        } else {
            let pane_hash = e3d_attlib::db1_hash("PANE");
            plan.ledger
                .entries()
                .iter()
                .filter(|entry| entry.kind != ChangeKind::Unresolved)
                .filter(|entry| {
                    !(entry.kind == ChangeKind::AttributesModified
                        && cache_stamp_refnos.contains(&(entry.refno.word0, entry.refno.word1)))
                })
                .filter(|entry| {
                    !crate::data_interface::room_recompute::is_room_definition_noun(
                        &entry.noun,
                        configured_room_noun.as_deref(),
                    )
                })
                .filter_map(|entry| {
                    if let Some(panel) =
                        find_pane_ancestor_in_index(&index, entry.refno, pane_hash)
                    {
                        return Some((entry.refno, entry.noun.clone(), panel));
                    }
                    let needs_base_lookup = matches!(
                        entry.kind,
                        ChangeKind::Deleted | ChangeKind::Reparented | ChangeKind::TypeChanged
                    ) || !index
                        .owners
                        .contains_key(&(entry.refno.word0, entry.refno.word1));
                    if needs_base_lookup
                        && let Some(panel) =
                            find_pane_ancestor_in_index(&base_index, entry.refno, pane_hash)
                    {
                        return Some((entry.refno, entry.noun.clone(), panel));
                    }
                    None
                })
                .collect()
        };
        timings.changes = lap(&mut tick);
        // 按根归因的候选表（刚体前移 ADR-066 与单元级发布 D10 共用）：两个开关都关 = 候选表空，下游产物
        let rigid_enabled = policy.rigid_enabled;
        let unit_level_enabled = policy.unit_level_enabled;
        let rigid = if rigid_enabled || unit_level_enabled {
            collect_rigid_motion_sources(
                &plan,
                base,
                target,
                index.owners.as_ref(),
                &roots_t,
                rigid_enabled,
            )
        } else {
            RigidMotionSources::default()
        };
        timings.rigid = lap(&mut tick);
        // C2/C8/P4 三条级联互不依赖、只读同一份窗口现场：串行时每条都按 design_dbs
        let structural_on = policy.structural_on;
        let cable_on = policy.cable_on;
        let design_on = policy.design_on;
        let (
            (structural_connection, structural_ms),
            (mut cable_endpoint, mut cable_ms),
            (design_reference, design_ref_ms),
        ) = std::thread::scope(|scope| {
            let structural = structural_on.then(|| {
                    scope.spawn(|| {
                        let started = Instant::now();
                        let cascade =
                            crate::data_interface::structural_connection::StructuralConnectionCascade::collect(
                                &plan,
                                base,
                                target,
                                &index.owners,
                                &roots_t,
                            );
                        (cascade, started.elapsed())
                    })
                });
            let cable = cable_on.then(|| {
                scope.spawn(|| {
                    let started = Instant::now();
                    let sources = crate::data_interface::cable_endpoint::sources_from_plan_with_base_set(
                        &plan,
                        Some(base),
                        &base_index.owners,
                        &index.owners,
                        &roots_s_full,
                        &roots_t,
                    );
                    let cascade =
                        crate::data_interface::cable_endpoint::CableEndpointCascade::from_sources_with_base(
                            &sources,
                            file,
                            target_sesno,
                            &base_index.owners,
                            &index.owners,
                            &roots_t,
                        )
                        .with_foreign_members_for_sources_with_base(
                            &sources,
                            &base_index.owners,
                            &index.owners,
                            index.dbnum,
                            design_dbs,
                        );
                    (cascade, started.elapsed())
                })
            });
            let design = design_on.then(|| {
                scope.spawn(|| {
                    let started = Instant::now();
                    let cascade =
                        crate::data_interface::reverse_reference::DesignReferenceCascade::collect(
                            &plan,
                            index.dbnum,
                            file,
                            target_sesno,
                            design_dbs,
                            &index.owners,
                            &roots_t,
                            base,
                            target,
                        );
                    (cascade, started.elapsed())
                })
            });
            // 开关关 = 对应 handle 为 None，直接 off()，不占线程。
            let (structural_connection, structural_ms) = match structural {
                Some(handle) => handle.join().expect("结构连接级联线程 panic"),
                None => (
                    crate::data_interface::structural_connection::StructuralConnectionCascade::off(
                    ),
                    Duration::ZERO,
                ),
            };
            let (cable_endpoint, cable_ms) = match cable {
                Some(handle) => handle.join().expect("电缆端点级联线程 panic"),
                None => (
                    crate::data_interface::cable_endpoint::CableEndpointCascade::off(),
                    Duration::ZERO,
                ),
            };
            let (design_reference, design_ref_ms) = match design {
                Some(handle) => handle.join().expect("设计引用级联线程 panic"),
                None => (
                    crate::data_interface::reverse_reference::DesignReferenceCascade::off(),
                    Duration::ZERO,
                ),
            };
            (
                (structural_connection, structural_ms),
                (cable_endpoint, cable_ms),
                (design_reference, design_ref_ms),
            )
        });
        // GitHub #333：设计引用级联（如 POSREF）命中的同库下游 CWBRAN / EQUI 不在窗口账本里，
        if cable_on && design_on && !design_reference.referrer_roots.is_empty() {
            let secondary = crate::data_interface::cable_endpoint::secondary_sources_from_roots(
                &design_reference.referrer_roots,
                &index.owners,
                &roots_t,
            );
            if !secondary.is_empty() {
                let started = Instant::now();
                let extra = crate::data_interface::cable_endpoint::CableEndpointCascade::from_sources(
                    &secondary,
                    file,
                    target_sesno,
                    &index.owners,
                    &roots_t,
                )
                .with_foreign_members_for_sources(
                    &secondary,
                    &index.owners,
                    index.dbnum,
                    design_dbs,
                );
                cable_endpoint.absorb(extra);
                cable_ms += started.elapsed();
            }
        }
        timings.cascade_structural = structural_ms;
        timings.cascade_cable = cable_ms;
        timings.cascade_design_ref = design_ref_ms;
        // GitHub #159：把「几个成员问不出会话 / 开不了库」变成两个可见的数。
        // `unreadable_members` 直接数 `design_dbs` 里 `sesno: None` 的那些——那是
        // `design_members` 当场问不出会话的成员（文件不在、被占、会话头读挂），
        // 这两格与 `cascade_degraded` 是两件事：那一位说「整窗退化了」，这两格说
        {
            timings.unreadable_members = count_unreadable_cascade_members(
                design_dbs,
                &structural_connection,
                &cable_endpoint,
            );
            timings.unreadable_dbs = design_reference.unreadable_dbs.len();
        }
        timings.cascades = lap(&mut tick);
        // 覆盖账（计划 D3）：被删单元的 S 端属主链在这里取——两端 `DbSet` 都在手，之后只剩纯比对。
        let removed_units = collect_removed_units(&plan, base);
        timings.removed = lap(&mut tick);
        let index_keys = index.owners.len();
        // Issue #50：把窗口计划与已打开的两端 `DbSet` / `SourceIndex` 存入有界缓存，供 `UnitDeltaProducer::open` 直接复用。
        // 载荷自带分域键（dbnum + file + 窗），插入时由它派生，规划器不再另传一份键。两端集合的依赖会话表
        crate::fast_model::e3d_model_service::insert_window_plan_sets(
            crate::fast_model::e3d_model_service::window_plan_sets(
                index.dbnum,
                file,
                base_sesno,
                target_sesno,
                &plan,
                Some(
                    crate::fast_model::e3d_model_service::CachedWindowInputs::planned(
                        base.clone(),
                        base_index,
                        target.clone(),
                        index,
                    ),
                ),
            ),
        );
        timings.cache = lap(&mut tick);
        Ok(Self {
            base_sesno,
            target_sesno,
            roots_s,
            roots_t,
            plan,
            closure,
            removed_units,
            index_keys,
            xgeometry_observed,
            xgeometry_unreadable,
            nested_roots,
            duplicate_coverage_elements,
            structural_connection,
            cable_endpoint,
            design_reference,
            rigid,
            changes,
            cache_stamp_refnos,
            type_changed_base_room_nouns,
            panel_descendant_room_changes,
            timings,
        })
    }

    /// 闭包**直接**命中的根：`(roots_S ∪ roots_T) ∩ closure`，`expand_touched` 之前那一份。
    fn directly_touched(&self, roots_s: &[PersistedRoot]) -> BTreeSet<RefnoEnum> {
        roots_s
            .iter()
            .map(|root| root.refno)
            .chain(self.roots_t.iter().map(|root| root.root))
            .filter(|refno| self.closure.contains(refno_to_e3d(*refno)))
            .collect()
    }

    /// 刚体前移（ADR-066）的分桶，在 [`Self::impact`] 之后调。`expanded` = 三条级联扩展
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn rigid_motion(
        &self,
        roots_s: &[PersistedRoot],
        settled: &BTreeSet<RefnoEnum>,
        impact: &WindowImpact,
    ) -> TransformClassification {
        self.rigid_motion_with_degraded(roots_s, settled, impact, None)
    }

    /// 携带窗口级 `plan.degraded`（含 `reconcile_uncovered_removed_units` 退化）的刚体分桶：
    /// 一旦窗口被标记为退化，即便 `impact.degraded_reason()` 为 `None` 也必须整窗禁用刚体前移。
    pub(crate) fn rigid_motion_with_degraded(
        &self,
        roots_s: &[PersistedRoot],
        settled: &BTreeSet<RefnoEnum>,
        impact: &WindowImpact,
        plan_degraded: Option<&str>,
    ) -> TransformClassification {
        if let Some(reason) = self.rigid_motion_cascade_off() {
            return TransformClassification {
                transform: BTreeMap::new(),
                rejected: self
                    .roots_t
                    .iter()
                    .filter(|root| impact.touched.contains(&root.root))
                    .map(|root| (root.root, reason.clone()))
                    .collect(),
            };
        }
        let direct = self.directly_touched(roots_s);
        let expanded: BTreeSet<RefnoEnum> = impact
            .touched
            .difference(&direct)
            .copied()
            .chain(self.cascaded_roots())
            .collect();
        let impact_degraded = impact.degraded_reason();
        let degraded = plan_degraded.or(impact_degraded.as_deref());
        classify_transform_roots(
            &self.roots_t,
            &self.rigid.root_ancestors_t,
            settled,
            &impact.touched,
            &expanded,
            degraded,
            &self.rigid.candidates,
            self.rigid.enabled,
        )
    }

    /// 刚体前移的级联前置：P4（设计引用级联）要开着。同一根里靠 `POSREF` 一类引用定位、却不在锚点子树里的
    /// 目标集（[`Self::cascaded_roots`]）。C2 / C8 不在此列：跨锚点边界的 GENSEC 关节由 `anchor_subtree_exclusion`
    /// 单独挡，电缆自成一根、不会与锚点同根。刚体开关本身关着时回 `None`——没有这条路，谈不上前置。
    pub(crate) fn rigid_motion_cascade_off(&self) -> Option<String> {
        (self.rigid.enabled && !self.design_reference.enabled).then(|| {
            "cascade off: model_design_reference_cascade (P4) — a same-root element positioned by \
             reference to the anchor is only stamped, so nothing would send this root back to regen"
                .to_string()
        })
    }

    /// 三条级联扩展（C2 / C8 / P4）各自要并进 `touched` 的根——**按各自的目标集取**，不是 `touched \ direct`：
    /// 一根可以既被闭包直接命中、又是某条级联的对端，`touched \ direct` 会把它算成「直接命中」，而它在
    /// 级联那一头的理由（对端变了、几何要跟）局部 DESI 差分看不见。开关关着的级联目标集为空。
    pub(crate) fn cascaded_roots(&self) -> BTreeSet<RefnoEnum> {
        let mut out = BTreeSet::new();
        if self.structural_connection.enabled {
            out.extend(self.structural_connection.far_end_roots.iter().copied());
        }
        if self.cable_endpoint.enabled {
            out.extend(self.cable_endpoint.referrer_roots.iter().copied());
        }
        if self.design_reference.enabled {
            out.extend(self.design_reference.referrer_roots.iter().copied());
        }
        out
    }

    /// 单元级发布要避开的 regen 根（GitHub #144）：`plan.regen` 里是三条级联目标的那些（[`Self::cascaded_roots`]），
    /// 级联把一根并进 `regen` 的理由——对端 / 被引用者变了、它名下另一件的几何要跟——在这根自己的 DESI 差分里
    /// 原先也在那一半里；2026-11-12 起 e3d-model `plan_update` 自己的关节级联接上了这两种，对端由它在单元这一层
    pub(crate) fn unit_publish_cascade_targets(&self, plan: &WindowRootPlan) -> Vec<String> {
        let cascaded = self.cascaded_roots();
        plan.regen
            .iter()
            .filter(|root| cascaded.contains(&root.root))
            .map(|root| root.root.to_pdms_str())
            .collect()
    }

    /// 三条级联命中、却落在**别的设计库**里的元素——跨库交接的输入（GitHub #34 前置 2 / #35 / #143）：C2 的跨库对端、
    /// C8 的跨库引用者、P4 里触发了的跨库引用者（`POSREF` 直接引用者与带条件 `COMPRE` 引用者）。关着的级联那一份是空的。
    pub(crate) fn cross_db_cascade_elements(&self) -> impl Iterator<Item = e3d_io::RefNo> + '_ {
        self.structural_connection
            .far_end_cross_db
            .iter()
            .map(|far_end| far_end.target)
            .chain(self.cable_endpoint.foreign_referrer_elements())
            .chain(self.design_reference.handoff_referrer_elements())
            .chain(self.plan.foreign_targets.iter().map(|ft| ft.target))
    }

    /// D10 的前置（用户 2026-09-17 拍板「级联关着 ⇒ D10 不分桶」，安全优先）：三条级联 C2 / C8 / P4 **都开着**
    /// 才分桶。理由：跨根设计引用（`JOIS` / `JOIE` / `CREF` / `CFRA` / `STAREF` / `ENDREF` / `POSREF`）的引用者
    pub(crate) fn no_model_only_cascades_off(&self) -> Option<String> {
        let off: Vec<&str> = [
            (
                self.structural_connection.enabled,
                "model_structural_connection_cascade",
            ),
            (self.cable_endpoint.enabled, "model_cable_endpoint_cascade"),
            (
                self.design_reference.enabled,
                "model_design_reference_cascade",
            ),
        ]
        .into_iter()
        .filter_map(|(enabled, name)| (!enabled).then_some(name))
        .collect();
        (!off.is_empty()).then(|| off.join(" / "))
    }

    /// 单元级发布 D10 的分桶，在 [`Self::impact`] 与 `plan_window_roots` 之后调：`plan.regen` 里哪些根这一窗
    pub(crate) fn no_model_only(
        &self,
        roots_s: &[PersistedRoot],
        settled: &BTreeSet<RefnoEnum>,
        impact: &WindowImpact,
        plan: &WindowRootPlan,
    ) -> NoModelOnlyClassification {
        classify_no_model_only_roots(
            &plan.regen,
            settled,
            &self.directly_touched(roots_s),
            &self.cascaded_roots(),
            impact.degraded_reason().as_deref(),
            self.no_model_only_cascades_off().as_deref(),
            &self.rigid.candidates,
        )
    }

    /// `roots_S ∪ roots_T` 里哪些根被这一窗波及（`UpdatePlan::touches_roots` 的判据），
    pub fn impact(&self, roots_s: &[PersistedRoot]) -> WindowImpact {
        let mut touched = self.directly_touched(roots_s);
        // C2 连接扩展：touched → roots 映射之后、`regen = touched ∩ roots_T` 之前，把结构连接
        self.structural_connection.expand_touched(&mut touched);
        // C8 同上：引用者（电缆）的根都取自 roots_T；开关关时是空操作。
        self.cable_endpoint.expand_touched(&mut touched);
        // P4 同上：`POSREF` 引用者的根都取自 roots_T；开关关时是空操作。
        self.design_reference.expand_touched(&mut touched);
        WindowImpact {
            touched,
            closure_complete: self.closure.is_complete(),
            cascade_degraded: combine_cascade_degraded_reasons(
                &self.design_reference,
                &self.cable_endpoint,
                &self.plan.report.derived_stale_unreadable,
                &self.plan.report.notes,
            ),
            unresolved: self.plan.report.unresolved.len(),
            candidates: self.plan.report.candidates,
            cache_stamp: self.plan.report.cache_stamp,
            index_keys: self.index_keys,
        }
    }
}

pub(crate) fn is_unreadable_plan_note(detail: &str) -> bool {
    detail.contains("读挂")
        || detail.contains("读不出")
        || detail.contains("反向引用表打开失败")
        || detail.contains("反向引用表失败")
        || detail.contains("反向引用查询失败")
}

fn combine_cascade_degraded_reasons(
    design_reference: &crate::data_interface::reverse_reference::DesignReferenceCascade,
    cable_endpoint: &crate::data_interface::cable_endpoint::CableEndpointCascade,
    derived_stale_unreadable: &[e3d_model::pipeline::Incident],
    plan_notes: &[e3d_model::pipeline::Incident],
) -> Option<String> {
    let cable_reason = cable_endpoint.degraded_reason();
    let derived_reason = derived_stale_unreadable.first().map(|first| {
        format!(
            "derived_stale_unreadable={} ({} {}: {})",
            derived_stale_unreadable.len(),
            first.noun,
            first.refno,
            first.detail
        )
    });
    let unreadable_notes: Vec<&e3d_model::pipeline::Incident> = plan_notes
        .iter()
        .filter(|note| is_unreadable_plan_note(&note.detail))
        .collect();
    let notes_reason = unreadable_notes.first().map(|first| {
        format!(
            "plan_notes_unreadable={} ({} {}: {})",
            unreadable_notes.len(),
            first.noun,
            first.refno,
            first.detail
        )
    });
    let parts: Vec<&str> = [
        design_reference.degraded.as_deref(),
        cable_reason.as_deref(),
        derived_reason.as_deref(),
        notes_reason.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join("；"))
}

fn count_unreadable_cascade_members(
    design_dbs: &[crate::data_interface::reverse_reference::SourceDb],
    structural_connection: &crate::data_interface::structural_connection::StructuralConnectionCascade,
    cable_endpoint: &crate::data_interface::cable_endpoint::CableEndpointCascade,
) -> usize {
    let unresolved_member_dbs: BTreeSet<u32> = design_dbs
        .iter()
        .filter(|db| db.sesno.is_none())
        .map(|db| db.dbnum)
        .collect();
    let extra_cable_unreadable_members = cable_endpoint
        .foreign
        .unreadable_members
        .keys()
        .filter(|dbnum| !unresolved_member_dbs.contains(dbnum))
        .count();
    unresolved_member_dbs.len()
        + structural_connection.unreadable_sources
        + usize::from(cable_endpoint.engine_unavailable)
        + cable_endpoint.query_failures
        + cable_endpoint.foreign.query_failures
        + extra_cable_unreadable_members
}

/// `roots_S` 里「已发布且安定」的根（ADR-079）：S 端根集减去进程内账本里**还欠着**的根
pub fn settled_base_roots(dbnum: u32, roots_s: &[PersistedRoot]) -> BTreeSet<RefnoEnum> {
    let chasing = crate::data_interface::model_root_ledger::chasing_roots(dbnum);
    roots_s
        .iter()
        .map(|root| root.refno)
        .filter(|refno| !chasing.contains(refno))
        .collect()
}

/// 纯函数：把刚体前移的分桶折成计划上的提示——`plan.regen` 里、且过了判据的根，各带锚点。
pub(crate) fn transform_units_for(
    plan: &WindowRootPlan,
    classification: &TransformClassification,
    base_sesno: u32,
) -> Vec<TransformUnit> {
    if plan.degraded.is_some() {
        return Vec::new();
    }
    plan.regen
        .iter()
        .filter_map(|root| {
            classification
                .transform
                .get(&root.root)
                .map(|anchors| TransformUnit {
                    root_refno: root.root.to_pdms_str(),
                    noun: root.noun.clone(),
                    source_start_sesno: base_sesno,
                    anchors: anchors.iter().map(Into::into).collect(),
                })
        })
        .collect()
}

/// warnings 里那一行刚体前移的账；开关关着时不出这一行（计划与今天逐字相同）。
fn rigid_motion_summary_line(
    dbnum: u32,
    units: &[TransformUnit],
    classification: &TransformClassification,
    notes: &[String],
) -> String {
    const SHOWN: usize = 6;
    let anchors: usize = units.iter().map(|unit| unit.anchors.len()).sum();
    let rejected = classification
        .rejected
        .iter()
        .take(SHOWN)
        .map(|(root, reason)| format!("{}: {reason}", root.to_pdms_str()))
        .collect::<Vec<_>>()
        .join(" | ");
    let more = classification.rejected.len().saturating_sub(SHOWN);
    format!(
        "dbnum={dbnum}: rigid-motion (model_transform_cheap_path) — transform={} (anchors={}) \
         rejected={}{}{}{}",
        units.len(),
        anchors,
        classification.rejected.len(),
        if rejected.is_empty() {
            String::new()
        } else {
            format!(" [{rejected}]")
        },
        if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        },
        if notes.is_empty() {
            String::new()
        } else {
            format!("; notes: {}", notes.join(" | "))
        },
    )
}

/// [`classify_no_model_only_roots`] 的产物（ADR-080 D10）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoModelOnlyClassification {
    /// 这一窗只被 `no_model` 候选碰到的 regen 根：单元路上切出的空子计划许当「没有一件几何要变」
    pub roots: BTreeSet<RefnoEnum>,
    /// 不合格的 regen 根与第一条原因——只供 warnings / 探针，它们照旧走完整的单元路（子计划非空就
    pub rejected: Vec<(RefnoEnum, String)>,
}

/// 纯函数（ADR-080 D10）：`regen` 里哪些根这一窗**只被账本去向 `no_model` 的候选碰到**。这样的根在
/// 1. 窗口没退化（`degraded`）——退化窗把每个持久根都判成 regen，那不是「这几件变了」；
/// 3. 根是闭包**直接**命中的（`direct`），且**不在**任何一条级联的目标集里（`cascaded`：C2 / C8 / P4）
///    ——级联把它并进来的理由（对端 / 被引用者变了）在这根自己的 DESI 差分里看不见，空清单不是「没变」；
/// 5. 归到它名下的候选**全部**是 [`CandidateKind::NoModel`]——只要有一个 `Anchor` / `Other`（`RolledUp` /
///    `Unresolved` 去向），它名下就有单元要重建（或分类不可信），空子计划另有原因。
/// 根下的几何（挪 ZONE / 换类型 / 删除），e3d-model 的级联会把根下的单元放进动作集、子计划就不空，
pub(crate) fn classify_no_model_only_roots(
    regen: &[GenerationRoot],
    settled: &BTreeSet<RefnoEnum>,
    direct: &BTreeSet<RefnoEnum>,
    cascaded: &BTreeSet<RefnoEnum>,
    degraded: Option<&str>,
    cascades_off: Option<&str>,
    candidates: &[WindowCandidate],
) -> NoModelOnlyClassification {
    let mut out = NoModelOnlyClassification::default();
    for root in regen {
        match classify_no_model_only_root(
            root.root,
            settled,
            direct,
            cascaded,
            degraded,
            cascades_off,
            candidates,
        ) {
            Ok(()) => {
                out.roots.insert(root.root);
            }
            Err(reason) => out.rejected.push((root.root, reason)),
        }
    }
    out
}

fn classify_no_model_only_root(
    root: RefnoEnum,
    settled: &BTreeSet<RefnoEnum>,
    direct: &BTreeSet<RefnoEnum>,
    cascaded: &BTreeSet<RefnoEnum>,
    degraded: Option<&str>,
    cascades_off: Option<&str>,
    candidates: &[WindowCandidate],
) -> Result<(), String> {
    if let Some(off) = cascades_off {
        return Err(format!(
            "cascade(s) off: {off}; D10 needs C2 / C8 / P4 all on so that referrers reached only \
             through a stamp are kept out of the bucket"
        ));
    }
    if let Some(reason) = degraded {
        return Err(format!("window degraded: {reason}"));
    }
    if !settled.contains(&root) {
        return Err("root is not a settled persisted root".into());
    }
    if !direct.contains(&root) {
        return Err("root is not directly hit by the closure".into());
    }
    if cascaded.contains(&root) {
        return Err(
            "root is a target of a cascade expansion (C2 / C8 / P4); its DESI delta cannot see why"
                .into(),
        );
    }
    let mut no_model = 0usize;
    for candidate in candidates {
        let touching = candidate.refno == root
            || candidate.chain_t.contains(&root)
            || candidate.chain_s.contains(&root);
        if !touching {
            continue;
        }
        match &candidate.kind {
            CandidateKind::NoModel(_) => no_model += 1,
            CandidateKind::Anchor { .. } => {
                return Err(format!(
                    "{}: placement-only candidate under the root (rolled up)",
                    candidate.refno.to_pdms_str()
                ));
            }
            CandidateKind::Other(reason) => {
                return Err(format!("{}: {reason}", candidate.refno.to_pdms_str()));
            }
        }
    }
    if no_model == 0 {
        return Err("touched, but no candidate could be attributed to it".into());
    }
    Ok(())
}

/// warnings 里那一行 D10 的账；开关关着时不出这一行（计划与今天逐字相同）。级联关着时只报一句为什么没分桶。
fn no_model_only_summary_line(
    dbnum: u32,
    classification: &NoModelOnlyClassification,
    regen: usize,
    cascades_off: Option<&str>,
) -> String {
    const SHOWN: usize = 6;
    if let Some(off) = cascades_off {
        return format!(
            "dbnum={dbnum}: unit-level publish (model_unit_level_publish) — no_model_only roots not \
             classified: cascade(s) off ({off}); D10 needs model_structural_connection_cascade / \
             model_cable_endpoint_cascade / model_design_reference_cascade all on, every empty \
             sub-plan falls back to regen"
        );
    }
    let shown = classification
        .roots
        .iter()
        .take(SHOWN)
        .map(|root| root.to_pdms_str())
        .collect::<Vec<_>>()
        .join(", ");
    let more = classification.roots.len().saturating_sub(SHOWN);
    format!(
        "dbnum={dbnum}: unit-level publish (model_unit_level_publish) — no_model_only roots={} of \
         regen={}{}{}; these publish an empty Partial (receipt only) on the unit path, the rest \
         rebuild their named units or fall back to regen",
        classification.roots.len(),
        regen,
        if shown.is_empty() {
            String::new()
        } else {
            format!(" [{shown}]")
        },
        if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        },
    )
}

/// warnings 里那一行「级联目标根整根重算」的账（GitHub #144）；名单空时调用方不出这一行。
fn unit_publish_cascade_target_summary_line(
    dbnum: u32,
    targets: &[String],
    regen: usize,
) -> String {
    const SHOWN: usize = 6;
    let shown = targets
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = targets.len().saturating_sub(SHOWN);
    format!(
        "dbnum={dbnum}: unit-level publish (model_unit_level_publish) — cascade-target roots={} of \
         regen={regen} [{shown}]{}; a cascade (C2 / C8 / P4) pulled them in for a reason their own DESI \
         delta cannot see, so they carry no unit-level hint and are regenerated whole",
        targets.len(),
        if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        },
    )
}

/// DESI 窗口 S→T 的模型计划，输入全部来自文件与进程内账本（P2-1 / ADR-079）。
/// 非 DESI 库返回空计划：CATA 窗口仍走 `build_cata_cascade_plan`（`ref_rev` 反查，P2-3），
/// SYST / 其它库没有模型面。两端 `DbSet` 由 `E3dModelService::build_set` 给出，其它库钉
pub(crate) async fn build_model_update_plan_from_window(
    dbnum: u32,
    db_type: &str,
    base_sesno: u32,
    target_sesno: u32,
) -> anyhow::Result<ModelUpdatePlan> {
    if !db_type.eq_ignore_ascii_case("DESI") {
        return Ok(ModelUpdatePlan::default());
    }
    let service = crate::fast_model::e3d_model_service::E3dModelService::from_current().await?;
    let unit_types = crate::data_interface::generation_root::configured_delivery_unit_types();
    let plan_started = Instant::now();
    let planned = tokio::task::spawn_blocking(move || {
        let mut tick = Instant::now();
        let file = service.source_file(dbnum)?.to_path_buf();
        // 两端 `DbSet` 互不依赖：各自要把 MDB 全部 pin 逐个远端开库，串行 ~23s。
        let (base, target) = std::thread::scope(|scope| {
            let base_handle = scope.spawn(|| service.build_set(dbnum, Some(base_sesno)));
            let target_handle = scope.spawn(|| service.build_set(dbnum, Some(target_sesno)));
            (
                base_handle.join().expect("base DbSet 构建线程 panic"),
                target_handle.join().expect("target DbSet 构建线程 panic"),
            )
        });
        let base = base?;
        let target = target?;
        let sets_ms = lap(&mut tick);
        // P4 逐库并集的输入：一张反向表只答它自己那个库的引用者，跨库引用者只有逐个开
        // 不让这一窗规划失败（`sesno: None` = 反查按文件最新自己开，开不了记进 `unreadable_dbs`、整窗退化点名；GitHub #32）。
        let design_dbs: Vec<crate::data_interface::reverse_reference::SourceDb> =
            if crate::options::model_design_reference_cascade()
                || crate::options::model_cable_endpoint_cascade()
            {
                service
                    .design_sources()
                    .into_iter()
                    .map(|(dbnum, file, sesno)| {
                        crate::data_interface::reverse_reference::SourceDb {
                            dbnum,
                            db_type: "DESI".to_string(),
                            file,
                            sesno,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let design_ms = lap(&mut tick);
        let sources = WindowRootSources::collect(
            &file,
            base_sesno,
            target_sesno,
            &base,
            &target,
            &unit_types,
            &design_dbs,
        )?;
        let collect_ms = lap(&mut tick);
        service.bind_window_input_dependencies(
            dbnum,
            &file,
            base_sesno,
            target_sesno,
            &base,
            &target,
        );
        let bind_ms = lap(&mut tick);
        anyhow::Ok((sources, [sets_ms, design_ms, collect_ms, bind_ms]))
    })
    .await
    .map_err(|error| anyhow::anyhow!("window root planning task failed: {error}"))??;
    let (sources, [sets_ms, design_ms, collect_ms, bind_ms]) = planned;
    let mut tick = Instant::now();
    // `roots_S` 来自 `DbSet@S`（ADR-079）；「哪些根安定」= S 端根集减去账本里还欠着的根。
    let roots_s = sources.roots_s.clone();
    let settled = settled_base_roots(dbnum, &roots_s);
    let settled_ms = lap(&mut tick);
    let impact = sources.impact(&roots_s);
    let impact_ms = lap(&mut tick);
    let mut plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    let bucket_ms = lap(&mut tick);
    carry_unsettled_generation(
        &crate::data_interface::model_root_ledger::chasing_roots(dbnum),
        &sources.roots_t,
        &mut plan,
    );
    let carry_ms = lap(&mut tick);
    // 覆盖账（计划 D3）在刚体前移 / 变化清单 / 摘要日志之前结算：存活父根被删子件时升级父根为 regen、
    // 读挂未知属主时整窗退化、仅当属主链确认已灭才定点补发 DeleteCleanup。
    let coverage_gap = uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen);
    let coverage_gap_notice = if !coverage_gap.is_empty() {
        let pre_delete = plan.delete.len();
        let pre_regen = plan.regen.len();
        let gap_warning = delete_coverage_gap_warning(
            dbnum,
            &coverage_gap,
            &sources.removed_units,
            roots_s.len(),
            sources.roots_t.len(),
            pre_delete,
            pre_regen,
        );
        let resolution = reconcile_uncovered_removed_units(
            &mut plan,
            &sources.roots_t,
            &roots_s,
            &coverage_gap,
            &sources.removed_units,
        );
        let resolution_note = format!(
            "dbnum={dbnum}: delete-coverage resolution — promoted_live_roots={} scheduled_orphan_deletes={} degraded_unknown_ancestry={}",
            resolution.promoted_live_roots.len(),
            resolution.scheduled_orphan_deletes.len(),
            resolution.degraded_unknown_ancestry.len(),
        );
        Some((gap_warning, resolution_note, resolution.promoted_live_roots))
    } else {
        None
    };
    // 分桶在 `carry_unsettled_generation` 与 `reconcile_uncovered_removed_units` 之后：
    // 带着未完成生成或未知属主删件退化的窗口不得下发刚体前移便宜路。
    let rigid =
        sources.rigid_motion_with_degraded(&roots_s, &settled, &impact, plan.degraded.as_deref());
    let mut transform_units = transform_units_for(&plan, &rigid, base_sesno);
    if let Some((_, _, promoted_live_roots)) = &coverage_gap_notice
        && !promoted_live_roots.is_empty()
    {
        let promoted_strs: BTreeSet<String> = promoted_live_roots
            .iter()
            .map(RefnoEnum::to_pdms_str)
            .collect();
        transform_units.retain(|unit| !promoted_strs.contains(&unit.root_refno));
    }
    let rigid_ms = lap(&mut tick);
    // 元素级变化清单（W3）：根桶定了才说得出每条改动折进了哪个根；按窗口寄存，执行体落地后按任务认领。
    {
        let regen_roots: BTreeSet<RefnoEnum> = plan.regen.iter().map(|root| root.root).collect();
        let delete_roots: BTreeSet<RefnoEnum> = plan.delete.iter().map(|root| root.refno).collect();
        let items = crate::data_interface::task_change_list::resolve(
            &sources.changes.candidates,
            &regen_roots,
            &delete_roots,
        );
        crate::data_interface::task_change_list::deposit(
            dbnum,
            base_sesno,
            target_sesno,
            sources.changes.total,
            items,
        );
    }
    let change_list_ms = lap(&mut tick);
    // 只带 e3d-model 账的计划半（`plan_totals_line`，GitHub #75）：执行半是 `execute_plan` 的，生产不跑它，恒为 0。
    let mut warnings = vec![format!(
        "dbnum={dbnum}: window {base_sesno}→{target_sesno} roots_T={} roots_S={} touched={} \
         regen={} delete={} advance={} lazy={} | {}",
        sources.roots_t.len(),
        roots_s.len(),
        impact.touched.len(),
        plan.regen.len(),
        plan.delete.len(),
        plan.advance.len(),
        plan.lazy.len(),
        plan_totals_line(&sources.plan.report)
    )];
    let promoted_live_roots =
        if let Some((gap_warning, resolution_note, promoted)) = coverage_gap_notice {
            warnings.push(gap_warning);
            warnings.push(resolution_note);
            promoted
        } else {
            Vec::new()
        };
    let gated = sources.plan.report.metadata_only
        + sources.plan.report.unread_attribute
        + sources.plan.report.cache_stamp;
    if gated > 0 {
        warnings.push(format!(
            "dbnum={dbnum}: metadata-only gate — {gated} modified candidate(s) changed nothing but \
             attributes with dictionary DCHC=0 that the generator never reads (or only the CACHID / \
             SPAMAP stamps) and were not rolled up (metadata_only={} on NAME/DESC/PURP/FUNC/LCHKDA, \
             unread_attribute={} on the wider S6 tier, cache_stamp={} on the stamp-only Q6 tier); \
             ledger unchanged; a candidate whose changed attributes carry no CACHID / SPAMAP stamp \
             does not seed the ancestor closure (its root advances instead of regenerating, GitHub #76), \
             a stamped one still does (model_skip_metadata_only_changes)",
            sources.plan.report.metadata_only,
            sources.plan.report.unread_attribute,
            sources.plan.report.cache_stamp
        ));
    }
    if sources.plan.report.unread_attribute > 0 {
        warnings.push(format!(
            "dbnum={dbnum}: unread-attribute gate — {} modified candidate(s) touched at least one \
             attribute outside the old list that the dictionary rates DCHC=0 and no generator \
             reads by name, and were not rolled up; ledger unchanged, closure seeding as stated on \
             the metadata-only gate line (model_skip_metadata_only_changes)",
            sources.plan.report.unread_attribute
        ));
    }
    warnings.push(format!(
        "dbnum={dbnum}: XGEOMETRY observation only — matched={} unreadable={}; \
         window work and credential advancement were unchanged",
        sources.xgeometry_observed, sources.xgeometry_unreadable
    ));
    warnings.push(format!(
        "dbnum={dbnum}: nested-root observation only — nested_roots={} \
         duplicate_coverage_elements={}; no cross-root task compression was applied",
        sources.nested_roots, sources.duplicate_coverage_elements
    ));
    warnings.push(sources.structural_connection.summary_line(dbnum));
    warnings.push(sources.cable_endpoint.summary_line(dbnum));
    warnings.push(sources.design_reference.summary_line(dbnum));
    if sources.rigid.enabled {
        warnings.push(rigid_motion_summary_line(
            dbnum,
            &transform_units,
            &rigid,
            &sources.rigid.notes,
        ));
    }
    let units = plan
        .regen
        .iter()
        .map(|root| DeliveryUnitSummary {
            root_refno: root.root.to_pdms_str(),
            noun: root.noun.clone(),
            name: root.name.clone(),
            will_generate: true,
            ..Default::default()
        })
        .collect();
    // 单元级发布（ADR-080 D9）的窗口基线只在开关开着、且本窗的根规划没退化时带上：退化窗把每个
    // 持久根都判成 regen，那不是「这几件变了」，局部清单没有对应的口径；开关关着时这一格是 `None`，
    let unit_publish_base_sesno = (crate::options::model_unit_level_publish()
        && plan.degraded.is_none())
    .then_some(base_sesno);
    // D10：基线带上了才分桶——`regen` 里只被 `no_model` 候选碰到的根随计划点名，单元路对它们的空子计划
    let unit_publish_no_model_only_roots = if unit_publish_base_sesno.is_some() {
        let classification = sources.no_model_only(&roots_s, &settled, &impact, &plan);
        warnings.push(no_model_only_summary_line(
            dbnum,
            &classification,
            plan.regen.len(),
            sources.no_model_only_cascades_off().as_deref(),
        ));
        classification
            .roots
            .iter()
            .map(|root| root.to_pdms_str())
            .collect()
    } else {
        Vec::new()
    };
    // GitHub #144：级联（C2 / C8 / P4）的目标根不带单元级提示、整根重算。它自己这一窗若也有改动，切给它的子计划
    let unit_publish_cascade_target_roots = if unit_publish_base_sesno.is_some() {
        let targets = sources.unit_publish_cascade_targets(&plan);
        let targets = if promoted_live_roots.is_empty() {
            targets
        } else {
            let mut merged: BTreeSet<String> = targets.into_iter().collect();
            merged.extend(promoted_live_roots.iter().map(RefnoEnum::to_pdms_str));
            merged.into_iter().collect()
        };
        if !targets.is_empty() {
            warnings.push(unit_publish_cascade_target_summary_line(
                dbnum,
                &targets,
                plan.regen.len(),
            ));
        }
        targets
    } else {
        Vec::new()
    };
    let mut out =
        plan.into_model_update_plan(dbnum, db_type, target_sesno as i32, roots_s.len(), warnings);
    // The queue consumer still speaks in delivery-unit summaries.  The window
    // summary for each eager root instead of re-running the legacy PE planner.
    out.units = units;
    // 刚体前移（ADR-066）的提示随计划走：`transform ⊆ regen`，`work_items` / `units` 一字未改，
    out.transform_units = transform_units;
    out.unit_publish_base_sesno = unit_publish_base_sesno;
    out.unit_publish_no_model_only_roots = unit_publish_no_model_only_roots;
    out.unit_publish_cascade_target_roots = unit_publish_cascade_target_roots;
    // 跨库交接（GitHub #34 前置 2 / #35 / #143）：结构连接的跨库对端、电缆端点的跨库引用者、被支撑的管件换了规格时
    // 不排工——预览与执行共用这一份计划。
    out.cross_db_elements = crate::data_interface::cross_db_handoff::elements_by_dbnum(
        sources.cross_db_cascade_elements(),
    );
    // 面板自身的变化（d-819 / ADR-073 D13）：本窗变更集碰到房间定义族（PANE / FRMW / SBFR / CWALL /
    // CFLOOR）→ 给本库排一条 `RoomOnly`——任务在本批根刷盘之后用现有几何重算本库全部根的两张
    // 的填法；不解析账本 `detail` 散文，仅按元数据门全集判定的 `CacheStamp` 过滤纯戳属性修改。
    let configured_room_noun = crate::fast_model::room_topology::RoomHierarchy::configured()
        .map(|hierarchy| hierarchy.room_noun().to_string());
    if let Some(reason) = crate::data_interface::room_recompute::room_definition_change_excluding_cache_stamps(
        sources.plan.ledger.entries(),
        &sources.cache_stamp_refnos,
    )
    .or_else(|| {
        configured_room_noun.as_deref().and_then(|room_noun| {
            crate::data_interface::room_recompute::room_definition_change_excluding_cache_stamps_with_room_noun(
                sources.plan.ledger.entries(),
                &sources.cache_stamp_refnos,
                Some(room_noun),
            )
        })
    })
    .or_else(|| {
        crate::data_interface::room_recompute::room_definition_change_from_base_nouns_with_room_noun(
            &sources.type_changed_base_room_nouns,
            configured_room_noun.as_deref(),
        )
    })
    .or_else(|| {
        crate::data_interface::room_recompute::room_definition_change_from_panel_descendants(
            &sources.panel_descendant_room_changes,
        )
    }) {
        out.warnings.push(format!(
            "dbnum={dbnum}: room definition changed — {reason}; a RoomOnly recompute of every \
             root's room edges runs in this task after the roots are durable (d-819)"
        ));
        out.work_items
            .push(crate::data_interface::room_recompute::room_only_work_item(
                dbnum,
                db_type,
                target_sesno as i32,
            ));
    }
    let finish_ms = lap(&mut tick);
    // GitHub #68：`plan=` 只有一个总数，这里把它拆到段上（只记账，不改判决）。
    let timing_line = format!(
        "dbnum={dbnum}: window {base_sesno}→{target_sesno} 规划耗时 total={}ms | sets={}ms design={}ms \
         collect={}ms [{}] bind={}ms | settled={}ms impact={}ms bucket={}ms carry={}ms rigid={}ms \
         change_list={}ms finish={}ms (GitHub #68)",
        plan_started.elapsed().as_millis(),
        sets_ms.as_millis(),
        design_ms.as_millis(),
        collect_ms.as_millis(),
        sources.timings.line(),
        bind_ms.as_millis(),
        settled_ms.as_millis(),
        impact_ms.as_millis(),
        bucket_ms.as_millis(),
        carry_ms.as_millis(),
        rigid_ms.as_millis(),
        change_list_ms.as_millis(),
        finish_ms.as_millis(),
    );
    println!("[窗口规划] {timing_line}");
    out.warnings.push(timing_line);
    Ok(out)
}

/// A later data window must carry unfinished generation to its own target even
/// update this intent: a root that failed (or was left half-published) in an
pub(crate) fn carry_unsettled_generation(
    unsettled: &BTreeSet<RefnoEnum>,
    roots_t: &[GenerationRoot],
    plan: &mut WindowRootPlan,
) {
    if unsettled.is_empty() {
        return;
    }
    for root in roots_t {
        if unsettled.contains(&root.root) && !plan.regen.iter().any(|item| item.root == root.root) {
            plan.regen.push(root.clone());
        }
    }
    plan.advance.retain(|root| !unsettled.contains(root));
    plan.lazy.retain(|root| !unsettled.contains(&root.root));
}

/// Select the same model planner for preview and execution.
/// DESI derives roots from the pinned S→T file window. CATA temporarily keeps
pub(crate) async fn build_effective_model_update_plan(
    dbnum: u32,
    db_type: &str,
    base_sesno: u32,
    target_sesno: u32,
    range_eles: &std::collections::BTreeMap<
        u32,
        Vec<crate::data_interface::ele_ops::EleOperationData>,
    >,
) -> anyhow::Result<ModelUpdatePlan> {
    if db_type.eq_ignore_ascii_case("DESI") {
        return build_model_update_plan_from_window(dbnum, db_type, base_sesno, target_sesno).await;
    }
    if db_type.eq_ignore_ascii_case("CATA") {
        crate::data_interface::model_update_plan::build_model_update_plan(
            &aios_core::SUL_DB,
            aios_core::get_db_option(),
            crate::options::data_face(),
            dbnum,
            target_sesno as i32,
            db_type,
            range_eles,
        )
        .await
    } else {
        Ok(ModelUpdatePlan::default())
    }
}

// ---- 未触根的「前移」：只剩回执（ADR-079）----

/// 回执上「凭证前移」那一格（`DataBatchResult.credential_advance`，plant-ui 计划 G3 / M3b）。
/// 逐根凭证行随 `gen_root` 退役（ADR-079），「未触根到 T 仍有效」由任务收尾盖到 T 的
/// `model_sesno` 承诺，库里没有任何一行要为它改；这一格于是只剩**账**：这一窗有多少根
/// - 名单非空：`requested = advanced = |advance|`，`degraded` 空；
/// - 规划器按护栏不信闭包：`requested = advanced = 0`，`degraded` 是原因——全部持久根按过期重排；
/// - 老规划器 / CATA / SYST 窗口：**没有这一格**（[`Self::from_plan`] 给 `None`，JSON 里整格
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CredentialAdvanceReceipt {
    /// 计划名单上的根数。
    pub requested: usize,
    /// 由水位承诺到 T 的根数（= `requested`）。
    pub advanced: usize,
    /// 不信闭包的原因（`credential_advance_degraded`）；正常时不出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded: Option<String>,
}

impl CredentialAdvanceReceipt {
    /// 由计划上的前移名单与退化原因折出回执；两者都没有 → `None`。
    pub fn from_plan(plan: &ModelUpdatePlan) -> Option<Self> {
        match (
            plan.credential_advance.len(),
            &plan.credential_advance_degraded,
        ) {
            (0, None) => None,
            (advanced, degraded) => Some(Self {
                requested: advanced,
                advanced,
                degraded: degraded.clone(),
            }),
        }
    }
}

// ---- 启动退化窗口（ADR-058 D4）----

/// 启动 / ModelOnly 那条路上不再有逐根凭证可读（ADR-079）：左端是这个库的模型水位

/// 一次启动退化窗口的账。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupWindowReport {
    pub dbnum: u32,
    /// 实际开窗的左端；`None` = 没开窗（模型水位为 0：整库重排；或已不早于右端：只重排欠账）。
    pub base_sesno: Option<u32>,
    pub target_sesno: u32,
    /// `roots_S` 的根数（`DbSet@S` 枚举；没开窗时为 0）。
    pub roots_s: usize,
    /// 账本里还欠着、被无条件重排的根数。
    pub unsettled: usize,
    /// 交回任务的工作项数（`work_items.len()`）。
    pub enqueued: usize,
    /// 由水位承诺到 T、免了重生成的根数（计划的 `advance` 名单，扣掉被强排的）。
    pub advanced: usize,
    /// 不信闭包 / 开窗失败的原因。
    pub degraded: Option<String>,
    /// 这一窗要做的工作项，**直接交给调用方的任务执行**（ADR-072 D5：计划在内存，不再写
    pub work_items: Vec<ModelWorkItem>,
    /// 本窗跨库级联命中的外库元素（按对端库 `dbnum` 分组），交给调用方执行体派发跨库交接。
    pub cross_db_elements: BTreeMap<u32, Vec<String>>,
}

/// 还没失败过的可解析根才并进批量重生成（ADR-012）；失败过的逐根跑，让它的错误自己说出口。
pub(crate) fn root_joins_regen_batch(attempts: u32, target_refno: &str) -> bool {
    use std::str::FromStr;
    attempts == 0 && aios_core::RefU64::from_str(target_refno).is_ok()
}

pub(crate) async fn enumerate_target_roots(
    dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<Vec<GenerationRoot>> {
    enumerate_target_roots_with_owners(dbnum, target_sesno)
        .await
        .map(|(roots, _)| roots)
}

pub(crate) async fn enumerate_target_roots_with_owners(
    dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<(Vec<GenerationRoot>, Arc<BTreeMap<(u32, u32), RefNo>>)> {
    let service = crate::fast_model::e3d_model_service::E3dModelService::from_current().await?;
    let unit_types = crate::data_interface::generation_root::configured_delivery_unit_types();
    let sesno = (target_sesno > 0).then_some(target_sesno);
    tokio::task::spawn_blocking(move || {
        let file = service.source_file(dbnum)?.to_path_buf();
        let target = service.build_set(dbnum, sesno)?;
        let index = scan_index(&file, sesno)?;
        let roots = enumerate_generation_roots(&target, &index.roots, &unit_types)?;
        anyhow::Ok((roots, index.owners))
    })
    .await
    .map_err(|error| anyhow::anyhow!("target root enumeration task failed: {error}"))?
}

fn collect_fallback_stale_delete_targets(
    target_roots: &[GenerationRoot],
    target_owners: &BTreeMap<(u32, u32), RefNo>,
    projected_roots: &[RefNo],
    chasing_roots: &[RefnoEnum],
    durable_inst_rows: &[(RefnoEnum, Vec<i64>)],
    durable_tubi_roots: &[RefnoEnum],
) -> Vec<RefnoEnum> {
    let target_root_set: BTreeSet<RefnoEnum> = target_roots.iter().map(|root| root.root).collect();
    let target_packed: BTreeSet<i64> = target_roots
        .iter()
        .map(|root| crate::fast_model::model_memory_store::packed_refno(refno_to_e3d(root.root)))
        .collect();
    let mut stale = BTreeSet::new();
    for root in projected_roots {
        let refno = refno_from_e3d(*root);
        if !target_root_set.contains(&refno) {
            stale.insert(refno);
        }
    }
    for refno in chasing_roots {
        if !target_root_set.contains(refno) {
            stale.insert(*refno);
        }
    }
    for refno in durable_tubi_roots {
        if target_root_set.contains(refno) {
            continue;
        }
        let e3d = refno_to_e3d(*refno);
        if target_owners.contains_key(&(e3d.word0, e3d.word1)) {
            continue;
        }
        stale.insert(*refno);
    }
    for (refno, anc) in durable_inst_rows {
        if target_root_set.contains(refno) {
            continue;
        }
        if anc.iter().any(|packed| target_packed.contains(packed)) {
            continue;
        }
        let e3d = refno_to_e3d(*refno);
        if target_owners.contains_key(&(e3d.word0, e3d.word1)) {
            continue;
        }
        stale.insert(*refno);
    }
    stale.into_iter().collect()
}

async fn load_durable_model_entries_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
) -> anyhow::Result<(Vec<(RefnoEnum, Vec<i64>)>, Vec<RefnoEnum>)> {
    #[derive(serde::Deserialize)]
    struct InstRow {
        refno: Option<String>,
        #[serde(default)]
        anc: Option<Vec<i64>>,
    }
    let mut response = db
        .query(format!(
            "SELECT record::id(in) AS refno, anc FROM inst_relate WHERE dbnum = {dbnum} AND in != NONE;\n\
             SELECT VALUE record::id(in) FROM tubi_relate WHERE dbnum = {dbnum} AND in != NONE;"
        ))
        .await
        .with_context(|| format!("load durable model entries for dbnum {dbnum}"))?
        .check()
        .with_context(|| format!("load durable model entries statement for dbnum {dbnum}"))?;
    let inst_rows_raw: Vec<InstRow> = response
        .take(0)
        .with_context(|| format!("decode inst_relate rows for dbnum {dbnum}"))?;
    let tubi_rows_raw: Vec<Option<String>> = response
        .take(1)
        .with_context(|| format!("decode tubi_relate rows for dbnum {dbnum}"))?;
    let inst_rows = inst_rows_raw
        .into_iter()
        .filter_map(|row| {
            let refno = crate::data_interface::model_root_ledger::parse_root(row.refno.as_deref()?)?;
            Some((refno, row.anc.unwrap_or_default()))
        })
        .collect();
    let tubi_roots = tubi_rows_raw
        .into_iter()
        .flatten()
        .filter_map(|raw| crate::data_interface::model_root_ledger::parse_root(&raw))
        .collect();
    Ok((inst_rows, tubi_roots))
}

/// `RootScope::All` 的覆盖面分母（issue #56，2026-10-19）：文件侧 `DbSet@T` 枚举
/// （[`enumerate_target_roots`]）∪ 持久层 `pe` 枚举
/// 漏一根则 `roots ⊆ covered_roots` 永假、`model_room_generation` 永不盖。
pub(crate) async fn library_target_roots(
    dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<Vec<RefNo>> {
    let (enumerated, enumerated_error) = match enumerate_target_roots(dbnum, target_sesno).await {
        Ok(roots) => (roots, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let (durable, durable_error) =
        match crate::data_interface::generation_root::enumerate_durable_generation_roots(
            dbnum,
            &crate::data_interface::generation_root::configured_delivery_unit_types(),
        )
        .await
        {
            Ok(roots) => (roots, None),
            Err(error) => (Vec::new(), Some(error)),
        };
    if let (Some(file_error), Some(durable_error)) = (&enumerated_error, &durable_error) {
        anyhow::bail!(
            "dbnum={dbnum} 文件侧根清单取不出（{file_error:#}）、持久侧也取不出（{durable_error:#}）"
        );
    }
    for error in [enumerated_error, durable_error].into_iter().flatten() {
        eprintln!("dbnum={dbnum} 根清单有一路取不出，用另一路兜底: {error:#}");
    }
    let mut seen = BTreeSet::new();
    let mut roots = Vec::new();
    for root in enumerated.into_iter().chain(durable) {
        let e3d = refno_to_e3d(root.root);
        if seen.insert(crate::fast_model::model_memory_store::packed_refno(e3d)) {
            roots.push(e3d);
        }
    }
    Ok(roots)
}

/// `refnos` 里在本库 `DbSet@T` 上**已不存在**的元素（审核 M2，2026-09-19）。房间反查命中却折不出根的元素分两类：
pub(crate) async fn missing_at_target(
    dbnum: u32,
    target_sesno: u32,
    refnos: Vec<RefNo>,
) -> anyhow::Result<Vec<RefNo>> {
    if refnos.is_empty() {
        return Ok(Vec::new());
    }
    let service = crate::fast_model::e3d_model_service::E3dModelService::from_current().await?;
    let sesno = (target_sesno > 0).then_some(target_sesno);
    tokio::task::spawn_blocking(move || {
        let target = service.build_set(dbnum, sesno)?;
        let mut missing = Vec::new();
        for refno in refnos {
            if !target.element_exists(refno).with_context(|| {
                format!("checking whether {refno} still exists in DbSet@{target_sesno}")
            })? {
                missing.push(refno);
            }
        }
        Ok(missing)
    })
    .await
    .map_err(|error| anyhow::anyhow!("target existence check task failed: {error}"))?
}

/// 纯函数：一窗左端怎么取（ADR-079）。`model_sesno` 是这个库模型面唯一的持久事实：
pub(crate) fn startup_window_base(model_sesno: Option<i32>, target_sesno: u32) -> Option<u32> {
    model_sesno
        .filter(|floor| *floor > 0 && (*floor as u32) < target_sesno)
        .map(|floor| floor as u32)
}

/// 启动 / ModelOnly 对一个库做一次退化窗口：`S` = 该库的模型水位、`T` = 文件最新（ADR-058 D4 / ADR-079）。
/// 1. 左端从模型水位取，而不是从 `applied_sesno` 取（ADR-054：生成时点是文件最新，水位只管数据）；
/// 由第 1 条兜住。真正失控的那一档由 [`WindowImpact::degraded_reason`] 的比例护栏接住。
pub async fn reconcile_startup_window(
    dbnum: u32,
    db_type: &str,
    model_sesno: Option<i32>,
    target: &crate::data_interface::model_source::SourceVersion,
) -> anyhow::Result<StartupWindowReport> {
    let target_sesno = target.sesno;
    let mut report = StartupWindowReport {
        dbnum,
        target_sesno,
        ..Default::default()
    };
    let regen_item = |refno: RefnoEnum, noun: &str| ModelWorkItem {
        dbnum,
        db_type: db_type.to_string(),
        source_end_sesno: target_sesno as i32,
        action: ModelWorkAction::RegenRoot,
        target_refno: refno.to_pdms_str(),
        noun: noun.to_string(),
    };

    // 账本里还欠着的根：本进程里失败过、还没成的，无条件重排。
    let chasing = crate::data_interface::model_root_ledger::chasing_entries(dbnum);
    report.unsettled = chasing.len();

    let base_sesno = startup_window_base(model_sesno, target_sesno);
    let window = match base_sesno {
        Some(base) => {
            report.base_sesno = Some(base);
            match build_model_update_plan_from_window(dbnum, db_type, base, target_sesno).await {
                Ok(plan) => Some(plan),
                Err(error) => {
                    // 开窗失败（水位会话不在链上、文件读不了……）不许静默跳过：退到
                    let reason = format!(
                        "startup window {base}→{target_sesno} failed: {error:#}; \
                         全部根按过期重排（DbSet@T 枚举）"
                    );
                    // 退化必须留声（ADR-056 约束 5）：report 之外 stdout 也落一行，
                    println!("启动退化窗口 dbnum={dbnum}: {reason}");
                    report.degraded = Some(reason);
                    None
                }
            }
        }
        None => None,
    };
    let fell_back = base_sesno.is_some() && window.is_none();
    let never_caught_up = model_sesno.is_none_or(|floor| floor <= 0);

    let mut work_items: Vec<ModelWorkItem> = if never_caught_up || fell_back {
        // 从没追平过（或开窗失败）：`DbSet@T` 上的每个根都要生成；同时清理库 / 投影 / 账本里
        // 不再属于 T 端根集的陈旧根，防止退化窗口留下幽灵几何。
        let (target_roots, target_owners) =
            enumerate_target_roots_with_owners(dbnum, target_sesno).await?;
        let projected_roots: Vec<RefNo> =
            crate::fast_model::model_memory_store::ModelMemoryStore::global()
                .roots(crate::fast_model::model_memory_store::ProjectionScope::Current)
                .into_iter()
                .filter(|root| root.dbno() == dbnum)
                .collect();
        let chasing_roots: Vec<RefnoEnum> = chasing.iter().map(|(refno, _)| *refno).collect();
        let (durable_inst_rows, durable_tubi_roots) =
            if crate::options::data_face().is_read_through() {
                (Vec::new(), Vec::new())
            } else {
                load_durable_model_entries_on(&aios_core::SUL_DB, dbnum).await?
            };
        let stale_deletes = collect_fallback_stale_delete_targets(
            &target_roots,
            &target_owners,
            &projected_roots,
            &chasing_roots,
            &durable_inst_rows,
            &durable_tubi_roots,
        );
        let mut items: Vec<ModelWorkItem> = target_roots
            .into_iter()
            .map(|root| regen_item(root.root, &root.noun))
            .collect();
        items.extend(stale_deletes.into_iter().map(|refno| ModelWorkItem {
            dbnum,
            db_type: db_type.to_string(),
            source_end_sesno: target_sesno as i32,
            action: ModelWorkAction::DeleteCleanup,
            target_refno: refno.to_pdms_str(),
            noun: String::new(),
        }));
        items
    } else {
        chasing
            .iter()
            .map(|(refno, entry)| regen_item(*refno, &entry.noun))
            .collect()
    };
    let forced: BTreeSet<String> = work_items
        .iter()
        .filter(|item| item.action == ModelWorkAction::RegenRoot)
        .map(|item| item.target_refno.clone())
        .collect();

    let mut lazy_roots = None;
    if let Some(plan) = window {
        for warning in &plan.warnings {
            println!("启动退化窗口 {warning}");
        }
        report.degraded = plan.credential_advance_degraded.clone();
        lazy_roots = plan.lazy_roots;
        report.roots_s = plan.base_roots.unwrap_or_default() as usize;
        // 被强排的根即便落在 advance 名单上也不算「免了」：两份名单当面不打架。
        report.advanced = plan
            .credential_advance
            .iter()
            .filter(|root| !forced.contains(*root))
            .count();
        report.cross_db_elements = plan.cross_db_elements;
        work_items.extend(plan.work_items);
    }

    if let Some(lazy) = lazy_roots {
        aios_core::SUL_DB
            .query(
                crate::data_interface::increment_tail::render_model_root_observation(
                    dbnum,
                    lazy,
                    target_sesno as i32,
                ),
            )
            .await?
            .check()?;
    }

    work_items.sort_by(|a, b| {
        (a.action, a.target_refno.as_str()).cmp(&(b.action, b.target_refno.as_str()))
    });
    work_items.dedup_by(|a, b| a.action == b.action && a.target_refno == b.target_refno);
    report.enqueued = work_items.len();
    // 工作项直接交给调用方的 ModelOnly 任务执行（ADR-072 D5）：没有 pending 行、也没有
    report.work_items = work_items;
    // Coverage advances only in the owning Task completion transaction.
    Ok(report)
}

#[cfg(test)]
mod tests;
