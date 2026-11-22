//! Point room queries over the current projection, without stored room edges.
use super::direct_tree::DirectTreeService;
use crate::fast_model::{
    e3d_model_service::{ModelFileTarget, ModelTarget, model_file_identity_digest},
    model_memory_store::{ModelMemoryStore, ProjectionScope, packed_refno},
    room_model::MemoryRoomCalculator,
    room_resident,
};
use aios_core::RefnoEnum;
use anyhow::{Context, ensure};
use e3d_io::refno::RefNo;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

#[derive(Debug)]
pub(crate) struct RoomNotReady(pub &'static str);
impl std::fmt::Display for RoomNotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for RoomNotReady {}

fn require_stable(model: bool, source: bool, rooms: bool) -> anyhow::Result<()> {
    ensure!(
        model && source && rooms,
        RoomNotReady("room inputs changed; retry")
    );
    Ok(())
}

/// 点查等空间串行锁的上限。到点答 [`RoomNotReady`]：`/element/rooms` 答成「还没算完」、界面给重试，
/// `e3d.room.lookup` 答 `UPDATING`。要远小于客户端的等待（plant-ui 这一问 15 秒），否则长作业持锁时
/// 界面只会停在「查询中」、最后变成「查询失败」。
const LOOKUP_SERIAL_WAIT: Duration = Duration::from_secs(3);

/// 回执里设计项 / 目录项的会话怎么对文件最新会话（ADR-089 D1 / D5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionRule {
    /// 回执会话 ≤ 文件最新即可：「落后」不是「过期」，中间的窗口有没有碰到这根由库级承诺回答
    /// （`model_coverage::root_credential_covers`，ADR-079 D6：水位盖到 T 就是「T 以前被碰到的根都重算过了」，
    /// 回执还在 S 的根正是没被碰到的那些）。调用方已经按那一半判过才该用它。
    NotBehind,
    /// 回执会话必须等于文件最新：没有库级承诺可听（读穿 / 只写内存形态下水位行不在或没盖到）时的退路，
    /// 即 2026-10-24 之前的判法。
    Exact,
}

/// 目标里的一项对此刻的文件（纯判据，[`target_current`] 逐项调）：身份摘要相同（冻结锚，
/// `frozen_source::model_file_identity`，ADR-089 D2），且记了会话的项按 [`SessionRule`] 对文件最新会话：
/// `NotBehind` 只拦「超前」（文件被回拨，ADR-054 实施约束 4 口径），`Exact` 连「落后」一起拦。
/// 会话位 0 的项（字典库，[`ModelFileTarget::session_tracked`]）只比身份——拿 0 去对文件最新会话永远
/// 不等，7bde2aeea 之后 `/model/ensure` 就是被这一刀判成每根每次都过期、生成完再判一次照样过期、抛 409 的。
///
/// 2026-10-24 之前这里对设计项也要等值，而窗口规划器的 `advance` 根什么都不做、回执留在 S（ADR-079 D3）：
/// 任何窗口落地后每个未触根都被判过期、按需显示整根重算；E3D 每次登录给 DESI 写一个只有 DBMDAT 的会话，
/// 让这件事天天发生（GitHub #65，夹具 8023 `db-20261024-211524-000008` 700→701 `advance=953`）。
fn target_file_current(
    file: &ModelFileTarget,
    latest_sesno: u32,
    identity_now: &str,
    rule: SessionRule,
) -> bool {
    let session_ok = !file.session_tracked()
        || match rule {
            SessionRule::NotBehind => file.session <= latest_sesno,
            SessionRule::Exact => file.session == latest_sesno,
        };
    session_ok && identity_now == file.digest
}

/// 没有生成根的元素的答复：字段与算得出的那一份同形，只是全部为空 / 未计算——前端按
/// `calculation_status` 分型，不必再多认一种形状。
fn no_generation_root_reply(member: RefnoEnum) -> Value {
    json!({"refno": member.to_string(), "memberships": [],
        "room_membership": true, "calculation_status": "not_computed", "source": "memory",
        "model_epoch": Value::Null, "source_sesno": Value::Null,
        "room_definition_version": Value::Null, "published_version": Value::Null,
        "stale": Value::Null, "publication_status": "unsupported"})
}

// Reuse the generator's identity recipe; inspect only its recorded dependencies.
pub(crate) fn target_current(target: &ModelTarget) -> anyhow::Result<bool> {
    target_current_under(target, SessionRule::NotBehind)
}

/// [`target_current`] 的带规则版：读穿 / 只写内存形态没有库级承诺可听时传 [`SessionRule::Exact`]（ADR-089 D5）。
pub(crate) fn target_current_under(
    target: &ModelTarget,
    rule: SessionRule,
) -> anyhow::Result<bool> {
    for file in std::iter::once(&target.design).chain(target.catalogue.iter()) {
        let path = Path::new(&file.file);
        let latest =
            super::model_source::latest_source_version_of_file(file.dbnum, &file.db_type, path)?;
        // 说清是哪一项、差在会话还是身份：此前这一句被 `unwrap_or(false)` 与「正在后台生成」
        // 盖住，日志里没有一行说得出这根的模型为什么不算新。
        let stale = |reason: String| {
            println!(
                "[模型目标核对] {} {} 已过期：{reason}（{}）",
                file.db_type, file.dbnum, file.file
            );
            Ok(false)
        };
        if file.session_tracked() && file.session > latest.sesno {
            // 回拨：文件被换回更早的世代。锚在这个会话上算不出来，先说清再返回。
            return stale(format!(
                "回执会话 {} 超前于文件最新 {}（文件被回拨）",
                file.session, latest.sesno
            ));
        }
        let identity = crate::data_interface::frozen_source::model_file_identity(
            path,
            file.session_tracked().then_some(file.session),
        )?;
        if !target_file_current(file, latest.sesno, &identity, rule) {
            return stale(if file.session_tracked() && file.session != latest.sesno {
                format!(
                    "会话 {} → 文件最新 {}（没有库级承诺可听，按等值判）",
                    file.session, latest.sesno
                )
            } else {
                format!(
                    "身份 {} → 现算 {identity}（换了文件或同号会话内容不同）",
                    file.digest
                )
            });
        }
    }
    let attlib = super::direct_store::DirectSchema::template_dir_from_env()?.join("attlib.dat");
    let attlib_current = model_file_identity_digest(&attlib, 0)? == target.template_attlib_digest;
    if !attlib_current {
        println!(
            "[模型目标核对] 模板 attlib.dat 已换版：记摘要 {}（{}）",
            target.template_attlib_digest,
            attlib.display()
        );
    }
    Ok(attlib_current)
}

pub(crate) async fn lookup(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
) -> anyhow::Result<Value> {
    lookup_scoped(member, tree, false).await
}

/// 同 [`lookup`]，但口径是构件自身 ∪ 全部后代，每条归属带 `holder`（边挂在谁身上）。后代分属几个
/// 生成根时（PIPE 下的几条 BRAN）逐根算、合在一起。
///
/// `GET /api/v1/element/rooms` 用它，与落盘形态的边查询（`inst_relate.anc CONTAINS`）同一口径。只问自身时
/// BRAN 只剩自己的直段：只挂一个阀门、一个管帽的短支管一间房也答不出来，而它的阀门明明在房间里；
/// 只算直接子层时 PIPE 一件都拿不到（管件是 PIPE 的孙层）。
pub(crate) async fn lookup_with_members(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
) -> anyhow::Result<Value> {
    lookup_scoped(member, tree, true).await
}

/// 一条投影记录算不算这个构件的：自身的记录算；`with_descendants` 时祖先链（「自身 → 顶层」）
/// 里有它的也算。
fn record_in_scope(
    source: RefNo,
    ancestors: &[i64],
    member: RefNo,
    with_descendants: bool,
) -> bool {
    source == member || (with_descendants && ancestors.contains(&packed_refno(member)))
}

async fn lookup_scoped(
    member: RefnoEnum,
    tree: Arc<DirectTreeService>,
    with_descendants: bool,
) -> anyhow::Result<Value> {
    ensure!(
        crate::options::room_membership(),
        RoomNotReady("room calculation is disabled")
    );
    let resolve_tree = tree.clone();
    let roots = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<RefnoEnum>> {
        let unit_types = super::generation_root::configured_delivery_unit_types();
        let roots = if with_descendants {
            resolve_tree.generation_roots_in_subtree(member.refno(), &unit_types)?
        } else {
            resolve_tree
                .generation_root_of(member.refno(), &unit_types)?
                .into_iter()
                .collect()
        };
        Ok(roots.into_iter().map(|found| found.root).collect())
    })
    .await
    .context("room root task failed")??;
    if roots.is_empty() {
        // 容器（WORL / SITE / ZONE …）与不在任何交付单元之下的元素没有生成根，也就没有房间归属可算：
        // 与摄入形态（`query_service::room` 对 `generation_root = None`）同一口径回 `not_computed`。
        // 不抛 `RoomNotReady`：`/element/rooms` 把它答成「还没算完」（`settled = false`），
        // 前端会把一个永远不会变的容器当成「房间归属更新中」。
        return Ok(no_generation_root_reply(member));
    }
    let native_member = super::generation_root::refno_to_e3d(member);
    let store = ModelMemoryStore::global();
    let scope = ProjectionScope::Current;
    let mut pinned = Vec::with_capacity(roots.len());
    for root in roots {
        let root = super::generation_root::refno_to_e3d(root);
        let epoch = store.commit_epoch(root.dbno());
        let receipt = store
            .receipt(scope, root)
            .ok_or(RoomNotReady("model is not ready"))?;
        let target = receipt
            .model_target
            .clone()
            .ok_or(RoomNotReady("model has no source identity"))?;
        ensure!(
            target.design.dbnum == root.dbno() && target.design.session == receipt.source_sesno,
            RoomNotReady("model source identity is inconsistent")
        );
        let before = target.clone();
        let source_tree = tree.clone();
        ensure!(
            tokio::task::spawn_blocking(move || {
                let selected = source_tree.source_metadata(root.dbno())?;
                // 来源会话按「没落后」判（ADR-089 D6）：E3D 每次登录都给 DESI 前移一个只有 DBMDAT 的会话，按等值判
                // 登录之后每个根的房间点查都是「model source has changed」；身份变了 / 回拨由 `target_current` 拦。
                Ok::<_, anyhow::Error>(
                    selected.source.sesno >= before.design.session
                        && selected.source.file.canonicalize()?
                            == Path::new(&before.design.file).canonicalize()?
                        && target_current(&before)?,
                )
            })
            .await??,
            RoomNotReady("model source has changed; regenerate model")
        );
        pinned.push((root, epoch, receipt, target));
    }
    let serial = crate::fast_model::spatial_state::lock_spatial_serial_within(LOOKUP_SERIAL_WAIT)
        .await
        .ok_or(RoomNotReady("room jobs hold the spatial lock; retry"))?;
    let rooms = room_resident::current_for_calculation()
        .map_err(|_| RoomNotReady("room definitions are not ready"))?;
    let definition = rooms.input_version();
    let mut batches = Vec::with_capacity(pinned.len());
    for (root, _, receipt, _) in &pinned {
        let records = store
            .records_of_root(scope, *root)
            .into_iter()
            .filter(|record| {
                record_in_scope(
                    record.source_refno,
                    &record.ancestors,
                    native_member,
                    with_descendants,
                )
            })
            .collect::<Vec<_>>();
        let session = i32::try_from(receipt.source_sesno).context("room session overflow")?;
        batches.push((root.dbno(), session, records));
    }
    let model = rooms.clone();
    let mesh_dir = crate::options::meshes_dir();
    let version = definition.clone();
    // 一次点查只建一台计算器：建它要按常驻模型填整套面板索引，按根各建一台，持锁时间就随分支数涨。
    let mut edges = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<_>> {
        let calculator = MemoryRoomCalculator::new(model, mesh_dir)?;
        let mut edges = Vec::new();
        for (dbno, session, records) in &batches {
            edges.extend(calculator.calculate(*dbno, *session, &version, records)?);
        }
        Ok(edges)
    })
    .await
    .context("room calculation task failed")??;
    // 下面的核对不必持锁：算的过程中输入变了就判重试；放锁之后才落下的改动，答的仍是改动前
    // 那一版自洽的结果。
    drop(serial);
    let after = room_resident::current_for_calculation()
        .map_err(|_| RoomNotReady("room definitions became unavailable"))?;
    let rooms_stable = after.input_version() == definition;
    for (root, epoch, receipt, target) in &pinned {
        let source_tree = tree.clone();
        let target = target.clone();
        let source_current = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>(source_tree.is_current() && target_current(&target)?)
        })
        .await??;
        require_stable(
            store.commit_epoch(root.dbno()) == *epoch
                && store.receipt(scope, *root).as_ref() == Some(receipt),
            source_current,
            rooms_stable,
        )?;
    }
    edges.sort_by(|a, b| {
        b.member
            .inside_count
            .cmp(&a.member.inside_count)
            .then_with(|| a.member.center_dist.total_cmp(&b.member.center_dist))
            .then_with(|| a.room_num.cmp(&b.room_num))
    });
    let memberships = edges.iter().map(|edge| json!({
        "room_refno": rooms.map.rooms.iter().find(|room| room.panels.contains(&edge.panel)).map(|room| room.room.to_string()),
        "panel_refno": edge.panel.to_string(), "room_num": edge.room_num,
        "inside_count": edge.member.inside_count, "center_dist": edge.member.center_dist,
        "holder": edge.member.refno.to_string(),
    })).collect::<Vec<_>>();
    // 世代与会话是一个生成根的回执值；几根合算时没有单一的值，给 null。
    let (model_epoch, source_sesno) = match pinned.as_slice() {
        [(_, epoch, receipt, _)] => (json!(epoch), json!(receipt.source_sesno)),
        _ => (Value::Null, Value::Null),
    };
    Ok(
        json!({"refno": member.to_string(), "memberships": memberships,
        "room_membership": true, "calculation_status": "computed", "source": "memory",
        "model_epoch": model_epoch, "source_sesno": source_sesno,
        "room_definition_version": definition, "published_version": null,
        "stale": null, "publication_status": "unsupported"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    /// `target_current` 逐根跑（`on_demand_model::memory_root_current`），只为取一个
    /// 模板目录就重载整套 schema 会把按需生成拖垮——`DbOption` 与 schema root 在一个
    /// 进程里不变，取缓存那一份。
    #[test]
    fn identity_checks_do_not_reload_the_schema_for_a_template_path() {
        let body = include_str!("room_read_through.rs")
            .split_once("pub(crate) fn target_current(")
            .expect("target_current exists")
            .1
            .split_once("pub(crate) async fn lookup(")
            .expect("target_current end")
            .0;
        assert!(body.contains("template_dir_from_env()"), "{body}");
        assert!(!body.contains("open_from_env()"), "{body}");
    }

    /// `lookup_with_members` 的取件口径：问 BRAN 时它自己的直段（来源就是它）、阀门（子层）与阀门下的
    /// 零件（孙层）都算，别的分支不算；问 PIPE 时两条分支都算——只看直接子层时 PIPE 一件都拿不到；
    /// 只问自身时还是只有直段。
    #[test]
    fn descendants_join_only_when_asked() {
        let pipe = RefNo::new(24383, 69999);
        let bran = RefNo::new(24383, 70000);
        let valve = RefNo::new(24383, 70001);
        let valve_part = RefNo::new(24383, 70003);
        let other_bran = RefNo::new(24383, 70010);
        let other = RefNo::new(24383, 70011);
        let chain = |refnos: &[RefNo]| -> Vec<i64> {
            refnos.iter().map(|refno| packed_refno(*refno)).collect()
        };
        let records: [(RefNo, Vec<i64>); 4] = [
            (bran, chain(&[bran, pipe])),
            (valve, chain(&[valve, bran, pipe])),
            (valve_part, chain(&[valve_part, valve, bran, pipe])),
            (other, chain(&[other, other_bran, pipe])),
        ];
        let picked = |member: RefNo, with_descendants: bool| -> Vec<RefNo> {
            records
                .iter()
                .filter(|(source, ancestors)| {
                    record_in_scope(*source, ancestors, member, with_descendants)
                })
                .map(|(source, _)| *source)
                .collect()
        };
        assert_eq!(picked(bran, true), vec![bran, valve, valve_part]);
        assert_eq!(picked(pipe, true), vec![bran, valve, valve_part, other]);
        assert_eq!(picked(bran, false), vec![bran]);
        assert_eq!(picked(pipe, false), Vec::<RefNo>::new());
    }

    /// 会话位 0 的项（字典库）只比身份；记了会话的项身份要对上、会话按规则对。AMS 的六本字典库文件最新
    /// 会话 27/7/18/17/13/277，记的是 0——此前第一项就判假，没有一根能算 current。
    #[test]
    fn dictionary_targets_are_judged_by_identity_alone() {
        let file = |db_type: &str, session: u32, digest: &str| ModelFileTarget {
            dbnum: 5100,
            db_type: db_type.into(),
            file: "acp5100".into(),
            session,
            digest: digest.into(),
        };
        let dict = file("DICT", 0, "d@0");
        for rule in [SessionRule::NotBehind, SessionRule::Exact] {
            assert!(
                target_file_current(&dict, 27, "d@0", rule),
                "字典库文件最新会话 27 ≠ 记的 0 不算过期"
            );
            assert!(
                !target_file_current(&dict, 27, "d@1", rule),
                "字典库换了文件 / 走了新会话才算过期"
            );
        }
    }

    /// ADR-089 D1 / D5 的真值表：同锚、落后（回执 11 < 文件 12）在 `NotBehind` 下不是过期——中间的窗口有没有碰到
    /// 这根由库级承诺回答；`Exact`（没有库级承诺可听）仍按 2026-10-24 之前的等值判。超前（回拨）、锚不同
    /// 在两条规则下都是过期。E3D 登录写的 DBMDAT 会话就是「同锚、落后」这一格（GitHub #65）。
    #[test]
    fn a_receipt_behind_the_file_is_stale_only_without_a_library_promise() {
        let design = ModelFileTarget {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: "ams8000_0001".into(),
            session: 11,
            digest: "anchor@11".into(),
        };
        assert!(target_file_current(
            &design,
            11,
            "anchor@11",
            SessionRule::NotBehind
        ));
        assert!(target_file_current(
            &design,
            11,
            "anchor@11",
            SessionRule::Exact
        ));
        assert!(
            target_file_current(&design, 12, "anchor@11", SessionRule::NotBehind),
            "落后不是过期（登录写的会话）"
        );
        assert!(
            !target_file_current(&design, 12, "anchor@11", SessionRule::Exact),
            "没有库级承诺时落后就是过期"
        );
        for rule in [SessionRule::NotBehind, SessionRule::Exact] {
            assert!(
                !target_file_current(&design, 10, "anchor@11", rule),
                "回执超前于文件（回拨）是过期"
            );
            assert!(
                !target_file_current(&design, 11, "anchor@11-replaced", rule),
                "同号会话换了文件是过期"
            );
            assert!(
                !target_file_current(&design, 12, "anchor@11-replaced", rule),
                "落后且换了文件是过期"
            );
        }
    }

    /// 源码钉（ADR-089 实施约束 4）：库文件的身份不再按 mtime 算——`target_current` 里只有模板项还调
    /// `model_file_identity_digest`；判据里没有「== latest」的绝对写法，等值只在 `SessionRule::Exact` 那一臂。
    #[test]
    fn library_file_identity_is_the_frozen_anchor_not_mtime() {
        let source = include_str!("room_read_through.rs");
        let current = source
            .split_once("pub(crate) fn target_current_under(")
            .expect("target_current_under exists")
            .1
            .split_once("pub(crate) async fn lookup(")
            .expect("target_current_under end")
            .0;
        assert_eq!(
            current.matches("model_file_identity_digest(").count(),
            1,
            "只有 attlib 那一处: {current}"
        );
        assert!(
            current.contains("model_file_identity_digest(&attlib, 0)"),
            "{current}"
        );
        assert!(
            current.contains("frozen_source::model_file_identity("),
            "{current}"
        );
        let predicate = source
            .split_once("fn target_file_current(")
            .expect("target_file_current exists")
            .1
            .split_once("pub(crate) fn target_current(")
            .expect("target_file_current end")
            .0;
        assert!(
            !predicate.contains("latest_sesno == file.session"),
            "{predicate}"
        );
        assert!(
            predicate.contains("SessionRule::NotBehind => file.session <= latest_sesno"),
            "{predicate}"
        );
    }

    /// 容器 / 无生成根的元素回 `not_computed`（与摄入形态同口径），不是 `RoomNotReady`（那会被答成还没算完）。
    #[test]
    fn an_element_without_a_generation_root_is_not_computed_rather_than_updating() {
        let reply = no_generation_root_reply(RefnoEnum::from("24381/147826"));
        assert_eq!(reply["refno"], "24381_147826");
        assert_eq!(reply["calculation_status"], "not_computed");
        assert_eq!(reply["memberships"], serde_json::json!([]));
        assert_eq!(reply["room_membership"], true);
        assert!(reply["model_epoch"].is_null() && reply["source_sesno"].is_null());
        let body = include_str!("room_read_through.rs")
            .split_once("pub(crate) async fn lookup(")
            .expect("lookup exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("lookup end")
            .0;
        assert!(
            !body.contains("element has no owning generation root"),
            "{body}"
        );
        assert!(body.contains("no_generation_root_reply(member)"), "{body}");
    }

    /// 点查不无限期排空间串行锁，也不按生成根各建一台计算器：锁只等 [`LOOKUP_SERIAL_WAIT`]，等不到答
    /// `RoomNotReady`；面板索引一次点查只建一次。
    #[test]
    fn a_point_lookup_bounds_its_lock_wait_and_builds_one_calculator() {
        let body = include_str!("room_read_through.rs")
            .split_once("async fn lookup_scoped(")
            .expect("lookup_scoped exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("lookup_scoped end")
            .0;
        assert!(
            body.contains("lock_spatial_serial_within(LOOKUP_SERIAL_WAIT)"),
            "{body}"
        );
        assert!(!body.contains("lock_spatial_serial()"), "{body}");
        assert_eq!(
            body.matches("MemoryRoomCalculator::new(").count(),
            1,
            "{body}"
        );
    }

    #[test]
    fn changes_to_any_room_input_reject_the_result() {
        for model in [false, true] {
            for source in [false, true] {
                for rooms in [false, true] {
                    assert_eq!(
                        require_stable(model, source, rooms).is_ok(),
                        model && source && rooms
                    );
                }
            }
        }
    }
}
