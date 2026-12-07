//! 分组写侧执行器：把 [`plan_stages`](super::group_write::plan_stages) 排好的 [`Stage`]
//! 落到 e3d-io 的 [`Transaction`] 上。
//! 一个库一个 Transaction：按序跑完 creates、记下 refno，再跑 fills（[`Slot::Created`] 回填），
//! e3d-io 的写侧只进这个文件；[`group_write`](super::group_write) 保持零 e3d-io 依赖。

use std::path::{Path, PathBuf};

use aios_core::RefU64;
use e3d_attlib::db1_hash;
use e3d_io::RefNo;
use e3d_io::db_element::template_file_for;
use e3d_io::record::template::TemplateProvider;
use e3d_io::write::group::GpsetMember;
use e3d_io::write::{self as e3d_write, SessionRequest, SpatialPolicy, Transaction};

use super::group_write::{Create, Fill, MemberPosition, Skipped, Slot, Stage};
use aios_e3d_record::refno_route::{refno_dbnum, to_refno};

/// GPWL / GPSET / GPITEM 只在设计库里；模板文件和模板类型都按它取。
const DESIGN_DB_TYPE: &str = "DESI";

/// 写会话的 `USER` / `DESC`：e3d-io 要求 ASCII，分别不超过 36 / 632 字节。
const SESSION_USER: &str = "gen-model";
const SESSION_COMMENT: &str = "gen-model GPWL/GPSET group write";

/// 执行结果：逐条回报，不做原子性承诺（跨库口径见设计文档 §3.4）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecReport {
    /// 已提交的库号，按提交顺序。
    pub committed: Vec<u32>,
    pub created: Vec<Created>,
    pub added: Vec<Added>,
    /// 已提交库上成功写入规则的 `SetRules` 回执。
    pub rules_set: Vec<RulesSet>,
    /// 已提交库对应的 already_member 标记，按 Stage 实际提交后再追加，避免部分失败时失真。
    pub skipped: Vec<Skipped>,
    /// 失败即停，所以至多一条。
    pub errors: Vec<ExecError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Created {
    pub index: usize,
    pub refno: RefU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Added {
    pub index: usize,
    pub item: RefU64,
    /// 新建了 GPITEM 为 `true`；目标早已在组里、e3d-io 交回原有 GPITEM 为 `false`。
    pub inserted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RulesSet {
    pub index: usize,
    pub gpset: RefU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecError {
    /// 出错的那条 op；找不到库文件、打开库、提交这类不属于某一条 op 的失败为 `None`。
    pub index: Option<usize>,
    pub stage_dbnum: u32,
    pub error: String,
}

/// 一个库一个 Transaction：按 Stage 顺序跑 creates（记下 refno），再跑 fills（Slot::Created 回填），
/// `template_dir` 里要有设计库模板 `desvir.dat`，`db_file` 把库号映射到库文件。只有开始写之前的
/// 同步执行：e3d-io 的写侧全是同步接口，`Transaction` 也不是 `Send`；异步调用方自己 `spawn_blocking`。
pub fn execute(
    template_dir: &Path,
    db_file: impl Fn(u32) -> Option<PathBuf>,
    stages: &[Stage],
    skipped: &[Skipped],
) -> anyhow::Result<ExecReport> {
    let template = template_file_for(template_dir, DESIGN_DB_TYPE)?;
    let mut provider = TemplateProvider::open(&template, Some(db1_hash(DESIGN_DB_TYPE)))
        .map_err(|e| anyhow::anyhow!("open template {}: {e}", template.display()))?;
    let request = SessionRequest { user: SESSION_USER, comment: SESSION_COMMENT, clock: None, };
    let mut report = ExecReport::default();
    for stage in stages {
        match run_stage(stage, &db_file, &mut provider, &request) {
            Ok((created, added, rules_set)) => {
                report.committed.push(stage.dbnum);
                report.created.extend(created);
                report.added.extend(added);
                report.rules_set.extend(rules_set);
                report.skipped.extend(stage_skipped(stage, skipped));
            }
            Err(error) => {
                report.errors.push(error);
                break;
            }
        }
    }
    Ok(report)
}

/// 挑出属于本 `Stage` 的 `skipped` 条目（按原批次下标匹配），只在 Stage 真正提交后追加进报告。
fn stage_skipped(stage: &Stage, skipped: &[Skipped]) -> Vec<Skipped> {
    skipped
        .iter()
        .copied()
        .filter(|entry| {
            stage.fills.iter().any(|fill| match fill {
                Fill::AddMember { index, .. } | Fill::SetRules { index, .. } => {
                    *index == entry.index
                }
            })
        })
        .collect()
}

/// 目标是隐含管段 `TUBI` 时返回它的 noun hash，否则 0。
fn implied_tube_noun(
    tx: &mut Transaction,
    db_file: &impl Fn(u32) -> Option<PathBuf>,
    stage_dbnum: u32,
    target: RefU64,
    target_ref: RefNo,
) -> u32 {
    let tubi = db1_hash("TUBI");
    let noun = if refno_dbnum(target) == Some(stage_dbnum) {
        tx.noun_of(target_ref).ok()
    } else {
        noun_in_other_db(db_file, target, target_ref)
    };
    match noun {
        Some(hash) if hash == tubi => tubi,
        _ => 0,
    }
}

fn noun_in_other_db(db_file: &impl Fn(u32) -> Option<PathBuf>, target: RefU64, target_ref: RefNo) -> Option<u32> {
    let path = db_file(refno_dbnum(target)?)?;
    let mut engine = e3d_io::ReadOnlyEngine::open(&path).ok()?;
    let view = engine.find_element(target_ref).ok()??;
    e3d_io::record::element::ParsedElement::parse(&view.raw_bytes)
        .ok()
        .map(|parsed| parsed.noun_hash)
}

/// 一个库：跑完 creates，再跑 fills，提交。交回的 refno 已按提交报告的 `reminted` 换成落盘的
fn run_stage(
    stage: &Stage,
    db_file: &impl Fn(u32) -> Option<PathBuf>,
    provider: &mut TemplateProvider,
    request: &SessionRequest<'_>,
) -> Result<(Vec<Created>, Vec<Added>, Vec<RulesSet>), ExecError> {
    let fail = |index: Option<usize>, error: String| ExecError {
        index,
        stage_dbnum: stage.dbnum,
        error,
    };
    let path = db_file(stage.dbnum)
        .ok_or_else(|| fail(None, format!("no database file for dbnum {}", stage.dbnum)))?;
    let mut tx = Transaction::open(&path, provider)
        .map_err(|e| fail(None, format!("open {}: {e}", path.display())))?
        .with_spatial(SpatialPolicy::Off);

    let mut minted: Vec<RefNo> = Vec::with_capacity(stage.creates.len());
    let mut created = Vec::with_capacity(stage.creates.len());
    for create in &stage.creates {
        let (index, result) = match create {
            Create::World { index, world, name } => {
                (*index, tx.insert_gpwl(to_refno(*world), name))
            }
            Create::Set { index, gpwl, name } => {
                let gpwl = container(*gpwl, &minted).map_err(|e| fail(Some(*index), e))?;
                (*index, tx.insert_gpset(gpwl, name))
            }
        };
        let refno = result.map_err(|e| fail(Some(index), e.to_string()))?;
        minted.push(refno);
        created.push((index, refno));
    }

    let mut added = Vec::new();
    let mut rules_set = Vec::new();
    for fill in &stage.fills {
        match fill {
            Fill::AddMember {
                index,
                gpset,
                target,
                at,
            } => {
                let gpset = container(*gpset, &minted).map_err(|e| fail(Some(*index), e))?;
                let target_ref = to_refno(*target);
                let gprfty = implied_tube_noun(&mut tx, db_file, stage.dbnum, *target, target_ref);
                let member = tx
                    .insert_gpset_member_with_gprfty(gpset, target_ref, position(*at), gprfty)
                    .map_err(|e| fail(Some(*index), e.to_string()))?;
                added.push((*index, member));
            }
            Fill::SetRules {
                index,
                gpset,
                scosel,
            } => {
                let gpset = container(*gpset, &minted).map_err(|e| fail(Some(*index), e))?;
                tx.set_gpset_rules(gpset, scosel)
                    .map_err(|e| fail(Some(*index), e.to_string()))?;
                rules_set.push((*index, gpset));
            }
        }
    }

    let commit = tx
        .commit_reporting(request)
        .map_err(|e| fail(None, format!("commit: {e}")))?;
    let written = |refno: RefNo| {
        let refno = commit
            .reminted
            .iter()
            .find(|(given, _)| *given == refno)
            .map_or(refno, |&(_, written)| written);
        ref_u64(refno)
    };
    let created = created
        .into_iter()
        .map(|(index, refno)| Created {
            index,
            refno: written(refno),
        })
        .collect();
    let added = added
        .into_iter()
        .map(|(index, member)| Added {
            index,
            item: written(member.item()),
            inserted: matches!(member, GpsetMember::Inserted(_)),
        })
        .collect();
    let rules_set = rules_set
        .into_iter()
        .map(|(index, gpset)| RulesSet {
            index,
            gpset: written(gpset),
        })
        .collect();
    Ok((created, added, rules_set))
}

/// `Created(k)` 是本库第 k 个已建容器。`plan_stages` 只产出指向前面的槽；手拼的 Stage 指错了
fn container(slot: Slot, minted: &[RefNo]) -> Result<RefNo, String> {
    match slot {
        Slot::Existing(refno) => Ok(to_refno(refno)),
        Slot::Created(k) => minted
            .get(k)
            .copied()
            .ok_or_else(|| format!("{slot:?} names no container created earlier in this stage")),
    }
}

fn position(at: MemberPosition) -> e3d_write::MemberPosition {
    match at {
        MemberPosition::Last => e3d_write::MemberPosition::Last,
        MemberPosition::First => e3d_write::MemberPosition::First,
        MemberPosition::After(anchor) => e3d_write::MemberPosition::After(to_refno(anchor)),
        MemberPosition::Before(anchor) => e3d_write::MemberPosition::Before(to_refno(anchor)),
    }
}

fn ref_u64(refno: RefNo) -> RefU64 { RefU64::from_two_nums(refno.word0, refno.word1) }

#[cfg(test)]
mod tests {
    use e3d_io::ReadOnlyEngine;
    use e3d_io::engine::ScanTier;
    use e3d_io::record::element::ParsedElement;
    use e3d_io::record::explicit::ExplicitValue;
    use e3d_io::write::group::attrs;

    use super::*;
    use crate::data_interface::group_write::{ContainerRef, GroupWriteOp, SkipReason, plan_stages};
    use aios_e3d_record::refno_route::refno_dbnum_of;

    fn template_dir() -> PathBuf { e3d_io::bundled_schema_root().join("e3d31").join("binaries") }

    #[test]
    fn skipped_entries_of_failed_or_unreached_stages_are_not_reported() {
        let ops = [
            GroupWriteOp::AddMember {
                gpset: ContainerRef::Existing(RefU64::from_two_nums(2, 11)),
                target: RefU64::from_two_nums(1, 3),
                at: MemberPosition::Last,
            },
            GroupWriteOp::AddMember {
                gpset: ContainerRef::Existing(RefU64::from_two_nums(3, 11)),
                target: RefU64::from_two_nums(1, 4),
                at: MemberPosition::Last,
            },
        ];
        let stages = plan_stages(&ops).expect("plan");
        let skipped = [
            Skipped { index: 0, reason: SkipReason::AlreadyMember, },
            Skipped { index: 1, reason: SkipReason::AlreadyMember, },
        ];
        let report = execute(&template_dir(), |_| None, &stages, &skipped).expect("execute");
        assert!(report.committed.is_empty());
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].stage_dbnum, 2);
        assert!(report.skipped.is_empty(), "未提交 stage 的 skipped 不应出现在部分失败报告里：{:?}", report.skipped);
        assert_eq!(stage_skipped(&stages[0], &skipped), vec![skipped[0]]);
        assert_eq!(stage_skipped(&stages[1], &skipped), vec![skipped[1]]);
    }
}
