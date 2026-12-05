//! 稳态增量窗口 S→T 的模型面选根：`roots_S ∪ roots_T` 与 `touches_roots`
//! （ADR-056 P2-1 / D3 / D9 / N7）。
//!
//! 输入只有两类：**文件**（e3d-io `DbSet@S` / `DbSet@T`、e3d-model `plan_update` 的
//! [`UpdatePlan`] 与它的祖先闭包 [`AffectedClosure`]、[`enumerate_generation_roots`] 在
//! `DbSet@S` / `DbSet@T` 上枚举出的 `roots_S` / `roots_T`）与**进程内的生成根账本**
//! （[`crate::data_interface::model_root_ledger`]：上一窗失败、还欠着的根）。
//! 一行 `pe` 都不读——从未跑过数据增量、`pe` 零行的库对一个窗口也能选根（N7）。
//! 一行 `gen_root` 也不读（ADR-079）：`S` 是这扇窗的**模型左端**——数据窗左端与库上
//! `model_sesno` 取小（ADR-092 D1，`increment_pipeline::model_plan_base_sesno`）；「S 时刻
//! 每个根都已发布」正是模型水位承诺的东西，所以 `roots_S` 就是 `DbSet@S` 上枚举出的根集本身。
//!
//! 候选根 = `roots_S ∪ roots_T`；`touched` = 其中落在闭包里的那些（闭包按祖先封闭，
//! 「根不在闭包里」＝「它子树里没有任何一件受影响的东西」）。四个去向（D9）：
//!
//! | 去向 | 集合 | 动作 |
//! |---|---|---|
//! | `regen`   | `touched ∩ roots_T`             | `RegenRoot`，eager 生成 |
//! | `delete`  | `roots_S \ roots_T`             | `DeleteCleanup`：根已删，或还在但不再是根（改挂到别的 MDU 之下 / 类型变了）——旧根名下的几何不能留 |
//! | `advance` | `(roots_S ∩ roots_T) \ touched` | 什么都不做：这份几何到 T 仍有效，由任务收尾盖到 T 的 `model_sesno` 一并承诺（ADR-079，原 P2-2 的逐根凭证前移退役） |
//! | `lazy`    | `(roots_T \ roots_S) \ touched` | 什么都不做：从未生成过又没被波及，等按需 `ensure` |
//!
//! 护栏（ADR-056 实施约束 5）：闭包不完整、`plan_update` 报 `unresolved`、或候选数超过
//! 索引键数的 [`CREDENTIAL_ADVANCE_CANDIDATE_RATIO`]（候选数按**净数**算：只有戳跳了的候选
//! `cache_stamp` 不计，2026-09-19，见 [`WindowImpact::cache_stamp`]）→ **不信闭包**：`advance` 清空、
//! `roots_S ∩ roots_T` 全部进 `regen`（「全部根过期」的行为），[`WindowRootPlan::degraded`]
//! 记原因，回执字段 `credential_advance_degraded`。`lazy` 在退化时也不动——没生成过的根
//! 即便波及不明也只需等按需生成，不必 eager。
//!
//! 执行端：`RegenRoot` / `DeleteCleanup` 随计划交回任务在内存里执行（ADR-072 D5）；`advance`
//! 名单只进回执（`DataBatchResult.credential_advance`：这一窗省掉了多少根的重生成），库里
//! 没有任何一行要为它改。
//!
//! 覆盖账（`docs/plans/2026-09-15-delete-window-model-orphans-dev-plan.md` D3，2026-09-18）：变更账本
//! [`UpdatePlan::remove`] 里每个被删的模型单元，自身或 S 端属主链上必须有一级落在 `delete` 或 `regen`
//! 里（[`WindowRootSources::removed_units`] 在 `collect` 里带上 S 端属主链，[`uncovered_removed_units`]
//! 算差集，[`delete_coverage_gap_warning`] 进回执 `warnings`）——只点名，不改任何桶、不判 `Partial`。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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

#[cfg(test)]
#[path = "window_root_plan_matrix_tests.rs"]
mod recorded_matrix_tests;

/// 候选数占索引键数的比例超过它就不信闭包、全部持久根按过期重排（ADR-056 实施约束 5、审核 P1-1）。
pub const CREDENTIAL_ADVANCE_CANDIDATE_RATIO: f64 = 0.30;

/// `roots_S` 的元素：窗口左端 `S`（= 这个库的模型左端，ADR-092 D1）上的一个生成根，由 `DbSet@S` 枚举。
///
/// 名字里的「已持久化」说的是模型面的承诺：`model_sesno = S` 意味着 S 时刻的每个根都已生成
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
    /// 元数据门关着时恒 0）。比例护栏的分子把它们净掉（2026-09-19，计划 §8 Q6 题 B / t-334，用户拍板）：
    /// 整库缓存 / 空间索引重建的扫写（`CACHID` / `SPAMAP` 逐元素 `+1`）能让一窗的候选数超过索引键数的 30%，
    /// 而这些候选去向 `NoModel`、不上卷、不级联，对闭包可不可信一个字都没说——ams7997 52→53 / 54→55 两窗
    /// 5819 个只 `SPAMAP` 候选把 7328 / 8535 顶过 5993 / 7652 的线、整窗退化 regen 216 根，净掉后 5161 / 5534
    /// 不再退化，216 根量到红 0（`docs/evidence/2026-09-16-q6-spamap-denominator-audit.md` §4 读法 4）。
    pub cache_stamp: usize,
    /// target 端索引键总数（护栏分母）。
    pub index_keys: usize,
}

impl WindowImpact {
    /// 不能前移凭证的原因；`None` = 闭包可信、可以前移。
    ///
    /// 比例护栏是「超过」不是「达到」：空库（0 键 0 候选）不算退化。分子是**净候选数**
    /// `candidates − cache_stamp`（[`Self::cache_stamp`]）；`cache_stamp` 为 0 时与 2026-09-19 之前逐位相同。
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
    /// `build_model_update_plan` 的口径一致。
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
    /// `base_roots` = `roots_S` 的根数（观测用）。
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
///
/// `roots_t` 按枚举序（存储成员序前序）、`roots_s` 按持久层返回序进来；输出各桶保持
/// 输入的相对顺序，`work_items` 再统一排序。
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
/// 根规划两个会清旧行的桶都没盖住的那些。
///
/// 「盖住」= 单元自身或它 S 端属主链上的某一级落在 `delete`（`roots_S \ roots_T` → `DeleteCleanup`，
/// 按 `anc` 清整根）或 `regen`（`RegenRoot`，整根重算、旧行随根级墓碑退掉）里。删掉一个成员、根还在
/// → 根在 `regen`，盖住；删掉整根 → 根在 `delete`，盖住。都不在只有两种可能——`roots_S` 漏了根
/// （09-15 S5 那四行孤儿：`gen_root` 里没有增量新建的 EQUI，`delete = ∅`、`regen = ∅` 而账本
/// `remove = {BOX}`，两个数并排躺在同一行日志里三天没人看见），或闭包 / 属主链读挂。哪一种都要在
/// 回执里点名。只比对、不改任何桶；输出按账本 `remove` 的键序。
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
/// 带账本记的 noun（账本没记的只出 refno）。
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

/// 窗口规划那一行回执里 e3d-model 账的**计划半**（GitHub #75）。
///
/// [`IncrementReport::totals_line`] 把计划账与 `execute_plan` 的执行账印在同一行：
/// `… units regen= remove= derived= | regenerated= skipped= failed= | derived regen= retired= failed= tubes + -`。
/// gen-model 生产只消费 `collect_window → plan_update`、按根重算，从不跑 `execute_plan`（e3d-model `increment`
/// 模块文档「生产定位」一节），后半段在这里**恒为 0**。整行照印，回执上读出来就是「计划重算 1 条派生、执行 0 条、
/// 管身 +0 −0」——BRAN 只改 `HPOS` 那一窗（ams7997 385→387）正是 `derived=1 | … derived regen=0 … tubes +0 -0`，
/// 而那一根其实照常生成了（单元回执 `status=generated`、几何 0 动 0 增 0 减）。
///
/// 这里只印规划器真算过的那一半，字段与顺序照 `totals_line` 的前半段；执行结果看单元回执
/// （`kind` / `status` / `geometry_diff`），不在这一行。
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
///
/// 四条缺一不可：没换类型、没换属主、成员表没动、记录变了能指出是哪几项（不 `opaque`）；
/// 且**每一个**变了的属性都过 [`crate::data_interface::model_impact::attribute_is_metadata_only`]
/// （E3D 字典 DCHC=0 ∧ 生成器不读；S6 之前是效果表 DataOnly ∧ DCHC=0 的五个名字）。名单与分档只有
/// [`crate::data_interface::model_impact::metadata_only_tier`] 那一份：全部落在老名单
/// `NAME / DESC / PURP / FUNC / LCHKDA` 上回 [`NoModelTier::MetadataOnly`]，否则
/// [`NoModelTier::UnreadAttribute`]；**只有戳**（`CACHID`，2026-09-19 起还有 `SPAMAP`——名单只有 e3d-model
/// `PLACEMENT_STAMP_ATTRIBUTES` 那一份）跳了回 [`NoModelTier::CacheStamp`]（2026-09-17 Q6：
/// 戳由 e3d-model 的戳表拿第一票、读取集合守卫拿第二票，跟着别的放行属性时不改档）——档位只进回执三个计数，
/// 不改去向；第三档另有一处用：护栏分子把它净掉（[`WindowImpact::cache_stamp`]）。`attributes` 为空回 `None`——那是「没变」（`is_unchanged`）或只动了结构，都不是这里的事。
///
/// 它只决定**上卷与级联**：账本照记、闭包种子照收（候选与它的祖先链照进闭包，候选所在的根凭证前移
/// 一个都不少收），房间结构触发照读账本（FRMW 改名命中关键字仍出 `RoomRecalcPanel`），设计引用级联照读
/// 账本。放行的候选不再触发 e3d-model 的粗级联（桥架分支「子树里改了任何东西就整条重建」那类按 noun 不按
/// 属性判的扇出），那片单元也就不进闭包、它们的根按两票前移——全语料两态门钉「闭包只少不多、少掉的全是
/// 少重建的单元及其祖先」（`assert_metadata_gate_two_state` 契约 2；aps250514 3→4 的 CWBRAN `HCREF`/`TCREF`
/// 就是这形状）。与 e3d-model 的 `is_placement_only` 是两个问题：那个问「除了摆放还动了别的没有」，
/// 这个问「动的全是不影响模型的属性吗」。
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
///
/// 门放行（[`change_metadata_tier`] 回 `Some`）只决定它不上卷、不级联（账本去向 `no_model`）；它照旧做 e3d-model
/// `affected_closure` 的种子，于是它所在的根整根进 `regen`，重算出来的几何与 S 端逐字相同、只有回执前移——夹具 `data`
/// （EQUI 只改名再改回）就是这样每窗白算一根，还顺带写出一条基线没有的几何关系。D10 本可把它收成只推回执的空 `Partial`，
/// 但 D10 的前置「三条级联都开」在默认配置（C2 关，GitHub #34）下永远不成立。
///
/// 按**档**分：
/// - 老名单 / 生成器不读的属性（[`NoModelTier::MetadataOnly`] / [`NoModelTier::UnreadAttribute`]）且变了的属性里
///   **没有戳**——两票已证几何不读它，E3D 也没给它盖戳，根不因它而变：不做种子，它所在的根照 `advance` 走
///   （库级承诺到 T，ADR-079 D3 / ADR-089 D1）；
/// - 只有戳跳了（[`NoModelTier::CacheStamp`]），或放行属性里夹着戳：照旧做种子。戳是「引用者的图形被重建过」的
///   唯一信号，级联关着时只有它能把引用者的根留在 `regen`（用户 2026-09-17 拍板的那条前置，这里不碰）。
///
/// `None`（门没放行）不归这里管——那样的候选本就该做种子。戳的名单只有 e3d-model 那一份
/// （[`crate::data_interface::model_impact::attribute_is_cache_stamp`]），这里不点名。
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
/// 认同一份的条件：文件 + 会话 + 交付单元口径 + 索引形状（键数与顶层根）全相等；认不出照旧全枚举。
/// 进程内、每个文件一格；`AIOS_ROOT_ENUMERATION_REUSE=0` 整个关掉（两端都回全枚举）。
struct CachedRootSet {
    sesno: u32,
    unit_types: Vec<String>,
    owners_len: usize,
    worl_roots: Vec<(u32, u32)>,
    roots: Arc<Vec<GenerationRoot>>,
}

static ROOT_SET_CACHE: OnceLock<Mutex<HashMap<(u32, PathBuf), CachedRootSet>>> = OnceLock::new();

fn root_set_cache() -> &'static Mutex<HashMap<(u32, PathBuf), CachedRootSet>> {
    ROOT_SET_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 根集缓存的文件键：同一文件可能以不同字符串进来（冻结源路径 vs MDB 目录清单路径），
/// 归一成 canonical 形态，分隔符 / `..` / 8.3 短名差异不再漏命中；canonicalize 失败
/// （文件暂时不存在）就退原样——那次 lookup 反正也会因索引形状对不上而失配。
fn root_set_file_key(file: &Path) -> PathBuf {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf())
}

fn root_set_reuse_enabled() -> bool {
    std::env::var_os("AIOS_ROOT_ENUMERATION_REUSE").is_none_or(|value| value != "0")
}

/// 增量枚举要不要同时跑一遍全枚举对拍：debug 构建默认开（回放夹具跑的就是它），release 用
/// `AIOS_ROOT_ENUMERATION_PARITY=1` 打开；显式 `=0` 连 debug 也关（预算门要量 release 路径时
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
    let cache = root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cached = cache.get(&(dbnum, root_set_file_key(file)))?;
    (cached.sesno == sesno
        && cached.unit_types == unit_types
        && cached.owners_len == index.owners.len()
        && cached.worl_roots == worl_keys(index))
    .then(|| cached.roots.clone())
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
    root_set_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            (dbnum, root_set_file_key(file)),
            CachedRootSet {
                sesno,
                unit_types: unit_types.to_vec(),
                owners_len: index.owners.len(),
                worl_roots: worl_keys(index),
                roots,
            },
        );
}

/// 沿索引属主表上溯到 WORL 的直接成员（顶层子树的根）。属主是 WORL（`worl` 里）、缺席或自身就停；
/// 自己就是 WORL 时返回自己，调用方自己判。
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
///
/// 一个根在不在根集里、noun / name / 种类是什么，只取决于它自己的 TYPE / NAME 和祖先是否交付单元；
/// 这些只会通过账本里的候选（增 / 删 / 改 / 改挂 / 改名）变，所以候选两端属主链顶上的那个 WORL 直接成员
/// （以及顶层非 `WORL` 非 `DBMETA`/`DBMDAT` 根，例如 `MNUM`）之外的子树，T 端根集与 S 端逐位相同。
/// 真实 E3D 库的顶层总带有 `DBMETA`（及其下的 `DBMDAT`）与 `MNUM`，这里与全枚举同样跳过 `DBMETA`/`DBMDAT`。
/// 结果顺序仍是「`index.roots` 序 × `WORL` 成员存储序 × 子树前序」。
/// 认不准就 `None`（调用方回全枚举）：账本退化 / 有读挂、`WORL` 自身在账上、账上候选的顶层成员对不上
/// T 端的顶层归属、T 端多出不在账上的顶层成员、S 端有根的顶层子树在 T 端还在却没被遍历到。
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
/// 填，外层段由 [`build_model_update_plan_from_window`] 填，拼成一行随 `roots_T=` 那行进 stdout 与回执 warnings。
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
    /// `parity-mismatch` / `full`），GitHub #68 的两步修法各自走没走到。
    pub roots_s_mode: &'static str,
    pub roots_t_mode: &'static str,
    /// 对拍用的那一遍全枚举（只在 `incremental+parity` / `parity-mismatch` 时非零），已计在 `roots_t` 里；减掉它就是增量枚举本身的费用。
    pub parity: Duration,
    /// 三条级联里**问不出会话 / 开不了库**的成员数（GitHub #159）。此前这些失败被 `.ok()` 吞掉，
    /// 现场只看得见「这次反查没找到引用者」，看不出是几个库根本没参与。这一格随耗时行一起进
    /// stdout 与回执 warnings，让「反查没跑全」在数字上可见。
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
/// [`build_model_update_plan_from_window`] 用 `E3dModelService::build_set` 的两端调用；
/// 测试与探针可以直接用 attlib 开两个钉住会话的 `DbSet`。
pub struct WindowRootSources {
    pub base_sesno: u32,
    pub target_sesno: u32,
    /// `DbSet@S` 上按同一口径枚举出的全部生成根 = `roots_S`（ADR-079：左端是模型水位，
    /// 「S 时刻每个根都已发布」就是那枚水位的承诺，不再从库里读逐根的行）。
    pub roots_s: Vec<PersistedRoot>,
    /// `DbSet@T` 上按 MDU / significant 口径枚举出的全部生成根。
    pub roots_t: Vec<GenerationRoot>,
    pub plan: UpdatePlan,
    pub closure: AffectedClosure,
    /// target 端索引键总数（`scan_index(...).owners.len()`）。
    pub index_keys: usize,
    /// R2 observation only. The window planner does not filter work or advance
    /// credentials from this count while the XGEOM gate remains default-off.
    pub xgeometry_observed: usize,
    pub xgeometry_unreadable: usize,
    /// R17–R20 observation only: roots whose owner chain contains another
    /// generation root, and indexed elements covered by at least two roots.
    pub nested_roots: usize,
    pub duplicate_coverage_elements: usize,
    /// 结构连接正向级联（C2）：变更的结构件正向读 `CREF` / `JOIS` / `JOIE` / `CFRA`、核对回指后
    /// 对端 owner 链上的根。[`Self::impact`] 把它并进 `touched`；开关
    /// `model_structural_connection_cascade` 关着时是 `StructuralConnectionCascade::off()`（零 I/O）。
    pub structural_connection:
        crate::data_interface::structural_connection::StructuralConnectionCascade,
    /// 电缆端点 / 路由反向级联（C8 同库版）：变更的 `EQUI` / `ELCONN` / `CWBRAN` 到 T 端文件的
    /// `STAREF` / `ENDREF` 反向表点查引用它的电缆，电缆 owner 链上的根。[`Self::impact`] 把它并进
    /// `touched`；开关 `model_cable_endpoint_cascade` 关着时是 `CableEndpointCascade::off()`（零 I/O）。
    pub cable_endpoint: crate::data_interface::cable_endpoint::CableEndpointCascade,
    /// 设计侧通用一跳反查（换源计划 P4）：变更元素到 **MDB 每个设计库**的每张 kind-16 反向表点查
    /// 引用者，`POSREF` 的引用者上卷成根由 [`Self::impact`] 并进 `touched`；`COMPRE` 的引用者（支撑件）只在
    /// 被引用件的 `LSTU` / `HSTU` 两端取值不同时才算——同库的一样上卷，别的库里的随计划交给跨库交接
    /// （[`Self::cross_db_cascade_elements`]，GitHub #143）；其余属性只记账。
    /// 反查判不了时把原因交给 [`WindowImpact::cascade_degraded`]（放弃凭证前移）。开关
    /// `model_design_reference_cascade` 关着时是 `DesignReferenceCascade::off()`（零 I/O）。
    pub design_reference: crate::data_interface::reverse_reference::DesignReferenceCascade,
    /// 按根归因的候选表（刚体前移 ADR-066 S4b 与单元级发布 ADR-080 D10 共用）：候选（两端属主链、
    /// 去向；刚体开关开着时另有 `Δ` 与三条排除的判决）与每个根在 T 端的属主链。两个开关
    /// （`model_transform_cheap_path` / `model_unit_level_publish`）都关着时两个集合都空；刚体开关关着时
    /// `enabled = false`、一次 `world_matrix` 都不算——`impact` / `plan_window_roots` 的产物与今天逐位相同。
    pub(crate) rigid: RigidMotionSources,
    /// 覆盖账（计划 D3）的输入：账本 [`UpdatePlan::remove`] 里每个被删的模型单元，连同它在 **S 端**
    /// 的属主链——删掉的东西只有 S 端说得出它曾挂在谁下面。分桶之后由 [`uncovered_removed_units`]
    /// 拿它对 `delete` / `regen` 两桶比。
    pub removed_units: Vec<RemovedUnit>,
    /// 元素级变化清单的候选（计划 2026-10-24 W3）：账本按 refno 折成一元素一条，带两端属主链；选完根之后
    /// 由 [`build_model_update_plan_from_window`] 折成清单寄存给执行体。不进计划、不持久。
    pub(crate) changes: crate::data_interface::task_change_list::WindowChanges,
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
/// （[`owner_chain_in_set`]）。链读挂时按空链记——那一件会被判成没盖住而出声，宁可多叫一次。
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
/// D10 分桶在 [`classify_no_model_only_roots`]。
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
/// （与 `e3d_model_service::ancestor_chain` 同一套停法，所以未索引的 WORL 不出现）。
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

/// 沿某一端 `DbSet` 的属主链上溯，**不含自身**。起点在这一端不存在回空链（Inserted 在 base、
/// Deleted 在 target 是常态）；读挂回 `Err`。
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
///
/// - 桥架件（`CTSTRA` 等七个）：`POS`/`ORI` 是 Core3D 伪属性、按路径现算，不是摆放；
/// - **P23**（`e3d_model::category::PLACEMENT_DERIVED_NOUNS`，ADR-066 D1 规则 3 的补条 / 开发计划
///   2026-09-15 S2）：core `change/UPGRPH`（`0x1022EAEE`）对这 23 个 noun 的类别 3 变化不走
///   `STRTRA`/`SEGTRA` 只改矩阵，而是 `REPELE` 整件重建——几何由摆放派生（门窗开孔、栏杆立柱随相邻件、
///   桥架支架随托盘 …），左乘 Δ 得到的网格是错的，根回 `regen`；
/// - **被属主消费的几何**（同计划 S3 / D1-b，按 noun 自己就判得出的三族）：负体（`Category::is_negative`，
///   属主正体拿它做 CSG 扣减，`elmodl::collect_negatives`）、剖面 / 路径数据（`ProfileData`：`PLOO PAVE LOOP VERT
///   SPINE CURVE RPATH POINTR POL*`，属主拉伸 / 扫掠的输入——注意 `PLOO` 的 gb 是 0，只靠「gb==1 容器之下」
///   那条接不住 `PANE → PLOO → PAVE`）、几何集成员（`GeometrySet` / `NegGeometrySet`，整个集合作为一件交付）。
///   它们自己没有挂在自己 refno 上的记录，挪它 = 属主网格变；core 侧对应 `EVALAT` 规则 J（`HOLC` 孔洞 → 自身类别 4）
///   与规则 S（`POPF` 点 → `FNDEQP` 所属几何件类别 4）。
///
/// Core3D `change/EVALAT`（`0x1022C679`，GitHub #330）在进 `UPGRPH` 之前直接强制 `cls = 4`
/// （整件重建、禁走刚体便宜路）且未被 `P23`（`0x1022EAEE`）与属主消费规则覆盖的名词：
/// - 入口 13 类中除 P23（`HRGATE`/`RAIL`/`KICKPL`/`HRPOST`）与开孔（`WLOPEN`/`BPOPEN`）之外：
///   `FLRLAY`、`STRTWR`、`AIDLIN`、`AIDARC`、`AIDCIR`、`AIDPOI`、`AIDTEX`（并含承载辅助图形的组容器 `AIDGRO`）；
/// - 中部显式强制 `cls = 4` 的多面体 `POHE`（`636109`）及同族现代多面体 `POLYHE`。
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
/// 分类表没认领的 noun 在正体下（说不清就不刚）。
///
/// 模型单元**不在此列**：BOX 在 TMPL 下、NOZZ 在 EQUI 下、CTRAY 在 CWAY 下——记录挂在自己 refno 上，跟着 Δ 走就对；
/// 纯容器属主（`List`：EQUI / SUBE / ZONE …）不消费成员，其下的非单元（SUBE、ELCONN 待建件）照旧放行。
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
/// 我方只取「严格祖先」这一半：型钢 / 板**上的附件**挪位 = 型钢 / 板重建（`FIXING` 的 `TMPL` 负体开在宿主上、
/// 接头随附件走——我们今天不扣宿主，但 core 那一票是「重建」，「少算」方向两票缺一不放行）；结构件**自己**挪位
/// 不在此列，它的网格只依赖自身属性 + 目录，左乘 Δ 就对（core 对它自己也记类别 4，那是连接重算 `ADSTCH` 那一支的事，
/// 连接属性回写会以属性变化的形式另进窗口）。
const STRUCTURAL_MEMBER_RULE_M_NOUNS: [&str; 4] = ["PANE", "GENSEC", "SCTN", "BPANEL"];

/// 这个祖先 noun 是不是规则 M 的结构件。
fn is_structural_member_rule_m(noun: &str) -> bool {
    STRUCTURAL_MEMBER_RULE_M_NOUNS.contains(&noun.trim().to_ascii_uppercase().as_str())
}

/// 刚体锚点资格里**只看 noun** 就能定的全部判决（ADR-066 D1 规则 3 + 2026-09-15 计划 S2 / S3 的补条），
/// 自下而上：候选自己（[`anchor_noun_exclusion`]）→ 直接属主（[`anchor_owner_exclusion`]）→ 逐级严格祖先
/// （`CWBRAN` 子树、点 / 环容器 `graphics_ignored_below`、规则 M 结构件）。`lineage` 是 T 端严格祖先
/// `(refno, noun)`，自下而上、不含自身。唯一要读元素的那条——路由容器 `derives_implied_tubes`（BRAN 的属主是不是
/// HVAC）——不在这里，由 [`rigid_anchor`] 在这之后补。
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
/// （`collect_wall_fixing_negatives`），不在那张表里；这里照 `DESP` 留着 `(FIXING, WALL)` 一行只会多判不刚，datum
/// 树里的件另由 `WALL_DATUM_NOUNS` 那条一律判不刚。这里管的是刚性前推那条路（挪刀不挪墙就不许前推）；走重建那条路时
/// 「刀要重建 → 墙一并重建」由 e3d-model 的 `increment::host_cutter_walls_of`（GWALL）与 `datum_fixing_host_of`
/// （弧墙）管（gen-model #150）。
const HOST_CUTTERS: [(&str, &str); 2] = [("FIXING", "WALL"), ("SBFI", "GWALL")];

/// 墙 datum 的两级：没有 POS/ORI，标架由属主现算。
const WALL_DATUM_NOUNS: [&str; 2] = ["JLDATU", "PLDATU"];

/// 锚点子树最多审多少个元素；再大就不审、判不刚（审不起的宁可整根重算）。
const ANCHOR_SUBTREE_CAP: usize = 200_000;

/// 锚点子树（含锚点自己，T 端成员表自上而下）里与「越过锚点边界的几何依赖」有关的事实，
/// 由 [`anchor_subtree_facts`] 读文件收集，[`anchor_subtree_exclusion`] 只看它判——判法是纯函数，单测直接喂。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AnchorSubtreeFacts {
    /// 子树里全部元素的 `(word0, word1)`。
    inside: BTreeSet<(u32, u32)>,
    /// 子树里、从锚点往下钻没穿过同名刀也没穿过同类宿主就碰到的刀：`(刀, 刀 noun)`——只有这些会被锚点**之上**的
    /// 宿主收走（子树里自带的宿主连刀一起挪，不算）。
    host_cutters: Vec<(RefNo, &'static str)>,
    /// 子树里 GENSEC 的关节：`(梁, JOIS | JOIE, 关节元素)`，只收指着 FIXING 或指到别的库的（后者读不了 noun，算关节）。
    beam_joints: Vec<(RefNo, &'static str, RefNo)>,
    /// 子树里的关节 FIXING 被哪根梁用：`(FIXING, 梁)`——`CREF` 回指的 GENSEC 的 `JOIS` / `JOIE` 指回它才算；
    /// `CREF` 指到别的库的也收（读不了梁，算关节）。
    joint_consumers: Vec<(RefNo, RefNo)>,
    /// 子树超过 [`ANCHOR_SUBTREE_CAP`]，没审完。
    truncated: bool,
}

/// 读 T 端文件收集 [`AnchorSubtreeFacts`]。只读成员表、noun、`DESP`、`JOIS` / `JOIE` / `CREF`。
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
        match noun.as_str() {
            "GENSEC" => {
                for attribute in ["JOIS", "JOIE"] {
                    let Some(joint) = element
                        .get_ref(attribute)
                        .with_context(|| format!("{attribute} of GENSEC {refno}"))?
                    else {
                        continue;
                    };
                    let is_fixing = joint.dbno() != refno.dbno()
                        || target
                            .element(joint)
                            .element_type()
                            .is_ok_and(|joint_noun| joint_noun == "FIXING");
                    if is_fixing {
                        facts.beam_joints.push((refno, attribute, joint));
                    }
                }
            }
            "FIXING" => {
                if let Some(beam) = element
                    .get_ref("CREF")
                    .with_context(|| format!("CREF of FIXING {refno}"))?
                {
                    let consumes = if beam.dbno() != refno.dbno() {
                        true
                    } else {
                        let beam_element = target.element(beam);
                        beam_element
                            .element_type()
                            .is_ok_and(|beam_noun| beam_noun == "GENSEC")
                            && ["JOIS", "JOIE"].iter().any(|attribute| {
                                beam_element
                                    .get_ref(attribute)
                                    .is_ok_and(|joint| joint == Some(refno))
                            })
                    };
                    if consumes {
                        facts.joint_consumers.push((refno, beam));
                    }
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
/// [`anchor_lineage_exclusion`]：T 端严格祖先 `(refno, noun)`，自下而上。
///
/// 1. **宿主墙上的刀**：锚点之上有 WALL / GWALL（中间没隔着同名刀），锚点自己或名下有那面墙开洞用的刀——墙扣的是
///    刀的世界体，挪刀不挪墙，洞停在原处，墙要整根重算。原因带 `host cutter owner <宿主 noun>`。
/// 2. **WALL datum 的现算标架**：锚点之上有 WALL 名下的 `JLDATU` / `PLDATU`——这两级没有 POS/ORI，FIXING 的实例标架由
///    e3d-model `fixing_host_frame` 沿墙 spine 现算，`world_matrix` 在这条链上折出的 Δ 不是它真正的位移。
///    （GENSEC 名下的 datum `world_matrix` 认得，而且规则 M 已经挡在前面。）
/// 3. **跨锚点边界的结构连接**：子树里的 GENSEC 从 `JOIS` / `JOIE` 指着的关节 FIXING 取负体扣梁端（e3d-model
///    `collect_joint_negatives`），FIXING 在子树外——刀口不随 Δ 走；反过来子树里的关节 FIXING 被子树外的梁用着——
///    梁端的刀跟着 Δ 走了、梁没动（子树外的梁由 e3d-model 关节级联 `joint_consumer_of` 拉进计划，但**同一根里**的
///    兄弟梁只能靠这里把整根踢回 `regen`）。跨库的一端一律算在外面。SCTN 的关节（`SJOI` / `PJOI`）e3d-model 今天
///    不扣负体，不在此列。原因带 `structural connection`。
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
            "anchor {refno} carries GENSEC {beam} whose {attribute} joint FIXING {joint} lies outside it; \
             the beam's end cut comes from that structural connection (e3d-model collect_joint_negatives) and does not move with Δ"
        ));
    }
    if let Some((fixing, beam)) = facts
        .joint_consumers
        .iter()
        .find(|(_, beam)| !inside(*beam))
    {
        return Err(format!(
            "anchor {refno} carries joint FIXING {fixing} of GENSEC {beam} outside it; \
             that structural connection moves the beam's end cut with Δ while the beam stays"
        ));
    }
    Ok(())
}

/// 一个只动了摆放的候选：`Δ = W_T·W_S⁻¹`（两端世界矩阵都在文件侧算），外加排除的判决
/// （ADR-066 D1 规则 3 及其 2026-09-15 / 2026-09-30 补条）——noun 级的全部判决在 [`anchor_lineage_exclusion`]
/// （候选自己：桥架件 / P23 / 负体 / 剖面数据 / 几何集；直接属主消费成员；祖先：`CWBRAN` / 点环容器 / 规则 M 结构件），
/// 之后再沿 T 端**严格祖先**读元素查路由容器（`derives_implied_tubes`），最后读锚点子树查越过锚点边界的依赖
/// （[`anchor_subtree_exclusion`]：宿主墙上的刀、WALL datum 现算标架、跨边界的结构连接）。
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
/// ADR-066 D1 规则 2（2026-09-17 修订）不数它：既不是锚点，也不把根踢回 `regen`。守恒（每个账上 refno 恰好一条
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
/// （[`no_model_candidates`]）算 `NoModel`——不是锚点也不挡路；其余一律 `Other`（新建 / 删除 / 改挂 /
/// 换类型 / 动成员 / 动了别的属性 / opaque / 读不出来）。
/// 锚点先于去向：`Δ` 是真的，乘上去永远不错；去向 `no_model` 的锚点名下本就没有单元，也就没有记录可乘。
/// 删除 / 改挂 / 换类型的候选另走一遍 S 端属主链——旧根只有它说得出。
///
/// `rigid_enabled` = `model_transform_cheap_path`：关着时**一次 `world_matrix` 都不算**，只动了摆放的候选
/// 记成 `Other`（对 D10 它本就不是 `no_model`，判法相同），`enabled` 也随之为假——刚体分桶照旧空。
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
/// 顶层窄树如 WORL→单 SITE 的链也会被走穿直到够宽或走尽），然后对每个挂起单元并行
/// 串行 DFS——每单元一个同会话 `DbSet`（`map_init` 按迭代分段开池，不用
/// thread_local：多任务在 rayon 全局池交错时线程级槽会被别的文件先占），结果按
/// 挂起序拼接 = 前序逐字不变。去重：扩展阶段按弹出序 claim（与串行完全一致），
/// 并行阶段共享 claim——树文件上每个元素只属于一个单元、零竞争，输出与串行
/// 完全一致；病态 DAG 下谁抢到共享点不定，根集不变、仅序可能变。树太小、凑不够
/// 宽度时，前沿展开阶段自己就把整棵树走完了，不会进并行段。
///
/// 开库失败当错误交回去：这里跑在规划的阻塞任务里，panic 传到调用方只剩一句
/// 「任务失败」，原因就丢了。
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
    for (root_idx, &root) in roots.iter().enumerate() {
        let mut claimed = HashSet::new();
        let mut frontier: Vec<(RefnoEnum, bool)> = vec![(refno_from_e3d(root), false)];
        // 前沿 = DFS 挂起栈按弹出序展开。每次取队首：claim → 读元素 → 发射判据
        // （与串行 DFS 逐字一致，含 DBMETA/DBMDAT 整支剪除）→ 成员原位展开到队首。
        while !frontier.is_empty() && frontier.len() < PARALLEL_TARGET_UNITS {
            let (current, inside_delivery) = frontier[0];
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
            frontier.splice(0..1, members);
        }
        per_root_claimed.push(std::sync::Mutex::new(claimed));
        all_frontier.extend(
            frontier
                .into_iter()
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
    // `duplicate_coverage` 要扫全文件每个元素（N 可达数十万），串行单窗要 ~0.5s。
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

impl WindowRootSources {
    /// 一次窗口的全部文件侧工作：索引差分 → `plan_update` → 祖先闭包 → `DbSet@T` 根枚举。
    /// 阻塞 I/O，异步上下文请放进 `spawn_blocking`。
    /// `design_dbs` = MDB 的设计成员，P4 逐库并集的输入（`E3dModelService::design_sources()`）。
    /// 给 `&[]` 就是「只查本库」——本库无论如何都在里面，只关心本库的探针与测试照旧这么调。
    pub fn collect(
        file: &Path,
        base_sesno: u32,
        target_sesno: u32,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        unit_types: &[String],
        design_dbs: &[crate::data_interface::reverse_reference::SourceDb],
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
        // 门对每个候选的判词顺手记下来（refno → 档）：变化清单（W3）要说得出 `no_model` 是哪一档放行的，
        // 而账本只记去向不记档；门关着就是空表。判词本身一字不改。
        let tiers = std::cell::RefCell::new(BTreeMap::<(u32, u32), NoModelTier>::new());
        // GitHub #76：放行的候选里，变了的属性**不带戳**的那些不做祖先闭包的种子（`metadata_only_change_seeds_no_root`）
        // ——它所在的根不再因它进 `regen`，按 `advance` 走。带戳的照旧做种子（2026-09-17 那条前置不碰）。
        let unseeded = std::cell::RefCell::new(BTreeSet::<(u32, u32)>::new());
        let uda_catalog = target.uda_catalog().map(Arc::as_ref);
        let plan = if crate::options::model_skip_metadata_only_changes() {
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
        timings.ledger = lap(&mut tick);
        let drop_no_geometry = crate::options::model_entry_drop_no_geometry();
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
        // 于是「S 端有哪些根」直接问 `DbSet@S`，与 T 端同一段枚举、同一套 MDU / significant 口径。
        // S/T 两端索引扫描互不相干（同一文件的两次只读遍历），并行跑——各自计时仍分开记账。
        // `scan_index_cached`：(文件戳,sesno) 键进程内复用——上一窗的 index_T 正好就是本窗
        // index_S；房间拓扑收组与面板签名扫的也是同一份 (file,target_sesno)。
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
        // 一遍全枚举比对，对不上以全枚举为准并出声。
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
        timings.changes = lap(&mut tick);
        // 按根归因的候选表（刚体前移 ADR-066 与单元级发布 D10 共用）：两个开关都关 = 候选表空，下游产物
        // 与今天逐位相同。任一开着时在这里（两端 `DbSet` 都在手、索引属主表刚扫完）把候选链一次算完；
        // `Δ` / 三条排除只在刚体开关开着时算（关着一次 `world_matrix` 都不算），执行体从此一个文件都不必读。
        // D10 那一半还要三条级联都开（`no_model_only_cascades_off`）——有关着的就不分桶，表也不必收。
        let rigid_enabled = crate::options::model_transform_cheap_path();
        let unit_level_enabled = crate::options::model_unit_level_publish()
            && crate::options::model_structural_connection_cascade()
            && crate::options::model_cable_endpoint_cascade()
            && crate::options::model_design_reference_cascade();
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
        // 逐库开文件反查，远端共享上一轮实测合计 ~27s。scoped 线程并行跑；开关关的
        // 照旧 `off()`，一次文件读都不发生，touched 一字不改。
        let structural_on = crate::options::model_structural_connection_cascade();
        let cable_on = crate::options::model_cable_endpoint_cascade();
        let design_on = crate::options::model_design_reference_cascade();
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
                    let cascade =
                        crate::data_interface::cable_endpoint::CableEndpointCascade::collect(
                            &plan,
                            file,
                            target_sesno,
                            &index.owners,
                            &roots_t,
                        )
                        .with_foreign_members(
                            &plan,
                            &index.owners,
                            &roots_t,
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
        // 但其路由节点（RNODE 等）或端点（ELCONN）世界坐标已随参照件漂移，需二次传播给电缆级联。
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
        //
        // `unreadable_members` 直接数 `design_dbs` 里 `sesno: None` 的那些——那是
        // `design_members` 当场问不出会话的成员（文件不在、被占、会话头读挂），
        // 过去被 `.ok()` 吞掉，现场只看得见「这次反查没找到引用者」。再并上两条级联
        // 自己记下的读不动源，覆盖它们各自额外遇到的开库失败。
        //
        // `unreadable_dbs` 是 P4 判不了、整窗退化的库数（`unreadable_dbs` 是它的点名表）。
        // 这两格与 `cascade_degraded` 是两件事：那一位说「整窗退化了」，这两格说
        // 「退化是因为几个成员读不动」。
        {
            let unresolved_members = design_dbs.iter().filter(|db| db.sesno.is_none()).count();
            timings.unreadable_members = unresolved_members
                + structural_connection.unreadable_sources
                + cable_endpoint.query_failures;
            timings.unreadable_dbs = design_reference.unreadable_dbs.len();
        }
        timings.cascades = lap(&mut tick);
        // 覆盖账（计划 D3）：被删单元的 S 端属主链在这里取——两端 `DbSet` 都在手，之后只剩纯比对。
        let removed_units = collect_removed_units(&plan, base);
        timings.removed = lap(&mut tick);
        let index_keys = index.owners.len();
        // Issue #50：把窗口计划与已打开的两端 `DbSet` / `SourceIndex` 存入有界缓存，供 `UnitDeltaProducer::open` 直接复用。
        // 载荷自带分域键（dbnum + file + 窗），插入时由它派生，规划器不再另传一份键。两端集合的依赖会话表
        // 这里拿不到，由打开它们的 service 随后绑定（`bind_window_input_dependencies`），没绑的只复用计划。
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
    /// （[`Self::cascaded_roots`]：C2 / C8 / P4 各自的目标集）并上 `impact.touched` 里不是闭包直接命中的根——
    /// 哪怕一根既被闭包直接命中（如所在 ZONE 挪位或自身纯位姿变动）、又是某条级联的对端，
    /// 也必须算进 `expanded` 而一律不走便宜路（D1 规则 5）。
    /// `settled` = `roots_S` 里已发布且安定的根（[`settled_base_roots`]：S 端根集减去账本里还欠着的）。
    /// 开关关着时 `self.rigid.enabled == false`，返回默认值；P4 关着时（[`Self::rigid_motion_cascade_off`]）
    /// 整窗不分桶，被波及的根都带着原因留在 `regen`。
    pub(crate) fn rigid_motion(
        &self,
        roots_s: &[PersistedRoot],
        settled: &BTreeSet<RefnoEnum>,
        impact: &WindowImpact,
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
        classify_transform_roots(
            &self.roots_t,
            &self.rigid.root_ancestors_t,
            settled,
            &impact.touched,
            &expanded,
            impact.degraded_reason().as_deref(),
            &self.rigid.candidates,
            self.rigid.enabled,
        )
    }

    /// 刚体前移的级联前置：P4（设计引用级联）要开着。同一根里靠 `POSREF` 一类引用定位、却不在锚点子树里的
    /// 元素，E3D 只给它盖戳（账本去向 `no_model`），D1 规则 2 不数它；能把那根挡回 `regen` 的只有 P4 的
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
    /// 按 `regen` 的顺序给 `a/b`。
    ///
    /// 级联把一根并进 `regen` 的理由——对端 / 被引用者变了、它名下另一件的几何要跟——在这根自己的 DESI 差分里
    /// 看不见。这根自己这一窗若也有改动，`plan_update(S→T)` 切给它的子计划不空，执行体（`UnitDeltaProducer::produce`）
    /// 只重建子计划里那几件，被牵连的那一件留在旧几何上；子计划为空时执行体本来就回退整根重算，那条路不靠这张
    /// 名单。所以这种根不带单元级提示、整根重算——与刚体前移的 `expanded`（[`Self::rigid_motion`]，ADR-066 D1
    /// 规则 5）、D10 的条件 3（[`classify_no_model_only_roots`]）是同一条规则的第三处。
    ///
    /// 只认**开着**的级联：关着的那条没读过边，目标集是空的。C2 默认关（GitHub #34），只有 C2 认得的依赖
    /// （`FIXING ↔ STWALL`、`SCOJ` / `SUBJ` 关节、跨库的结构连接）在缺省配置下不在这张名单里——那一半这条规则罩不住。
    /// 「带目录正体的 `PJOI` 与它 `CREF` 的梁」「不成单元却给梁出刀的关节（没有目录正体、只有负体）与被它切的梁」
    /// 原先也在那一半里；2026-11-12 起 e3d-model `plan_update` 自己的关节级联接上了这两种，对端由它在单元这一层
    /// 点名，不再靠这条规则，也不靠 C2。
    pub(crate) fn unit_publish_cascade_targets(&self, plan: &WindowRootPlan) -> Vec<String> {
        let cascaded = self.cascaded_roots();
        plan.regen
            .iter()
            .filter(|root| cascaded.contains(&root.root))
            .map(|root| root.root.to_pdms_str())
            .collect()
    }

    /// 三条级联命中、却落在**别的设计库**里的元素——跨库交接的输入（GitHub #34 前置 2 / #35 / #143）：C2 的跨库对端、
    /// C8 的跨库引用者、P4 里带条件那一类触发了的跨库引用者（被支撑的管件换了规格，别的库里经 `COMPRE` 指着它的
    /// 支撑件）。关着的级联那一份是空的。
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
    /// 只被盖戳这一形状，今天靠戳做种子整根 regen 收住；D10 把它变成只推回执之后，唯一能把引用者的根挡在
    /// 桶外的就是级联的目标集（条件 ③）——级联关着，那一格是空的，条件 ③ 形同虚设。回 `Some(哪几条关着)`。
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
    /// **只被 `no_model` 候选碰到**（[`classify_no_model_only_roots`]）。候选表随 `model_unit_level_publish`
    /// 开关（且三条级联都开）收集；关着时表空，每根都判不出候选、一根都不合格；任一级联关着时
    /// （[`Self::no_model_only_cascades_off`]）整窗一根都不点名。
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
    /// 连同护栏要看的三个数。
    pub fn impact(&self, roots_s: &[PersistedRoot]) -> WindowImpact {
        let mut touched = self.directly_touched(roots_s);
        // C2 连接扩展：touched → roots 映射之后、`regen = touched ∩ roots_T` 之前，把结构连接
        // 对端的根并进来（对端根都取自 roots_T）。开关关时是空操作。
        self.structural_connection.expand_touched(&mut touched);
        // C8 同上：引用者（电缆）的根都取自 roots_T；开关关时是空操作。
        self.cable_endpoint.expand_touched(&mut touched);
        // P4 同上：`POSREF` 引用者的根都取自 roots_T；开关关时是空操作。
        self.design_reference.expand_touched(&mut touched);
        WindowImpact {
            touched,
            closure_complete: self.closure.is_complete(),
            cascade_degraded: self.design_reference.degraded.clone(),
            unresolved: self.plan.report.unresolved.len(),
            candidates: self.plan.report.candidates,
            cache_stamp: self.plan.report.cache_stamp,
            index_keys: self.index_keys,
        }
    }
}

/// `roots_S` 里「已发布且安定」的根（ADR-079）：S 端根集减去进程内账本里**还欠着**的根
/// （上一窗失败、尚未重生成成功的，`model_root_ledger::chasing_roots`）。
///
/// 左端 S 是模型水位，它已经承诺 S 时刻的每个根都落库了；账本记的是这枚水位盖上之后、
/// 本进程里又失败过的根——它们的几何不可信，刚体前移（ADR-066 D1 规则 1）与「未触即安定」
/// 都不对它们开放。重启后账本是空的：那时 `model_sesno` 若没盖到 T，启动核对整窗重排，
/// 不需要知道上一进程里哪一根曾经失败。
pub fn settled_base_roots(dbnum: u32, roots_s: &[PersistedRoot]) -> BTreeSet<RefnoEnum> {
    let chasing = crate::data_interface::model_root_ledger::chasing_roots(dbnum);
    roots_s
        .iter()
        .map(|root| root.refno)
        .filter(|refno| !chasing.contains(refno))
        .collect()
}

/// 纯函数：把刚体前移的分桶折成计划上的提示——`plan.regen` 里、且过了判据的根，各带锚点。
/// 它是 `regen` 的**子集**（`transform ⊆ regen`）：`work_items` / `units` 一字不改，不认识提示的
/// 执行体照旧整根重算。退化窗口与开关关都在分桶那一层已经空了，这里不再判。
/// `base_sesno` 是算 `Δ` 的窗口基线 S，随提示带给执行体——重放闸（`republish_gate`）拿它对回执，
/// 投影不在 S 上就不许左乘（S4b 审核 P0）。
pub(crate) fn transform_units_for(
    plan: &WindowRootPlan,
    classification: &TransformClassification,
    base_sesno: u32,
) -> Vec<TransformUnit> {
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
    /// 发一份空 `Partial`、只推回执。
    pub roots: BTreeSet<RefnoEnum>,
    /// 不合格的 regen 根与第一条原因——只供 warnings / 探针，它们照旧走完整的单元路（子计划非空就
    /// 局部重建，为空就回退整根 regen）。
    pub rejected: Vec<(RefnoEnum, String)>,
}

/// 纯函数（ADR-080 D10）：`regen` 里哪些根这一窗**只被账本去向 `no_model` 的候选碰到**。这样的根在
/// 单元路上切出的子计划必然为空——Q6 第一手（元数据门三档：`NAME` 一类 / 生成器不读的属性 / 只跳
/// `CACHID` 戳）已把它名下要重建的单元归零——今天的执行体把空子计划一律当「选根看得比 `plan_update`
/// 远」回退整根 regen；对这一类根那一退是白算：整根重算出来的几何与 S 端逐字相同，只有回执前移了。
///
/// **前置**（用户 2026-09-17 拍板「级联关着 ⇒ D10 不分桶」）：`cascades_off` 非空 = C2 / C8 / P4 里有关着的，
/// 整窗一根都不点名——条件 3 靠级联目标集挡「引用者只被盖戳」的根，级联关着那一格是空的。
///
/// 五条缺一不可，任一不成就留在 `rejected`（照旧整根 regen，回退永远正确）：
/// 1. 窗口没退化（`degraded`）——退化窗把每个持久根都判成 regen，那不是「这几件变了」；
/// 2. 根在 `settled` 里：S 端已发布且安定（`settled_base_roots`，ADR-079）——新根 / 上一窗欠着的根
///    没有「S 上的全集」可叠；
/// 3. 根是闭包**直接**命中的（`direct`），且**不在**任何一条级联的目标集里（`cascaded`：C2 / C8 / P4）
///    ——级联把它并进来的理由（对端 / 被引用者变了）在这根自己的 DESI 差分里看不见，空清单不是「没变」；
/// 4. 归到它名下的候选至少一个——一个都归不到是被别的机制选进来的（恢复 / 目录名单），同上；
/// 5. 归到它名下的候选**全部**是 [`CandidateKind::NoModel`]——只要有一个 `Anchor` / `Other`（`RolledUp` /
///    `Unresolved` 去向），它名下就有单元要重建（或分类不可信），空子计划另有原因。
///
/// 归因只看两个方向：候选就是根、候选的 T 端链或 S 端链经过根。**不看根之上的候选**（与刚体路
/// `classify_one` 差这一条，故意的）：祖先闭包按构造不因根之上的种子把根收进来；根之上的改动若真波及
/// 根下的几何（挪 ZONE / 换类型 / 删除），e3d-model 的级联会把根下的单元放进动作集、子计划就不空，
/// 这里的判决在那条路上根本用不到；反过来把 `WORL` 的 `UPDT` 一类每窗必跳的祖先候选算进来，这条路在
/// 真库上一次都打不着。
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
///
/// 非 DESI 库返回空计划：CATA 窗口仍走 `build_cata_cascade_plan`（`ref_rev` 反查，P2-3），
/// SYST / 其它库没有模型面。两端 `DbSet` 由 `E3dModelService::build_set` 给出，其它库钉
/// 各自当前 pin、目录库经 `E3dDbResolver` 惰性解析。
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
        // scoped 双线程并行，产物与串行一致。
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
        // MDB 的设计成员才找得到。C8 的跨库版（电缆端点，GitHub #35）用同一份名单。两个开关都关着时
        // 连成员名单都不解——`design_sources` 要为每个未钉住的库开一次文件问最新会话。问不出会话的成员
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
    // 欠着的根要随本窗重排，刚体前移那一臂另要「安定」集合。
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
    // 分桶在 `carry_unsettled_generation` 之后：带着未完成生成的根不在 `settled` 里，判据本身
    // 就不会把它判成 transform；这里的顺序只是让「提示 ⊆ 最终 regen」一目了然。
    let rigid = sources.rigid_motion(&roots_s, &settled, &impact);
    let transform_units = transform_units_for(&plan, &rigid, base_sesno);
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
    // 覆盖账（计划 D3，2026-09-18）：账本说要删的单元，自身或 S 端属主链上得有一级落在 `delete`
    // 或 `regen` 里，否则它的旧行这一窗没人清——09-15 S5 那窗 `remove=1` / `delete=0` 就并排在
    // 上面那一行里躺了三天没人看见。排在 `carry_unsettled_generation` 之后：欠着的根并进 regen 也算盖住。只告警。
    let coverage_gap = uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen);
    if !coverage_gap.is_empty() {
        warnings.push(delete_coverage_gap_warning(
            dbnum,
            &coverage_gap,
            &sources.removed_units,
            roots_s.len(),
            sources.roots_t.len(),
            plan.delete.len(),
            plan.regen.len(),
        ));
    }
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
    // 执行体一次都不被叫到，计划与今天逐位相同（实施约束 9）。选根一个字不改（实施约束 6）。
    let unit_publish_base_sesno = (crate::options::model_unit_level_publish()
        && plan.degraded.is_none())
    .then_some(base_sesno);
    // D10：基线带上了才分桶——`regen` 里只被 `no_model` 候选碰到的根随计划点名，单元路对它们的空子计划
    // 只推回执。它也是 `regen` 的子集加提示，`work_items` / `units` 一字不改。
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
    // 不空，执行体只重建点名的那几件，级联要它重算的那一件不在其中。名单随计划走，`collect_unit_tasks` 据此不给
    // 这些根提示；基线没带就不算。选根一个字不改（实施约束 6）。
    let unit_publish_cascade_target_roots = if unit_publish_base_sesno.is_some() {
        let targets = sources.unit_publish_cascade_targets(&plan);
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
    // planner already has the authoritative root list, so carry a minimal
    // summary for each eager root instead of re-running the legacy PE planner.
    out.units = units;
    // 刚体前移（ADR-066）的提示随计划走：`transform ⊆ regen`，`work_items` / `units` 一字未改，
    // 不认识它的执行体（今天的 drain）照旧整根重算；B6 的分流认它。开关关时分桶已空，
    // `transform_units` 为空，计划与今天逐位相同。
    out.transform_units = transform_units;
    out.unit_publish_base_sesno = unit_publish_base_sesno;
    out.unit_publish_no_model_only_roots = unit_publish_no_model_only_roots;
    out.unit_publish_cascade_target_roots = unit_publish_cascade_target_roots;
    // 跨库交接（GitHub #34 前置 2 / #35 / #143）：结构连接的跨库对端、电缆端点的跨库引用者、被支撑的管件换了规格时
    // 别的库里的支撑件随计划走，执行体在本窗落地之后交给那个库的任务（`cross_db_handoff::hand_off`）。规划器自己
    // 不排工——预览与执行共用这一份计划。
    out.cross_db_elements = crate::data_interface::cross_db_handoff::elements_by_dbnum(
        sources.cross_db_cascade_elements(),
    );
    // 面板自身的变化（d-819 / ADR-073 D13）：本窗变更集碰到房间定义族（PANE / FRMW / SBFR / CWALL /
    // CFLOOR）→ 给本库排一条 `RoomOnly`——任务在本批根刷盘之后用现有几何重算本库全部根的两张
    // 房间边。逐根路径只算「本根在哪些面板里」，面板那一侧变了、它名下别的根点不着，这是那个盲区
    // 的填法；不解析账本 `detail` 散文，只按 noun 判。
    if let Some(reason) =
        crate::data_interface::room_recompute::room_definition_change(sources.plan.ledger.entries())
    {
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
/// when its geometry closure is empty. Advancing settled credentials cannot
/// update this intent: a root that failed (or was left half-published) in an
/// earlier window has no valid credential to advance, and nothing else revisits it.
///
/// 「未完成」的判据是进程内账本（`model_root_ledger::chasing_roots`），不再是 pending 表里的一行
/// （ADR-072 D5）、也不再是库里的凭证行（ADR-079）：账本里还欠着、且在 T 端仍是根的那些，
/// 并进本窗的 regen，从前移与懒生成名单里摘掉。T 端已不是根的欠账随 `delete` 去向清掉。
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
///
/// DESI derives roots from the pinned S→T file window. CATA temporarily keeps
/// its isolated `ref_rev` cascade arm; other database types have no model plan.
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
///
/// 逐根凭证行随 `gen_root` 退役（ADR-079），「未触根到 T 仍有效」由任务收尾盖到 T 的
/// `model_sesno` 承诺，库里没有任何一行要为它改；这一格于是只剩**账**：这一窗有多少根
/// 免了重生成。字段名与形状不动——跨仓契约。三种形状，界面各画一行：
/// - 名单非空：`requested = advanced = |advance|`，`degraded` 空；
/// - 规划器按护栏不信闭包：`requested = advanced = 0`，`degraded` 是原因——全部持久根按过期重排；
/// - 老规划器 / CATA / SYST 窗口：**没有这一格**（[`Self::from_plan`] 给 `None`，JSON 里整格
///   不出现，客户端 `serde(default)` 收成「服务端没说」而不是「前移了 0 根」）。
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
/// `model_sesno`，「还欠着的根」是进程内账本里失败过的那些（`model_root_ledger::chasing_entries`）。
/// 重启后账本为空——那时若 `model_sesno` 没盖到 T，窗口 `model_sesno → T` 本身就把上一进程
/// 没做完的根全部重排（它们都在那一窗的差分里），不需要任何一行留痕。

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
    /// `model_update_pending` 行再由任务领回来）。`RegenRoot` 是要重生成的根，其余是就地
    /// 执行的副动作。
    pub work_items: Vec<ModelWorkItem>,
}

/// 还没失败过的可解析根才并进批量重生成（ADR-012）；失败过的逐根跑，让它的错误自己说出口。
/// 纯谓词（原 `model_update_pending::root_joins_regen_batch`）。
pub(crate) fn root_joins_regen_batch(attempts: u32, target_refno: &str) -> bool {
    use std::str::FromStr;
    attempts == 0 && aios_core::RefU64::from_str(target_refno).is_ok()
}

pub(crate) async fn enumerate_target_roots(
    dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<Vec<GenerationRoot>> {
    let service = crate::fast_model::e3d_model_service::E3dModelService::from_current().await?;
    let unit_types = crate::data_interface::generation_root::configured_delivery_unit_types();
    let sesno = (target_sesno > 0).then_some(target_sesno);
    tokio::task::spawn_blocking(move || {
        let file = service.source_file(dbnum)?.to_path_buf();
        let target = service.build_set(dbnum, sesno)?;
        let index = scan_index(&file, sesno)?;
        enumerate_generation_roots(&target, &index.roots, &unit_types)
    })
    .await
    .map_err(|error| anyhow::anyhow!("target root enumeration task failed: {error}"))?
}

/// `RootScope::All` 的覆盖面分母（issue #56，2026-10-19）：文件侧 `DbSet@T` 枚举
/// （[`enumerate_target_roots`]）∪ 持久层 `pe` 枚举
/// （[`enumerate_durable_generation_roots`]）的同口径并集，按打包 refno 序去重。
///
/// 文件在的节点上源清单是权威；部署包不带 E3D 工程文件的纯数据节点上
/// `enumerate_target_roots` 必败，持久层清单是唯一拿得到的同口径根集。只有两路
/// 都拿不出清单才 `Err`——分母里多一根只是多点名一次回读（库上确有那些根），
/// 漏一根则 `roots ⊆ covered_roots` 永假、`model_room_generation` 永不盖。
///
/// [`enumerate_durable_generation_roots`]: crate::data_interface::generation_root::enumerate_durable_generation_roots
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
/// 元素还在 T 上、祖先链却对不上根清单 = 枚举不一致，反查不可信、退整库；元素在 T 上已经没了（本窗删掉的，树 / 库上
/// 的残留还没刷掉）= 它没有边要维护（对账删除那一半清），忽略即可。这里只答后一问，与 [`enumerate_target_roots`] 同一个
/// `DbSet@T`（`build_set` 走生成输入缓存）。dabacon 没有墓碑位，「不存在」就是这个时点上键集里没有它。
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
/// `0` = 从没追平过 → 不开窗，`DbSet@T` 全部根重排；`>= T` = 已追平 → 不开窗，只重排账本里欠着的；
/// 其余 → 开 `model_sesno → T` 的窗。
pub(crate) fn startup_window_base(model_sesno: Option<i32>, target_sesno: u32) -> Option<u32> {
    model_sesno
        .filter(|floor| *floor > 0 && (*floor as u32) < target_sesno)
        .map(|floor| floor as u32)
}

/// 启动 / ModelOnly 对一个库做一次退化窗口：`S` = 该库的模型水位、`T` = 文件最新（ADR-058 D4 / ADR-079）。
///
/// 选根、分桶、护栏**全部**来自稳态那条路（[`build_model_update_plan_from_window`]）——
/// 启动没有自己的选根判据（ADR-058 S1），这里只负责三件启动特有的事：
///
/// 1. 左端从模型水位取，而不是从 `applied_sesno` 取（ADR-054：生成时点是文件最新，水位只管数据）；
/// 2. 账本里还欠着的根无条件重排（本进程里失败过、还没成的）；
/// 3. 模型水位为 0 的库（从没追平过、或被清零）整库重排——`DbSet@T` 上枚举出的每一个根。
///
/// 重启后账本是空的，第 2 条自然为空；上一进程没做完的根都落在 `model_sesno → T` 这一窗的差分里，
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
                    // 「全部根按过期处理」，与比例护栏退化同一个去向（ADR-056 实施约束 5）。
                    let reason = format!(
                        "startup window {base}→{target_sesno} failed: {error:#}; \
                         全部根按过期重排（DbSet@T 枚举）"
                    );
                    // 退化必须留声（ADR-056 约束 5）：report 之外 stdout 也落一行，
                    // 调用方再把 reason 并进任务 warnings。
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
        // 从没追平过（或开窗失败）：`DbSet@T` 上的每个根都要生成。账本里的欠账是它的子集。
        enumerate_target_roots(dbnum, target_sesno)
            .await?
            .into_iter()
            .map(|root| regen_item(root.root, &root.noun))
            .collect()
    } else {
        chasing
            .iter()
            .map(|(refno, entry)| regen_item(*refno, &entry.noun))
            .collect()
    };
    let forced: BTreeSet<String> = work_items
        .iter()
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
    // 「排进队列再被领走」那一步——这里就在任务里。
    report.work_items = work_items;
    // Coverage advances only in the owning Task completion transaction.
    // 即使本窗口没有生成项，也不在规划/探针路径推进库级完成水位。调用方仍需通过
    // ModelOnly Task 完成发布、空间与房间，再由 Task 收尾盖章。
    Ok(report)
}


#[cfg(test)]
mod tests;
