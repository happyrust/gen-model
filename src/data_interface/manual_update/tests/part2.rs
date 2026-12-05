use super::*;
use super::super::*;


#[test]
fn cross_unit_move_regenerates_both_units() {
    // GASK 6 moves from BRAN 5 to BRAN 50 (different delivery-unit roots).
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
        (50, Some(30), "BRAN"),
        (6, Some(5), "GASK"),
    ]);
    snap.overlay.insert(r(6), owner_node(Some(r(50)), "GASK"));

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(6, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);

    // Old side: the original BRAN regenerates (element left it).
    let old_unit = unit_of(&units, 5);
    assert_eq!(old_unit.moved_out, 1);
    assert!(old_unit.will_generate);

    // New side: the receiving BRAN regenerates too.
    let new_unit = unit_of(&units, 50);
    assert_eq!(new_unit.modified, 1);
    assert_eq!(new_unit.moved_in, 1);
    assert!(new_unit.will_generate);
}


#[test]
fn unit_resolves_even_when_owner_chain_breaks_above_it() {
    // Owner 99 is missing from the graph, but the nearest BRAN ancestor
    // still resolves, so the unit generates.
    let snap = base_snap(&[(5, Some(99), "BRAN"), (6, Some(5), "GASK")]);

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(6, NetOp::Modified, true)],
        &default_unit_types(),
    );

    assert!(
        warnings.is_empty(),
        "unit resolved → no warning: {warnings:?}"
    );
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);
    assert!(unit_of(&units, 5).will_generate);
}


#[test]
fn missing_owner_uses_the_changed_element_as_normal_root() {
    // GASK under a missing owner: no BRAN/EQUI/… ancestor at all.
    let snap = base_snap(&[(6, Some(99), "GASK")]);

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(6, NetOp::Modified, true)],
        &default_unit_types(),
    );

    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_refno, r(6).to_pdms_str());
    assert_eq!(no_gen, 0);
    assert!(warnings.is_empty(), "{warnings:?}");
}


#[test]
fn above_delivery_unit_change_is_skipped() {
    // A change on SITE itself has no delivery-unit ancestor → skip + warn.
    let snap = base_snap(&[(1, None, "WORL"), (2, Some(1), "SITE")]);

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(2, NetOp::Modified, true)],
        &default_unit_types(),
    );

    assert!(units.is_empty());
    assert_eq!(no_gen, 1);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("跳过模型生成"), "{warnings:?}");
}


#[test]
fn delete_resolves_against_pre_update_snapshot() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
        (6, Some(5), "GASK"),
    ]);
    snap.deleted_post.insert(r(6));

    // Post state no longer sees the element; pre state does.
    assert!(snap.node(r(6), true).is_none());
    assert!(snap.node(r(6), false).is_some());

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(6, NetOp::Deleted, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);

    let unit = unit_of(&units, 5);
    assert_eq!(unit.deleted, 1);
    assert!(unit.will_generate, "unit must regenerate to drop geometry");
}


#[test]
fn added_element_resolves_through_the_overlay() {
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
    ]);
    snap.overlay.insert(r(20), owner_node(Some(r(5)), "GASK"));

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(20, NetOp::Added, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);

    let unit = unit_of(&units, 5);
    assert_eq!(unit.added, 1);
    assert!(unit.will_generate);
}


#[test]
fn ancestor_moving_in_the_same_window_keeps_the_same_unit() {
    // PIPE 4 moves ZONE 3 → ZONE 30 inside the window; leaf 6 keeps its
    // owner and its delivery unit (BRAN 5) is unchanged, so it is a plain
    // modify — the removed ZONE tracking no longer records a move.
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (4, Some(3), "PIPE"),
        (5, Some(4), "BRAN"),
        (6, Some(5), "GASK"),
    ]);
    snap.overlay.insert(r(4), owner_node(Some(r(30)), "PIPE"));

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(6, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);

    let unit = unit_of(&units, 5);
    assert_eq!(unit.modified, 1);
    assert_eq!(unit.moved_in, 0);
    assert_eq!(unit.moved_out, 0);
    assert!(unit.will_generate);
}


#[test]
fn delivery_unit_resolution_handles_self_missing_and_cycles() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
        (40, Some(41), "GASK"),
        (41, Some(40), "GASK"),
    ]);

    // A delivery-unit element resolves to itself.
    assert_eq!(
        resolve_change_unit(&snap, r(5), &default_unit_types(), false)
            .expect("unit")
            .root,
        r(5)
    );
    // Above every delivery unit (ZONE) → None.
    assert!(resolve_change_unit(&snap, r(3), &default_unit_types(), false).is_none());
    // Missing element → None.
    assert!(resolve_change_unit(&snap, r(99), &default_unit_types(), false).is_none());
    // Ownership cycles terminate as None instead of looping.
    assert!(resolve_change_unit(&snap, r(40), &default_unit_types(), false).is_none());
}


#[test]
fn cancelled_changes_never_reach_the_rollup() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
    ]);
    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(5, NetOp::Cancelled, false)],
        &default_unit_types(),
    );
    assert!(units.is_empty());
    assert_eq!(no_gen, 0);
    assert!(warnings.is_empty());
}


#[test]
fn overlay_wins_over_base_and_deletion_hides_post_state() {
    let mut snap = base_snap(&[(6, Some(5), "GASK")]);
    snap.overlay.insert(r(6), owner_node(Some(r(50)), "GASK"));

    assert_eq!(
        snap.node(r(6), true).and_then(|n| n.owner),
        Some(r(50)),
        "post state must read the overlay"
    );
    assert_eq!(
        snap.node(r(6), false).and_then(|n| n.owner),
        Some(r(5)),
        "pre state must ignore the overlay"
    );

    snap.deleted_post.insert(r(6));
    assert!(snap.node(r(6), true).is_none());
    assert!(snap.node(r(6), false).is_some());
}


// -----------------------------------------------------------------------
// TUBI 行为对齐语料 (plan §5：设计变更 → 期望重生成根集合)
//
// TUBI（隐式管段）无独立持久几何，是在整条 BRAN 生成时由 `cata_model::gen_cata_geos`
// 遍历分支成员表「现场推导」出来的：相邻元件的 arrive/leave 点 + 分支自身
// HPOS/TPOS/HDIR/TDIR + HSTU/LSTU 管件规格（见 cata_model.rs:822-839、insert_tubi）。
// 因此 TUBI 从不作为独立交付单元、也从不单独重生成——它的更新完全依赖「其所属 BRAN
// 被选为重生成根」。BRAN 是内置 MDU，所以分支内任何变更都会归一到 BRAN → 整条分支
// （含所有管段）一起重算。选「分支」而非「叶子元件」当交付单元，正是为了把管段的
// 跨元件依赖关进分支内部。
//
// 下列语料把三类场景 + 两个已知缺口钉死（断言的是「重生成根集合」，即 plan §5 口径）：
//   S1  分支内变更（元件移动/增删、管段自身、分支头尾属性）→ ✅ 覆盖（TUBI 随 BRAN 重算）
//   缺口 A  只动相连的 NOZZ/EQUI/相邻分支、不动本分支 → ❌ 无 HREF/TREF 反向连接级联
//   缺口 B  改被共享的目录/管件规格本身            → ❌ 无 CATA 反向级联（本期规格明确不做）
// 缺口用例断言的是「当前行为」；一旦补齐对应级联，用例须同步更新为期望行为（含被连接分支）。
// -----------------------------------------------------------------------

/// S1: 一条 TUBI 元素自身变更 → 归一到其所属 BRAN（TUBI 本身永远不是交付单元）。
#[test]
fn tubi_change_regenerates_its_owning_branch() {
    // TUBI 从不在默认 MDU 集合里：它只能靠上溯到 BRAN 才会被重生成。
    assert!(
        !DEFAULT_DELIVERY_UNIT_TYPES.contains(&"TUBI"),
        "TUBI must never be a delivery unit on its own"
    );

    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (4, Some(3), "PIPE"),
        (5, Some(4), "BRAN"),
        (60, Some(5), "TUBI"),
    ]);

    let unit = resolve_change_unit(&snap, r(60), &default_unit_types(), false)
        .expect("TUBI must resolve up to its owning BRAN");
    assert_eq!(unit.root, r(5));
    assert_eq!(unit.noun, "BRAN");

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(60, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1, "the only regen root is the owning BRAN");
    assert!(unit_of(&units, 5).will_generate);
}


/// S1: 分支内元件移动与其相邻 TUBI 变更共用同一个 BRAN 重生成根（去重为一次生成）。
#[test]
fn component_and_tubi_share_one_branch_regen_root() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
        (60, Some(5), "TUBI"),
        (61, Some(5), "ELBO"),
    ]);

    let (units, no_gen, _) = build_unit_rollup(
        &snap,
        &[
            change(61, NetOp::Modified, true), // 弯头移动
            change(60, NetOp::Modified, true), // 相邻管段
        ],
        &default_unit_types(),
    );
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1, "elbow + tube collapse to one BRAN root");
    let unit = unit_of(&units, 5);
    assert_eq!(unit.modified, 2);
    assert!(unit.will_generate);

    // 一次分支重生成即可同时重算弯头与相邻管段——生成任务只有一个。
    let tasks = collect_unit_tasks(&units, &[], 1, 42, None, &[], &[]);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].root_refno, r(5).to_pdms_str());
}


/// S1b: 分支自身头/尾属性（HPOS/TPOS/HDIR/HSTU…）变更 → self-match 到该 BRAN，
/// 头/尾管段随分支重生成而重算。
#[test]
fn branch_head_tail_attr_change_regenerates_its_tubi() {
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (4, Some(3), "PIPE"),
        (5, Some(4), "BRAN"),
        (60, Some(5), "TUBI"),
    ]);

    // 改动落在 BRAN 自身（如 HPOS/TPOS/HDIR/HSTU）→ 自匹配到 BRAN(5)。
    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(5, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);
    let unit = unit_of(&units, 5);
    assert_eq!(unit.noun, "BRAN");
    assert_eq!(unit.modified, 1);
    assert!(unit.will_generate);
}


/// 缺口 A（反向索引「未落地 B1」时的行为）：只移动分支相连的 NOZZ/EQUI、不动分支
/// 自身，且 `ref_reversal` 为空（base_snap 不带反向索引）→ 仅 EQUI 重生成；被连接
/// 分支（及其头/尾 TUBI）不被级联，管段会陈旧。级联「消费」逻辑已就位（见
/// `reverse_cascade_nozzle_move_regenerates_connected_branch`），只待 B1 落库把
/// 反向索引填上，此缺口即在生产闭合。
#[test]
fn gap_a_neighbor_nozzle_move_without_reverse_index_leaves_branch_tubi_stale() {
    // 现实场景：BRAN(5) 的 HREF 指向 EQUI(7) 上的 NOZZ(70)（跨表引用，不是 owner 边，
    // 故不在 owner 图里）。这次只移动了 NOZZ(70)，分支自身属性没有任何变化。
    let snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (7, Some(3), "EQUI"),
        (70, Some(7), "NOZZ"),
        (4, Some(3), "PIPE"),
        (5, Some(4), "BRAN"),
        (60, Some(5), "TUBI"), // 头段几何本应随 NOZZ 位置变，本用例证明它不会被重算
    ]);

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(70, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(no_gen, 0);
    // 当前行为：只有 NOZZ 所属的 EQUI 被重生成。
    assert_eq!(units.len(), 1);
    assert_eq!(unit_of(&units, 7).noun, "EQUI");
    // 反向索引为空 → 被连接分支（及其 TUBI）不进入重生成集 —— 缺口 A 未闭合。
    assert!(
        units.iter().all(|u| u.root_refno != r(5).to_pdms_str()),
        "GAP A: with an empty reverse index the connected BRAN head TUBI is NOT cascaded"
    );
}


/// 缺口 B（反向索引「未落地 B1」时的行为）：改动被多分支共享的目录/管件规格元件
/// 本身（HSTU/LSTU→CATR 指向的 SPCO），其 owner 链在目录树里、无任何 MDU 祖先，且
/// `ref_reversal` 为空 → 计入 no_generation + 告警；引用它的分支（及其 TUBI 口径）
/// 不被级联。级联「消费」逻辑已就位（见
/// `reverse_cascade_shared_spec_regenerates_referring_branches`），只待 B1 落库
/// 把反向索引填上（本期规格 docs/specs/manual-model-update.md:40 暂列不做）。
#[test]
fn shared_tube_spec_without_reverse_index_uses_normal_root() {
    let snap = base_snap(&[
        // 目录/规格树：无 BRAN/EQUI/… 祖先。
        (80, None, "SPWL"),
        (81, Some(80), "CATA"),
        (82, Some(81), "SPCO"), // 被分支 HSTU/LSTU→CATR 引用的共享管件规格
        // 引用它的设计分支（跨表引用，不在 owner 图里），本次未改动。
        (3, None, "ZONE"),
        (5, Some(3), "BRAN"),
        (60, Some(5), "TUBI"),
    ]);

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(82, NetOp::Modified, true)],
        &default_unit_types(),
    );
    // 没有反向索引时仍按 Normal Granularity 重建目录父节点；不会跳过。
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_refno, r(81).to_pdms_str());
    assert_eq!(no_gen, 0);
    assert!(warnings.is_empty(), "{warnings:?}");
}


/// 缺口 B「已消费」：反向索引把共享规格 SPCO 反查到两条引用分支 → 两条 BRAN 都被
/// 级联重生成，规格自身无 MDU 也不再计入 no_generation / 告警（TUBI 口径随之更新）。
#[test]
fn reverse_cascade_shared_spec_regenerates_referring_branches() {
    let snap = snap_with_refs(
        &[
            (80, None, "SPWL"),
            (81, Some(80), "CATA"),
            (82, Some(81), "SPCO"), // 被 BRAN 5/50 经 HSTU/LSTU→CATR 引用的共享规格
            (3, None, "ZONE"),
            (5, Some(3), "BRAN"),
            (50, Some(3), "BRAN"),
            (60, Some(5), "TUBI"),
        ],
        &[(82, &[5, 50])],
    );

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(82, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(
        no_gen, 0,
        "referrers resolved → not an ungeneratable change"
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(units.len(), 2, "both referring branches regenerate");
    for root in [5u64, 50] {
        let unit = unit_of(&units, root);
        assert_eq!(unit.noun, "BRAN");
        assert_eq!(unit.cascaded, 1);
        assert_eq!(
            unit.modified, 0,
            "the branch itself did not change directly"
        );
        assert!(unit.will_generate);
    }
}


/// 缺口 A「已消费」：反向索引把被移动的 NOZZ 反查到相连分支 → EQUI 直接重生成 +
/// 被连接 BRAN 级联重生成（其头段 TUBI 随接管位置更新）。
#[test]
fn reverse_cascade_nozzle_move_regenerates_connected_branch() {
    let snap = snap_with_refs(
        &[
            (1, None, "WORL"),
            (2, Some(1), "SITE"),
            (3, Some(2), "ZONE"),
            (7, Some(3), "EQUI"),
            (70, Some(7), "NOZZ"),
            (4, Some(3), "PIPE"),
            (5, Some(4), "BRAN"),
            (60, Some(5), "TUBI"),
        ],
        &[(70, &[5])], // BRAN(5) 的 HREF 引用 NOZZ(70)
    );

    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(70, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(no_gen, 0);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(units.len(), 2, "EQUI (direct) + connected BRAN (cascaded)");

    // NOZZ 自身归一到 EQUI（直接重生成）。
    let equi = unit_of(&units, 7);
    assert_eq!(equi.noun, "EQUI");
    assert_eq!(equi.modified, 1);
    assert!(equi.will_generate);

    // 被连接分支经反向级联重生成（头段 TUBI 更新），非直接改动。
    let bran = unit_of(&units, 5);
    assert_eq!(bran.noun, "BRAN");
    assert_eq!(bran.cascaded, 1);
    assert_eq!(bran.modified, 0);
    assert!(bran.will_generate);
}


/// 级联去重 + 空索引不改行为：一次改共享规格、多引用者归一到同一 BRAN 时只累计到
/// 一个单元；反向索引缺省为空时 `build_unit_rollup` 行为与旧实现完全一致。
#[test]
fn reverse_cascade_dedupes_and_empty_index_is_a_noop() {
    // 两个引用者都在同一条 BRAN(5) 下 → 级联归一到同一个单元根。
    let snap = snap_with_refs(
        &[
            (3, None, "ZONE"),
            (5, Some(3), "BRAN"),
            (61, Some(5), "ELBO"),
            (62, Some(5), "GASK"),
            (82, None, "SPCO"),
        ],
        &[(82, &[61, 62])],
    );
    let (units, no_gen, _) = build_unit_rollup(
        &snap,
        &[change(82, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(no_gen, 0);
    assert_eq!(
        units.len(),
        1,
        "both referrers collapse to their shared BRAN"
    );
    assert_eq!(unit_of(&units, 5).cascaded, 2);

    // 反向索引为空时没有级联，但 Normal Granularity 仍重建变更本身。
    let empty = base_snap(&[(82, None, "SPCO")]);
    let (units, no_gen, warnings) = build_unit_rollup(
        &empty,
        &[change(82, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_refno, r(82).to_pdms_str());
    assert_eq!(no_gen, 0);
    assert!(warnings.is_empty());
}


/// ADR-003 B3（间接引用）：改动 TABITE，经目录中间体 SPCO 传递级联到设计 BRAN。
/// SPCO 无交付单元（目录里），BFS 应穿过它继续上溯到有 MDU 的 BRAN。
#[test]
fn reverse_cascade_is_transitive_through_catalog_intermediates() {
    let snap = snap_with_refs(
        &[
            (90, None, "TABI"), // 被 SPCO 引用的表项（目录，无 MDU）
            (80, None, "SPWL"),
            (81, Some(80), "CATA"),
            (82, Some(81), "SPCO"), // 目录中间体，无 MDU
            (3, None, "ZONE"),
            (5, Some(3), "BRAN"),
        ],
        &[
            (90, &[82]), // SPCO 引用 TABITE
            (82, &[5]),  // BRAN 引用 SPCO
        ],
    );
    let (units, no_gen, warnings) = build_unit_rollup(
        &snap,
        &[change(90, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(no_gen, 0, "reached a delivery unit transitively");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(units.len(), 1);
    let bran = unit_of(&units, 5);
    assert_eq!(bran.cascaded, 1);
    assert!(bran.will_generate);
}


/// 传递级联对环安全（visited 去重）：SPCO 与另一目录体互相引用，仍收敛到 BRAN。
#[test]
fn reverse_cascade_transitive_is_cycle_safe() {
    let snap = snap_with_refs(
        &[
            (90, None, "TABI"),
            (82, None, "SPCO"),
            (83, None, "SCOM"),
            (3, None, "ZONE"),
            (5, Some(3), "BRAN"),
        ],
        &[
            (90, &[82]),
            (82, &[83]),
            (83, &[82, 5]), // 82<->83 互引成环 + 83->5
        ],
    );
    let (units, no_gen, _) = build_unit_rollup(
        &snap,
        &[change(90, NetOp::Modified, true)],
        &default_unit_types(),
    );
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 1);
    assert!(unit_of(&units, 5).will_generate);
}


/// The rollup above only cascades through a catalogue intermediate when the
/// LOADER supplies that intermediate's own referrers. A single-hop load
/// leaves SPCO keyless, so the BRAN behind it is never reached and the
/// change is silently counted as「无法解析最小交付单元」(ADR-003 B3).
#[tokio::test]
async fn reverse_cascade_closure_loads_every_hop() {
    // TABITE 90 <- SPCO 82 <- BRAN 5
    let stored = [(r(82), r(90)), (r(5), r(82))];
    let mut queried = Vec::new();

    let closure = collect_ref_reversal_closure(&HashSet::from([r(90)]), |frontier| {
        let edges = fake_ref_rev(&stored, &mut queried, frontier);
        async move { anyhow::Ok(edges) }
    })
    .await
    .expect("load reverse-reference closure");

    assert_eq!(closure.get(&r(90)), Some(&vec![r(82)]), "hop 1 TABITE→SPCO");
    assert_eq!(closure.get(&r(82)), Some(&vec![r(5)]), "hop 2 SPCO→BRAN");
}


/// Mutually referencing catalogue elements must not make the loader spin:
/// each element is queried at most once and the walk still reaches the BRAN.
#[tokio::test]
async fn reverse_cascade_closure_terminates_on_cycles() {
    // 82 <-> 83 reference each other; BRAN 5 references 83.
    let stored = [
        (r(82), r(90)),
        (r(83), r(82)),
        (r(82), r(83)),
        (r(5), r(83)),
    ];
    let mut queried = Vec::new();

    let closure = collect_ref_reversal_closure(&HashSet::from([r(90)]), |frontier| {
        let edges = fake_ref_rev(&stored, &mut queried, frontier);
        async move { anyhow::Ok(edges) }
    })
    .await
    .expect("load reverse-reference closure");

    assert!(
        closure
            .get(&r(83))
            .is_some_and(|referrers| referrers.contains(&r(5))),
        "cycle must not hide the design referrer: {closure:?}"
    );
    let unique: HashSet<RefnoEnum> = queried.iter().copied().collect();
    assert_eq!(
        unique.len(),
        queried.len(),
        "每个元素最多查询一次: {queried:?}"
    );
}


#[tokio::test]
async fn owner_graph_read_error_is_not_treated_as_a_missing_record() {
    let error = collect_base_graph(HashSet::from([r(5)]), |_| async {
        anyhow::bail!("surreal unavailable")
    })
    .await
    .expect_err("owner graph read failures must abort planning");

    assert!(
        error.to_string().contains("surreal unavailable"),
        "{error:#}"
    );
}


#[tokio::test]
async fn reverse_cascade_closure_reports_truncation() {
    let stored = [(r(82), r(90)), (r(83), r(82)), (r(5), r(83))];
    let (closure, truncated) = collect_ref_reversal_closure_with_limit(
        &HashSet::from([r(90)]),
        2,
        Some(MAX_REVERSE_CASCADE_HOPS),
        |frontier| {
            let mut queried = Vec::new();
            let edges = fake_ref_rev(&stored, &mut queried, frontier);
            async move { anyhow::Ok(edges) }
        },
    )
    .await
    .expect("load bounded reverse-reference closure");

    assert!(truncated);
    assert_eq!(closure.get(&r(90)), Some(&vec![r(82)]));
    assert_eq!(closure.get(&r(82)), Some(&vec![r(83)]));
}


#[tokio::test]
async fn deferred_reverse_cascade_has_no_hop_limit() {
    let stored = (0..10).map(|i| (r(i + 2), r(i + 1))).collect::<Vec<_>>();
    let (closure, truncated) = collect_ref_reversal_closure_with_limit(
        &HashSet::from([r(1)]),
        usize::MAX,
        None,
        |frontier| {
            let mut queried = Vec::new();
            let edges = fake_ref_rev(&stored, &mut queried, frontier);
            async move { anyhow::Ok(edges) }
        },
    )
    .await
    .expect("load unbounded deferred cascade");

    assert!(!truncated);
    assert_eq!(closure.get(&r(10)), Some(&vec![r(11)]));
}


#[test]
fn reference_cascade_targets_admits_references_and_cascade_names_only() {
    let referrer = r(100);
    let att = ref_attmap(&[
        ("SPRE", r(1)),  // DependencyCascade → kept
        ("CATR", r(2)),  // DependencyCascade → kept
        ("HREF", r(3)),  // connection (DependencyCascade) → kept
        ("OWNER", r(4)), // ELEMENT ref, but ownership graph handles it → excluded
        ("NAME", r(5)),  // non-reference, DataOnly → excluded
    ]);
    let targets = reference_cascade_targets(&att, referrer);
    assert!(targets.contains(&r(1)));
    assert!(targets.contains(&r(2)));
    assert!(targets.contains(&r(3)));
    assert!(
        !targets.contains(&r(4)),
        "OWNER is structural, not a reversed cross-reference"
    );
    assert!(!targets.contains(&r(5)));
    assert_eq!(targets.len(), 3);
}


#[test]
fn reference_cascade_targets_dedupes_and_excludes_self() {
    let referrer = r(100);
    let att = ref_attmap(&[
        ("SPRE", r(1)),
        ("CATR", r(1)),   // same target twice → dedup to one
        ("HREF", r(100)), // self reference → excluded
    ]);
    assert_eq!(reference_cascade_targets(&att, referrer), vec![r(1)]);
}


#[test]
fn reference_cascade_targets_handles_ref_lists() {
    let referrer = r(100);
    let mut att = NamedAttrMap::default();
    // PRTREF is DependencyCascade and can carry a ref list.
    att.insert(
        "PRTREF".to_string(),
        NamedAttrValue::RefU64Array(vec![r(1), r(2)]),
    );
    let targets = reference_cascade_targets(&att, referrer);
    assert!(targets.contains(&r(1)) && targets.contains(&r(2)));
    assert_eq!(targets.len(), 2);
}


#[test]
fn reference_cascade_targets_includes_schema_element_refs_not_in_curated_names() {
    let info = aios_core::get_default_pdms_db_info();
    let dynamic_ref_name = info
        .named_attr_info_map
        .iter()
        .flat_map(|noun| {
            noun.value()
                .iter()
                .map(|entry| entry.value().name.clone())
                .collect::<Vec<_>>()
        })
        .find(|name| {
            attribute_is_reference(name)
                && classify_attribute_effect(name) == AttributeEffect::Unknown
        })
        .expect("default schema must contain an ELEMENT ref outside curated names");
    let referrer = r(100);
    let target = r(77);
    let att = ref_attmap(&[(&dynamic_ref_name, target)]);

    assert_eq!(
        reference_cascade_targets(&att, referrer),
        vec![target],
        "schema ELEMENT ref {dynamic_ref_name} must be indexed"
    );
}


/// P1 审核修复的钉子：ELEMENT 引用即便被效果分类归入 DirectGeometry
/// （`NGMR`/`ORRF`/`VXREF`），也必须建反向边——分类不应吞掉级联。
#[test]
fn reference_cascade_targets_indexes_geometry_classified_element_refs() {
    let referrer = r(100);
    let att = ref_attmap(&[("NGMR", r(1)), ("ORRF", r(2)), ("VXREF", r(3))]);
    let targets = reference_cascade_targets(&att, referrer);
    for expected in [r(1), r(2), r(3)] {
        assert!(targets.contains(&expected), "{targets:?}");
    }
    assert_eq!(targets.len(), 3);
}


/// 系统性守护：schema 里所有 ELEMENT 引用属性（唯一例外 `OWNER`）都有
/// 建边资格。防止未来某个引用名被写进非 CASCADE 名单后静默丢边。
#[test]
fn all_schema_element_refs_except_owner_are_edge_eligible() {
    let info = aios_core::get_default_pdms_db_info();
    let mut names = std::collections::BTreeSet::new();
    for noun in info.named_attr_info_map.iter() {
        for entry in noun.value().iter() {
            let name = entry.value().name.trim().to_ascii_uppercase();
            if !name.is_empty() && attribute_is_reference(&name) {
                names.insert(name);
            }
        }
    }
    assert!(names.len() > 50, "ELEMENT 引用属性过少：{}", names.len());
    for name in &names {
        assert_eq!(
            reference_edge_eligible(name),
            name != "OWNER",
            "{name} 的建边资格与预期不符"
        );
    }
}


/// C-REF-02（v2 测试计划 批次 C·级联范围**下界**）：core.dll 的依赖订阅按
/// `(noun, attribute)` 建键（`DB_UserChangesDependency::addSubsciber` 0x59a1140），
/// 使用者反查必须一个不少。离线下界 = curated `DependencyCascade` 名单 ∪ 运行库
/// schema 全部 ELEMENT 引用属性（结构性 `OWNER` 除外，归 ownership 图）——逐名
/// 断言建边资格，漏一个名字就存在「共享元件变了、引用者不刷新」的路径。
#[test]
fn c_ref_02_cascade_lower_bound_covers_every_dependency_reference() {
    let referrer = r(100);
    let target = r(77);

    // 下界的 curated 半边：DependencyCascade 名单逐名建边。
    for name in crate::data_interface::model_impact::DEPENDENCY_CASCADE_ATTR_NAMES {
        let att = ref_attmap(&[(name, target)]);
        assert_eq!(
            reference_cascade_targets(&att, referrer),
            vec![target],
            "curated cascade name {name} must produce a reverse edge"
        );
    }

    // 下界的 schema 半边：运行库全部 ELEMENT 引用属性（除 OWNER）逐名建边。
    let info = aios_core::get_default_pdms_db_info();
    let mut schema_names = std::collections::BTreeSet::new();
    for noun in info.named_attr_info_map.iter() {
        for entry in noun.value().iter() {
            schema_names.insert(entry.value().name.clone());
        }
    }
    if schema_names.is_empty() {
        return; // 无 schema 的环境软跳过（与 curated 对账守护同口径）
    }
    let mut checked = 0usize;
    for name in &schema_names {
        if !attribute_is_reference(name) {
            continue;
        }
        let expected =
            if crate::data_interface::model_impact::normalize_attribute_name(name) == "OWNER" {
                Vec::new()
            } else {
                vec![target]
            };
        let att = ref_attmap(&[(name, target)]);
        assert_eq!(
            reference_cascade_targets(&att, referrer),
            expected,
            "schema ELEMENT ref {name} violates the cascade lower bound"
        );
        checked += 1;
    }
    assert!(
        checked > 100,
        "lower-bound sweep looks vacuous: only {checked} schema ELEMENT refs seen"
    );
}


/// C-REF-03（v2 测试计划 批次 C·级联范围**上界**）：`ref_rev` 不带属性维度（G8），
/// 守住上界的方式是钉死建边资格 = 「schema ELEMENT 引用（除 OWNER）∪ curated
/// DependencyCascade」，其余一切属性（数据、几何数值、位姿…）即使值长得像引用
/// 也不得建边——否则传播范围会静默放大、把无关 noun 拉进重生成集合。
#[test]
fn c_ref_03_cascade_upper_bound_rejects_every_non_dependency_attribute() {
    let referrer = r(100);
    let target = r(77);

    // 典型非级联属性显式拒绝（值刻意给成引用形态，资格必须按名字裁决）。
    for name in ["NAME", "DESC", "POS", "ORI", "HEIG", "OWNER"] {
        let att = ref_attmap(&[(name, target)]);
        assert_eq!(
            reference_cascade_targets(&att, referrer),
            Vec::<RefnoEnum>::new(),
            "{name} must never widen the cascade"
        );
    }

    // 全 schema 扫描：既非 ELEMENT 引用、又非 curated DependencyCascade 的属性
    // 一律不建边。
    let info = aios_core::get_default_pdms_db_info();
    let mut schema_names = std::collections::BTreeSet::new();
    for noun in info.named_attr_info_map.iter() {
        for entry in noun.value().iter() {
            schema_names.insert(entry.value().name.clone());
        }
    }
    if schema_names.is_empty() {
        return; // 无 schema 的环境软跳过
    }
    let mut checked = 0usize;
    for name in &schema_names {
        if attribute_is_reference(name)
            || classify_attribute_effect(name) == AttributeEffect::DependencyCascade
        {
            continue;
        }
        let att = ref_attmap(&[(name, target)]);
        assert_eq!(
            reference_cascade_targets(&att, referrer),
            Vec::<RefnoEnum>::new(),
            "non-dependency attribute {name} violates the cascade upper bound"
        );
        checked += 1;
    }
    // schema_names 按属性名去重，当前 schema 去重后约 558 个非依赖属性；
    // 门槛只为识破 schema 加载失败导致的空转，不追口径。
    assert!(
        checked > 300,
        "upper-bound sweep looks vacuous: only {checked} non-dependency attributes seen"
    );
}


#[test]
fn collect_reverse_index_rows_backfills_all_current_referrers() {
    let target = r(82);
    let mut first = ref_attmap(&[("SPRE", target)]);
    first.insert("REFNO".into(), NamedAttrValue::RefnoEnumType(r(5)));
    let mut second = ref_attmap(&[("SPRE", target), ("CATR", r(70))]);
    second.insert("REFNO".into(), NamedAttrValue::RefnoEnumType(r(50)));

    let rows = collect_reverse_index_rows([&first, &second]);

    assert!(rows.contains(&(r(5), target)));
    assert!(rows.contains(&(r(50), target)));
    assert!(rows.contains(&(r(50), r(70))));
    assert_eq!(rows.len(), 3);
}


/// ADR-063：`ref_rev` 只是 UI 便利，不是正确性依赖。三条钉在一起看才成立——
///
/// D1 选根不读它（默认窗口规划器全文没有反查）；D2 读透形态不维护它；
/// D3 读透形态下**读它要报错**，绝不返回空集——空集与「真的没有引用者」长得一样，
/// 而后者会让引用它的根静默不重生成。少了 D3，D2 就是个静默漏算的开关。
#[test]
fn ref_rev_is_a_ui_convenience_and_never_answers_root_selection() {
    let planner = include_str!("../../window_root_plan.rs");
    for forbidden in ["<-ref_rev", "->ref_rev", "ref_reversal", "FROM ref_rev"] {
        assert!(
            !planner.contains(forbidden),
            "默认窗口规划器不许反查 ref_rev（ADR-063 D1）：{forbidden}"
        );
    }

    // 2026-09-10 起 `ref_rev` 语句在 Task 只渲染（`build_reverse_index_statements`）、随
    // 工件由 lane 执行；形态门要挡在渲染之前，否则读透形态下 lane 会替 Task 把索引写回去。
    let pipeline = include_str!("../../increment_pipeline.rs")
        .split_once("async fn apply_one(")
        .expect("apply_one 还在")
        .1;
    let guarded = pipeline
        .find("if env.data_face.is_read_through() {")
        .expect("反向索引渲染必须先问形态（ADR-063 D2）");
    let rendered = pipeline
        .find("build_reverse_index_statements(&range_eles)")
        .expect("渲染调用还在");
    assert!(
        guarded < rendered,
        "读透形态必须在渲染之前就跳过（ADR-063 D2）"
    );

    let body = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"))
        .split_once("async fn fetch_ref_rev_edges(")
        .expect("生产侧反查入口还在")
        .1
        .split_once("\n}\n")
        .expect("函数有结尾")
        .0;
    assert!(
        body.contains("is_read_through()") && body.contains("ensure!"),
        "读透形态下反查必须报错而不是返回空集（ADR-063 D3）：{body}"
    );
}


#[test]
fn extract_reverse_ref_edges_deleted_purges_and_none_is_noop() {
    let refno = RefU64((1u64 << 32) | 7);

    let del = EleOperationData::new(refno, 1, EleOperationDetail::Deleted);
    let edges = extract_reverse_ref_edges(&del);
    assert_eq!(edges.referrer, RefnoEnum::from(refno));
    assert!(
        edges.purge,
        "a deleted referrer must purge its outgoing edges"
    );
    assert!(edges.referenced.is_empty());

    let none = EleOperationData::new(refno, 1, EleOperationDetail::None);
    let edges = extract_reverse_ref_edges(&none);
    assert!(!edges.purge);
    assert!(edges.referenced.is_empty());
}


#[test]
fn build_reverse_index_statements_skips_none_and_deletes_by_referrer() {
    let a = RefU64((1u64 << 32) | 7);
    let b = RefU64((1u64 << 32) | 8);
    let mut range: BTreeMap<u32, Vec<EleOperationData>> = BTreeMap::new();
    range.insert(
        1,
        vec![
            EleOperationData::new(a, 1, EleOperationDetail::Deleted), // → DELETE only
            EleOperationData::new(b, 1, EleOperationDetail::None),    // → nothing (no-op)
        ],
    );
    let stmts = build_reverse_index_statements(&range);
    assert_eq!(
        stmts.len(),
        1,
        "None emits nothing; Deleted emits one DELETE"
    );
    // Adjacency-local arrow delete, not a `WHERE` filter over the table.
    assert_eq!(
        stmts[0],
        format!("DELETE {}->ref_rev;", RefnoEnum::from(a).to_pe_key())
    );
    assert!(stmts.iter().all(|s| !s.contains("INSERT")));
}


/// A referrer with references must emit an idempotent RELATION insert whose
/// composite id is derived from the edge itself, so replaying a window
/// cannot duplicate edges.
#[test]
fn build_reverse_index_statements_emit_keyed_relation_edges() {
    let referrer = RefnoEnum::from(RefU64((1u64 << 32) | 7));
    let target = RefnoEnum::from(RefU64((1u64 << 32) | 9));
    let edge = render_ref_rev_edge(&referrer.to_pe_key(), target);

    assert_eq!(
        edge,
        format!(
            "{{ id: ref_rev:[{referrer}, {target}], in: {referrer}, out: {target} }}",
            referrer = referrer.to_pe_key(),
            target = target.to_pe_key()
        )
    );
}


#[test]
fn build_reverse_index_statements_empty_window_is_empty() {
    let range: BTreeMap<u32, Vec<EleOperationData>> = BTreeMap::new();
    assert!(build_reverse_index_statements(&range).is_empty());
}


/// 批量口径（plan 2026-09-06 P3）：两个 referrer 各带引用 → 两条邻接 DELETE 排在前面，
/// 边攒成**一条** `INSERT RELATION IGNORE`；没有逐 referrer 的 INSERT。
#[test]
fn build_reverse_index_statements_batches_all_edges_into_one_insert_after_the_deletes() {
    use crate::data_interface::ele_data::EleData;
    use aios_core::NamedAttrValue;
    fn referrer(refno: RefU64, spre: RefU64) -> EleData {
        let mut ele = EleData::default();
        ele.refno = refno;
        let map = &mut ele.whole_attmap.attmap.map;
        map.insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        map.insert("TYPE".into(), NamedAttrValue::StringType("BRAN".into()));
        map.insert("SPRE".into(), NamedAttrValue::RefU64Type(spre));
        ele
    }
    let (a, b, spec) = (
        RefU64((1u64 << 32) | 7),
        RefU64((1u64 << 32) | 8),
        RefU64((2u64 << 32) | 1),
    );
    let mut range: BTreeMap<u32, Vec<EleOperationData>> = BTreeMap::new();
    range.insert(
        1,
        vec![
            EleOperationData::new(a, 1, EleOperationDetail::Add(referrer(a, spec))),
            EleOperationData::new(b, 1, EleOperationDetail::Add(referrer(b, spec))),
        ],
    );
    let stmts = build_reverse_index_statements(&range);
    let deletes = stmts.iter().filter(|s| s.starts_with("DELETE ")).count();
    let inserts = stmts.iter().filter(|s| s.starts_with("INSERT")).count();
    assert_eq!(deletes, 2, "{stmts:?}");
    assert_eq!(inserts, 1, "整窗口的边攒成一条 INSERT: {stmts:?}");
    assert!(
        stmts.iter().position(|s| s.starts_with("INSERT"))
            > stmts.iter().rposition(|s| s.starts_with("DELETE ")),
        "全部 DELETE 排在 INSERT 之前: {stmts:?}"
    );
    let insert = stmts.last().unwrap();
    assert!(
        insert.starts_with("INSERT RELATION IGNORE INTO ref_rev ["),
        "{insert}"
    );
    assert!(
        insert.contains(&format!(
            "ref_rev:[{}, {}]",
            RefnoEnum::from(a).to_pe_key(),
            RefnoEnum::from(spec).to_pe_key()
        )),
        "{insert}"
    );
    assert!(
        insert.contains(&format!(
            "ref_rev:[{}, {}]",
            RefnoEnum::from(b).to_pe_key(),
            RefnoEnum::from(spec).to_pe_key()
        )),
        "{insert}"
    );
}


#[test]
fn assemble_ref_reversal_groups_by_referenced_and_dedupes() {
    let rows = vec![
        (r(5), r(82)),
        (r(50), r(82)),
        (r(5), r(82)), // duplicate referrer for same referenced → deduped
        (r(9), r(70)),
    ];
    let map = assemble_ref_reversal(&rows);
    assert_eq!(map.get(&r(82)).unwrap(), &vec![r(5), r(50)]);
    assert_eq!(map.get(&r(70)).unwrap(), &vec![r(9)]);
}


#[test]
fn the_batch_receipt_carries_the_credential_advance_receipt() {
    use crate::data_interface::window_root_plan::CredentialAdvanceReceipt;

    // 正常形态：名单非空 → requested = advanced，degraded 整格不出现。
    let mut advanced = batch(7997, BatchStatus::Applied);
    advanced.credential_advance = Some(CredentialAdvanceReceipt {
        requested: 12,
        advanced: 12,
        degraded: None,
    });
    let json = serde_json::to_value(&advanced).unwrap();
    assert_eq!(json["credential_advance"]["requested"], 12, "{json}");
    assert_eq!(json["credential_advance"]["advanced"], 12, "{json}");
    assert!(
        json["credential_advance"].get("degraded").is_none(),
        "degraded 缺席时整格不出现：{json}"
    );

    // 退化形态：护栏不信闭包 → 两个 0 加一句原因原文。
    let mut degraded = batch(7997, BatchStatus::Applied);
    degraded.credential_advance = Some(CredentialAdvanceReceipt {
        requested: 0,
        advanced: 0,
        degraded: Some("candidates_ratio_above_threshold".into()),
    });
    let json = serde_json::to_value(&degraded).unwrap();
    assert_eq!(
        json["credential_advance"]["degraded"], "candidates_ratio_above_threshold",
        "{json}"
    );

    // 缺席形态：整键不出现，而不是 null。
    let absent = batch(7997, BatchStatus::Applied);
    let json = serde_json::to_value(&absent).unwrap();
    assert!(json.get("credential_advance").is_none(), "整键缺席：{json}");
}


/// 凭证前移的账只从成功结果搬：失败早退（`failed_window_result`）恒为 `None`。
///
/// 结构体上有了字段，不等于每条出口都填了它——这条钉的是搬运点本身。
#[test]
fn the_applied_batch_moves_the_credential_advance_receipt_from_the_success() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("if let Some(success) = incr.successes.first() {")
        .expect("成功收尾块")
        .1
        .split_once("// MySQL 可选同步")
        .expect("收尾块边界")
        .0;
    let counts = body
        .find("batch.set_change_counts(&success.range_eles);")
        .expect("增删改统计");
    let moved = body
        .find("batch.credential_advance = success.credential_advance.clone();")
        .expect("凭证前移必须从成功结果搬到回执");
    assert!(counts < moved, "搬运必须落在同一个成功块内且在其后：{body}");

    // 失败早退那条出口拿不到成功结果，只能是 `None`。
    let worker = concat!(
        include_str!("../../batch_worker/task_context.rs"),
        "\n",
        include_str!("../../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../../batch_worker/runner.rs"),
        "\n",
        include_str!("../../batch_worker.rs"),
    );
    let failed = worker
        .split_once("fn failed_window_result(")
        .expect("失败早退构造点")
        .1
        .split_once("units: Vec::new(),")
        .expect("构造点边界")
        .0;
    assert!(
        failed.contains("credential_advance: None,"),
        "失败批次没有凭证前移可搬：{failed}"
    );
}


#[test]
fn batch_change_counts_use_the_frozen_net_operations() {
    let mut batch = batch(8000, BatchStatus::Applied);
    let operations = BTreeMap::from([(
        235,
        vec![
            EleOperationData::new(
                r(1).into(),
                235,
                EleOperationDetail::Add(Default::default()),
            ),
            EleOperationData::new(
                r(2).into(),
                235,
                EleOperationDetail::Modified(crate::data_interface::ele_ops::ModifiedElement {
                    current_data: Default::default(),
                    added_attrs: Default::default(),
                    deleted_attrs: Default::default(),
                    modified_attrs: Default::default(),
                    added_explicit_attrs: Default::default(),
                    deleted_explicit_attrs: Default::default(),
                    modified_explicit_attrs: Default::default(),
                    added_uda_attrs: Default::default(),
                    deleted_uda_attrs: Default::default(),
                    modified_uda_attrs: Default::default(),
                    noun: "STRU".into(),
                    children_changed: None,
                }),
            ),
            EleOperationData::new(r(3).into(), 235, EleOperationDetail::Deleted),
            EleOperationData::new(r(4).into(), 235, EleOperationDetail::None),
        ],
    )]);

    batch.set_change_counts(&operations);

    assert_eq!(batch.added_elements, 1);
    assert_eq!(batch.modified_elements, 1);
    assert_eq!(batch.deleted_elements, 1);
    assert_eq!(batch.changed_elements, 3, "None 不属于增删改合计");
}


#[test]
fn one_dbnum_failing_while_others_succeed_is_partial() {
    let status = aggregate_manual_status(
        &[
            batch(1, BatchStatus::Applied),
            batch(2, BatchStatus::Failed),
        ],
        &[],
    );
    assert_eq!(status, ManualUpdateStatus::Partial);
}


#[test]
fn data_success_with_model_failure_is_partial() {
    // 数据成功后模型失败：数据批次不回滚（Applied 保持），任务整体部分完成。
    let status = aggregate_manual_status(
        &[batch(1, BatchStatus::Applied)],
        &[unit_result(5, UnitGenStatus::Failed)],
    );
    assert_eq!(status, ManualUpdateStatus::Partial);
}


#[test]
fn nothing_succeeding_is_failed_and_nothing_executable_is_up_to_date() {
    assert_eq!(
        aggregate_manual_status(&[batch(1, BatchStatus::Failed)], &[]),
        ManualUpdateStatus::Failed
    );
    // Skipped batches are not executable work.
    assert_eq!(
        aggregate_manual_status(&[batch(1, BatchStatus::Skipped)], &[]),
        ManualUpdateStatus::UpToDate
    );
    assert_eq!(
        aggregate_manual_status(&[], &[]),
        ManualUpdateStatus::UpToDate
    );
}


/// 读状态失败必须计为 Failed，不得借 Skipped 伪装成 up_to_date（2026-08-06 审计）。
///
/// Skipped 在上面的聚合口径里等于「无可执行工作」——这只配给判得出结论的主动
/// 裁决（阻断异常、排除）。7999@42 实测：一次持久层读错误走了 Skipped，任务
/// 终态 succeeded/up_to_date，水位没动也没人重试，故障完全不可见。
#[test]
fn a_state_read_error_fails_the_batch_instead_of_masking_as_skipped() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let match_block = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum 必须存在")
        .1
        .split_once("match DbnumState::classify_scan_on(env.db, &obs).await")
        .expect("执行侧必须复核扫描裁决")
        .1
        .split_once("DbnumState::record_observation")
        .expect("复核之后是扫描观察落库")
        .0;
    assert!(
        match_block.contains("status: BatchStatus::Failed"),
        "classify_scan 的 Err 分支必须产出 Failed 批次: {match_block}"
    );
    assert!(
        !match_block.contains("skipped("),
        "读失败不得复用 skipped 闭包: {match_block}"
    );
}


/// `执行阶段:` 这个前缀专属于「进入了一个登记过的阶段」——控制台印一行、任务
/// 登记表记一格，两边一起写。
///
/// 回退成裸 `println!` 等于「屏幕上有、回执里没有」：异机排查只剩一张截图，而
/// `/tasks` 上那个 failed 任务说不出自己死在哪一步。收集口有十几个各自具名的
/// 硬失败出口，回执里那句原话分不出它发生在收集还是写回。
///
/// 走完一步的提示走 `阶段完成:`，**不登记**。它们不是可以死在里面的地方，登记
/// 了反而会盖掉真正该显示的那一格——「暂存应用返回」印在 apply 之后，把它记成
/// 阶段，apply 自己失败的批次就会显示成死在它的下一步。
///
/// 另一半是次序：登记必须发生在真正开始收集**之前**，否则窗口在收集里炸掉时
/// 登记表停在上一个阶段，指向的是已经走完的那一步。
#[test]
fn every_execution_stage_is_registered_not_just_printed() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum 必须存在")
        .1
        .split_once(concat!("async fn ", "build_transform_target_summaries("))
        .expect("execute_one_dbnum 之后应当是 build_transform_target_summaries")
        .0;

    assert!(
        !body.contains(concat!("println!(\"dbnum={dbnum} 执行", "阶段")),
        "阶段行不得只印不记，走 Self::stage: {body}"
    );
    let registered = body
        .find("\"collect_window\"")
        .expect("收集这一步必须登记阶段");
    let collecting = body
        .find("IncrementPipeline::collect_window_for_candidate(")
        .expect("执行体必须走候选收集入口");
    assert!(
        registered < collecting,
        "阶段要在收集之前登记，否则炸在收集里时登记表指向上一步: {body}"
    );
}


/// `merged_sesnos` 的基线必须用入队时冻结、随 `FrozenBatch` 传进来的那份，
/// 执行体不得再现读观察值（2026-08-16 pipeline-f5 现场：入队扫描先把
/// `file_latest_sesno` 推到窗口右端，执行侧读回的「上一次观察」就是右端
/// 本身，相对预览新增合并的会话恒空）。
///
/// 钉两半：①执行体内不得出现 `previous_file_latest_sesno`（回退到旧写法
/// 立刻红）；②入队扫描必须在 `record_observation` 之前冻结基线。
#[test]
fn the_merge_baseline_is_frozen_at_enqueue_not_reread_at_execution() {
    let source = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    let body = source
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("execute_one_dbnum 必须存在")
        .1
        .split_once(concat!("async fn ", "build_transform_target_summaries("))
        .expect("execute_one_dbnum 之后应当是 build_transform_target_summaries")
        .0;
    assert!(
        !body.contains(concat!("previous_file_latest", "_sesno")),
        "执行体不得从执行时裁决再取基线，必须用 FrozenBatch 传入的冻结值"
    );
    assert!(
        body.contains("sessions_merged_after(") && body.contains("previous_observed_sesno"),
        "并入名单必须由冻结基线算出"
    );

    let enqueue_body = source
        .split_once("pub async fn enqueue_manual_update(")
        .expect("enqueue_manual_update 必须存在")
        .1
        .split_once("pub(crate) async fn execute_one_dbnum(")
        .expect("enqueue_manual_update 之后应当是 execute_one_dbnum")
        .0;
    let capture_at = enqueue_body
        .find(concat!("verdict.previous_file_latest", "_sesno()"))
        .expect("入队扫描必须冻结 merged_sesnos 基线");
    let record_at = enqueue_body
        .find("DbnumState::record_observation(")
        .expect("入队扫描必须登记观察");
    assert!(
        capture_at < record_at,
        "基线必须在 record_observation 覆盖它之前冻结（先裁决，后落库）"
    );
}


#[test]
fn retry_only_run_with_all_units_generated_is_success() {
    // 无新会话（无数据批次）时只重试模型，全部成功 → Success。
    let status = aggregate_manual_status(&[], &[unit_result(5, UnitGenStatus::Generated)]);
    assert_eq!(status, ManualUpdateStatus::Success);
}


#[test]
fn failed_side_effect_cannot_be_reported_as_success_or_up_to_date() {
    assert_eq!(
        include_model_side_effect_failure(ManualUpdateStatus::Success, true),
        ManualUpdateStatus::Partial
    );
    assert_eq!(
        include_model_side_effect_failure(ManualUpdateStatus::UpToDate, true),
        ManualUpdateStatus::Failed
    );
    assert_eq!(
        include_model_side_effect_failure(ManualUpdateStatus::Success, false),
        ManualUpdateStatus::Success
    );
}


#[test]
fn collect_unit_tasks_dedupes_by_root_and_skips_non_generating() {
    // GASK 6 is deleted (resolves pre-state under BRAN 5) and GASK 20 is
    // added (resolves post-state under BRAN 5): both map to the SAME unit
    // root, which the flat rollup already dedupes; the generation worklist
    // must contain it exactly once.
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (5, Some(3), "BRAN"),
        (6, Some(5), "GASK"),
    ]);
    snap.overlay.insert(r(20), owner_node(Some(r(5)), "GASK"));
    snap.deleted_post.insert(r(6));

    let (units, _no_gen, _) = build_unit_rollup(
        &snap,
        &[
            change(6, NetOp::Deleted, true),
            change(20, NetOp::Added, true),
        ],
        &default_unit_types(),
    );
    let root_key = r(5).to_pdms_str();
    assert_eq!(units.len(), 1, "both changes map to one unit root");
    let unit = unit_of(&units, 5);
    assert_eq!(unit.deleted, 1);
    assert_eq!(unit.added, 1);

    let tasks = collect_unit_tasks(&units, &[], 1, 42, None, &[], &[]);
    assert_eq!(tasks.len(), 1, "same root dedupes to one generation task");
    assert_eq!(tasks[0].root_refno, root_key);
    assert_eq!(tasks[0].source_end_sesno, 42);

    // A data-only change never becomes a generation task.
    let (units, _no_gen, _) = build_unit_rollup(
        &snap,
        &[change(20, NetOp::Added, false)],
        &default_unit_types(),
    );
    assert!(collect_unit_tasks(&units, &[], 1, 42, None, &[], &[]).is_empty());

    // Issue #18: deleting the delivery root itself is handled by DeleteCleanup. The preview
    // rollup may still mark the old BRAN model-affecting, but it no longer exists post-save.
    let deleted_root = DeliveryUnitSummary {
        root_refno: r(5).to_pdms_str(),
        noun: "BRAN".into(),
        deleted: 1,
        model_affecting: 1,
        will_generate: true,
        old_owner: Some(r(3).to_pdms_str()),
        new_owner: None,
        ..Default::default()
    };
    assert!(
        collect_unit_tasks(&[deleted_root], &[], 1, 42, None, &[], &[]).is_empty(),
        "a deleted delivery root must not be regenerated"
    );
}


/// B5 载体：规划器判成 `transform` 的根，其锚点随 `UnitTask.transform` 带下去；没进
/// `transform_units` 的根照旧 `None`（整根重算）。
#[test]
fn collect_unit_tasks_carries_the_rigid_motion_hint() {
    let equi = DeliveryUnitSummary {
        root_refno: r(5).to_pdms_str(),
        noun: "EQUI".into(),
        will_generate: true,
        ..Default::default()
    };
    let bran = DeliveryUnitSummary {
        root_refno: r(6).to_pdms_str(),
        noun: "BRAN".into(),
        will_generate: true,
        ..Default::default()
    };
    let hint = vec![TransformUnit {
        root_refno: r(5).to_pdms_str(),
        noun: "EQUI".into(),
        source_start_sesno: 41,
        anchors: vec![TransformAnchorWire {
            refno: r(3).to_pdms_str(),
            delta: crate::data_interface::rigid_motion::MatrixWire([0.0; 16]),
        }],
    }];
    let tasks = collect_unit_tasks(
        &[equi.clone(), bran.clone()],
        &hint,
        7997,
        42,
        None,
        &[],
        &[],
    );
    let equi_task = tasks
        .iter()
        .find(|t| t.root_refno == r(5).to_pdms_str())
        .expect("EQUI task present");
    let bran_task = tasks
        .iter()
        .find(|t| t.root_refno == r(6).to_pdms_str())
        .expect("BRAN task present");
    let carried = equi_task.transform.as_ref().expect("EQUI carries the hint");
    assert_eq!(carried.anchors.len(), 1);
    assert_eq!(carried.anchors[0].refno, r(3).to_pdms_str());
    assert_eq!(
        carried.source_start_sesno, 41,
        "算 Δ 的窗口基线 S 随提示带到执行体（重放闸对回执用）"
    );
    assert!(
        bran_task.transform.is_none(),
        "没进 transform_units 的根不带提示"
    );
    assert!(
        tasks.iter().all(|task| task.unit_publish.is_none()),
        "计划上没有单元级发布基线（开关关 / 退化窗）时一个都不带提示，与今天逐位相同"
    );

    // ADR-080 D9：计划带了基线 S，本窗的每个新单元都带单元级发布提示——与 transform 提示可以
    // 同时在（执行期 transform 优先，实施约束 7）。D10：只有计划点了名的根提示里才标 `no_model_only`。
    let tasks = collect_unit_tasks(
        &[equi.clone(), bran.clone()],
        &hint,
        7997,
        42,
        Some(41),
        &[r(6).to_pdms_str()],
        &[],
    );
    assert_eq!(tasks.len(), 2);
    for task in &tasks {
        assert_eq!(
            task.unit_publish,
            Some(UnitPublishHint {
                source_start_sesno: 41,
                no_model_only: task.root_refno == r(6).to_pdms_str(),
            }),
            "{}: 本窗产物都带基线 S；只有名单上的 BRAN 标 no_model_only",
            task.root_refno
        );
    }
    assert!(
        tasks
            .iter()
            .find(|t| t.root_refno == r(5).to_pdms_str())
            .unwrap()
            .transform
            .is_some(),
        "带了单元级提示不影响 transform 提示"
    );
    // 基线为 None 时名单不看：一个都不带提示。
    assert!(
        collect_unit_tasks(
            &[equi.clone(), bran.clone()],
            &hint,
            7997,
            42,
            None,
            &[r(6).to_pdms_str()],
            &[]
        )
        .iter()
        .all(|task| task.unit_publish.is_none()),
        "没有基线就没有单元级提示，名单上的根也不例外"
    );

    // GitHub #144：计划点名的级联目标根不带单元级提示（整根重算），别的根照旧；transform 提示不受影响，
    // D10 名单上的根若同时被点名成级联目标，也不带（规划器不会同时点两张名单，这里钉的是谁说了算）。
    let tasks = collect_unit_tasks(
        &[equi.clone(), bran.clone()],
        &hint,
        7997,
        42,
        Some(41),
        &[],
        &[r(6).to_pdms_str()],
    );
    let of = |n: u64| {
        tasks
            .iter()
            .find(|task| task.root_refno == r(n).to_pdms_str())
            .expect("task present")
    };
    assert_eq!(
        of(6).unit_publish,
        None,
        "级联目标根不带单元级提示：切给它的子计划里没有级联要它重算的那一件"
    );
    assert_eq!(
        of(5).unit_publish,
        Some(UnitPublishHint {
            source_start_sesno: 41,
            no_model_only: false,
        }),
        "名单之外的根照旧带基线 S"
    );
    assert!(of(5).transform.is_some(), "transform 提示不看这张名单");
    let both = collect_unit_tasks(
        &[equi, bran],
        &hint,
        7997,
        42,
        Some(41),
        &[r(6).to_pdms_str()],
        &[r(6).to_pdms_str()],
    );
    assert!(
        both.iter()
            .find(|task| task.root_refno == r(6).to_pdms_str())
            .expect("task present")
            .unit_publish
            .is_none(),
        "两张名单都点了它：级联目标说了算，整根重算"
    );
}


/// 几路来的交付单元合并时，单元级发布提示与 transform 提示同款：带着它的那一条补进空白。
#[test]
fn merging_the_worklist_keeps_the_unit_publish_hint() {
    let planner = unit_task(1, 5, 40, 0);
    let fresh = UnitTask {
        unit_publish: Some(UnitPublishHint {
            source_start_sesno: 41,
            no_model_only: true,
        }),
        ..unit_task(1, 5, 42, 0)
    };
    let merged = merge_unit_worklist(vec![planner, fresh]);
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].unit_publish,
        Some(UnitPublishHint {
            source_start_sesno: 41,
            no_model_only: true,
        }),
        "D10 的 no_model_only 随整条提示一起带过来"
    );
    assert_eq!(merged[0].source_end_sesno, 42);
}


/// 旧回执（没有 `kind` / `transform_fallback_reason` 两列）反序列化仍成立：`kind` 默认 `Regen`。
#[test]
fn an_old_model_unit_result_without_kind_deserialises_as_regen() {
    let legacy = serde_json::json!({
        "dbnum": 7997,
        "root_refno": "24384/5",
        "noun": "BRAN",
        "status": "generated",
        "attempts": 1,
        "message": null
    });
    let result: ModelUnitResult = serde_json::from_value(legacy).unwrap();
    assert_eq!(result.kind, UnitKind::Regen);
    assert_eq!(result.transform_fallback_reason, None);
    // 新回执带上两列后 round-trip 仍一致。
    let round: ModelUnitResult =
        serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
    assert_eq!(round.kind, UnitKind::Regen);
    assert_eq!(round.transform_fallback_reason, None);
}


#[test]
fn unit_rollup_reports_old_and_new_owner_when_unit_changes_zone() {
    // EQUI 5 (a delivery unit itself) moves from ZONE 3 to ZONE 30: the unit
    // root is unchanged (5), but its OWNER changed, so both the old and the
    // new branch must be refreshable by the client (plan 阶段 6.2).
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
        (30, Some(2), "ZONE"),
        (5, Some(3), "EQUI"),
    ]);
    snap.overlay.insert(r(5), owner_node(Some(r(30)), "EQUI"));

    let (units, _no_gen, _) = build_unit_rollup(
        &snap,
        &[change(5, NetOp::Modified, true)],
        &default_unit_types(),
    );

    let unit = unit_of(&units, 5);
    assert_eq!(unit.old_owner.as_deref(), Some(r(3).to_pdms_str().as_str()));
    assert_eq!(
        unit.new_owner.as_deref(),
        Some(r(30).to_pdms_str().as_str())
    );
}


#[test]
fn unit_rollup_added_unit_has_new_owner_only() {
    // A newly-added EQUI 7 under ZONE 3: no pre-update owner, new owner = 3.
    let mut snap = base_snap(&[
        (1, None, "WORL"),
        (2, Some(1), "SITE"),
        (3, Some(2), "ZONE"),
    ]);
    snap.overlay.insert(r(7), owner_node(Some(r(3)), "EQUI"));

    let (units, _no_gen, _) = build_unit_rollup(
        &snap,
        &[change(7, NetOp::Added, true)],
        &default_unit_types(),
    );

    let unit = unit_of(&units, 7);
    assert_eq!(unit.old_owner, None);
    assert_eq!(unit.new_owner.as_deref(), Some(r(3).to_pdms_str().as_str()));
}


#[test]
fn sessions_after_the_previous_observation_count_as_merged() {
    // 预览时文件观察到 sesno=5；执行时窗口到 7 → 6、7 是预览后合并的会话。
    assert_eq!(sessions_merged_after(&[4, 5, 6, 7], 5), vec![6, 7]);
    // 从未预览过（观察值 0）→ 全部视为新合并。
    assert_eq!(sessions_merged_after(&[4, 5], 0), vec![4, 5]);
    // 无新增。
    assert!(sessions_merged_after(&[4, 5], 7).is_empty());
}


/// 并入名单与它的平行时刻数组的两条硬约束（plant-ui ADR-0019 Q5）。
#[test]
fn merged_times_must_stay_parallel_to_the_merged_sesnos() {
    let mut result = batch(8000, BatchStatus::Applied);
    result.end_sesno = 1031;
    result.end_sesno_time = Some("2026-08-07T14:10:00+08:00".into());
    result.merged_sesnos = vec![1029, 1030, 1031];

    // 长度对不上：界面会把 1029 的时刻挂到 1030 上，比整格空着还糟。
    result.merged_sesno_times = vec![Some("2026-08-07T09:26:00+08:00".into())];
    assert!(!result.merged_times_aligned(), "长度不等必须判为错位");

    // 读不到的那条填 None 占位，长度仍然相等 → 合法。
    result.merged_sesno_times = vec![
        Some("2026-08-07T09:26:00+08:00".into()),
        None,
        Some("2026-08-07T14:10:00+08:00".into()),
    ];
    assert!(result.merged_times_aligned());

    // 末条并入正好是窗口右端：两处说的是同一页会话，时刻不许有两种说法。
    result.merged_sesno_times[2] = Some("2026-08-07T15:42:00+08:00".into());
    assert!(
        !result.merged_times_aligned(),
        "末条并入就是右端时，两处时刻必须一致"
    );

    // 右端那次保存没改元素就不进并入名单，此时末条比右端早是正常的。
    result.merged_sesnos = vec![1029, 1030];
    result.merged_sesno_times = vec![Some("2026-08-07T09:26:00+08:00".into()), None];
    assert!(
        result.merged_times_aligned(),
        "末条不是右端时不该要求两者相等"
    );
}


/// 文件打不开时的降级：时刻全空，但平行数组的长度一格不少。
#[test]
fn unreadable_file_leaves_empty_times_without_breaking_the_parallel_array() {
    let mut result = batch(8000, BatchStatus::Applied);
    result.start_sesno = 1024;
    result.end_sesno = 1031;
    result.start_sesno_time = Some("陈旧".into());
    result.end_sesno_time = Some("陈旧".into());

    let missing = std::env::temp_dir().join("plant-3-no-such-e3d-file.dbf");
    fill_batch_session_times(&mut result, "TEST", &missing, vec![1029, 1030, 1031]);

    assert_eq!(result.merged_sesnos, vec![1029, 1030, 1031]);
    assert_eq!(
        result.merged_sesno_times,
        vec![None, None, None],
        "读不到就是三个 None 占位，不许把数组缩短"
    );
    // 上一轮留下的时刻必须被覆盖掉：号和时刻只能一起说话。
    assert!(result.start_sesno_time.is_none());
    assert!(result.end_sesno_time.is_none());
    assert!(result.merged_times_aligned());
}


// `pending_record_id_is_stable_per_dbnum_and_root` 随 `manual_model_pending`
// 的读写路径一并退役；接手它的那张模型意图队列表也随 ADR-072 D5 退了，
// 任务的单元清单只在内存，没有行 id 可钉。

// `project_exec_guard_is_exclusive_per_project` 随 `ProjectExecGuard` 一并
// 退役（ADR-011 §12）：互斥由数据批次队列的单 worker 承担，见
// `batch_scheduler` / `batch_worker` 的单测。

/// 手动那条链的三段都必须过同一道阻断门。
///
/// 「落库口径」那一半已由类型系统兜住：`record_scan` /
/// `record_blocked_observation` 都是 `DbnumState` 的私有函数，模块外只能走
/// `record_observation`，选错语句已经编译不过。这里守的是剩下那一半——
/// **拿到裁决之后真的去拦**：
///
/// * `preview_one_dbnum` 曾经算完 anomaly 却照常刷新文件身份，把 `TypeChanged`
///   的判据顶掉，连自动路径下一轮都检不出来；
/// * `enqueue_manual_update` 与 `execute_one_dbnum` 只挡回退，于是「同号文件
///   被换成另一类型的库」一路畅通到水位推进。
#[test]
fn every_manual_entry_point_consults_the_shared_block_verdict() {
    let src = concat!(include_str!("../../manual_update/rollup.rs"), "\n", include_str!("../../manual_update/types.rs"), "\n", include_str!("../../manual_update.rs"));
    // 用「下一个函数定义」收边，不按缩进花括号找：这个文件是 CRLF 的。
    let body_between = |from: &str, to: &str| -> &str {
        let after = src
            .split_once(from)
            .unwrap_or_else(|| panic!("{from} 未找到"))
            .1;
        after
            .split_once(to)
            .unwrap_or_else(|| panic!("{from} 之后应当是 {to}"))
            .0
    };

    let cases = [
        (
            "preview_one_dbnum",
            body_between(
                concat!("async fn ", "preview_one_dbnum("),
                concat!("pub async fn ", "enqueue_manual_update("),
            ),
            // 预览不拦执行，它把裁决原样报进 DTO 让界面显示。
            "blocked",
            ("classify_scan(", "record_observation("),
        ),
        (
            "enqueue_manual_update",
            body_between(
                concat!("pub async fn ", "enqueue_manual_update("),
                concat!("pub(crate) async fn ", "execute_one_dbnum("),
            ),
            "block_reason()",
            ("classify_scan(", "record_observation("),
        ),
        (
            "execute_one_dbnum",
            body_between(
                concat!("pub(crate) async fn ", "execute_one_dbnum("),
                concat!("fn ", "fill_change_summary("),
            ),
            "block_reason()",
            // 执行体走任务给的库。
            ("classify_scan_on(", "record_observation_on("),
        ),
    ];

    for (name, body, gate, (classify, record)) in cases {
        assert!(
            body.contains(classify),
            "{name}: 必须用共用裁决，不得自己拼 check_file_against_state"
        );
        assert!(
            body.contains(gate),
            "{name}: 拿到裁决还得真的去拦，否则阻断类异常照常放行"
        );
        let classify_at = body.find(classify).expect("已在上面断言过存在");
        let record_at = body
            .find(record)
            .unwrap_or_else(|| panic!("{name}: 仍应落一次扫描观察"));
        assert!(
            classify_at < record_at,
            "{name}: 必须先裁决再落库——落库会按 dbnum 覆盖 db_type/file_path，\
             而它们正是判据本身"
        );
    }
}


/// 数据支撑探针探的是给它的库：有行的库号为真，没有行的库号为假。
#[tokio::test]
async fn the_backing_probe_reads_the_given_database() {
    let db = mem_db("backing_probe").await;
    let row = RefnoEnum::from("7/1").to_pe_key();
    seed(&db, &format!("CREATE {row} SET dbnum = 7;")).await;

    assert!(dbnum_has_any_pe_row_on(&db, 7).await.unwrap());
    assert!(!dbnum_has_any_pe_row_on(&db, 8).await.unwrap());
}


/// 非设计库号取自给它的库的水位登记：只算登记了非 `DESI` 类型的库，缺类型或空类型按设计侧。
#[tokio::test]
async fn non_design_dbnums_come_from_the_given_database() {
    let db = mem_db("non_design").await;
    seed(
        &db,
        "CREATE dbnum_watermark:1 SET dbnum = 1, db_type = 'DESI';
         CREATE dbnum_watermark:2 SET dbnum = 2, db_type = 'CATA';
         CREATE dbnum_watermark:3 SET dbnum = 3, db_type = '';
         CREATE dbnum_watermark:4 SET dbnum = 4;
         CREATE dbnum_watermark:5 SET dbnum = 5, db_type = 'SYST';",
    )
    .await;

    assert_eq!(
        load_non_design_dbnums_on(&db).await.unwrap(),
        HashSet::from([2, 5])
    );
}


/// 反向级联的引用边、拓扑与引用者库号都读任务给的库：目录库里的 SPCO 只穿过、不成根，
/// 设计库里经它引用到种子的 EQUI 成为生成根。
#[tokio::test]
async fn the_live_cascade_walks_the_task_database() {
    let db = mem_db("cascade").await;
    let [scom, spco, zone, equi] = ["100/1", "100/2", "200/1", "200/2"].map(RefnoEnum::from);
    let [scom_key, spco_key, zone_key, equi_key] =
        [scom, spco, zone, equi].map(|refno| refno.to_pe_key());
    seed(
        &db,
        &format!(
            "CREATE dbnum_watermark:100 SET dbnum = 100, db_type = 'CATA';
             CREATE dbnum_watermark:200 SET dbnum = 200, db_type = 'DESI';
             CREATE {scom_key} SET dbnum = 100, noun = 'SCOM', name = '/S1';
             CREATE {spco_key} SET dbnum = 100, noun = 'SPCO', name = '/P1';
             CREATE {zone_key} SET dbnum = 200, noun = 'ZONE', name = '/Z1';
             CREATE {equi_key} SET dbnum = 200, noun = 'EQUI', name = '/E1', owner = {zone_key};
             RELATE {spco_key}->ref_rev->{scom_key};
             RELATE {equi_key}->ref_rev->{spco_key};"
        ),
    )
    .await;

    let env = mem_env(&db, crate::options::DataFace::Ingest);
    let roots = expand_live_reverse_cascade(env, scom).await.unwrap();

    assert_eq!(
        roots.iter().map(|root| root.root).collect::<Vec<_>>(),
        vec![equi]
    );
}


/// 读透形态取自任务环境：那一档不维护 `ref_rev`，级联必须报错而不是返回空集（ADR-063）。
#[tokio::test]
async fn the_live_cascade_refuses_a_read_through_task() {
    let db = mem_db("cascade_read_through").await;
    let env = mem_env(&db, crate::options::DataFace::ReadThrough);

    let error = expand_live_reverse_cascade(env, RefnoEnum::from("100/1"))
        .await
        .expect_err("读透形态下级联必须报错");

    assert!(format!("{error:#}").contains("ADR-063"), "{error:#}");
}


/// 基线的身份门读写任务给的库：那里登记的已应用水位比文件新，就裁成回退重建、在读计数之前拒绝
/// （本进程的库在单测里没连，读它只会得到「身份异常阻断」）。
#[tokio::test]
async fn the_baseline_identity_gate_reads_the_task_database() {
    let db = mem_db("baseline_gate").await;
    seed(
        &db,
        "CREATE dbnum_watermark:7997 SET dbnum = 7997, owner_project = 'AMS', \
         db_type = 'DESI', file_name = 'ams7997', file_path = 'ams7997', file_size = 0, \
         file_latest_sesno = 26, applied_sesno = 26, state_revision = 3;",
    )
    .await;
    let mgr = crate::data_interface::increment_manager::offline_manager_for_tests();

    let error = mgr
        .initialize_dbnum_baseline_in(
            mem_env(&db, crate::options::DataFace::Ingest),
            "AMS",
            7997,
            "ams7997",
            std::path::Path::new("ams7997"),
            None,
            "DESI",
            12,
            crate::data_interface::dbnum_initialize::ModelHalf::Skip,
        )
        .await
        .expect_err("文件会话比已应用水位旧，基线必须拒绝");

    assert!(format!("{error:#}").contains("回退重建"), "{error:#}");
}


#[test]
fn candidate_header_and_sesno_caches_hit_preserve_warnings_and_invalidate_on_stamp_change() {
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    fn write_synth_db(
        path: &std::path::Path,
        dbnum: u32,
        db_type: &str,
        sesno: u32,
        extra_pages: usize,
        mtime: SystemTime,
    ) {
        const WORDS_PER_PAGE: usize = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE * 4;
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 4 + extra_pages];
        let put = |page: &mut [u8], off: usize, v: u32| {
            page[off..off + 4].copy_from_slice(&v.to_be_bytes());
        };
        put(&mut pages[0], 0x04, 2);
        put(&mut pages[0], 0x08, dbnum);
        put(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
        put(&mut pages[0], 0x28, 1);
        put(&mut pages[0], 0x2C, 1);
        put(&mut pages[0], 0x30, 1);
        put(&mut pages[0], 0x34, WORDS_PER_PAGE as u32);
        put(&mut pages[0], 0x38, 1);

        put(&mut pages[1], 0x00, 3);
        put(&mut pages[1], 0x04, u32::MAX);
        put(&mut pages[1], 0x0C, sesno);
        put(&mut pages[1], 0x1C, 2);
        put(&mut pages[1], 0x20, 1);

        let mut file = std::fs::File::create(path).unwrap();
        for page in &pages {
            file.write_all(page).unwrap();
        }
        file.flush().unwrap();
        file.set_modified(mtime).unwrap();
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut clock = SystemTime::now();
    let db_path = tmp.path().join("ams8000_0001");
    let bad60_path = tmp.path().join("ams8001_0001");
    let short_path = tmp.path().join("ams8002_0001");
    let missing_path = tmp.path().join("ams8003_0001");

    write_synth_db(&db_path, 8000, "DESI", 7, 0, clock);
    {
        let mut bad = std::fs::File::create(&bad60_path).unwrap();
        bad.write_all(&[0xFFu8; 64]).unwrap();
        bad.flush().unwrap();
        bad.set_modified(clock).unwrap();
    }
    std::fs::write(&short_path, b"short").unwrap();

    // Header cache: miss -> hit, preserving exact metadata & info.
    let p1 = read_candidate_header_cached(&db_path);
    assert!(!p1.cache_hit);
    assert!(p1.warning.is_none());
    assert_eq!(p1.file_size, 1024);
    assert_eq!(
        p1.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)),
        Some(("DESI", 8000))
    );
    let p2 = read_candidate_header_cached(&db_path);
    assert!(p2.cache_hit, "unchanged header must hit cache");
    assert_eq!(p2.info, p1.info);
    assert_eq!(p2.file_size, p1.file_size);

    // Non-dabacon >= 60B file: caches None and preserves exact warning message.
    let bad1 = read_candidate_header_cached(&bad60_path);
    assert!(!bad1.cache_hit);
    assert!(bad1.info.is_none());
    let expected_bad_warn = format!(
        "跳过头 60 字节不是 dabacon 描述符页的文件 {}",
        bad60_path.display()
    );
    assert_eq!(bad1.warning.as_deref(), Some(expected_bad_warn.as_str()));
    let bad2 = read_candidate_header_cached(&bad60_path);
    assert!(bad2.cache_hit, "non-dabacon file caches None");
    assert_eq!(bad2.warning.as_deref(), Some(expected_bad_warn.as_str()));

    // Short (<60B) file & missing file preserve existing behavior without poisoning cache.
    let short_probe = read_candidate_header_cached(&short_path);
    assert!(short_probe.info.is_none() && short_probe.warning.is_none());
    let miss_probe = read_candidate_header_cached(&missing_path);
    assert!(
        miss_probe
            .warning
            .as_deref()
            .is_some_and(|w| w.starts_with("跳过无法读取数据库头的文件"))
    );

    // Sesno cache: miss -> hit (both with hint_stamp and metadata lookup).
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p1.stamp),
        Ok((7, false))
    );
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p1.stamp),
        Ok((7, true))
    );
    assert_eq!(read_candidate_sesno_cached(&db_path, None), Ok((7, true)));

    // Length + mtime change (E3D append) invalidates both header and sesno caches.
    clock += Duration::from_secs(2);
    write_synth_db(&db_path, 8000, "DESI", 8, 1, clock);
    let p3 = read_candidate_header_cached(&db_path);
    assert!(!p3.cache_hit, "len change must invalidate header cache");
    assert_eq!(p3.file_size, 1280);
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p3.stamp),
        Ok((8, false))
    );
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p3.stamp),
        Ok((8, true))
    );

    // Same-length mtime-only change invalidates both caches cleanly.
    clock += Duration::from_secs(2);
    write_synth_db(&db_path, 8000, "ISOD", 9, 1, clock);
    let p4 = read_candidate_header_cached(&db_path);
    assert!(!p4.cache_hit, "mtime change must invalidate header cache");
    assert_eq!(
        p4.info.as_ref().map(|i| (i.db_type.as_str(), i.db_no)),
        Some(("ISOD", 8000))
    );
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p4.stamp),
        Ok((9, false))
    );
    assert_eq!(
        read_candidate_sesno_cached(&db_path, p4.stamp),
        Ok((9, true))
    );

    // Truncating/corrupting file invalidates sesno cache and cleans up stale entry.
    clock += Duration::from_secs(2);
    {
        let mut bad = std::fs::File::create(&db_path).unwrap();
        bad.write_all(&[0xFFu8; 64]).unwrap();
        bad.flush().unwrap();
        bad.set_modified(clock).unwrap();
    }
    assert!(read_candidate_sesno_cached(&db_path, None).is_err());
    assert!(CANDIDATE_SESNO_CACHE.get(&db_path).is_none());

    for path in [&db_path, &bad60_path, &short_path, &missing_path] {
        CANDIDATE_HEADER_CACHE.remove(path);
        CANDIDATE_SESNO_CACHE.remove(path);
    }
}
